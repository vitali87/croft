//! Source control: git status, staging, commits, branches, push and pull,
//! rebase, blame, the timeline and the commit graph.

use super::*;
use crate::widgets::source_control::KeyStop;

/// #857: Cmd+Shift+S and (when shift is reported) Ctrl+Shift+S jump to Source
/// Control from Explorer or a dirty Editor without saving, while Cmd+Shift+G
/// no longer jumps there and plain Ctrl+S still saves.
#[test]
fn source_control_jump_shortcuts_focus_panel_without_saving() {
    for c in ['s', 'S'] {
        let ctrl_shift = key(
            KeyCode::Char(c),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert!(is_source_control_jump_key(ctrl_shift));
        assert!(!is_save_key(ctrl_shift, true));
        let cmd_shift = key(KeyCode::Char(c), KeyModifiers::SUPER | KeyModifiers::SHIFT);
        assert!(is_source_control_jump_key(cmd_shift));
        assert!(!is_save_key(cmd_shift, false));
    }

    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("notes.txt");
    std::fs::write(&f, "on disk").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Old Cmd+Shift+G alias stays free; Cmd+Shift+S jumps from Explorer.
    press(
        &mut app,
        KeyCode::Char('G'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    assert_ne!(app.sidebar_view, SidebarView::SourceControl);
    press(
        &mut app,
        KeyCode::Char('S'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    assert_eq!(app.sidebar_view, SidebarView::SourceControl);
    assert!(matches!(app.focus, Pane::Tree));

    // From a dirty focused editor, Ctrl+Shift+S and Cmd+Shift+S jump without saving.
    app.set_sidebar_view(SidebarView::Explorer);
    app.kitty_keys = true;
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.insert_str("edited ");
    assert!(app.editor.dirty);

    press(
        &mut app,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(app.sidebar_view, SidebarView::SourceControl);
    assert!(matches!(app.focus, Pane::Tree));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "on disk");

    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Editor);
    press(
        &mut app,
        KeyCode::Char('s'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    assert_eq!(app.sidebar_view, SidebarView::SourceControl);
    assert!(matches!(app.focus, Pane::Tree));

    // Plain Ctrl+S still saves from the editor.
    app.focus_pane(Pane::Editor);
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(
        std::fs::read_to_string(&f).unwrap().trim_end(),
        "edited on disk"
    );
}

/// Inactive split groups render their editors, so their git gutters paint from
/// whatever baseline they hold. `sync_git_gutters` fetched baselines for the
/// ACTIVE group only, so a tab in the other pane painted bars against nothing
/// (or, after a commit, against a baseline that HEAD had moved past) and never
/// self-corrected: focusing it makes `git_baseline_for == path`, so the fetch
/// is skipped from then on.
#[test]
fn git_gutter_baselines_are_fetched_for_inactive_split_groups() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git_init_with_identity(root);
    let f = root.join("seed.txt");
    std::fs::write(&f, "one\ntwo\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-m", "init", "--quiet"]] {
        let _ = git_succeeds(root, &args);
    }

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.split_editor(); // both groups now hold seed.txt; right is focused
    app.sync_git_gutters();

    let inactive_baselines: Vec<Option<std::path::PathBuf>> = app
        .editor_layout
        .inactive_groups()
        .flat_map(|g| g.editors.iter())
        .filter(|e| e.path.as_deref() == Some(f.as_path()))
        .map(|e| e.git_baseline_for.clone())
        .collect();
    assert!(
        !inactive_baselines.is_empty(),
        "the inactive group holds a tab on seed.txt"
    );
    for baseline in inactive_baselines {
        assert_eq!(
            baseline.as_deref(),
            Some(f.as_path()),
            "a tab in an inactive split group needs its git baseline too"
        );
    }
}

/// #3125 review: a tab on a file outside any repository must still get BOTH
/// gutter markers (HEAD and index). Skipping it instead leaves the "nothing
/// is stale" idle pass permanently false, and every tick re-reads HEAD and
/// the index for the repo tabs beside it.
#[test]
fn a_file_outside_any_repo_still_gets_both_gutter_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git_init_with_identity(root);
    let f = root.join("seed.txt");
    std::fs::write(&f, "one\ntwo\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-m", "init", "--quiet"]] {
        let _ = git_succeeds(root, &args);
    }
    let loose = tempfile::tempdir().unwrap();
    let outside = loose.path().join("loose.txt");
    std::fs::write(&outside, "x\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.editor.open_pinned(&outside).unwrap();
    app.sync_git_gutters();
    let tab = app
        .editor
        .iter_tabs()
        .find(|e| e.path.as_deref() == Some(outside.as_path()))
        .expect("the loose file is open");
    assert_eq!(
        tab.git_baseline_for.as_deref(),
        Some(outside.as_path()),
        "the HEAD marker must update even with no repo, or the idle pass never holds"
    );
    assert_eq!(
        tab.git_index_for.as_deref(),
        Some(outside.as_path()),
        "the index marker likewise"
    );
    assert_eq!(tab.git_head_lines, None);
    assert_eq!(tab.git_index_lines, None);
}

/// Round 7 review: an external `git add` moves the porcelain from " M" to
/// "M " while the GitStatus summary stays equal — one change, a Modified
/// decoration, both times — so the status drain reports no change. The
/// index marker must still drop on the reply's ARRIVAL, or the staged
/// line keeps its vivid unstaged bar until someone opens Source Control.
#[test]
fn external_git_add_flips_the_gutter_bar_even_with_an_equal_status_summary() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Unstaged edit: the vivid bar sits on the edited line (row 1).
    std::fs::write(&f, "A\nB2\nC\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Modified { staged: false })
        ),
        "the fixture must put the unstaged bar on the edited line"
    );
    // Let the worker's seeded first reply land — it CHANGES the summary
    // (empty to one modified) and so drops the markers even under the
    // old gate.
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the first status reply",
        || {
            run_git_ticks(&mut app);
            app.git.reported()
        },
    );
    // Re-arm the markers on the pre-add content: after this the only
    // invalidation left that can flip the bar is the reply the external
    // add provokes, and that one is equal-summary.
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Modified { staged: false })
        ),
        "the first reply must not have staged anything"
    );
    // Prime the git-state stamps on the pre-add state: the first call for
    // a repo only takes stamps (#2577), and the external add must land
    // after them for the watcher's poll to notice it.
    app.git.refresh_if_git_moved(false);
    // Stage outside croft: the porcelain moves, the summary does not.
    git_ok(root, &["add", "letters.txt"]);
    let before = app.git.status().clone();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the staged bar through the equal-summary reply",
        || {
            run_git_ticks(&mut app);
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.sync_git_gutters();
            matches!(
                app.editor.current_git_mark_at(1),
                Some(crate::widgets::editor::GitMark::Modified { staged: true })
            )
        },
    );
    assert_eq!(
        app.git.status(),
        &before,
        "the premise of the scenario: the summary stayed equal across the \
        add, so no drain reported a change"
    );
}

/// #2860: Source Control's change-list scrollbar jumps on track click and
/// drags smoothly to the top, and clicking a change row below a stale
/// `tree.last_area` still selects it.
#[test]
fn change_list_click_below_stale_tree_and_scrollbar_drag() {
    use crate::git::{ChangeEntry, ChangeKind};
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_tree = true;
    app.tree.last_area = Rect {
        x: 4,
        y: 1,
        width: 30,
        height: 6,
    };
    app.set_sidebar_view(SidebarView::SourceControl);
    app.source_control.status.in_repo = true;
    app.source_control.status.branch = Some("main".into());
    app.source_control.entries = (0..80)
        .map(|i| ChangeEntry {
            path: format!("file{i:02}.py"),
            kind: ChangeKind::Untracked,
            ..Default::default()
        })
        .collect();
    draw(&mut app, 80, 30);

    // Scrollbar click-jump and thumb drag.
    let bar = app.source_control.last_scrollbar;
    assert!(bar.width > 0 && bar.height > 2);
    assert_eq!(app.source_control.scroll, 0);
    let foot = bar.y + bar.height - 1;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, foot));
    draw(&mut app, 80, 30);
    assert!(
        app.source_control.scroll > 20,
        "press on scrollbar foot must jump down, got {}",
        app.source_control.scroll
    );
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), bar.x, bar.y));
    draw(&mut app, 80, 30);
    assert_eq!(app.source_control.scroll, 0);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y));

    // Clicking an entry below the stale tree.last_area still selects it.
    let stale_bottom = app.tree.last_area.y + app.tree.last_area.height;
    let list_area = app.source_control.last_list_area;
    assert!(list_area.y + list_area.height > stale_bottom);
    let target_row = (stale_bottom..list_area.y + list_area.height)
        .find(|y| app.source_control.entry_at_y(*y).is_some())
        .expect("at least one entry renders below the stale tree band");
    left_click(&mut app, list_area.x + 4, target_row);
    assert!(app.source_control.selected_change.is_some());
}

/// Clicking a modified entry opens a diff against HEAD, and clicking a deleted
/// entry opens a unified diff showing every HEAD line as removed.
#[test]
fn opening_modified_and_deleted_scm_entries_shows_expected_diffs() {
    use crate::git::{ChangeEntry, ChangeKind};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git_init(root);
    let _ = git_succeeds(root, &["config", "user.email", "t@t"]);
    let _ = git_succeeds(root, &["config", "user.name", "t"]);
    std::fs::write(root.join("a.py"), b"print(1)\n").unwrap();
    std::fs::write(root.join("doomed.txt"), b"alpha\nbeta\ngamma\n").unwrap();
    let _ = git_succeeds(root, &["add", "."]);
    let _ = git_succeeds(root, &["commit", "-q", "-m", "seed"]);
    std::fs::write(root.join("a.py"), b"print(2)\n").unwrap();
    std::fs::remove_file(root.join("doomed.txt")).unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    app.source_control.entries = vec![
        ChangeEntry {
            path: "a.py".into(),
            kind: ChangeKind::Modified,
            ..Default::default()
        },
        ChangeEntry {
            path: "doomed.txt".into(),
            kind: ChangeKind::Deleted,
            ..Default::default()
        },
    ];

    app.open_source_control_entry(0);
    assert!(app.editor.diff.is_some(), "modified entry opens a diff");

    app.open_source_control_entry(1);
    let diff = app
        .editor
        .diff
        .as_ref()
        .expect("deleted entry opens a diff tab");
    assert!(diff.unified);
    assert_eq!(diff.left_lines, vec!["alpha", "beta", "gamma"]);
    assert!(
        diff.rows
            .iter()
            .all(|r| matches!(r, crate::diff::DiffRow::Removed { .. })),
        "every row of a deleted file diff must be Removed"
    );
}

/// Shared ritual for the hunk-staging tests: a real repo whose committed
/// 20-line file has been edited at line 2 and line 18, so the working
/// tree carries two well-separated hunks, opened as an SCM diff.
fn scm_two_hunk_app() -> (tempfile::TempDir, App) {
    use crate::git::{ChangeEntry, ChangeKind};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| git_ok(root, args);
    git_init(root);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    let original: String = (1..=20).map(|i| format!("line{i}\n")).collect();
    std::fs::write(root.join("f.txt"), original).unwrap();
    git(&["add", "f.txt"]);
    git(&["commit", "-q", "-m", "init"]);
    let mut edited: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
    edited[1] = "LINE2".into();
    edited[17] = "LINE18".into();
    std::fs::write(root.join("f.txt"), edited.join("\n") + "\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.source_control.entries = vec![ChangeEntry {
        path: "f.txt".into(),
        kind: ChangeKind::Modified,
        ..Default::default()
    }];
    app.set_sidebar_view(SidebarView::SourceControl);
    app.open_source_control_entry(0);
    assert!(app.editor.diff.is_some(), "the SCM diff must be open");
    (tmp, app)
}

/// #965: in an SCM diff, `s` stages only the first visible hunk (when no caret)
/// or the hunk under the caret, committing from the commit box commits only
/// that staged hunk, and `u` unstages only the hunk under the caret.
#[test]
fn scm_diff_hunk_stage_unstage_and_commit_staged_hunk() {
    // Stage with no caret (first visible hunk) and commit only that staged hunk.
    let (tmp, mut app) = scm_two_hunk_app();
    press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);
    let staged = git_stdout_untrimmed(tmp.path(), &["diff", "--cached"]);
    assert!(
        staged.contains("+LINE2") && !staged.contains("LINE18"),
        "{staged}"
    );
    app.source_control.message = String::from("Ship line 2");
    app.source_control.message_cursor = 11;
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    let committed = git_stdout_untrimmed(tmp.path(), &["show", "HEAD:f.txt"]);
    assert!(
        committed.contains("LINE2") && !committed.contains("LINE18"),
        "only the staged hunk is committed: {committed}"
    );
    let unstaged = git_stdout_untrimmed(tmp.path(), &["diff"]);
    assert!(unstaged.contains("+LINE18"), "{unstaged}");

    // Stage hunk under caret, then stage all and unstage only hunk under caret.
    let (tmp, mut app) = scm_two_hunk_app();
    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Right, 1, 0);
    press(&mut app, KeyCode::Char('s'), KeyModifiers::ALT);
    let staged = git_stdout_untrimmed(tmp.path(), &["diff", "--cached"]);
    assert!(
        staged.contains("+LINE2") && !staged.contains("LINE18"),
        "{staged}"
    );
    let unstaged = git_stdout_untrimmed(tmp.path(), &["diff"]);
    assert!(unstaged.contains("+LINE18"), "{unstaged}");

    assert!(git_succeeds(tmp.path(), &["add", "f.txt"]));
    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Right, 1, 0);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::ALT);
    let staged = git_stdout_untrimmed(tmp.path(), &["diff", "--cached"]);
    assert!(
        !staged.contains("LINE2") && staged.contains("+LINE18"),
        "{staged}"
    );
}

/// In an SCM diff, `r` requires confirmation before reverting a hunk, `n`
/// cancels without modifying disk, and `y` reverts only that hunk.
#[test]
fn scm_diff_hunk_revert_confirms_or_cancels_on_n() {
    let (tmp, mut app) = scm_two_hunk_app();
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert!(content.contains("LINE2") && content.contains("LINE18"));

    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Right, 1, 0);
    press(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    assert!(
        std::fs::read_to_string(tmp.path().join("f.txt"))
            .unwrap()
            .contains("LINE2"),
        "revert must wait for the confirm popup"
    );
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    let after = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert!(after.contains("line2") && !after.contains("LINE2"));
    assert!(after.contains("LINE18"), "hunk 2 must survive the revert");
}

/// A `GitStatus` on `main` in a repository, clean or dirty.
fn branch_status(dirty: bool) -> crate::git::GitStatus {
    crate::git::GitStatus {
        in_repo: true,
        branch: Some("main".into()),
        dirty,
        ..Default::default()
    }
}

/// #2660: `git_status_spans` is empty outside a repo, renders clean/dirty
/// branch styles and amber dot, honours light theme text colour, and shows
/// detached hashes and ahead/behind counts.
#[test]
fn git_status_spans_cover_repo_states_and_themes() {
    let theme = crate::theme::Theme::default();
    let tones = StatusTones::new(theme, status_bar_bg(theme));

    assert!(git_status_spans(&crate::git::GitStatus::default(), theme).is_empty());

    // Clean branch: no dirty dot, bar text tone, accent branch glyph.
    let clean_st = branch_status(false);
    let clean = git_status_spans(&clean_st, theme);
    let joined: String = clean.iter().map(|s| s.content.as_ref()).collect();
    assert!(!joined.contains(GIT_DIRTY_DOT), "{joined}");
    let clean_branch = clean
        .iter()
        .find(|s| s.content.contains("main"))
        .expect("branch span");
    assert_eq!(clean_branch.style.fg, Some(tones.text));
    let glyph = clean
        .iter()
        .find(|s| s.content.contains('\u{ea68}'))
        .expect("branch glyph");
    assert_eq!(glyph.style.fg, Some(theme.accent()));

    // Dirty branch: adds amber dot while keeping the branch's style.
    let dirty_st = branch_status(true);
    let dirty = git_status_spans(&dirty_st, theme);
    let dirty_branch = dirty
        .iter()
        .find(|s| s.content.contains("main"))
        .expect("branch span");
    assert_eq!(dirty_branch.style, clean_branch.style);
    let dot = dirty
        .iter()
        .find(|s| s.content.contains(GIT_DIRTY_DOT))
        .expect("dirty dot");
    assert_eq!(dot.style.fg, Some(theme.ui(GIT_DIRTY_COLOR)));

    // Light non-HC theme uses syntax().fg for the branch name.
    let light = crate::theme::Theme::all()
        .iter()
        .find(|t| t.is_light() && !t.high_contrast())
        .copied()
        .expect("a bundled light theme");
    let (r, g, b) = light.syntax().fg;
    let light_spans = git_status_spans(&clean_st, light);
    let light_branch = light_spans
        .iter()
        .find(|s| s.content.contains("main"))
        .expect("branch span");
    assert_eq!(light_branch.style.fg, Some(Color::Rgb(r, g, b)));

    // Detached HEAD renders short hash when branch is None.
    let detached = crate::git::GitStatus {
        in_repo: true,
        detached_hash: Some("abc1234".into()),
        ..Default::default()
    };
    let joined: String = git_status_spans(&detached, theme)
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("abc1234"));

    // Ahead/behind counts render arrows and numbers.
    let ahead_behind = crate::git::GitStatus {
        in_repo: true,
        branch: Some("main".into()),
        ahead: 2,
        behind: 1,
        ..Default::default()
    };
    let joined: String = git_status_spans(&ahead_behind, theme)
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("↑2") && joined.contains("↓1"));
}

/// Pressing Enter on a removed line in a single-file SCM diff or on a file
/// line in a multi-file `git diff --staged` opens the real working file at
/// the corresponding line.
#[test]
fn enter_in_single_and_multifile_git_diffs_opens_working_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let foo = tmp.path().join("foo.txt");
    std::fs::write(&foo, "alpha\ncharlie\n").unwrap();
    let label = std::path::PathBuf::from("foo.txt (HEAD)");
    app.editor
        .open_head_diff_with_text(label, "alpha\nbravo\ncharlie\n", &foo, true)
        .unwrap();
    app.focus = Pane::Editor;
    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Left, 1, 0);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.editor.diff.is_none(), "status was {:?}", app.status);
    assert_eq!(app.editor.path.as_deref(), Some(foo.as_path()));

    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let foo_rs = src_dir.join("foo.rs");
    std::fs::write(&foo_rs, "keep1\nold\nkeep2\n").unwrap();
    let raw = concat!(
        "diff --git a/src/foo.rs b/src/foo.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/foo.rs\n",
        "+++ b/src/foo.rs\n",
        "@@ -1,3 +1,4 @@\n",
        " keep1\n",
        "-old\n",
        "+new1\n",
        "+new2\n",
        " keep2\n",
    );
    let label = std::path::PathBuf::from("git diff --staged");
    app.editor.open_git_diff_side_by_side(&label, raw).unwrap();
    app.focus = Pane::Editor;
    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Right, 3, 0);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.path.as_deref(), Some(foo_rs.as_path()));
    assert_eq!(app.editor.cursor_row, 1, "+new1 is new-file line 2");
}

#[test]
fn ctrl_d_with_no_anchor_stashes_selected_file() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.txt");
    std::fs::write(&f, "v1").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path == f)
        .expect("file must appear in tree");
    app.tree.selected = idx;
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.compare_anchor.as_deref(), Some(f.as_path()));
}

/// COMMITS graph answers mouse wheel scrolling and scrollbar thumb drag, and
/// a stale `commit_graph.last_scrollbar` rect under Explorer does not deaden
/// the sidebar splitter while a live Source Control scrollbar keeps priority.
#[test]
fn commits_graph_mouse_wheel_scrollbar_drag_and_splitter_hit_test() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_view = SidebarView::SourceControl;
    app.show_tree = true;
    app.source_control.status.in_repo = true;
    let commits: Vec<crate::git::GraphCommit> = (0..100)
        .map(|i| crate::git::GraphCommit {
            hash: format!("{i:040x}"),
            short_hash: format!("{i:07x}"),
            parents: vec![format!("{:040x}", i + 1)],
            refs: Vec::new(),
            summary: format!("commit {i}"),
            author: String::from("t"),
            age_secs: 0,
        })
        .collect();
    app.commit_graph.set_rows(crate::git::layout_graph(commits));
    draw(&mut app, 100, 40);

    // Wheel down scrolls the commit graph, wheel up returns to top.
    let area = app.commit_graph.last_area;
    assert!(area.height > 3, "the COMMITS section must render");
    let (col, row) = (area.x + 2, area.y + 2);
    assert!(!rect_contains(app.source_control.last_area, col, row));
    let before = app
        .commit_graph
        .commit_at(row)
        .expect("probe row lands on a commit")
        .hash
        .clone();
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, col, row));
    let after = app
        .commit_graph
        .commit_at(row)
        .expect("scrolled probe row still lands on a commit")
        .hash
        .clone();
    assert_ne!(before, after);
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, col, row));
    assert_eq!(
        app.commit_graph.commit_at(row).map(|c| c.hash.as_str()),
        Some(before.as_str())
    );

    // Dragging the scrollbar thumb to the bottom scrolls the graph.
    let bar = app.commit_graph.last_scrollbar;
    assert!(bar.width > 0 && bar.height > 2);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, bar.y));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.x,
        bar.y + bar.height - 1,
    ));
    assert_ne!(
        app.commit_graph.commit_at(row).map(|c| c.hash.as_str()),
        Some(before.as_str())
    );
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y));

    // Stale commit_graph.last_scrollbar outside Source Control never blocks splitter.
    app.sidebar_splitter_x = Some(36);
    app.last_content_width = 60;
    app.last_content_height = 20;
    app.sidebar_width = 32;
    app.commit_graph.last_scrollbar = Rect {
        x: 35,
        y: 4,
        width: 1,
        height: 10,
    };
    app.sidebar_view = SidebarView::Explorer;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 35, 5));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 35, 5));
    app.sidebar_view = SidebarView::SourceControl;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 35, 5));
    assert!(!matches!(app.gesture, Some(Gesture::Splitter(_))));
}

#[test]
fn a_graph_refresh_swallowed_by_an_inflight_fetch_refires_when_the_reply_drains() {
    // Make Root during an in-flight COMMITS fetch: set_root clears the
    // panel and triggers a refresh, but the inflight latch swallows it,
    // and the old root's reply is then dropped by the drain's root tag.
    // Without a queued re-fire nothing refetches until HEAD next moves,
    // so the panel sits on "Loading" indefinitely.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Settle any startup fetch so the latch state is ours alone.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.graph_fetch.is_some() {
        app.sync_explorer_panels();
        assert!(
            std::time::Instant::now() < deadline,
            "startup graph fetch must settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // A fetch is mid-flight for the old root when the trigger arrives; the
    // root change has cleared the panel back to "Loading". Its stale reply
    // lands next and is dropped by the root tag.
    app.commit_graph.clear();
    app.graph_fetch = Some(crate::jobs::Job::finished((
        std::path::PathBuf::from("/since-left/root"),
        None,
        Vec::new(),
    )));
    app.refresh_commit_graph();
    // The re-fire is the contract, but the inflight latch is transient: the
    // drain that re-fires can also drain the re-fired worker's reply in the
    // SAME call (an empty root answers in microseconds), legitimately
    // clearing the latch again. Poll the resolved outcome instead: the
    // cleared panel must leave "Loading" with rows for the CURRENT root.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app.commit_graph.is_loaded() {
        app.sync_explorer_panels();
        assert!(
            std::time::Instant::now() < deadline,
            "the trigger swallowed during flight must re-fire once the stale reply drains"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// #2564: a fetch whose thread crashed is no longer in flight. The crash
/// notice tells the user; the next refresh then fetches again, instead of
/// only queueing behind it until a restart.
#[test]
fn a_commit_graph_fetch_whose_thread_crashed_lets_the_next_one_run() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.graph_fetch.is_some() {
        app.sync_explorer_panels();
        assert!(
            std::time::Instant::now() < deadline,
            "startup graph fetch must settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    app.graph_fetch = Some(
        crate::jobs::Job::spawn(
            "commit-graph",
            crate::jobs::Start::Now,
            || -> (
                std::path::PathBuf,
                Option<String>,
                Vec<crate::git::GraphRow>,
            ) { panic!("the fetch crashed (on purpose, in a test)") },
        )
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed fetch to settle",
        || {
            app.sync_explorer_panels();
            app.graph_fetch.is_none()
        },
    );
    app.refresh_commit_graph();
    assert!(
        app.graph_fetch.is_some(),
        "the next refresh started a fetch"
    );
    assert!(!app.graph_refetch_queued, "rather than only queueing one");
}

#[test]
fn clicking_source_control_does_not_block_on_git_and_posts_a_changes_request() {
    // Regression for the user-reported "Source Control click feels
    // sluggish vs the other sidebar icons" bug. The cause was a
    // synchronous `git status --porcelain` shell-out from
    // `refresh_source_control` running on the UI thread, costing
    // 15-50 ms per click on a small repo and 100-300 ms on a large
    // one. The fix routes every git status query through a
    // background worker; the click path now does a single
    // non-blocking `mpsc::Sender::send` and returns within the
    // microsecond range.
    let tmp = tempfile::tempdir().unwrap();
    git_init_with_identity(tmp.path());
    std::fs::write(tmp.path().join("dirty.txt"), "x").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Pretend the worker is idle by draining its initial Status
    // response (App::new posts one to seed the badge). This isn't
    // strictly required for the assertion but keeps the test from
    // racing with that startup reply.
    std::thread::sleep(std::time::Duration::from_millis(150));
    let _ = app.drain_git_responses();
    // The synchronous shell-out used to take 15-50 ms minimum on
    // any real machine; an order of magnitude headroom catches the
    // regression even on a fast CI box. A single wall-clock sample
    // measures the scheduler as much as the code under suite load
    // (#57): one preemption between the clock reads adds milliseconds
    // with no regression present. The MINIMUM of several attempts is
    // immune — a preemption doesn't repeat on every try, while a
    // genuine synchronous shell-out fails all of them.
    let mut fastest = std::time::Duration::MAX;
    for _ in 0..5 {
        let started = std::time::Instant::now();
        app.set_sidebar_view(SidebarView::SourceControl);
        fastest = fastest.min(started.elapsed());
    }
    assert!(
        fastest < std::time::Duration::from_millis(5),
        "Source Control click must not block on git; fastest of 5 took {fastest:?}",
    );
    // The Changes request must have landed on the worker — give it
    // up to 2 s to respond, then drain. The response carries the
    // single untracked file we wrote above.
    let mut got_changes = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if app.drain_git_responses() && !app.source_control.entries.is_empty() {
            got_changes = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        got_changes,
        "the worker must reply with the dirty file's Changes entry; entries = {:?}",
        app.source_control.entries,
    );
}

/// #1513: the git worker's status response populates both explorer git
/// decorations (propagated to parent folders, excluding workspace root) and
/// the ignored-paths set for `.gitignore` rules.
#[test]
fn git_worker_status_response_feeds_explorer_decorations_and_ignored_set() {
    use crate::git::GitDecoration as D;
    let tmp = tempfile::tempdir().unwrap();
    git_init(tmp.path());
    std::fs::create_dir(tmp.path().join("pkg")).unwrap();
    std::fs::write(tmp.path().join("pkg/new.py"), "x = 1\n").unwrap();
    std::fs::write(tmp.path().join(".gitignore"), "build/\n").unwrap();
    std::fs::create_dir(tmp.path().join("build")).unwrap();
    std::fs::write(tmp.path().join("build/out.txt"), "").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while (app.tree.git_decorations.is_empty() || app.tree.ignored.is_empty())
        && std::time::Instant::now() < deadline
    {
        let _ = app.drain_git_responses();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        app.tree.git_decoration(&tmp.path().join("pkg/new.py")),
        Some(D::Untracked)
    );
    assert_eq!(
        app.tree.git_decoration(&tmp.path().join("pkg")),
        Some(D::Untracked)
    );
    assert_eq!(app.tree.git_decoration(tmp.path()), None);
    assert!(app.tree.is_ignored(&tmp.path().join("build")));
    assert!(app.tree.is_ignored(&tmp.path().join("build/out.txt")));
    assert!(!app.tree.is_ignored(&tmp.path().join(".gitignore")));
}

#[test]
fn source_control_stages_a_toplevel_entry_from_a_subdir_workspace() {
    // #139: porcelain paths are toplevel-relative, but every Source
    // Control operation ran `git -C <workspace_root>` with them as
    // cwd-relative pathspecs. A workspace rooted in a repo SUBDIR could
    // not stage anything living outside that subdir.
    let outer = tempfile::tempdir().unwrap();
    let repo = outer.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("seed.txt"), "one\ntwo\n").unwrap();
    let sub = repo.join("crates").join("foo");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("keep.txt"), "x\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-qm", "init"]] {
        git_ok(&repo, &args);
    }
    // A tracked TOPLEVEL file goes dirty while the workspace opens the
    // subdirectory two levels down.
    std::fs::write(repo.join("seed.txt"), "one\ntwo\nthree\n").unwrap();

    let mut app = App::new(sub.clone()).unwrap();
    app.refresh_source_control();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut entry_idx = None;
    while std::time::Instant::now() < deadline {
        let _ = app.drain_git_responses();
        if let Some(i) = app
            .source_control
            .entries
            .iter()
            .position(|e| e.path == "seed.txt")
        {
            entry_idx = Some(i);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let entry_idx = entry_idx
        .expect("the panel lists the toplevel-relative porcelain entry from a subdir workspace");
    assert_eq!(
        app.scm_root().canonicalize().unwrap(),
        repo.canonicalize().unwrap(),
        "the discovered repo root rides the status reply"
    );

    app.stage_source_control_entry(entry_idx);

    let staged = git_ok(&repo, &["diff", "--cached", "--name-only"]);
    assert!(
        staged.contains("seed.txt"),
        "staging from the panel must address the file by its toplevel-relative path; \
         `git -C <subdir> add seed.txt` matches nothing"
    );
}

#[test]
fn change_workspace_root_into_a_git_subdir_flips_source_control_into_repo_state() {
    // Regression for the user's "Make Root into a .git-bearing folder
    // doesn't update Source Control" bug: the git worker thread was
    // spawned ONCE with the initial root captured by value. After
    // change_workspace_root, the worker kept shelling git status
    // against the OLD root, so the Source Control panel stayed in
    // its no-repo empty state even though the new root was a real
    // git tree.
    let outer = tempfile::tempdir().unwrap();
    let repo = outer.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_init_with_identity(&repo);
    let mut app = App::new(outer.path().to_path_buf()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    let _ = app.drain_git_responses();
    assert!(
        !app.source_control.status.in_repo,
        "preconditions: outer dir must NOT be a git repo"
    );

    app.change_workspace_root(repo.clone());
    app.settle_workspace_load();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut flipped = false;
    while std::time::Instant::now() < deadline {
        if app.drain_git_responses() && app.source_control.status.in_repo {
            flipped = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        flipped,
        "after Make Root into a real git tree the worker must re-query against the new root and the Source Control panel must report in_repo=true; saw status={:?}",
        app.source_control.status,
    );
    assert_eq!(app.source_control.status.branch.as_deref(), Some("main"));
}

/// #2901: a push landing in the workspace it started in reports under the
/// commit box, switching workspaces clears previous feedback, and an in-flight
/// push from the left-behind workspace reports only in the status bar.
#[test]
fn workspace_switch_clears_commit_feedback_and_ignores_stale_push() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let mut app = App::new(a.clone()).unwrap();

    // Push landing in the same workspace reports under the commit box.
    app.spawn_git_net("push", || {
        Box::new(|app: &mut App| app.finish_push(Ok(String::new())))
    });
    wait_for_git_net(&mut app);
    assert_eq!(app.status, "Pushed");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pushed")
    );

    // Switching workspace clears existing error feedback under the commit box.
    app.finish_push(Err(String::from("rejected")));
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("push failed: rejected")
    );
    assert!(app.source_control.commit_feedback_is_error);
    app.change_workspace_root(b);
    app.settle_workspace_load();
    assert_eq!(app.source_control.commit_feedback, None);
    assert!(!app.source_control.commit_feedback_is_error);

    // An in-flight push from the old workspace updates status bar only.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    app.spawn_git_net("push", move || {
        let _ = wait.recv();
        Box::new(|app: &mut App| app.finish_push(Ok(String::new())))
    });
    assert!(app.git_net_job.is_some(), "the push is in flight");
    app.change_workspace_root(a);
    app.settle_workspace_load();
    go.send(()).unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(app.status, "Pushed");
    assert_eq!(app.source_control.commit_feedback, None);
    assert!(!app.source_control.commit_feedback_is_error);
}

/// #2901 review: pinning Source Control to another folder's repository clears
/// the commit box feedback and keeps an in-flight push started on the first
/// repository from writing under the second repository's commit box.
#[test]
fn repo_switch_clears_commit_feedback_and_ignores_stale_push() {
    let (_tmp, mut app, a, b) = scm_with_two_repositories();
    app.finish_push(Err(String::from("rejected")));
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("push failed: rejected")
    );
    app.pin_scm_repository(b);
    assert_eq!(app.source_control.commit_feedback, None);
    assert!(!app.source_control.commit_feedback_is_error);

    let (go, wait) = std::sync::mpsc::channel::<()>();
    app.spawn_git_net("push", move || {
        let _ = wait.recv();
        Box::new(|app: &mut App| app.finish_push(Ok(String::new())))
    });
    app.pin_scm_repository(a);
    go.send(()).unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(app.status, "Pushed");
    assert_eq!(app.source_control.commit_feedback, None);
    assert!(!app.source_control.commit_feedback_is_error);
}

/// #1350: Undo Last Commit (from menu and command palette) restores the
/// commit's changes staged and refills an empty box, preserves an existing
/// user draft, and warns before undoing a commit already pushed to upstream.
#[test]
fn undo_last_commit_menu_palette_draft_preservation_and_pushed_warning() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, _bare) = repo_with_bare_origin();
    let init = git_ok(tmp.path(), &["rev-parse", "HEAD"]);
    std::fs::write(tmp.path().join("b.txt"), "b\n").unwrap();
    git_ok(tmp.path(), &["add", "b.txt"]);
    git_ok(tmp.path(), &["commit", "-q", "-m", "Add b too early"]);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.dispatch_scm_action(ScmAction::UndoLastCommit);
    assert_eq!(git_ok(tmp.path(), &["rev-parse", "HEAD"]), init);
    assert_eq!(app.source_control.message, "Add b too early");
    assert_eq!(
        git_ok(tmp.path(), &["diff", "--cached", "--name-only"]),
        "b.txt"
    );
    assert!(
        !app.source_control.commit_feedback_is_error,
        "{:?}",
        app.source_control.commit_feedback
    );

    // Existing typed draft is preserved instead of overwritten.
    git_ok(tmp.path(), &["commit", "-q", "-m", "second"]);
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;
    app.source_control.insert_str("my draft");
    app.dispatch_scm_action(ScmAction::UndoLastCommit);
    assert_eq!(app.source_control.message, "my draft");
    assert_eq!(git_ok(tmp.path(), &["log", "-1", "--format=%s"]), "init");

    // Palette command runs Undo Last Commit too.
    git_ok(tmp.path(), &["commit", "-q", "-m", "third"]);
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;
    let cmd = Command::from_id("git_undo_last_commit").expect("Undo Last Commit command");
    assert_eq!(cmd.title(), "Git: Undo Last Commit");
    app.run_command(cmd);
    assert_eq!(app.source_control.message, "third");

    // A pushed commit warns once about force push and undoes on the second ask.
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;
    app.dispatch_scm_action(ScmAction::UndoLastCommit);
    assert_eq!(git_ok(tmp.path(), &["rev-parse", "HEAD"]), init, "not yet");
    let warning = app
        .source_control
        .commit_feedback
        .clone()
        .unwrap_or_default();
    assert!(warning.contains("force push"), "{warning}");
    app.dispatch_scm_action(ScmAction::UndoLastCommit);
    assert_eq!(app.source_control.message, "init", "second ask undoes it");
}

/// #1352: editor hunk commands stage or revert only the caret's hunk, refuse
/// dirty buffers, unchanged lines, and local-history snapshot diffs, and F7
/// on a clean file leaves the caret put.
#[test]
fn editor_hunk_actions_stage_revert_and_refuse_invalid_targets() {
    use crate::widgets::command_palette::Command;
    let (mut app, t) = app_with_change_bars();

    // Unchanged line has no hunk; clean file has no next change on F7.
    app.editor.cursor_row = 0;
    app.run_command(Command::StageHunk);
    assert!(app.status.contains("No change"), "{}", app.status);
    assert_eq!(git_stdout(t.path(), &["diff", "--cached"]), "");
    app.editor.open_pinned(&t.path().join("seed.txt")).unwrap();
    app.sync_git_gutters();
    app.editor.cursor_row = 0;
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    assert_eq!(app.editor.cursor_row, 0);

    // Stage Hunk stages only line 5's hunk and leaves line 9's deletion unstaged.
    app.editor.open_pinned(&t.path().join("v.txt")).unwrap();
    app.sync_git_gutters();
    app.editor.cursor_row = 4;
    app.run_command(Command::StageHunk);
    let staged = git_stdout(t.path(), &["diff", "--cached"]);
    assert!(staged.contains("+value_FIVE"), "{staged}\n{}", app.status);
    assert!(!staged.contains("-value_9"), "{staged}");
    let unstaged = git_stdout(t.path(), &["diff"]);
    assert!(unstaged.contains("-value_9"), "{unstaged}");
    git_ok(t.path(), &["reset", "-q"]);

    // Dirty buffer refuses hunk actions and asks to save first.
    app.editor.insert_str("x");
    app.run_command(Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_none());
    assert!(app.status.contains("Save"), "{}", app.status);
    assert!(
        std::fs::read_to_string(t.path().join("v.txt"))
            .unwrap()
            .contains("value_FIVE")
    );

    // Clean buffer reverts only line 5's hunk in both disk and tab.
    revert_file(&mut app);
    app.editor.cursor_row = 4;
    app.run_command(Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_some(), "{}", app.status);
    app.confirm_pending_revert_hunk();
    let disk = std::fs::read_to_string(t.path().join("v.txt")).unwrap();
    assert!(
        disk.contains("value_5\n") && !disk.contains("value_FIVE"),
        "{disk}"
    );
    assert!(!disk.contains("value_9\n"), "the other hunk stays");
    assert_eq!(app.editor.lines[4], "value_5");

    // Local-history snapshot diffs refuse hunk actions.
    app.editor
        .open_head_diff_with_text(
            PathBuf::from("v.txt (local snapshot)"),
            "old\n",
            &t.path().join("v.txt"),
            false,
        )
        .unwrap();
    app.stage_hunk_at_caret();
    assert_eq!(
        app.status,
        "Hunk actions need a working-tree diff from Source Control"
    );
}

/// #3125 review: a staged insertion of Z, then Z taken back off the disk
/// and F added at the end unstaged. The bar at B marks the unstaged
/// deletion of Z, but HEAD and the disk agree on B — a HEAD-vs-disk patch
/// cannot express it, and the old code picked the NEXT change (F) and
/// reverted that instead. Refuse, and leave F and the index alone.
#[test]
fn hunk_actions_in_the_editor_refuse_a_bar_that_head_and_disk_agree_on() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\nD\nE\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Stage an insertion of Z after A...
    std::fs::write(&f, "A\nZ\nB\nC\nD\nE\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    // ...then take Z back off the disk and add F at the end, unstaged.
    std::fs::write(&f, "A\nB\nC\nD\nE\nF\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    // The bar at B (row 1) marks the unstaged deletion of Z.
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put an unstaged deletion bar on B"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_none(), "{}", app.status);
    assert!(app.status.contains("against HEAD"), "{}", app.status);
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(disk.contains("F\n"), "F must survive: {disk}");
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(staged.contains("+Z"), "Z must stay staged: {staged}");
}

/// #3125 review round 2: a deletion at end of file has no line after the
/// run, so its bar (and the caret) sits on the file's last line with the
/// Removed row just BELOW — the action must still reach it, not refuse.
#[test]
fn stage_hunk_in_the_editor_reaches_a_deletion_at_end_of_file() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Delete the last line, unstaged; its bar sits on B (row 1).
    std::fs::write(&f, "A\nB\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put the deletion bar on the last line"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::StageHunk);
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(staged.contains("-C"), "{staged}\n{}", app.status);
}

/// The staged form likewise: unstage reaches a staged deletion at end of
/// file through the editor tab's bar.
#[test]
fn unstage_hunk_in_the_editor_reaches_a_staged_deletion_at_end_of_file() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Delete the last line and stage it; the dim bar sits on B (row 1).
    std::fs::write(&f, "A\nB\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: true })
        ),
        "the fixture must put a staged deletion bar on the last line"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::UnstageHunk);
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(
        staged.is_empty(),
        "the staged deletion must unstage: [{staged}]\n{}",
        app.status
    );
    let unstaged = git_stdout(root, &["diff", "--name-only"]);
    assert!(
        unstaged.contains("letters.txt"),
        "and reappear as unstaged: {unstaged}"
    );
}

/// Round 3: the trailing run may be several lines long — HEAD A B C D,
/// disk A B, the bar on B must still stage both C and D.
#[test]
fn stage_hunk_in_the_editor_reaches_a_multi_line_trailing_deletion() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\nD\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    std::fs::write(&f, "A\nB\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put the deletion bar on the last line"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::StageHunk);
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(
        staged.contains("-C") && staged.contains("-D"),
        "{staged}\n{}",
        app.status
    );
}

/// Round 5: an edit above a trailing deletion (HEAD A B C D, disk X B).
/// The bar on B must anchor the hunk on the trailing run — Revert Hunk
/// restores C and D and leaves the X edit alone, not the reverse.
#[test]
fn revert_hunk_anchors_on_a_trailing_deletion_not_the_edit_above_it() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\nD\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Edit line 1 and delete the tail, all unstaged; the deletion bar sits on B.
    std::fs::write(&f, "X\nB\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put the deletion bar on B"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_some(), "{}", app.status);
    app.confirm_pending_revert_hunk();
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(
        disk.starts_with("X\n"),
        "the edit above the run must survive: {disk}"
    );
    assert!(
        disk.contains("C\n") && disk.contains("D\n"),
        "the deleted tail must come back: {disk}"
    );
}

#[test]
fn a_new_staged_file_has_addition_bars_before_the_first_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git_ok(root, &["init", "-q"]);
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    for row in 0..2 {
        assert!(matches!(
            app.editor.current_git_mark_at(row),
            Some(crate::widgets::editor::GitMark::Added { staged: true })
        ));
    }
}

#[test]
fn stage_hunk_follows_the_index_after_an_earlier_staged_deletion() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    let original: String = (0..24).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&f, &original).unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    let index = original.replace("line 2\n", "");
    std::fs::write(&f, &index).unwrap();
    git_ok(root, &["add", "letters.txt"]);
    let wanted = index.replace("line 12\n", "");
    let disk = wanted.replace("line 22\n", "");
    std::fs::write(&f, &disk).unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    app.editor.cursor_row = 11;
    assert!(matches!(
        app.editor.current_git_mark_at(11),
        Some(crate::widgets::editor::GitMark::Deleted { staged: false })
    ));
    app.stage_hunk_at_caret();
    assert_eq!(
        crate::git::read_bytes_at_index(root, "letters.txt")
            .unwrap()
            .unwrap(),
        wanted.as_bytes(),
        "{}",
        app.status
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), disk);
}

#[test]
fn stage_hunk_refuses_a_new_index_deletion_at_the_same_gutter_row() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let file = root.join("letters.txt");
    std::fs::write(&file, "A\nB\nC\nD\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    let disk = "A\nC\nD\n";
    std::fs::write(&file, disk).unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    app.editor.cursor_row = 1;
    assert!(matches!(
        app.editor.current_git_mark_at(1),
        Some(crate::widgets::editor::GitMark::Deleted { staged: false })
    ));
    let staged = "A\nreplacement\nC\nD\n";
    std::fs::write(&file, staged).unwrap();
    git_ok(root, &["add", "letters.txt"]);
    std::fs::write(&file, disk).unwrap();
    app.stage_hunk_at_caret();
    assert_eq!(app.status, crate::git::REFUSE_INDEX);
    assert_eq!(
        crate::git::read_bytes_at_index(root, "letters.txt")
            .unwrap()
            .unwrap(),
        staged.as_bytes()
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), disk);
    assert!(app.editor.git_index_for.is_none());
}

#[test]
fn unstaged_deletion_refuses_a_different_head_line_at_the_same_bar() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\nD\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    std::fs::write(&f, "A\nZ\nC\nD\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    std::fs::write(&f, "A\nC\nD\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    app.editor.cursor_row = 1;
    assert!(matches!(
        app.editor.current_git_mark_at(1),
        Some(crate::widgets::editor::GitMark::Deleted { staged: false })
    ));
    assert!(app.editor_hunk_patch_at_caret().is_err());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "A\nC\nD\n");
}

#[test]
fn unstaged_deletion_above_the_caret_does_not_revert_a_staged_tail() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    std::fs::write(&f, "A\nZ\nB\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    std::fs::write(&f, "A\nB\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    app.editor.cursor_row = 1;
    assert!(matches!(
        app.editor.current_git_mark_at(1),
        Some(crate::widgets::editor::GitMark::Deleted { staged: false })
    ));
    assert!(app.editor_hunk_patch_at_caret().is_err());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "A\nB\n");
}

/// Round 6: the trailing run must be a pure deletion — a Replaced row at
/// EOF is not the caret's deletion. HEAD A B C, index A Z B C (Z staged),
/// disk A B X (X replaces C unstaged): the bar on B marks the deletion of
/// Z, but the HEAD-vs-disk tail is a replacement — refuse, X and staged Z
/// both survive.
#[test]
fn hunk_actions_refuse_a_deletion_bar_whose_tail_is_a_replacement() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    std::fs::write(&f, "A\nZ\nB\nC\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    std::fs::write(&f, "A\nB\nX\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(1),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put the deletion bar on B"
    );
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_none(), "{}", app.status);
    assert!(app.status.contains("against HEAD"), "{}", app.status);
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(
        disk.contains("X\n"),
        "the unstaged replacement must survive: {disk}"
    );
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(staged.contains("+Z"), "Z must stay staged: {staged}");
}

/// Round 3: a deletion bar whose HEAD-vs-disk neighbour is a Replaced run
/// (a staged edit plus a staged insertion later deleted on disk) must be
/// refused too — the row above the caret is a modification, not the
/// caret's deletion, and acting on it would eat an edit the caret is not
/// on.
#[test]
fn hunk_actions_refuse_a_deletion_bar_beside_a_replaced_run() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let f = root.join("letters.txt");
    std::fs::write(&f, "A\nB\nC\nD\nE\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    git_ok(root, &["commit", "-q", "-m", "letters"]);
    // Stage an edit of B to X and an insertion of Z after it...
    std::fs::write(&f, "A\nX\nZ\nC\nD\nE\n").unwrap();
    git_ok(root, &["add", "letters.txt"]);
    // ...then delete Z from the disk, unstaged.
    std::fs::write(&f, "A\nX\nC\nD\nE\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_git_gutters();
    assert!(
        matches!(
            app.editor.current_git_mark_at(2),
            Some(crate::widgets::editor::GitMark::Deleted { staged: false })
        ),
        "the fixture must put the deletion bar on C"
    );
    app.editor.cursor_row = 2;
    app.run_command(crate::widgets::command_palette::Command::RevertHunk);
    assert!(app.pending_revert_hunk.is_none(), "{}", app.status);
    assert!(app.status.contains("against HEAD"), "{}", app.status);
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(disk.contains("X\n"), "the staged edit must survive: {disk}");
    let staged = git_stdout(root, &["diff", "--cached"]);
    assert!(staged.contains("+Z"), "Z must stay staged: {staged}");
}

/// A committed repo with a bare `origin` it has pushed `main` to (#1582).
fn repo_with_bare_origin() -> (tempfile::TempDir, tempfile::TempDir) {
    let tmp = make_committed_repo();
    let bare = tempfile::tempdir().unwrap();
    git_stdout(bare.path(), &["init", "-q", "--bare", "-b", "main"]);
    git_stdout(
        tmp.path(),
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git_stdout(tmp.path(), &["push", "-q", "-u", "origin", "main"]);
    (tmp, bare)
}

/// #1582: the Tags menu creates lightweight (blank message) and annotated tags,
/// pushes tags, handles empty remotes and Esc cancellation on remote deletion,
/// deletes confirmed remote tags while keeping local ones, and refuses remote
/// tag operations when no remote exists.
#[test]
fn tags_menu_creates_lightweight_and_annotated_pushes_and_deletes_remote() {
    use crate::widgets::input_prompt::InputPurpose;
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, bare) = repo_with_bare_origin();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Empty remote reports no tags.
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    wait_for_git_net(&mut app);
    assert!(app.list_picker.is_none());
    assert_eq!(app.status, "No tags on origin");

    // Lightweight tag with blank message.
    app.dispatch_scm_action(ScmAction::CreateTag);
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.purpose.clone()),
        Some(InputPurpose::CreateTag)
    );
    append_and_submit_prompt(&mut app, "v9.9.9");
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.purpose.clone()),
        Some(InputPurpose::CreateTagMessage {
            name: String::from("v9.9.9")
        })
    );
    app.submit_input_prompt();
    wait_for_git_net(&mut app);
    assert!(app.input_prompt.is_none());
    assert!(
        crate::git::list_tags(tmp.path())
            .unwrap()
            .contains(&"v9.9.9".to_string())
    );
    assert_eq!(
        git_stdout(tmp.path(), &["cat-file", "-t", "v9.9.9"]),
        "commit"
    );
    git_ok(tmp.path(), &["tag", "-d", "v9.9.9"]);

    // While another Git job runs the prompt keeps what was typed.
    app.dispatch_scm_action(ScmAction::CreateTag);
    append_and_submit_prompt(&mut app, "v0.1");
    let (_running, rx) = std::sync::mpsc::channel();
    app.git_net_job = Some((String::from("clone"), tmp.path().to_path_buf(), rx));
    append_and_submit_prompt(&mut app, "Drafted");
    assert_eq!(app.status, "Git: clone is still running");
    assert!(app.input_prompt.is_some());
    app.git_net_job = None;
    app.submit_input_prompt();
    wait_for_git_net(&mut app);
    assert_eq!(
        git_stdout(
            tmp.path(),
            &["tag", "-l", "--format=%(contents:subject)", "v0.1"]
        ),
        "Drafted"
    );
    git_ok(tmp.path(), &["tag", "-d", "v0.1"]);

    // Annotated tag, pushed to bare origin.
    app.dispatch_scm_action(ScmAction::CreateTag);
    append_and_submit_prompt(&mut app, "v1.0");
    append_and_submit_prompt(&mut app, "Release 1.0");
    wait_for_git_net(&mut app);
    assert_eq!(git_stdout(tmp.path(), &["cat-file", "-t", "v1.0"]), "tag");
    assert_eq!(
        git_stdout(
            tmp.path(),
            &["tag", "-l", "--format=%(contents:subject)", "v1.0"]
        ),
        "Release 1.0"
    );
    app.run_command(crate::widgets::command_palette::Command::GitPushTags);
    wait_for_git_net(&mut app);
    assert!(app.status.starts_with("Pushed tags"), "{}", app.status);
    assert_eq!(git_stdout(bare.path(), &["tag"]), "v1.0");

    // Esc on confirmation keeps the remote tag; Enter deletes remote and keeps local.
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    wait_for_git_net(&mut app);
    let picker = app.list_picker.as_ref().expect("the remote's tags");
    assert_eq!(picker.title, "Delete Remote Tag from origin");
    app.confirm_list_picker();
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.purpose.clone()),
        Some(InputPurpose::DeleteRemoteTag {
            root: app.scm_root(),
            remote: String::from("origin"),
            name: String::from("v1.0"),
        })
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.input_prompt.is_none() && app.git_net_job.is_none());
    assert_eq!(git_stdout(bare.path(), &["tag"]), "v1.0", "Esc keeps it");

    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    wait_for_git_net(&mut app);
    app.confirm_list_picker();
    assert_eq!(
        git_stdout(bare.path(), &["tag"]),
        "v1.0",
        "not before Enter"
    );
    app.submit_input_prompt();
    wait_for_git_net(&mut app);
    assert_eq!(git_stdout(bare.path(), &["tag"]), "", "gone from remote");
    assert_eq!(git_stdout(tmp.path(), &["tag"]), "v1.0", "kept locally");

    // Repo with no remote refuses PushTags and DeleteRemoteTag synchronously.
    let lone = make_committed_repo();
    let mut app = App::new(lone.path().to_path_buf()).unwrap();
    app.dispatch_scm_action(ScmAction::PushTags);
    assert!(app.git_net_job.is_none());
    assert_eq!(app.status, "Push tags: no remote to push tags to");
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    assert!(app.git_net_job.is_none());
    assert_eq!(app.status, "Delete remote tag: no remote to push tags to");
}

/// #1582: explicit tag actions choose a destination, including remotes
/// other than the default, and preserve the separate delete confirmation.
#[test]
fn tag_remote_picker_preselects_the_default_and_guards_repo_changes() {
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, remotes) = unpublished_topic_repo(&["backup", "origin"]);
    let root = tmp.path();
    let mut app = App::new(root.to_path_buf()).unwrap();
    git_ok(root, &["tag", "v1"]);
    app.dispatch_scm_action(ScmAction::PushTags);
    let picker = app.list_picker.as_ref().unwrap();
    assert_eq!(picker.selected_row().unwrap().id, "origin");
    assert!(app.git_net_job.is_none());
    type_keys(&mut app, "backup");
    app.confirm_list_picker();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remotes[0].path(), &["tag"]), "v1");
    assert_eq!(git_ok(remotes[1].path(), &["tag"]), "");

    git_ok(root, &["config", "remote.pushDefault", "backup"]);
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    let picker = app.list_picker.as_ref().unwrap();
    assert_eq!(picker.selected_row().unwrap().id, "backup");
    app.confirm_list_picker();
    wait_for_git_net(&mut app);
    assert_eq!(
        app.list_picker.as_ref().unwrap().title,
        "Delete Remote Tag from backup"
    );
    app.confirm_list_picker();
    assert_eq!(git_ok(remotes[0].path(), &["tag"]), "v1");
    app.submit_input_prompt();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remotes[0].path(), &["tag"]), "");
    assert_eq!(git_ok(root, &["tag"]), "v1");

    for action in [ScmAction::PushTags, ScmAction::DeleteRemoteTag] {
        app.dispatch_scm_action(action);
        app.remote_tag_root = Some(remotes[0].path().to_path_buf());
        app.confirm_list_picker();
        assert!(app.git_net_job.is_none());
        assert!(app.status.contains("another repository"), "{}", app.status);
    }
}

/// #1582: the remote-tag deletion stays bound to the repository whose
/// remote was listed. When Source Control has moved to another root by
/// the time the listing lands, the picker is chosen from, or the
/// confirmation is submitted, nothing is deleted.
#[test]
fn a_remote_tag_is_not_deleted_after_source_control_moved_repos() {
    use crate::widgets::input_prompt::InputPurpose;
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, bare) = repo_with_bare_origin();
    git_stdout(tmp.path(), &["tag", "v3"]);
    git_stdout(tmp.path(), &["push", "-q", "origin", "v3"]);
    let other = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let moved = "Delete remote tag cancelled: Source Control moved to another repository";

    // The listing lands after the move: no picker.
    app.show_remote_tags(other.path(), "origin", Ok(vec![String::from("v3")]));
    assert!(app.list_picker.is_none());
    assert_eq!(app.status, moved);

    // The picker was listed for another root: no confirmation.
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    wait_for_git_net(&mut app);
    assert!(app.list_picker.is_some());
    app.remote_tag_root = Some(other.path().to_path_buf());
    app.confirm_list_picker();
    assert!(app.input_prompt.is_none());
    assert_eq!(app.status, moved);

    // The confirmation was for another root: nothing runs.
    app.dispatch_scm_action(ScmAction::DeleteRemoteTag);
    wait_for_git_net(&mut app);
    app.confirm_list_picker();
    match &mut app.input_prompt.as_mut().expect("the confirmation").purpose {
        InputPurpose::DeleteRemoteTag { root, .. } => *root = other.path().to_path_buf(),
        other => panic!("unexpected prompt {other:?}"),
    }
    app.submit_input_prompt();
    assert!(app.input_prompt.is_none() && app.git_net_job.is_none());
    assert_eq!(app.status, moved);
    assert_eq!(
        git_stdout(bare.path(), &["tag"]),
        "v3",
        "kept on the remote"
    );
}

/// #988: Merge, Rebase, Delete Branch, and Create Branch from tailor the
/// branch picker's title, status hint, branch filter, and Create-row
/// availability; deleting an unmerged branch prompts to force-delete with `-D`.
#[test]
fn branch_picker_adapts_per_purpose_and_confirms_force_delete_of_unmerged_branch() {
    use crate::widgets::input_prompt::InputPurpose;
    use crate::widgets::scm_menu::ScmAction;

    let tmp = make_committed_repo();
    git_ok(tmp.path(), &["switch", "-c", "spike"]);
    std::fs::write(tmp.path().join("spike.txt"), "unmerged work\n").unwrap();
    git_ok(tmp.path(), &["add", "spike.txt"]);
    git_ok(tmp.path(), &["commit", "-m", "unmerged spike commit"]);
    git_ok(tmp.path(), &["switch", "main"]);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Merge picker: titled "Merge Branch", hides current branch `main`, hides Create row.
    app.dispatch_scm_action(ScmAction::Merge);
    {
        let p = app.branch_picker.as_ref().expect("Merge opens picker");
        assert_eq!(p.title, "Merge Branch");
        assert!(!p.allow_create);
        assert!(
            p.branches.iter().all(|b| !b.is_current),
            "Merge must omit current branch: {:?}",
            p.branches
        );
        assert!(app.status.starts_with("Merge branch:"), "{}", app.status);
    }
    type_keys(&mut app, "release/2.0");
    assert_eq!(app.branch_picker.as_ref().unwrap().row_count(), 0);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.branch_picker.is_none());
    assert_eq!(
        app.branch_purpose,
        crate::app::BranchPurpose::Checkout,
        "closing a non-checkout picker resets branch_purpose to Checkout"
    );

    for (action, title, hide_current) in [
        (ScmAction::Rebase, "Rebase onto Branch", true),
        (ScmAction::CreateBranchFrom, "Create Branch from", false),
    ] {
        app.dispatch_scm_action(action);
        let p = app.branch_picker.as_ref().unwrap();
        assert_eq!(p.title, title);
        assert!(!p.allow_create);
        assert_eq!(p.branches.iter().any(|b| b.is_current), !hide_current);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
    }

    // Delete picker: titled "Delete Branch", omits `main`, offers force-delete on unmerged `spike`.
    app.dispatch_scm_action(ScmAction::DeleteBranch);
    {
        let p = app.branch_picker.as_ref().expect("Delete opens picker");
        assert_eq!(p.title, "Delete Branch");
        assert!(!p.allow_create);
        assert!(p.branches.iter().all(|b| !b.is_current && !b.is_remote));
        assert!(app.status.starts_with("Delete branch:"), "{}", app.status);
    }
    type_keys(&mut app, "spike");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.branch_picker.is_none());
    let prompt = app
        .input_prompt
        .as_ref()
        .expect("unmerged branch delete must open force-delete confirmation");
    assert!(
        matches!(
            &prompt.purpose,
            InputPurpose::ForceDeleteBranch { name, .. } if name == "spike"
        ),
        "unexpected prompt purpose: {:?}",
        prompt.purpose
    );
    assert!(
        prompt.title.contains("not fully merged"),
        "{}",
        prompt.title
    );

    // Cancelling with Esc keeps the branch intact.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(
        crate::git::list_branches(tmp.path())
            .unwrap()
            .iter()
            .any(|b| b.checkout_name == "spike"),
        "cancelling force-delete must keep the branch"
    );

    // A different commit at the same name was never confirmed.
    pick_branch_858(&mut app, ScmAction::DeleteBranch, "spike");
    git_ok(tmp.path(), &["branch", "-f", "spike", "main"]);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status.contains("changed while confirming"),
        "{}",
        app.status
    );
    assert!(crate::git::local_branch_tip(tmp.path(), "spike").is_some());
    git_ok(tmp.path(), &["branch", "-f", "spike", "spike@{1}"]);

    // Confirming with Enter runs `git branch -D spike`.
    pick_branch_858(&mut app, ScmAction::DeleteBranch, "spike");
    assert!(app.input_prompt.is_some());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(
        app.status.starts_with("Deleted branch spike"),
        "unexpected status after force delete: {}",
        app.status
    );
    assert!(
        !crate::git::list_branches(tmp.path())
            .unwrap()
            .iter()
            .any(|b| b.checkout_name == "spike"),
        "confirmed force-delete must remove the unmerged branch"
    );
}

// ---- A commit's hooks run off the UI thread (#1153) ----

/// A committed repo with `seed.txt` changed and a `pre-commit` hook that
/// runs `body`.
fn repo_with_pre_commit_hook(body: &str) -> tempfile::TempDir {
    let tmp = make_committed_repo();
    let hook = tmp.path().join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    tmp
}

/// A hook that runs until the test drops a `go` file next to the repo, or
/// for five seconds, whichever comes first: long enough to tell a commit
/// that waited for it from one that did not.
const HOOK_UNTIL_GO: &str =
    "i=0; while [ ! -f go ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done";

fn last_commit_subject(root: &Path) -> String {
    git_stdout(root, &["log", "-1", "--format=%s"])
}

fn app_with_commit_message(root: &Path, message: &str) -> App {
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    app.source_control.message = message.to_string();
    app.source_control.message_cursor = message.chars().count();
    app
}

/// #1153: empty messages refuse synchronously, commit hooks run off the UI
/// thread (refusing overlapping commits and preserving drafts typed while in
/// flight), and a rejecting hook keeps the commit message and reports why.
#[test]
fn commit_hooks_run_off_ui_thread_preserve_inflight_draft_and_handle_rejection() {
    let tmp = repo_with_pre_commit_hook(HOOK_UNTIL_GO);
    let mut app = app_with_commit_message(tmp.path(), "   ");
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.git_net_job.is_none(), "empty message runs nothing");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Empty commit message")
    );

    // Non-blocking commit while hook waits on `go`, rejecting a second Enter.
    app.source_control.message = String::from("fix: hooked");
    app.source_control.message_cursor = 11;
    let started = std::time::Instant::now();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "Enter blocked for {:?} on the hook",
        started.elapsed()
    );
    assert!(app.git_net_job.is_some());
    assert_eq!(app.status, "Committing\u{2026} (running hooks)");
    assert_eq!(app.source_control.message, "fix: hooked");
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.status.contains("commit is still running"),
        "{}",
        app.status
    );
    std::fs::write(tmp.path().join("go"), b"").unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_subject(tmp.path()), "fix: hooked");
    assert!(app.source_control.message.is_empty());
    assert!(app.status.starts_with("Committed: "), "{}", app.status);

    // A message typed while a commit is in flight is preserved when it lands.
    std::fs::remove_file(tmp.path().join("go")).unwrap();
    std::fs::write(tmp.path().join("seed.txt"), b"changed again\n").unwrap();
    app.source_control.message = String::from("fix: first");
    app.source_control.message_cursor = 10;
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app.source_control.message = String::from("fix: the next one");
    std::fs::write(tmp.path().join("go"), b"").unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_subject(tmp.path()), "fix: first");
    assert_eq!(app.source_control.message, "fix: the next one");

    // A commit rejected by its hook keeps the message and reports stderr.
    let tmp = repo_with_pre_commit_hook("echo 'lint: 3 problems' >&2; exit 1");
    let mut app = app_with_commit_message(tmp.path(), "wip: broken");
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_subject(tmp.path()), "init");
    assert_eq!(app.source_control.message, "wip: broken");
    assert!(app.source_control.commit_feedback_is_error);
    assert!(app.status.contains("lint: 3 problems"), "{}", app.status);
}

/// #1153: Commit & Push and Push run off the UI thread, block overlapping
/// network operations while in flight, and report when the worker lands.
#[test]
fn commit_and_push_and_push_run_off_ui_thread() {
    let tmp = repo_with_pre_commit_hook(HOOK_UNTIL_GO);
    let mut app = app_with_commit_message(tmp.path(), "feat: pushed");
    let started = std::time::Instant::now();
    app.commit_and_push_source_control();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "blocked for {:?} on the hook",
        started.elapsed()
    );
    std::fs::write(tmp.path().join("go"), b"").unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_subject(tmp.path()), "feat: pushed");
    wait_for_git_net(&mut app);
    assert!(
        app.status.starts_with("Commit ok; push failed"),
        "with no remote the push that follows fails, after the commit: {}",
        app.status
    );

    let (tmp, bare) = repo_with_bare_origin();
    std::fs::write(tmp.path().join("seed.txt"), b"two\n").unwrap();
    git_ok(tmp.path(), &["commit", "-qam", "two"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.push_source_control();
    assert!(app.git_net_job.is_some(), "the push is in flight");
    app.pull_source_control();
    assert!(app.status.contains("still running"), "{}", app.status);
    wait_for_git_net(&mut app);
    assert!(
        !app.source_control.commit_feedback_is_error,
        "{:?}",
        app.source_control.commit_feedback
    );
    assert_eq!(
        git_stdout_untrimmed(bare.path(), &["rev-parse", "main"]),
        git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"])
    );
}

/// #1356: idle repositories refuse Abort/Continue and omit Abort from the
/// menu; conflicted merges refuse Continue and restore pre-merge HEAD on
/// Abort; conflicted cherry-picks expose Continue/Abort and clean up on Abort;
/// and bisects report Bisect and reset on Abort.
#[test]
fn in_progress_merge_cherry_pick_bisect_and_idle_guards() {
    use crate::git::RepoOp;
    use crate::widgets::command_palette::Command;
    use crate::widgets::scm_menu::{Node, ScmAction};
    let tmp = diverged_repo();
    let p = tmp.path();
    let before = git_stdout(p, &["rev-parse", "HEAD"]);
    let mut app = App::new(p.to_path_buf()).unwrap();

    // Idle state refuses Abort and Continue and offers no Abort in menu.
    assert_eq!(crate::git::repo_operation(p), None);
    app.run_command(Command::GitAbortOperation);
    assert!(app.status.contains("No merge"), "{}", app.status);
    app.run_command(Command::GitContinueOperation);
    wait_for_git_net(&mut app);
    assert!(app.status.contains("No "), "{}", app.status);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), before);
    assert!(
        !crate::widgets::scm_menu::menu_for(None)
            .iter()
            .any(|n| matches!(n, Node::Item(l) if l.action == ScmAction::AbortOperation))
    );

    // Conflicted merge refuses Continue and restores HEAD + clean tree on Abort.
    assert!(!git_succeeds(p, &["merge", "feat"]), "merge must conflict");
    assert_eq!(crate::git::repo_operation(p), Some(RepoOp::Merge));
    app.run_command(Command::GitContinueOperation);
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), Some(RepoOp::Merge));
    assert!(app.status.contains("Commit"), "{}", app.status);
    app.dispatch_scm_action(ScmAction::AbortOperation);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), before);
    assert_eq!(git_stdout(p, &["status", "--porcelain"]), "");

    // Conflicted cherry-pick exposes Continue + Abort in menu and cleans up on Abort.
    assert!(!git_succeeds(p, &["cherry-pick", "feat"]));
    assert_eq!(crate::git::repo_operation(p), Some(RepoOp::CherryPick));
    let actions: Vec<ScmAction> = crate::widgets::scm_menu::menu_for(Some(RepoOp::CherryPick))
        .iter()
        .filter_map(|n| match n {
            Node::Item(l) => Some(l.action),
            _ => None,
        })
        .collect();
    assert!(actions.contains(&ScmAction::ContinueOperation));
    assert!(actions.contains(&ScmAction::AbortOperation));
    app.run_command(Command::GitAbortOperation);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["status", "--porcelain"]), "");

    // Bisect reports Bisect and resets via Abort.
    assert!(git_succeeds(p, &["bisect", "start", "main", "feat~1"]));
    assert_eq!(crate::git::repo_operation(p), Some(RepoOp::Bisect));
    app.run_command(Command::GitAbortOperation);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
}

/// #1356 / #989: mid-rebase, Continue, Commit, Commit & Push, and Skip each
/// conclude the rebase cleanly on the branch without leaving HEAD detached.
#[test]
fn rebase_continue_skip_and_commit_mid_rebase_finish_on_branch() {
    use crate::git::RepoOp;
    use crate::widgets::command_palette::Command;
    let tmp = diverged_repo();
    let p = tmp.path();
    assert!(git_succeeds(p, &["checkout", "-q", "feat"]));
    let orig_feat = git_stdout(p, &["rev-parse", "HEAD"]);
    let mut app = App::new(p.to_path_buf()).unwrap();

    // Continue finishes the resolved rebase on feat.
    assert!(!git_succeeds(p, &["rebase", "main"]));
    assert_eq!(
        crate::git::repo_operation(p),
        Some(RepoOp::Rebase { step: 1, total: 1 })
    );
    std::fs::write(p.join("f"), "resolved\n").unwrap();
    assert!(git_succeeds(p, &["add", "f"]));
    app.run_command(Command::GitContinueOperation);
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["symbolic-ref", "--short", "HEAD"]), "feat");
    assert_eq!(git_stdout(p, &["log", "--format=%s", "-2"]), "feat\nmain");

    // Committing mid-rebase continues the rebase.
    git_ok(p, &["reset", "-q", "--hard", &orig_feat]);
    assert!(!git_succeeds(p, &["rebase", "main"]));
    std::fs::write(p.join("f"), "resolved\n").unwrap();
    assert!(git_succeeds(p, &["add", "f"]));
    app.source_control.message = String::from("feat");
    app.commit_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["symbolic-ref", "--short", "HEAD"]), "feat");

    // Commit & Push mid-rebase continues the rebase first.
    git_ok(p, &["reset", "-q", "--hard", &orig_feat]);
    assert!(!git_succeeds(p, &["rebase", "main"]));
    std::fs::write(p.join("f"), "resolved\n").unwrap();
    assert!(git_succeeds(p, &["add", "f"]));
    app.source_control.message = String::from("feat");
    app.commit_and_push_source_control();
    wait_for_git_net(&mut app);
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["symbolic-ref", "--short", "HEAD"]), "feat");

    // Skip drops the conflicting commit and finishes the rebase.
    git_ok(p, &["reset", "-q", "--hard", &orig_feat]);
    assert!(!git_succeeds(p, &["rebase", "main"]));
    app.run_command(Command::GitSkipOperation);
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(std::fs::read_to_string(p.join("f")).unwrap(), "mainline\n");
}

/// #1387 review: a commit whose hooks outlast a switch to another repository
/// reports there what it left undone. It neither pushes the repository now
/// shown nor continues the rebase behind the user's back.
#[test]
fn a_commit_finishing_after_a_repository_switch_runs_nothing_in_the_other_one() {
    use crate::git::RepoOp;
    let (_tmp, mut app, a, b) = scm_with_two_repositories();
    app.pin_scm_repository(a.clone());
    let a_root = app.scm_root();
    let gate = a_root.join(".git/go");
    let hook = a_root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\nwhile [ ! -f .git/go ]; do sleep 0.02; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    std::fs::write(a_root.join("one"), "1").unwrap();
    git_ok(&a_root, &["add", "one"]);
    app.source_control.message = String::from("one");
    app.commit_and_push_source_control();
    app.pin_scm_repository(b.clone());
    std::fs::write(&gate, "").unwrap();
    wait_for_git_net(&mut app);
    assert!(app.status.contains("Push did not run"), "{}", app.status);
    assert_eq!(git_stdout(&a_root, &["log", "--format=%s", "-1"]), "one");

    // The same commit, with a rebase waiting for it.
    app.pin_scm_repository(a);
    let base = git_stdout(&a_root, &["rev-parse", "HEAD"]);
    std::fs::write(a_root.join("one"), "ours").unwrap();
    git_ok(&a_root, &["commit", "-q", "-a", "-m", "ours"]);
    git_ok(&a_root, &["branch", "other", &base]);
    git_ok(&a_root, &["checkout", "-q", "other"]);
    std::fs::write(a_root.join("one"), "theirs").unwrap();
    git_ok(&a_root, &["commit", "-q", "-a", "-m", "theirs"]);
    assert!(!git_succeeds(&a_root, &["rebase", "-"]));
    std::fs::write(a_root.join("one"), "both").unwrap();
    git_ok(&a_root, &["add", "one"]);
    std::fs::remove_file(&gate).unwrap();
    app.source_control.message = String::from("both");
    app.commit_and_push_source_control();
    app.pin_scm_repository(b);
    std::fs::write(&gate, "").unwrap();
    wait_for_git_net(&mut app);
    assert!(
        app.status.contains("rebase was not continued and Push"),
        "{}",
        app.status
    );
    assert!(matches!(
        crate::git::repo_operation(&a_root),
        Some(RepoOp::Rebase { .. })
    ));
}

/// #1647: mid-rebase HEAD names the branch being rebased in status pill and
/// Source Control (for both merge and apply backends), while plain detached
/// HEAD and rebasing a detached HEAD still show the commit hash.
#[test]
fn rebase_names_rebasing_branch_while_detached_head_shows_hash() {
    let tmp = diverged_repo();
    let p = tmp.path();
    assert!(git_succeeds(p, &["checkout", "-q", "feat"]));
    for rebase in [&["rebase", "main"][..], &["rebase", "--apply", "main"][..]] {
        assert!(!git_succeeds(p, rebase), "the rebase must conflict");
        let st = crate::git::query(p);
        assert_eq!(st.head_label(), "feat", "{rebase:?}");
        let pill: String = git_status_spans(&st, crate::theme::Theme::default())
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(pill.contains("feat | REBASING 1/1"), "{rebase:?}: {pill}");
        let mut panel = crate::widgets::source_control::SourceControlPanel::new();
        panel.set_status(st, Vec::new());
        let area = ratatui::layout::Rect::new(0, 0, 60, 12);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        panel.draw(&crate::widgets::view_cx::ViewCx::default(), area, &mut buf);
        let panel_text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|xy| buf[xy].symbol())
            .collect();
        assert!(panel_text.contains("feat"), "{rebase:?}: {panel_text}");
        assert!(git_succeeds(p, &["rebase", "--abort"]));
    }

    assert!(git_succeeds(p, &["checkout", "-q", "--detach", "feat"]));
    let short = git_stdout(p, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(crate::git::query(p).head_label(), short);
    assert!(!git_succeeds(p, &["rebase", "main"]));
    let onto = git_stdout(p, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(crate::git::query(p).head_label(), onto);
    assert!(git_succeeds(p, &["rebase", "--abort"]));
    assert!(git_succeeds(p, &["checkout", "-q", "main"]));
    assert_eq!(crate::git::query(p).head_label(), "main");
}

/// A committed repo whose `main` tracks `<remote>/main` in a bare repo, for
/// each named remote, then a local branch `topic` with one more commit and
/// no upstream (#1245).
fn unpublished_topic_repo(remotes: &[&str]) -> (tempfile::TempDir, Vec<tempfile::TempDir>) {
    let tmp = make_committed_repo();
    let bares: Vec<_> = remotes
        .iter()
        .map(|name| {
            let bare = tempfile::tempdir().unwrap();
            git_stdout(bare.path(), &["init", "-q", "--bare", "-b", "main"]);
            git_stdout(
                tmp.path(),
                &["remote", "add", name, bare.path().to_str().unwrap()],
            );
            git_stdout(tmp.path(), &["push", "-q", "-u", name, "main"]);
            bare
        })
        .collect();
    git_stdout(tmp.path(), &["checkout", "-q", "-b", "topic"]);
    std::fs::write(tmp.path().join("seed.txt"), b"two\n").unwrap();
    git_stdout(tmp.path(), &["commit", "-qam", "two"]);
    (tmp, bares)
}

/// #1582: the user can follow annotated tags without publishing every tag.
#[test]
fn push_follow_tags_respects_reachability_and_the_applied_user_setting() {
    let (tmp, bares) = unpublished_topic_repo(&["origin"]);
    let root = tmp.path();
    let remote = bares[0].path();
    let mut app = App::new(root.to_path_buf()).unwrap();
    git_ok(root, &["tag", "local"]);
    git_ok(root, &["tag", "-am", "Release", "v1"]);
    let other = git_ok(root, &["commit-tree", "HEAD^{tree}", "-m", "Unpublished"]);
    git_ok(root, &["tag", "-am", "Private", "private", &other]);

    // An ordinary push obeys Git's configuration, even on first publication.
    git_ok(root, &["config", "push.followTags", "false"]);
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert!(
        !app.source_control.commit_feedback_is_error,
        "{}",
        app.status
    );
    assert_eq!(git_ok(remote, &["tag", "-l"]), "");

    // Reload the opt-in and push again with no new commits (#1582's repro).
    app.apply_merged_settings(&crate::prefs::Prefs {
        push_follow_tags: true,
        ..Default::default()
    });
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remote, &["tag", "-l"]), "v1");
    assert_eq!(git_ok(remote, &["cat-file", "-t", "v1"]), "tag");

    git_ok(root, &["tag", "-am", "Sync", "v2"]);
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remote, &["tag", "-l"]), "v1\nv2");

    // Commit & Push also follows tags when it has to set an upstream.
    git_ok(root, &["checkout", "-qb", "next"]);
    git_ok(root, &["tag", "-am", "Publish", "v3"]);
    std::fs::write(root.join("seed.txt"), "three\n").unwrap();
    app.source_control.message = String::from("three");
    app.commit_and_push_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remote, &["tag", "-l"]), "v1\nv2\nv3");
    assert_eq!(
        git_ok(remote, &["log", "-1", "--format=%s", "next"]),
        "three"
    );

    // Turning the setting off leaves a user's own Git preference alone.
    app.apply_merged_settings(&crate::prefs::Prefs::default());
    git_ok(root, &["config", "push.followTags", "true"]);
    git_ok(root, &["tag", "-am", "Configured", "v4"]);
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(git_ok(remote, &["tag", "-l"]), "v1\nv2\nv3\nv4");
}

/// #1245 / #858: Push, Commit & Push, and Sync on unpublished branches each
/// publish to `origin` with upstream tracking instead of failing on missing
/// upstream.
#[test]
fn push_commit_and_push_and_sync_publish_unpublished_branches() {
    let (tmp, bares) = unpublished_topic_repo(&["origin"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Push publishes `topic`.
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert!(!app.source_control.commit_feedback_is_error);
    assert!(
        app.status.contains("published topic to origin"),
        "{}",
        app.status
    );
    assert_eq!(
        git_stdout(tmp.path(), &["rev-parse", "--abbrev-ref", "topic@{u}"]),
        "origin/topic"
    );
    assert_eq!(
        git_stdout(bares[0].path(), &["rev-parse", "topic"]),
        git_stdout(tmp.path(), &["rev-parse", "HEAD"])
    );

    // Commit & Push on a new unpublished branch commits then publishes.
    git_ok(tmp.path(), &["checkout", "-q", "-b", "topic2"]);
    std::fs::write(tmp.path().join("seed.txt"), b"three\n").unwrap();
    app.source_control.message = String::from("three");
    app.commit_and_push_source_control();
    wait_for_git_net(&mut app);
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(
        git_stdout(tmp.path(), &["log", "-1", "--format=%s"]),
        "three"
    );
    assert_eq!(
        git_stdout(bares[0].path(), &["rev-parse", "topic2"]),
        git_stdout(tmp.path(), &["rev-parse", "HEAD"])
    );

    // Sync on a new unpublished branch publishes without failing on pull.
    git_ok(tmp.path(), &["checkout", "-q", "-b", "topic3"]);
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Synced: pulled: nothing, branch not published yet | pushed: published topic3 to origin"
    );
    assert_eq!(
        git_stdout(tmp.path(), &["rev-parse", "--abbrev-ref", "topic3@{u}"]),
        "origin/topic3"
    );
    assert_eq!(
        git_stdout(bares[0].path(), &["rev-parse", "topic3"]),
        git_stdout(tmp.path(), &["rev-parse", "HEAD"])
    );
}

/// #1245: Push refuses to guess with multiple non-origin remotes or with no
/// remote at all, while Sync on an already-tracked branch still pulls first.
#[test]
fn push_refuses_ambiguous_or_missing_remotes_and_sync_pulls_tracked_branch() {
    let (tmp, bares) = unpublished_topic_repo(&["alpha", "beta"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    assert!(app.status.contains("remote.pushDefault"), "{}", app.status);
    for bare in &bares {
        assert_eq!(git_stdout(bare.path(), &["branch", "--list", "topic"]), "");
    }
    assert_eq!(
        git_stdout(tmp.path(), &["rev-parse", "--abbrev-ref", "topic@{u}"]),
        ""
    );

    let (tmp, _) = unpublished_topic_repo(&[]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.push_source_control();
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    assert!(app.status.contains("no remote"), "{}", app.status);

    let (tmp, bares) = unpublished_topic_repo(&["origin"]);
    git_stdout(tmp.path(), &["checkout", "-q", "main"]);
    let other = tempfile::tempdir().unwrap();
    git_stdout(
        other.path(),
        &[
            "clone",
            "-q",
            "-b",
            "main",
            bares[0].path().to_str().unwrap(),
            ".",
        ],
    );
    git_stdout(other.path(), &["config", "user.email", "a@b"]);
    git_stdout(other.path(), &["config", "user.name", "a"]);
    std::fs::write(other.path().join("theirs.txt"), b"theirs\n").unwrap();
    git_stdout(other.path(), &["add", "theirs.txt"]);
    git_stdout(other.path(), &["commit", "-qm", "theirs"]);
    git_stdout(other.path(), &["push", "-q", "origin", "main"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert!(
        app.status.starts_with("Synced: pulled: Fast-forward"),
        "{}: {:?}",
        app.status,
        app.source_control.commit_feedback
    );
    assert!(tmp.path().join("theirs.txt").exists());
    assert_eq!(
        git_stdout(bares[0].path(), &["branch", "--list", "topic"]),
        ""
    );
}

/// #3280: Shift extends a range, Alt+click adds or removes one row, and S and
/// U stage and unstage just the selection. A plain click goes back to one.
#[test]
fn several_picked_changes_stage_and_unstage_in_one_action() {
    let tmp = make_committed_repo();
    for f in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        std::fs::write(tmp.path().join(f), b"new\n").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .len()
        == 5));
    app.set_sidebar_view(SidebarView::SourceControl);
    app.focus_pane(Pane::Tree);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.source_control.last_list_area;
    let click = |app: &mut App, name: &str, modifiers| {
        let row = (area.y..area.bottom())
            .find(|&y| {
                app.source_control
                    .entry_at_y(y)
                    .is_some_and(|i| app.source_control.entries[i].path == name)
            })
            .unwrap();
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 4,
            row,
            modifiers,
        });
    };
    let picked = |app: &App| -> Vec<String> {
        let sc = &app.source_control;
        sc.multi_selection
            .iter()
            .map(|&i| sc.entries[i].path.clone())
            .collect()
    };
    let staged = |app: &App| -> Vec<String> {
        app.source_control
            .entries
            .iter()
            .filter(|e| e.kind.section() == crate::git::ChangeSection::Staged)
            .map(|e| e.path.clone())
            .collect()
    };

    click(&mut app, "a.txt", KeyModifiers::NONE);
    click(&mut app, "c.txt", KeyModifiers::SHIFT);
    assert_eq!(picked(&app), ["a.txt", "b.txt", "c.txt"]);
    click(&mut app, "b.txt", KeyModifiers::ALT);
    click(&mut app, "e.txt", KeyModifiers::CONTROL);
    assert_eq!(picked(&app), ["a.txt", "c.txt", "e.txt"]);
    assert!(app.status.contains("3 changes selected"), "{}", app.status);
    app.focus_pane(Pane::Tree);
    let press = |app: &mut App, code, m| app.handle_key(KeyEvent::new(code, m)).unwrap();
    press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);
    assert!(app.status.contains("Staged 3 files"), "{}", app.status);
    assert!(wait_for_changes(&mut app, |a| staged(a).len() == 3));
    assert_eq!(staged(&app), ["a.txt", "c.txt", "e.txt"]);

    // The selection followed its files into Staged Changes, so U undoes it.
    press(&mut app, KeyCode::Char('u'), KeyModifiers::NONE);
    assert!(app.status.contains("Unstaged 3 files"), "{}", app.status);
    assert!(wait_for_changes(&mut app, |a| staged(a).is_empty()));

    // The keyboard's range grows and shrinks from the selected row.
    term.draw(|f| app.render(f)).unwrap();
    click(&mut app, "b.txt", KeyModifiers::NONE);
    assert_eq!(picked(&app), ["b.txt"], "a plain click selects one row");
    app.focus_pane(Pane::Tree);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(picked(&app), ["b.txt", "c.txt", "d.txt"]);
    press(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(picked(&app), ["b.txt", "c.txt"]);
}

/// Staging and unstaging a single entry, staging a porcelain-quoted filename
/// with spaces, and Stage All / Unstage All round-trip every change cleanly.
#[test]
fn stage_unstage_entry_all_and_space_filename_round_trip() {
    use crate::git::{ChangeKind, ChangeSection};
    let tmp = make_committed_repo();
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    std::fs::write(tmp.path().join("fresh.txt"), b"new\n").unwrap();
    std::fs::write(tmp.path().join("linked_list copy.py"), b"x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        wait_for_changes(&mut app, |a| a.source_control.entries.len() >= 3),
        "preconditions: all three files must show as changes"
    );
    assert!(
        !app.source_control
            .entries
            .iter()
            .any(|e| e.path.starts_with('"') || e.path.ends_with('"')),
        "no entry's path may still carry the porcelain quoting wrapper"
    );

    // Stage then unstage a single modified entry.
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt" && e.kind == ChangeKind::Modified)
        .unwrap();
    app.stage_source_control_entry(idx);
    assert!(
        wait_for_changes(&mut app, |a| a
            .source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt" && e.kind == ChangeKind::StagedModified)),
        "saw {:?}",
        app.source_control.entries,
    );
    let staged_idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt" && e.kind == ChangeKind::StagedModified)
        .unwrap();
    app.unstage_source_control_entry(staged_idx);
    assert!(
        wait_for_changes(&mut app, |a| a
            .source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt" && e.kind == ChangeKind::Modified)),
        "saw {:?}",
        app.source_control.entries,
    );

    // Staging a filename with spaces succeeds after porcelain dequoting.
    let space_idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "linked_list copy.py")
        .unwrap();
    app.stage_source_control_entry(space_idx);
    assert!(
        wait_for_changes(&mut app, |a| a
            .source_control
            .entries
            .iter()
            .any(
                |e| e.path == "linked_list copy.py" && e.kind.section() == ChangeSection::Staged
            )),
        "saw status={:?}",
        app.status,
    );

    // Stage All then Unstage All round-trips every entry.
    app.stage_all_source_control();
    assert!(
        wait_for_changes(&mut app, |a| !a.source_control.entries.is_empty()
            && a.source_control
                .entries
                .iter()
                .all(|e| e.kind.section() == ChangeSection::Staged)),
        "saw {:?}",
        app.source_control.entries,
    );
    app.unstage_all_source_control();
    assert!(
        wait_for_changes(&mut app, |a| !a.source_control.entries.is_empty()
            && a.source_control
                .entries
                .iter()
                .all(|e| e.kind.section() != ChangeSection::Staged)),
        "saw {:?}",
        app.source_control.entries,
    );
}

/// Discarding a modified entry, an untracked entry, or all changes always
/// arms confirmation first without touching disk, cancels cleanly, and
/// restores HEAD or deletes untracked files once confirmed.
#[test]
fn discard_entry_and_discard_all_confirm_cancel_and_apply() {
    let tmp = make_committed_repo();
    let seed = tmp.path().join("seed.txt");
    let scratch = tmp.path().join("scratch.txt");
    std::fs::write(&seed, b"changed\n").unwrap();
    std::fs::write(&scratch, b"untracked\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(|e| e.path == "seed.txt")
        && a.source_control.entries.iter().any(|e| e.path
            == "scratch.txt"
            && e.kind == crate::git::ChangeKind::Untracked)));

    // Request discard arms modal without touching disk; cancel clears it safely.
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.request_discard_source_control_entry(idx);
    assert!(app.pending_discard.is_some());
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), "changed\n");
    app.cancel_pending_discard();
    assert!(app.pending_discard.is_none());
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), "changed\n");

    // Confirming discard on a Modified file restores HEAD content.
    app.request_discard_source_control_entry(idx);
    app.confirm_pending_discard();
    assert!(app.pending_discard.is_none());
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), "seed\n");

    // Confirming discard on an Untracked file deletes it from disk.
    let scratch_idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "scratch.txt")
        .unwrap();
    app.request_discard_source_control_entry(scratch_idx);
    assert!(matches!(
        app.pending_discard.as_ref(),
        Some(pd) if pd.untracked
    ));
    app.confirm_pending_discard();
    assert!(!scratch.exists());

    // Discard All requires confirmation then reverts tracked changes.
    std::fs::write(&seed, b"dirty edit\n").unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(|e| e.path == "seed.txt")));
    app.request_discard_all_source_control();
    assert!(app.pending_discard_all);
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), "dirty edit\n");
    app.confirm_pending_discard_all();
    assert!(!app.pending_discard_all);
    assert!(
        wait_for_changes(&mut app, |_| std::fs::read_to_string(&seed)
            .map(|s| !s.contains("dirty edit"))
            .unwrap_or(false)),
        "after confirming, the tracked edit must be reverted to HEAD"
    );
}

/// Clicking the inline discard icon on a selected unstaged row arms the
/// confirmation modal without touching disk, and clicking the stage icon
/// stages that entry.
#[test]
fn clicking_row_discard_and_stage_icons_on_selected_entry() {
    let tmp = make_committed_repo();
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    });
    app.set_sidebar_view(SidebarView::SourceControl);
    draw(&mut app, 80, 30);
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.source_control.selected_change = Some(idx);
    draw(&mut app, 80, 30);
    let actions = app
        .source_control
        .last_row_actions
        .expect("selected unstaged row must expose action rects");

    left_click(&mut app, actions.discard.x, actions.discard.y);
    assert!(app.pending_discard.is_some());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        "changed\n"
    );
    app.cancel_pending_discard();

    left_click(&mut app, actions.stage.x, actions.stage.y);
    assert!(
        wait_for_changes(&mut app, |a| a
            .source_control
            .entries
            .iter()
            .any(
                |e| e.path == "seed.txt" && e.kind == crate::git::ChangeKind::StagedModified
            )),
        "clicking the stage cell must run `git add` against that entry"
    );
}

/// In the Source Control pane, Cmd+S stages only a single selected row when
/// one is selected, Cmd+A selects all rows, and Cmd+S routed through
/// `handle_key` dispatches to Source Control (not editor save) to stage every
/// multi-selected entry.
#[test]
fn cmd_a_and_cmd_s_selection_staging_through_handle_key() {
    use crate::git::{ChangeKind, ChangeSection};
    let tmp = make_committed_repo();
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    std::fs::write(tmp.path().join("scratch.txt"), b"new\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| a.source_control.entries.len() >= 2);
    app.set_sidebar_view(SidebarView::SourceControl);

    // Single selection stages only that row.
    let scratch_idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "scratch.txt")
        .unwrap();
    app.source_control.multi_selection.clear();
    app.source_control.multi_selection.insert(scratch_idx);
    app.source_control.selected_change = Some(scratch_idx);
    app.handle_source_control_key(key(KeyCode::Char('s'), KeyModifiers::SUPER));
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(
            |e| e.path == "scratch.txt" && e.kind.section() == ChangeSection::Staged
        )));
    assert!(
        app.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt" && e.kind == ChangeKind::Modified),
        "seed.txt must remain unstaged"
    );

    // Reset, select all via Cmd+A, and stage every row via handle_key(Cmd+S).
    app.unstage_all_source_control();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .len()
        >= 2
        && a.source_control
            .entries
            .iter()
            .all(|e| e.kind.section() != ChangeSection::Staged)));
    let n = app.source_control.entries.len();
    app.handle_source_control_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    assert_eq!(app.source_control.multi_selection.len(), n);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        wait_for_changes(&mut app, |a| !a.source_control.entries.is_empty()
            && a.source_control
                .entries
                .iter()
                .all(|e| e.kind.section() == ChangeSection::Staged)),
        "Cmd+S through handle_key must stage every multi-selected entry; saw {:?}",
        app.source_control.entries,
    );
}

/// #871: `seed.txt` changed and `scratch.txt` untracked, Source Control
/// open on them.
fn scm_with_two_changes() -> (tempfile::TempDir, App) {
    let tmp = make_committed_repo();
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    std::fs::write(tmp.path().join("scratch.txt"), b"new\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| a.source_control.entries.len() >= 2);
    app.set_sidebar_view(SidebarView::SourceControl);
    (tmp, app)
}

fn scm_kind_of(app: &App, path: &str) -> Option<crate::git::ChangeKind> {
    let entries = &app.source_control.entries;
    entries.iter().find(|e| e.path == path).map(|e| e.kind)
}

/// The open menu's label at the keyboard's row, on the level it is on.
fn scm_menu_cursor(app: &App) -> String {
    let menu = app.context_menu.as_ref().expect("a menu is open");
    let entry = match menu.open_submenu.and_then(|i| menu.items.get(i)) {
        Some(MenuEntry::Submenu { items, .. }) => items.get(menu.submenu_selected),
        _ => menu.items.get(menu.selected),
    };
    match entry {
        Some(MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. }) => label.clone(),
        other => panic!("the cursor is on {other:?}"),
    }
}

fn scm_actions_menu_open(app: &App) -> bool {
    app.context_menu
        .as_ref()
        .is_some_and(|m| matches!(m.look, MenuLook::ScmActions { .. }))
}

/// #871: Cmd+K Shift+A opens the keyed actions menu and Enter runs a row,
/// keyboard arrows/Enter/Esc open and close fly-outs, clicking `⋯` opens
/// unkeyed until a key and toggles closed on re-click, clicking a fly-out row
/// runs it, and hiding or switching away from Source Control closes the menu.
#[test]
fn scm_actions_menu_keyboard_flyouts_mouse_clicks_and_auto_close() {
    let (_tmp, mut app) = scm_with_two_changes();

    // Cmd+K Shift+A from Explorer/Editor opens keyed actions menu and Enter runs row.
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Editor);
    press(&mut app, KeyCode::Char('k'), KeyModifiers::SUPER);
    press(&mut app, KeyCode::Char('A'), KeyModifiers::SHIFT);
    assert_eq!(app.sidebar_view, SidebarView::SourceControl);
    assert!(scm_actions_menu_open(&app));
    assert!(app.context_menu.as_ref().unwrap().keyed);
    draw(&mut app, 120, 40);
    assert!(scm_actions_menu_open(&app), "drawn, it stays open");
    assert_eq!(scm_menu_cursor(&app), "Pull");
    for _ in 0..3 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(scm_menu_cursor(&app), "Checkout to");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.context_menu.is_none());
    assert!(app.branch_picker.is_some());
    app.branch_picker = None;

    // Keyboard fly-out open/close via Right/Left/Enter/Esc.
    app.open_scm_actions_menu_from_keyboard();
    draw(&mut app, 120, 40);
    for _ in 0..5 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(scm_menu_cursor(&app), "Commit", "Down steps over separator");
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(scm_menu_cursor(&app), "Commit", "the fly-out's first row");
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_some());
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(scm_menu_cursor(&app), "Commit Staged");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_none());
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(scm_actions_menu_open(&app), "Esc closes the fly-out first");
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_none());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.context_menu.is_none());

    // Clicking `⋯` opens unkeyed, first key reveals highlight, second click closes.
    draw(&mut app, 120, 40);
    let more = app.source_control.header_more_btn;
    assert!(more.width > 0);
    left_click(&mut app, more.x, more.y);
    assert!(scm_actions_menu_open(&app));
    assert!(!app.context_menu.as_ref().unwrap().keyed);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert!(app.context_menu.as_ref().unwrap().keyed);
    assert_eq!(scm_menu_cursor(&app), "Pull");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(scm_menu_cursor(&app), "Push");
    draw(&mut app, 120, 40);
    left_click(&mut app, more.x, more.y);
    assert!(app.context_menu.is_none(), "second click on ⋯ closes it");

    // Clicking a submenu row opens its fly-out, and clicking a fly-out item runs it.
    left_click(&mut app, more.x, more.y);
    draw(&mut app, 120, 40);
    let branch = app
        .context_menu
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|e| matches!(e, MenuEntry::Submenu { label, .. } if label == "Branch"))
        .unwrap();
    let row = app.scm_menu_layout().unwrap().top.row(branch).unwrap();
    left_click(&mut app, row.x + 2, row.y);
    assert_eq!(
        app.context_menu.as_ref().unwrap().open_submenu,
        Some(branch)
    );
    draw(&mut app, 120, 40);
    let (_, fly_out) = app.scm_menu_layout().unwrap().fly_out.unwrap();
    let rename = fly_out.row(2).unwrap();
    left_click(&mut app, rename.x + 2, rename.y);
    assert!(app.context_menu.is_none());
    assert!(app.input_prompt.is_some());
    app.input_prompt = None;

    // Menu closes when the sidebar hides or switches to another view.
    app.open_scm_actions_menu_from_keyboard();
    draw(&mut app, 120, 40);
    assert!(scm_actions_menu_open(&app));
    app.show_tree = false;
    draw(&mut app, 120, 40);
    assert!(app.context_menu.is_none(), "the side bar hid");
    app.open_scm_actions_menu_from_keyboard();
    assert!(app.show_tree, "the keyboard brings the side bar back");
    draw(&mut app, 120, 40);
    assert!(scm_actions_menu_open(&app));
    app.sidebar_view = SidebarView::Explorer;
    draw(&mut app, 120, 40);
    assert!(app.context_menu.is_none(), "another view took the side bar");
}

/// #871 review: on short terminals, both the Source Control actions menu and
/// the Commit dropdown scroll their window to keep the keyboard's row visible
/// and hit-testable on screen.
#[test]
fn short_terminal_scrolls_actions_menu_and_commit_dropdown_to_keyboard_row() {
    let (_tmp, mut app) = scm_with_two_changes();

    app.open_scm_actions_menu_from_keyboard();
    draw(&mut app, 120, 12);
    let layout = app.scm_menu_layout().expect("the menu is drawn");
    assert!(layout.top.shown() < layout.rows.len());
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(scm_menu_cursor(&app), "Show Git Output");
    let buf = draw_buffer(&mut app, 120, 12);
    let selected = app.context_menu.as_ref().unwrap().selected;
    let row = app
        .scm_menu_layout()
        .and_then(|l| l.top.row(selected))
        .expect("the keyboard's row is drawn");
    let text: String = (row.x..row.right())
        .map(|x| buf[(x, row.y)].symbol().to_string())
        .collect();
    assert!(text.contains("Show Git Output"), "{text:?}");
    assert_eq!(
        app.scm_menu_layout()
            .and_then(|l| l.top.row_at(row.x + 2, row.y)),
        Some(selected)
    );
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    draw(&mut app, 120, 12);
    assert!(app.scm_menu_layout().and_then(|l| l.top.row(0)).is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    app.open_commit_actions_menu_from_keyboard();
    draw(&mut app, 120, 18);
    let layout = app.scm_menu_layout().expect("the dropdown is drawn");
    assert!(layout.top.shown() < layout.rows.len());
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert!(scm_menu_cursor(&app).starts_with("View Changes vs "));
    let buf = draw_buffer(&mut app, 120, 18);
    let selected = app.context_menu.as_ref().unwrap().selected;
    let row = app
        .scm_menu_layout()
        .and_then(|l| l.top.row(selected))
        .expect("the keyboard's row is drawn");
    let text: String = (row.x..row.right())
        .map(|x| buf[(x, row.y)].symbol().to_string())
        .collect();
    assert!(text.contains("View Changes vs "), "{text:?}");
}

fn commit_dropdown_open(app: &App) -> bool {
    app.context_menu
        .as_ref()
        .is_some_and(|m| m.look == MenuLook::CommitActions)
}

/// #871: Cmd+K Shift+C opens the keyed Commit dropdown from Editor or
/// non-shell panel tabs (while keeping last-command copy inside Terminal),
/// and clicking `▾`, a row, Esc, or outside behaves consistently.
#[test]
fn commit_dropdown_shortcuts_terminal_guard_and_mouse_interactions() {
    let (_tmp, mut app) = scm_with_two_changes();

    // Cmd+K Shift+C from Explorer/Editor opens keyed dropdown and Enter runs a row.
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Editor);
    press(&mut app, KeyCode::Char('k'), KeyModifiers::SUPER);
    press(&mut app, KeyCode::Char('C'), KeyModifiers::SHIFT);
    assert_eq!(app.sidebar_view, SidebarView::SourceControl);
    assert!(commit_dropdown_open(&app));
    assert!(app.context_menu.as_ref().unwrap().keyed);
    draw(&mut app, 120, 40);
    assert!(commit_dropdown_open(&app));
    assert_eq!(scm_menu_cursor(&app), "Commit & Push");
    for _ in 0..4 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(scm_menu_cursor(&app), "Checkout / Create Branch");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.context_menu.is_none());
    assert!(app.branch_picker.is_some());
    app.branch_picker = None;

    // Click on `▾` opens unkeyed, re-click closes, Esc closes, clicking row runs it.
    draw(&mut app, 120, 40);
    let caret = app.source_control.last_commit_caret_area;
    assert!(caret.width > 0);
    left_click(&mut app, caret.x, caret.y);
    assert!(commit_dropdown_open(&app));
    assert!(!app.context_menu.as_ref().unwrap().keyed);
    draw(&mut app, 120, 40);
    left_click(&mut app, caret.x, caret.y);
    assert!(app.context_menu.is_none());
    draw(&mut app, 120, 40);
    assert!(app.context_menu.is_none());
    left_click(&mut app, caret.x, caret.y);
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.context_menu.is_none());
    left_click(&mut app, caret.x, caret.y);
    draw(&mut app, 120, 40);
    let row = app.scm_menu_layout().unwrap().top.row(4).unwrap();
    left_click(&mut app, row.x + 2, row.y);
    assert!(app.context_menu.is_none());
    assert!(app.branch_picker.is_some());
    app.branch_picker = None;

    // Click outside closes the dropdown and still dispatches to the target control.
    left_click(&mut app, caret.x, caret.y);
    draw(&mut app, 120, 40);
    assert!(commit_dropdown_open(&app));
    let refresh = app.source_control.header_refresh_btn;
    assert!(refresh.width > 0);
    left_click(&mut app, refresh.x, refresh.y);
    assert!(app.context_menu.is_none());
    assert_eq!(app.status, "Refreshed Source Control");

    // In the shell terminal, Cmd+K Shift+C keeps copying last command output.
    app.focus_pane(Pane::Terminal);
    press(&mut app, KeyCode::Char('k'), KeyModifiers::SUPER);
    press(&mut app, KeyCode::Char('C'), KeyModifiers::SHIFT);
    assert!(app.context_menu.is_none());
    assert_eq!(app.status, "No finished commands yet");

    // On non-shell bottom panel tabs (e.g. Problems), Cmd+K Shift+C opens dropdown.
    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    assert!(app.focus == Pane::Terminal);
    press(&mut app, KeyCode::Char('k'), KeyModifiers::SUPER);
    press(&mut app, KeyCode::Char('C'), KeyModifiers::SHIFT);
    assert!(commit_dropdown_open(&app), "{}", app.status);
}

#[test]
fn git_feedback_leaves_changes_accessible_with_commits_expanded() {
    let (tmp, mut app) = scm_with_two_changes();
    let history = crate::git::layout_graph(crate::git::commit_graph(tmp.path(), 1));
    app.commit_graph.set_rows(vec![history[0].clone(); 30]);
    app.source_control.commit_feedback = Some(format!("pushed: {}", "long-branch-name".repeat(8)));
    assert!(app.source_control.focus_list());
    draw(&mut app, 110, 36);

    assert!(app.commit_graph.last_area.height > 2);
    let actions = app
        .source_control
        .last_row_actions
        .expect("selected change is visible");
    assert_eq!(
        app.source_control.entries[actions.entry_idx].path,
        "seed.txt"
    );
    assert_eq!(
        app.source_control
            .click_stage_action(actions.stage.x, actions.stage.y),
        Some(actions.entry_idx)
    );
    let refresh = app.source_control.header_refresh_btn;
    left_click(&mut app, refresh.x, refresh.y);
    assert!(app.source_control.commit_feedback.is_none());
}

/// #871 step 4: Source Control with `seed.txt` modified and `scratch.txt`
/// new, and `seed.txt` open in the editor with the editor focused.
fn scm_with_seed_open() -> (tempfile::TempDir, App) {
    let (tmp, mut app) = scm_with_two_changes();
    assert!(app.open_file_at_launch(&tmp.path().join("seed.txt")));
    app.focus_pane(Pane::Editor);
    (tmp, app)
}

fn staged_names(tmp: &tempfile::TempDir) -> String {
    git_stdout(tmp.path(), &["diff", "--cached", "--name-only"])
}

/// Run a *Git: … Changes* command and wait for its read of the changes to
/// land and the command to act (#871).
fn run_git_file_command(app: &mut App, command: crate::widgets::command_palette::Command) {
    app.run_command(command);
    settle_git_file_commands(app);
}

/// Drain the *Git: … Changes* commands until none is reading and none can
/// start: the queue is empty, or a discard is asking first.
fn settle_git_file_commands(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        app.drain_git_file_lookup();
        let idle = app.git_file_lookup.is_none()
            && (app.git_file_queue.is_empty() || app.pending_discard.is_some());
        if idle {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "the read lands");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// #871 step 4: Git file commands (Stage, Unstage, Discard, Open Changes) act
/// on the open editor file, report clearly when nothing applies, and act on
/// the selected row when the Source Control change list holds focus.
#[test]
fn git_file_commands_act_on_open_file_list_row_and_report_noops() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_with_seed_open();

    // Unstage on an unstaged file says why it did nothing.
    run_git_file_command(&mut app, Command::GitUnstageChanges);
    assert_eq!(app.status, "No staged changes in seed.txt");

    // Stage and Unstage act on the open file only.
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(staged_names(&tmp).trim(), "seed.txt", "{}", app.status);
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(
            |e| e.path == "seed.txt" && e.kind.section() == crate::git::ChangeSection::Staged
        )));
    run_git_file_command(&mut app, Command::GitUnstageChanges);
    assert_eq!(staged_names(&tmp).trim(), "", "{}", app.status);
    assert!(git_stdout(tmp.path(), &["status", "--porcelain"]).contains("?? scratch.txt"));

    // Discard asks first and Open Changes opens the diff.
    run_git_file_command(&mut app, Command::GitDiscardChanges);
    let pending = app.pending_discard.as_ref().expect("Discard asks first");
    assert_eq!(pending.rel_path, "seed.txt");
    app.pending_discard = None;
    run_git_file_command(&mut app, Command::GitOpenChanges);
    let diff = app
        .editor
        .diff
        .as_ref()
        .expect("Open Changes opens the diff");
    assert!(diff.right_path.ends_with("seed.txt"));

    // Clean file has nothing to stage.
    std::fs::write(tmp.path().join("clean.txt"), "same\n").unwrap();
    assert!(git_succeeds(tmp.path(), &["add", "clean.txt"]));
    assert!(git_succeeds(tmp.path(), &["commit", "-q", "-m", "clean"]));
    assert!(app.open_file_at_launch(&tmp.path().join("clean.txt")));
    app.focus_pane(Pane::Editor);
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(app.status, "No changes in clean.txt");
    assert_eq!(staged_names(&tmp).trim(), "");

    // With the change list focused, Stage acts on the selected list row.
    app.set_sidebar_view(SidebarView::SourceControl);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::List);
    let scratch = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "scratch.txt")
        .unwrap();
    app.source_control.selected_change = Some(scratch);
    app.run_command(Command::GitStageChanges);
    assert_eq!(staged_names(&tmp).trim(), "scratch.txt", "{}", app.status);
}

/// #871 (review of #2732): Git file commands read changes before Source
/// Control opens, stage deleted files from their `/dev/null` diff view, and
/// act in the repository root their read discovered even from a subdir
/// workspace before startup status arrives.
#[test]
fn git_file_commands_work_before_scm_opens_on_deleted_views_and_in_subdirs() {
    use crate::widgets::command_palette::Command;

    // Works before Source Control has ever loaded entries.
    let tmp = make_committed_repo();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a.git.status().in_repo));
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    assert!(app.open_file_at_launch(&tmp.path().join("seed.txt")));
    app.focus_pane(Pane::Editor);
    assert!(app.source_control.entries.is_empty());
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(staged_names(&tmp).trim(), "seed.txt", "{}", app.status);

    // Acts on a deleted file's `/dev/null` diff view.
    let tmp = make_committed_repo();
    std::fs::remove_file(tmp.path().join("seed.txt")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| !a
        .source_control
        .entries
        .is_empty()));
    app.set_sidebar_view(SidebarView::SourceControl);
    let row = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .expect("the deletion is listed");
    app.open_source_control_entry(row);
    let diff = app.editor.diff.as_ref().expect("the deletion's view");
    assert_eq!(diff.right_path, Path::new("/dev/null"));
    app.focus_pane(Pane::Editor);
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(
        git_stdout(tmp.path(), &["diff", "--cached", "--name-status"]).trim(),
        "D\tseed.txt",
        "{}",
        app.status
    );

    // Acts in the discovered repository root from a subdir workspace before first status.
    let tmp = make_committed_repo();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("f.txt"), b"one\n").unwrap();
    assert!(git_succeeds(tmp.path(), &["add", "sub/f.txt"]));
    assert!(git_succeeds(tmp.path(), &["commit", "-q", "-m", "sub"]));
    std::fs::write(sub.join("f.txt"), b"two\n").unwrap();
    let mut app = App::new(sub.clone()).unwrap();
    assert!(app.open_file_at_launch(&sub.join("f.txt")));
    app.focus_pane(Pane::Editor);
    assert_eq!(app.git.status().repo_root, None);
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(staged_names(&tmp).trim(), "sub/f.txt", "{}", app.status);
}

/// #871 (review of #2732): a workspace opened through a symlink names its
/// files one way and git names its root the other (macOS's `/var` is
/// `/private/var`); the commands found every file outside the repository.
#[cfg(unix)]
#[test]
fn git_file_commands_find_the_file_through_a_symlinked_folder() {
    use crate::widgets::command_palette::Command;
    let tmp = make_committed_repo();
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("through-a-link");
    std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    let mut app = App::new(link.clone()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a.git.status().in_repo));
    assert!(app.open_file_at_launch(&link.join("seed.txt")));
    app.focus_pane(Pane::Editor);
    run_git_file_command(&mut app, Command::GitStageChanges);
    assert_eq!(staged_names(&tmp).trim(), "seed.txt", "{}", app.status);
}

/// #871 (review of #2732): a command run while another is still reading the
/// changes waits its turn; it replaced the first, which never ran.
#[test]
fn git_file_commands_run_while_one_is_reading_wait_their_turn() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_with_seed_open();
    app.run_command(Command::GitStageChanges);
    assert!(
        app.git_file_lookup.is_some(),
        "Stage on seed.txt is reading"
    );
    assert!(app.open_file_at_launch(&tmp.path().join("scratch.txt")));
    app.focus_pane(Pane::Editor);
    run_git_file_command(&mut app, Command::GitStageChanges);
    let staged = staged_names(&tmp);
    assert!(
        staged.contains("seed.txt") && staged.contains("scratch.txt"),
        "both are staged: {staged:?} ({})",
        app.status
    );
}

/// #871 (review of #2732): a command waiting its turn does not run while a
/// discard is asking first. A second Discard replaced the question's file,
/// so answering yes discarded the wrong one; it now asks after the first is
/// answered.
#[test]
fn a_waiting_command_holds_while_a_discard_asks_first() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_with_seed_open();
    app.run_command(Command::GitDiscardChanges);
    assert!(app.open_file_at_launch(&tmp.path().join("scratch.txt")));
    app.focus_pane(Pane::Editor);
    run_git_file_command(&mut app, Command::GitDiscardChanges);
    let asking = |app: &App| app.pending_discard.as_ref().map(|p| p.rel_path.clone());
    assert_eq!(asking(&app).as_deref(), Some("seed.txt"));
    for _ in 0..20 {
        app.drain_git_file_lookup();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        asking(&app).as_deref(),
        Some("seed.txt"),
        "the question stays on its own file"
    );
    app.confirm_pending_discard();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        git_stdout_untrimmed(tmp.path(), &["show", "HEAD:seed.txt"]),
        "yes discarded seed.txt"
    );
    assert!(
        tmp.path().join("scratch.txt").exists(),
        "scratch.txt is kept"
    );
    settle_git_file_commands(&mut app);
    assert_eq!(asking(&app).as_deref(), Some("scratch.txt"));
}

/// #871 (review of #2732): a command whose read is in flight when a discard
/// in the change list starts asking does not land behind the question. Its
/// Discard replaced the file the question was about, so yes deleted the
/// wrong one; it now reads again once the question is answered.
#[test]
fn a_command_reading_when_a_discard_asks_reads_again_after() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_with_seed_open();
    app.run_command(Command::GitDiscardChanges);
    assert!(
        app.git_file_lookup.is_some(),
        "Discard on seed.txt is reading"
    );
    let scratch = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "scratch.txt")
        .expect("scratch.txt is listed");
    app.request_discard_source_control_entry(scratch);
    let asking = |app: &App| app.pending_discard.as_ref().map(|p| p.rel_path.clone());
    for _ in 0..20 {
        app.drain_git_file_lookup();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        asking(&app).as_deref(),
        Some("scratch.txt"),
        "the question stays on its own file"
    );
    app.confirm_pending_discard();
    assert!(
        !tmp.path().join("scratch.txt").exists(),
        "yes discarded scratch.txt"
    );
    assert_ne!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        git_stdout_untrimmed(tmp.path(), &["show", "HEAD:seed.txt"]),
        "seed.txt is untouched"
    );
    settle_git_file_commands(&mut app);
    assert_eq!(asking(&app).as_deref(), Some("seed.txt"));
}

/// #871 (review of #2732): a command run while an earlier one waits its
/// turn joins the back of the line. Run between a discard's answer and the
/// next tick, Unstage started ahead of the Stage set aside for the question,
/// and the Stage then staged the whole file.
#[test]
fn a_command_run_while_one_waits_goes_behind_it() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_with_seed_open();
    app.run_command(Command::GitStageChanges);
    let scratch = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "scratch.txt")
        .expect("scratch.txt is listed");
    app.request_discard_source_control_entry(scratch);
    app.drain_git_file_lookup();
    assert!(app.git_file_lookup.is_none(), "Stage is set aside");
    assert_eq!(app.git_file_queue.len(), 1);
    app.cancel_pending_discard();
    app.run_command(Command::GitUnstageChanges);
    settle_git_file_commands(&mut app);
    assert_eq!(app.status, "Unstaged seed.txt");
    assert_eq!(
        staged_names(&tmp).trim(),
        "",
        "Stage ran first, then Unstage"
    );
}

/// #871 step 5: a repository with `n` commits and a clean tree, Source
/// Control showing its COMMITS loaded and drawn at 120x40.
fn scm_with_history(n: usize) -> (tempfile::TempDir, App) {
    let tmp = make_committed_repo();
    for i in 1..n {
        std::fs::write(tmp.path().join("seed.txt"), format!("change {i}\n")).unwrap();
        assert!(git_succeeds(
            tmp.path(),
            &["commit", "-q", "-am", &format!("change {i}")]
        ));
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .status
        .in_repo));
    app.set_sidebar_view(SidebarView::SourceControl);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !(app.commit_graph.is_loaded() && app.commit_graph.last_row() + 1 == n) {
        app.sync_explorer_panels();
        assert!(std::time::Instant::now() < deadline, "COMMITS loads");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    draw(&mut app, 120, 40);
    (tmp, app)
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(key(code, mods)).unwrap();
}

/// #871 step 5: Tab/Shift+Tab cycle message box <-> change list <-> COMMITS
/// (hiding the message caret while COMMITS has focus), `r` types in the box
/// and refreshes from the lists, list keys `s`/`u`/`d` stage/unstage/confirm-
/// discard the selected row, and arrows + Enter open the selected change's diff.
#[test]
fn scm_keyboard_tab_stops_refresh_and_list_keys() {
    use crate::git::ChangeKind;
    let (tmp, mut app) = scm_with_two_changes();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !app.commit_graph.is_loaded() {
        app.sync_explorer_panels();
        assert!(std::time::Instant::now() < deadline, "COMMITS loads");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    draw(&mut app, 120, 40);
    let at = |app: &App| match app.source_control.keys {
        KeyStop::Message => "message",
        KeyStop::List => "list",
        KeyStop::Commits => "commits",
        KeyStop::Repositories => "repositories",
        KeyStop::Card => "card",
    };
    assert_eq!(at(&app), "message");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(at(&app), "list");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(at(&app), "commits");
    assert!(
        app.commit_graph.selected_commit().is_some(),
        "a commit is picked"
    );
    draw(&mut app, 120, 40);
    assert_eq!(app.source_control.cursor_screen_pos(true), None);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(at(&app), "message");
    draw(&mut app, 120, 40);
    assert!(app.source_control.cursor_screen_pos(true).is_some());
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(at(&app), "commits");
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(at(&app), "list");
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(at(&app), "message");

    // `r` types in the message box and refreshes from the list and COMMITS.
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
    assert_eq!(app.source_control.message, "r");
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    app.status.clear();
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
    assert_eq!(app.status, "Refreshed Source Control");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    app.status.clear();
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
    assert_eq!(app.status, "Refreshed Source Control");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(at(&app), "message");

    // List keys s/u/d act on the selected row without typing into the message box.
    app.source_control.selected_change = None;
    for code in [KeyCode::Tab, KeyCode::Down, KeyCode::Char('s')] {
        press(&mut app, code, KeyModifiers::NONE);
    }
    assert!(wait_for_changes(&mut app, |a| {
        scm_kind_of(a, "scratch.txt") == Some(ChangeKind::StagedAdded)
    }));
    assert_eq!(scm_kind_of(&app, "seed.txt"), Some(ChangeKind::Modified));
    press(&mut app, KeyCode::Char('u'), KeyModifiers::NONE);
    assert!(wait_for_changes(&mut app, |a| {
        scm_kind_of(a, "scratch.txt") == Some(ChangeKind::Untracked)
    }));
    press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
    let pending = app.pending_discard.as_ref().expect("d asks first");
    assert_eq!(pending.rel_path, "scratch.txt");
    assert!(tmp.path().join("scratch.txt").exists());
    assert!(app.source_control.message.is_empty(), "no key was typed");
    app.cancel_pending_discard();

    // Down from the message box steps into the list and Enter opens the diff.
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(at(&app), "message");
    app.source_control.selected_change = None;
    for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Enter] {
        press(&mut app, code, KeyModifiers::NONE);
    }
    let diff = app.editor.diff.as_ref().expect("Enter opens a diff");
    assert!(
        diff.right_path.ends_with("seed.txt"),
        "{:?}",
        diff.right_path
    );
    assert!(app.focus == Pane::Editor);
}

/// #871 step 5: on a clean repo Tab skips the empty change list straight to
/// COMMITS, arrows/Home/End/PageUp/Enter/Left/Right navigate and toggle it,
/// clicking a commit row gives COMMITS focus there, and clicking the message
/// input returns focus to the box.
#[test]
fn commits_keyboard_navigation_click_focus_and_empty_list_tab() {
    let (_tmp, mut app) = scm_with_history(40);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::Commits);

    let summary = |app: &App| app.commit_graph.selected_commit().unwrap().summary.clone();
    assert_eq!(summary(&app), "change 39", "the newest commit first");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(summary(&app), "change 38");
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(summary(&app), "init");
    let buf = draw_buffer(&mut app, 120, 40);
    let area = app.commit_graph.last_area;
    let drawn: String = (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_string())
        .collect();
    assert!(
        drawn.contains("init"),
        "End scrolls oldest commit on screen"
    );
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert_ne!(summary(&app), "init");
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(summary(&app), "change 39");
    let short = app
        .commit_graph
        .selected_commit()
        .unwrap()
        .short_hash
        .clone();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.status, format!("Loading commit {short}\u{2026}"));
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert!(app.commit_graph.collapsed);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        summary(&app),
        "change 39",
        "collapsed section does not move"
    );
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert!(!app.commit_graph.collapsed);

    // Click a visible commit row to give COMMITS keys there, then click message box.
    draw(&mut app, 120, 40);
    let row_y = (0..40)
        .find(|&y| {
            app.commit_graph
                .commit_at(y)
                .is_some_and(|c| c.summary == "change 37")
        })
        .expect("change 37 is drawn");
    let x = app.commit_graph.last_area.x + 4;
    left_click(&mut app, x, row_y);
    assert_eq!(app.source_control.keys, KeyStop::Commits);
    assert_eq!(summary(&app), "change 37");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(summary(&app), "change 36");
    draw(&mut app, 120, 40);
    let input = app.source_control.last_input_area;
    left_click(&mut app, input.x + 1, input.y);
    assert_eq!(app.source_control.keys, KeyStop::Message);
}

/// #871 (review of #2733): Tab to COMMITS before its history has loaded
/// picks the newest commit once it lands, so Enter opens it; nothing stayed
/// picked until an arrow was pressed.
#[test]
fn commits_given_the_keys_while_loading_pick_the_newest_once_loaded() {
    let tmp = make_committed_repo();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .status
        .in_repo));
    app.set_sidebar_view(SidebarView::SourceControl);
    assert!(!app.commit_graph.is_loaded(), "COMMITS is still loading");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::Commits);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !app.commit_graph.is_loaded() {
        app.sync_explorer_panels();
        assert!(std::time::Instant::now() < deadline, "COMMITS loads");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        app.commit_graph
            .selected_commit()
            .map(|c| c.summary.as_str()),
        Some("init")
    );
}

/// #871: a partly staged file has a row in Staged and one in Changes; `s`
/// on the Staged row and `u` on the Changes row leave both halves where
/// they are, as the mouse's row actions do, instead of `git add` or `git
/// reset` on the whole file.
#[test]
fn list_keys_keep_a_partly_staged_files_halves_apart() {
    use crate::git::ChangeSection;
    let tmp = make_committed_repo();
    let git = |args: &[&str]| git_succeeds(tmp.path(), args);
    std::fs::write(tmp.path().join("seed.txt"), b"staged\n").unwrap();
    assert!(git(&["add", "seed.txt"]));
    std::fs::write(tmp.path().join("seed.txt"), b"staged\nunstaged\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| a.source_control.entries.len() >= 2);
    app.set_sidebar_view(SidebarView::SourceControl);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    let row = |app: &App, section| {
        let entries = &app.source_control.entries;
        entries.iter().position(|e| e.kind.section() == section)
    };
    app.source_control.selected_change = row(&app, ChangeSection::Staged);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(!git(&["diff", "--quiet"]), "s staged the unstaged half");
    app.source_control.selected_change = row(&app, ChangeSection::Changes);
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !git(&["diff", "--cached", "--quiet"]),
        "u unstaged the staged half"
    );
}

/// #871: the Commit button's and menus' actions are on the palette, so
/// they need no click: Git: Checkout to… opens the branch picker, Git:
/// Stash asks for a name, and Git: Commit commits the message.
#[test]
fn git_checkout_stash_and_commit_run_from_the_palette() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_ready_to_commit();
    let run = |app: &mut App, id: &str| app.run_command(Command::from_id(id).unwrap());
    run(&mut app, "git_checkout_to");
    assert_eq!(app.branch_purpose, crate::app::BranchPurpose::Checkout);
    assert!(
        app.branch_picker.take().is_some(),
        "the branch picker opens"
    );
    run(&mut app, "git_stash");
    assert!(
        app.input_prompt.take().is_some(),
        "the stash name prompt opens"
    );
    app.source_control.message = String::from("from the palette");
    run(&mut app, "git_commit");
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_subject(tmp.path()), "from the palette");
}

/// #1438: Commit with an unsaved tab refuses empty messages before asking,
/// opens and renders the UNSAVED CHANGES prompt without committing, cancels
/// cleanly on Esc, and commits the on-disk text while keeping the tab dirty
/// on Commit Anyway (`c`).
#[test]
fn unsaved_commit_prompt_refuses_empty_renders_cancels_and_commits_anyway() {
    let (tmp, mut app) = scm_with_unsaved_tab();
    let head = git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]);

    // Empty message is refused before asking about unsaved tabs.
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Empty commit message")
    );

    // Non-empty message opens the prompt and holds the commit.
    app.source_control.message = "bump seed".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    let pending = app.pending_unsaved_scm.as_ref().expect("the prompt opens");
    assert_eq!(pending.op, ScmWrite::Commit);
    assert_eq!(pending.files, vec![tmp.path().join("seed.txt")]);
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]),
        head,
        "no commit yet"
    );
    let rendered = draw_screen(&mut app, 120, 40);
    assert!(rendered.contains("UNSAVED CHANGES"), "{rendered}");
    assert!(rendered.contains("Save All & Commit"), "{rendered}");
    assert!(rendered.contains("seed.txt"), "{rendered}");

    // Esc closes the prompt with no commit and preserves the message and dirty edit.
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]),
        head
    );
    assert!(app.editor.dirty);
    assert_eq!(app.source_control.message, "bump seed");

    // Commit Anyway (`c`) commits disk text and leaves the tab unsaved.
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["show", "HEAD:seed.txt"]),
        "changed\n"
    );
    assert!(app.editor.dirty, "Commit Anyway saves nothing");
}

/// #1438: an unsaved tab outside the repository does not hold the commit, and
/// an open unsaved-commit prompt refuses to commit if Source Control moved to
/// another repository before the choice is made.
#[test]
fn unsaved_commit_prompt_ignores_outside_tabs_and_guards_repo_switch() {
    let (tmp, mut app) = scm_ready_to_commit();
    let elsewhere = tempfile::tempdir().unwrap();
    let other = elsewhere.path().join("scratch.txt");
    std::fs::write(&other, "scratch\n").unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.editor.insert_str("more ");
    assert!(app.editor.dirty);
    app.source_control.message = "bump seed".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none(), "no prompt");
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["show", "HEAD:seed.txt"]),
        "changed\n"
    );
    assert_eq!(last_commit_message(tmp.path()), "bump seed\n\n");

    let (tmp, mut app) = scm_with_unsaved_tab();
    let head = git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]);
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let other_repo = tempfile::tempdir().unwrap();
    app.pending_unsaved_scm
        .as_mut()
        .expect("the prompt opens")
        .root = other_repo.path().to_path_buf();
    press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]),
        head
    );
    assert!(
        app.status.contains("moved to another repository"),
        "{}",
        app.status
    );
}

fn stash_names(root: &std::path::Path) -> String {
    git_stdout_untrimmed(root, &["stash", "list", "--format=%gs"])
}

/// #1581: Stash prompts for a name (Esc cancels, blank yields git's `WIP on`,
/// non-empty commit box seeds the first line, and Stash Include Untracked
/// takes untracked files with a typed name).
#[test]
fn stash_create_prompts_seeded_name_untracked_blank_wip_and_esc() {
    let (tmp, mut app) = scm_ready_to_commit();
    app.source_control.message.clear();
    app.stash_source_control();
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.input_prompt.is_none(), "Esc closes the prompt");
    assert_eq!(stash_names(tmp.path()), "", "Esc stashes nothing");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        "changed\n"
    );

    // Blank submission creates a default `WIP on` stash.
    app.stash_source_control();
    app.submit_input_prompt();
    let names = stash_names(tmp.path());
    assert!(names.starts_with("WIP on main: "), "{names}");

    // Seeded from commit box first line.
    std::fs::write(tmp.path().join("seed.txt"), b"changed again\n").unwrap();
    app.source_control.message = "retry tweak\n\nlonger body".to_string();
    app.stash_source_control();
    let prompt = app.input_prompt.as_ref().expect("the name prompt opens");
    assert_eq!(
        prompt.purpose,
        crate::widgets::input_prompt::InputPurpose::StashMessage {
            kind: crate::git::StashKind::Tracked
        }
    );
    assert_eq!(prompt.value, "retry tweak");
    app.submit_input_prompt();
    assert!(app.input_prompt.is_none());
    assert!(
        stash_names(tmp.path()).starts_with("On main: retry tweak\n"),
        "{}",
        stash_names(tmp.path())
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        "seed\n"
    );

    // Include Untracked asks too, and takes a typed name.
    std::fs::write(tmp.path().join("new.txt"), b"fresh\n").unwrap();
    app.source_control.message.clear();
    app.stash_include_untracked_source_control();
    assert_eq!(
        app.input_prompt
            .as_ref()
            .expect("the -u prompt opens")
            .value,
        "",
        "an empty commit box seeds nothing"
    );
    append_and_submit_prompt(&mut app, "spike");
    assert!(
        stash_names(tmp.path()).starts_with("On main: spike\nOn main: retry tweak\n"),
        "{}",
        stash_names(tmp.path())
    );
    assert!(!tmp.path().join("new.txt").exists(), "-u took the new file");
}

/// #1581: View Stash says when there are no stashes, otherwise lists each
/// stash with age and files and opens its patch without applying or dropping.
#[test]
fn view_stash_lists_files_opens_patch_and_handles_empty() {
    use crate::widgets::command_palette::Command;
    let (tmp, mut app) = scm_ready_to_commit();
    app.run_command(Command::GitViewStash);
    assert!(app.list_picker.is_none());
    assert_eq!(app.status, "No stashes to choose");
    assert!(app.git_view_job.is_none());

    std::fs::write(tmp.path().join("seed.txt"), b"retries = 5\n").unwrap();
    git_ok(tmp.path(), &["stash", "push", "-m", "retries"]);
    std::fs::write(tmp.path().join("other.txt"), b"x\n").unwrap();
    git_ok(tmp.path(), &["stash", "push", "-u", "-m", "other"]);
    app.run_command(Command::GitViewStash);
    let picker = app.list_picker.as_ref().expect("the picker opens");
    assert_eq!(picker.title, "View Stash");
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert!(
        labels[0].starts_with("stash@{0}: On main: other \u{b7} ")
            && labels[0].ends_with(" \u{b7} other.txt"),
        "{labels:?}"
    );
    assert!(labels[1].ends_with(" \u{b7} seed.txt"), "{labels:?}");
    app.list_picker.as_mut().unwrap().select_next();
    app.confirm_list_picker();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the stash patch",
        || {
            app.drain_git_view();
            app.git_view_job.is_none()
        },
    );
    assert_eq!(app.status, "Opened stash@{1}");
    assert_eq!(app.editor.path.as_deref(), Some(Path::new("stash@{1}")));
    let body = app.editor.lines.join("\n");
    assert!(body.contains("+retries = 5"), "{body}");
    assert_eq!(
        stash_names(tmp.path()).lines().count(),
        2,
        "nothing dropped"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        "seed\n",
        "nothing applied"
    );
}

/// #1128 fixture: a repository with two stashes, `stash@{0}: quick
/// experiment` and `stash@{1}: WIP payment retries`, and the Drop Stash
/// picker open on the second.
fn drop_stash_picker_1128() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_ok(tmp.path(), args);
    git_init(tmp.path());
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(tmp.path().join("billing.py"), "v1\n").unwrap();
    git(&["add", "billing.py"]);
    git(&["commit", "-qm", "billing"]);
    std::fs::write(tmp.path().join("billing.py"), "half-finished refactor\n").unwrap();
    git(&["stash", "push", "-q", "-m", "WIP payment retries"]);
    std::fs::write(tmp.path().join("billing.py"), "v2\n").unwrap();
    git(&["stash", "push", "-q", "-m", "quick experiment"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_stash_picker(crate::widgets::list_picker::ListPurpose::StashDrop);
    app.list_picker.as_mut().unwrap().select_next();
    (tmp, app)
}

fn stash_messages_1128(root: &Path) -> Vec<String> {
    crate::git::list_stashes(root)
        .unwrap()
        .into_iter()
        .map(|s| s.message)
        .collect()
}

/// #1128: Drop Stash asks before deleting (ignoring Enter and modified
/// Ctrl+Shift+Y), cancels on N or Esc keeping all stashes, and drops on
/// Shift+Y.
#[test]
fn drop_stash_confirms_ignores_enter_and_modified_y_and_cancels_on_n_or_esc() {
    let (tmp, mut app) = drop_stash_picker_1128();
    app.confirm_list_picker();
    assert_eq!(stash_messages_1128(tmp.path()).len(), 2);
    let screen = draw_screen(&mut app, 160, 40);
    assert!(screen.contains("DROP STASH?"), "{screen}");
    assert!(screen.contains("WIP payment retries"), "{screen}");

    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(stash_messages_1128(tmp.path()).len(), 2, "Enter keeps it");
    press(
        &mut app,
        KeyCode::Char('Y'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(
        stash_messages_1128(tmp.path()).len(),
        2,
        "Ctrl+Shift+Y kept it"
    );
    assert!(draw_screen(&mut app, 160, 40).contains("DROP STASH?"));

    // N and Esc both cancel and keep every stash.
    for answer in [KeyCode::Char('n'), KeyCode::Esc] {
        press(&mut app, answer, KeyModifiers::NONE);
        assert_eq!(stash_messages_1128(tmp.path()).len(), 2, "{answer:?}");
        assert_eq!(app.status, "Kept the stash");
        assert!(!draw_screen(&mut app, 160, 40).contains("DROP STASH?"));
        app.open_stash_picker(crate::widgets::list_picker::ListPurpose::StashDrop);
        app.list_picker.as_mut().unwrap().select_next();
        app.confirm_list_picker();
    }

    press(&mut app, KeyCode::Char('Y'), KeyModifiers::SHIFT);
    let left = stash_messages_1128(tmp.path());
    assert_eq!(left.len(), 1, "Shift+Y answers: {left:?}");
    assert!(left[0].contains("quick experiment"), "{left:?}");
    assert!(app.status.starts_with("Dropped stash"), "{}", app.status);
    assert!(!draw_screen(&mut app, 160, 40).contains("DROP STASH?"));
}

/// #1128: Drop Stash still drops the originally named stash if another stash
/// is pushed while the prompt is open, and refuses cleanly if the named stash
/// was already dropped elsewhere.
#[test]
fn drop_stash_tracks_named_stash_when_list_shifts_or_disappears() {
    let (tmp, mut app) = drop_stash_picker_1128();
    app.confirm_list_picker();
    std::fs::write(tmp.path().join("billing.py"), "v3\n").unwrap();
    git_ok(
        tmp.path(),
        &["stash", "push", "-q", "-m", "pushed meanwhile"],
    );
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    let left = stash_messages_1128(tmp.path());
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(
        left.iter().all(|m| !m.contains("WIP payment retries")),
        "the named stash went: {left:?}"
    );
    assert!(
        left.iter().any(|m| m.contains("quick experiment")),
        "the one now at its old index stayed: {left:?}"
    );
    assert!(app.status.starts_with("Dropped stash"), "{}", app.status);

    // Arm on `quick experiment` (now stash@{1}), drop it externally, then answer y.
    app.open_stash_picker(crate::widgets::list_picker::ListPurpose::StashDrop);
    app.list_picker.as_mut().unwrap().select_next();
    app.confirm_list_picker();
    git_ok(tmp.path(), &["stash", "drop", "-q", "stash@{1}"]);
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    let left = stash_messages_1128(tmp.path());
    assert_eq!(left.len(), 1, "nothing else dropped: {left:?}");
    assert!(left[0].contains("pushed meanwhile"), "{left:?}");
    assert!(
        app.status.contains("no longer in the stash list"),
        "{}",
        app.status
    );
}

/// #1334: focused commit box exposes a visible caret that tracks typed chars,
/// Home/End and Ctrl+Home/Ctrl+End navigate line vs whole message, Shift/Alt+
/// Enter insert newlines without committing, pasted multi-line bodies stay
/// intact, and plain Enter or Cmd+Enter commits locally.
#[test]
fn commit_box_editing_multiline_home_end_caret_and_commit_keys() {
    let (tmp, mut app) = scm_ready_to_commit();
    assert!(app.source_control.status.in_repo);

    // Visible caret tracks typed characters inside the rendered input box.
    draw(&mut app, 80, 30);
    for c in "fix".chars() {
        app.handle_source_control_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    draw(&mut app, 80, 30);
    assert!(app.cursor_should_be_visible());
    let (cx, cy) = app
        .source_control
        .cursor_screen_pos(true)
        .expect("focused SC panel exposes a caret cell");
    let r = app.source_control.last_input_area;
    assert!(cx >= r.x + 2 && cx < r.x + r.width - 1 && cy == r.y + 1);
    assert_eq!(cx, r.x + 2 + 3);
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;

    // Home/End work on the caret's line; Ctrl+Home/Ctrl+End on the whole message.
    app.handle_paste("Add rounding\n\nRounds to cents.\nFixes 42");
    let sc_key = |app: &mut App, code: KeyCode, mods: KeyModifiers| {
        app.handle_source_control_key(key(code, mods));
    };
    sc_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    sc_key(&mut app, KeyCode::Home, KeyModifiers::NONE);
    sc_key(&mut app, KeyCode::Char('['), KeyModifiers::NONE);
    sc_key(&mut app, KeyCode::End, KeyModifiers::NONE);
    sc_key(&mut app, KeyCode::Char(']'), KeyModifiers::NONE);
    assert_eq!(
        app.source_control.message,
        "Add rounding\n\n[Rounds to cents.]\nFixes 42"
    );
    sc_key(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    sc_key(&mut app, KeyCode::Char('>'), KeyModifiers::NONE);
    sc_key(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    sc_key(&mut app, KeyCode::Char('.'), KeyModifiers::NONE);
    assert_eq!(
        app.source_control.message,
        ">Add rounding\n\n[Rounds to cents.]\nFixes 42."
    );
    app.source_control.message.clear();
    app.source_control.message_cursor = 0;

    // Shift+Enter and Alt+Enter add newlines without committing; plain Enter commits.
    for (idx, modifier) in [KeyModifiers::SHIFT, KeyModifiers::ALT]
        .into_iter()
        .enumerate()
    {
        std::fs::write(tmp.path().join("seed.txt"), format!("step {idx}\n")).unwrap();
        let prev = last_commit_message(tmp.path());
        let subj = format!("subj {idx}");
        for c in subj.chars() {
            sc_key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        sc_key(&mut app, KeyCode::Enter, modifier);
        sc_key(&mut app, KeyCode::Enter, modifier);
        for c in "body".chars() {
            sc_key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(
            app.source_control.message,
            format!("{subj}\n\nbody"),
            "{modifier:?}"
        );
        assert_eq!(
            last_commit_message(tmp.path()),
            prev,
            "{modifier:?} must not commit"
        );
        sc_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait_for_git_net(&mut app);
        assert_eq!(
            last_commit_message(tmp.path()),
            format!("{subj}\n\nbody\n\n")
        );
    }

    // Pasted multi-line CRLF message commits with its body intact.
    std::fs::write(tmp.path().join("seed.txt"), b"pasted\n").unwrap();
    app.handle_paste("Fix rounding\r\n\r\nTotals were floats\r\nFixes #42");
    sc_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_for_git_net(&mut app);
    assert_eq!(
        last_commit_message(tmp.path()),
        "Fix rounding\n\nTotals were floats\nFixes #42\n\n"
    );

    // Plain Enter commits a one-line message and clears the box.
    std::fs::write(tmp.path().join("seed.txt"), b"one-line\n").unwrap();
    for c in "one line".chars() {
        sc_key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    sc_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_message(tmp.path()), "one line\n\n");
    assert_eq!(app.source_control.message, "");

    // Cmd+Enter falls back to a plain local commit without pushing.
    std::fs::write(tmp.path().join("seed.txt"), b"cmd-enter\n").unwrap();
    app.source_control.message = "fix: plain cmd-enter".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    sc_key(&mut app, KeyCode::Enter, KeyModifiers::SUPER);
    wait_for_git_net(&mut app);
    let log_out = git_stdout_untrimmed(tmp.path(), &["log", "--oneline"]);
    assert!(log_out.contains("fix: plain cmd-enter"), "{log_out:?}");
}

/// #1336: finishing a conflicted `git revert` from Source Control commits
/// git's whole message, "This reverts commit <sha>." included, as
/// `git revert --continue` would.
#[test]
fn finishing_a_conflicted_revert_commits_gits_whole_message() {
    let tmp = make_committed_repo();
    let root = tmp.path();
    let git = |args: &[&str]| git_succeeds(root, args);
    std::fs::write(root.join("seed.txt"), b"rate = 2\n").unwrap();
    git(&["commit", "-qam", "Raise rate", "-m", "Body explaining why."]);
    let reverted = git_stdout(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("seed.txt"), b"rate = 3\n").unwrap();
    git(&["commit", "-qam", "Raise rate again"]);
    assert!(
        !git(&["revert", "--no-edit", "HEAD~1"]),
        "staging: the revert stops on a conflict"
    );
    std::fs::write(root.join("seed.txt"), b"rate = 1\n").unwrap();
    git(&["add", "seed.txt"]);
    let mut app = App::new(root.to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| !a.source_control.message.is_empty());
    app.set_sidebar_view(SidebarView::SourceControl);
    let expected = format!("Revert \"Raise rate\"\n\nThis reverts commit {reverted}.");
    assert_eq!(app.source_control.message, expected);
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    assert_eq!(last_commit_message(root), format!("{expected}\n\n"));
}

/// #858: refused commits report the reason on one line as an error, clean
/// commits report git's first line while logging the diffstat, and Ctrl+Enter
/// commits and pushes to the remote.
#[test]
fn ctrl_enter_commits_and_pushes_and_commit_feedback_is_one_line() {
    let (tmp, remote) = repo_with_bare_origin();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);

    // Refused commit (nothing to commit) names the reason on one line.
    app.source_control.message = "fix: nothing here".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    let feedback = app
        .source_control
        .commit_feedback
        .clone()
        .unwrap_or_default();
    let shown = crate::git::headline(&feedback);
    assert!(shown.contains("nothing to commit"), "{shown:?}");
    assert!(!app.status.contains('\n'), "{:?}", app.status);
    assert!(app.status.contains("nothing to commit"), "{:?}", app.status);

    // Clean commit reports git's first line and logs the diffstat.
    std::fs::write(tmp.path().join("seed.txt"), b"changed\n").unwrap();
    app.source_control.message = "fix: one line".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    let feedback = app
        .source_control
        .commit_feedback
        .clone()
        .unwrap_or_default();
    assert!(
        feedback.starts_with("[main ") && feedback.ends_with("] fix: one line"),
        "{feedback:?}"
    );
    assert_eq!(app.status, format!("Committed: {feedback}"));
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("1 file changed"), "{logged:?}");

    // Ctrl+Enter commits and pushes to origin.
    std::fs::write(tmp.path().join("seed.txt"), b"changed twice\n").unwrap();
    app.source_control.message = "fix: bump seed".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::CONTROL));
    wait_for_git_net(&mut app);
    let log_out = git_stdout_untrimmed(remote.path(), &["log", "--oneline"]);
    assert!(
        log_out.lines().count() >= 3 && log_out.contains("fix: bump seed"),
        "Ctrl+Enter must commit and push: {log_out:?}"
    );
}

#[test]
fn saving_records_a_local_history_snapshot_that_diffs_and_restores() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    std::fs::write(&f, "v1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);

    // Type and save: the save hook records a snapshot of the on-disk bytes
    // (off-thread, so poll for it).
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    app.save();
    let saved = std::fs::read_to_string(&f).unwrap();
    let snaps = wait_for_snapshots(&app.history_root, &f);
    assert_eq!(snaps.len(), 1, "a save must record one snapshot");
    assert_eq!(
        std::fs::read_to_string(&snaps[0].file).unwrap(),
        saved,
        "the snapshot holds exactly what hit the disk"
    );

    // Clicking the snapshot row opens a diff of snapshot vs working file and
    // arms restore.
    let hash = format!("local:{}", snaps[0].millis);
    app.open_timeline_diff(f.clone(), hash);
    assert!(
        app.editor.diff.is_some(),
        "a local snapshot row opens a diff view"
    );
    assert!(app.history_restore.is_some(), "restore is armed");

    // Corrupt the file, then restore the snapshot back over it.
    std::fs::write(&f, "clobbered\n").unwrap();
    app.restore_history_snapshot();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        saved,
        "restore writes the snapshot contents back to disk"
    );
}

/// Restoring a snapshot preserves any overwritten version (even a recent
/// snapshot inside the merge window or an unsnapshotted external write), and
/// a failed snapshot click disarms any previously armed restore.
#[test]
fn snapshot_restore_preserves_overwritten_versions_and_disarms_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.rs");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    let now = super::now_millis();
    crate::history::record_in(&app.history_root, &f, b"v1\n", now - 60_000).unwrap();
    crate::history::record_in(&app.history_root, &f, b"v2\n", now - 1_000).unwrap();
    std::fs::write(&f, "v3 by an agent\n").unwrap();
    app.history_restore = Some((f.clone(), now - 60_000, b"v1\n".to_vec()));
    app.restore_history_snapshot();
    assert_eq!(std::fs::read(&f).unwrap(), b"v1\n");
    let held: Vec<Vec<u8>> = crate::history::entries_in(&app.history_root, &f)
        .iter()
        .map(|s| std::fs::read(&s.file).unwrap())
        .collect();
    assert!(held.contains(&b"v2\n".to_vec()), "{held:?}");
    assert!(held.contains(&b"v3 by an agent\n".to_vec()), "{held:?}");

    // A failed click on a pruned snapshot disarms any previously armed restore.
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "a-disk\n").unwrap();
    std::fs::write(&b, "b-disk\n").unwrap();
    crate::history::record_in(&app.history_root, &a, b"a-old\n", 1000).unwrap();
    app.editor.open(&a).unwrap();
    app.open_timeline_diff(a.clone(), "local:1000".into());
    assert!(app.history_restore.is_some());
    app.open_timeline_diff(b, "local:999".into());
    assert_eq!(app.status, "Snapshot no longer available");
    assert!(app.history_restore.is_none());
    app.restore_history_snapshot();
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "a-disk\n",
        "stale restore must not clobber a.txt"
    );
}

/// #349 review: restoring a snapshot with provenance seats carries those seats
/// onto the reverted buffer and its newly recorded snapshot (without losing the
/// overwritten version inside the merge window), whereas restoring a snapshot
/// without a sidecar clears provenance so every line returns to unknown.
#[test]
fn restoring_a_snapshot_carries_or_clears_provenance_seats() {
    use crate::provenance::Seat;
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    let (v1, v2) = (b"one\ntwo\n".as_slice(), b"one\ntwo\nthree\n".as_slice());
    let mut seats_v1 = crate::provenance::Provenance::new();
    seats_v1.record(0..1, Seat::Navigator);
    let mut seats_v2 = crate::provenance::Provenance::new();
    seats_v2.record(2..3, Seat::Agent(String::from("pane 2")));
    let recent = now_millis() - 100;
    crate::history::record_with_seats_in(hist.path(), &f, v1, 1_000, &seats_v1).unwrap();
    crate::history::record_with_seats_in(hist.path(), &f, v2, recent, &seats_v2).unwrap();
    std::fs::write(&f, v2).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_provenance();
    assert_eq!(app.editor.provenance, seats_v2);

    app.open_timeline_diff(f.clone(), String::from("local:1000"));
    assert!(app.history_restore.is_some());
    // Its seats are the ones it had when shown, whatever is there by now.
    let shown = crate::history::snapshot_file_in(hist.path(), &f, 1_000).unwrap();
    std::fs::remove_file(shown.with_extension("seats")).unwrap();
    app.editor.open(&f).unwrap();
    app.restore_history_snapshot();
    assert_eq!(std::fs::read(&f).unwrap(), v1);
    assert_eq!(app.editor.provenance, seats_v1);

    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the restore's snapshot",
        || {
            crate::history::entries_in(hist.path(), &f)
                .first()
                .is_some_and(|newest| newest.millis > recent)
        },
    );
    let snaps = crate::history::entries_in(hist.path(), &f);
    assert_eq!(
        snaps.len(),
        3,
        "v1 restored, v2 kept, v1 original: {snaps:?}"
    );
    assert_eq!(std::fs::read(&snaps[0].file).unwrap(), v1);
    assert_eq!(std::fs::read(&snaps[1].file).unwrap(), v2);
    wait_for_seats(hist.path(), &f, snaps[0].millis);
    assert_eq!(
        crate::history::seats_for(hist.path(), &f, snaps[0].millis),
        Some(seats_v1.clone())
    );
    let mut again = App::new(tmp.path().to_path_buf()).unwrap();
    again.history_root = hist.path().to_path_buf();
    again.editor.open(&f).unwrap();
    again.sync_provenance();
    assert_eq!(again.editor.provenance, seats_v1);

    // A snapshot recorded without seats clears provenance back to unknown.
    let g = tmp.path().join("plain.txt");
    let mut seats_g2 = crate::provenance::Provenance::new();
    seats_g2.record(1..2, Seat::Navigator);
    crate::history::record_in(hist.path(), &g, b"one\n", 1_000).unwrap();
    crate::history::record_with_seats_in(
        hist.path(),
        &g,
        b"one\ntwo\n",
        now_millis() - 100,
        &seats_g2,
    )
    .unwrap();
    std::fs::write(&g, b"one\ntwo\n").unwrap();
    app.editor.open(&g).unwrap();
    app.sync_provenance();
    assert_eq!(app.editor.provenance, seats_g2);
    app.open_timeline_diff(g.clone(), String::from("local:1000"));
    app.editor.open(&g).unwrap();
    app.restore_history_snapshot();
    assert_eq!(std::fs::read(&g).unwrap(), b"one\n");
    assert_eq!(
        app.editor.provenance.attributed(),
        0,
        "a snapshot without seats restores every line unknown: {:?}",
        app.editor.provenance
    );
}

/// #1973: the default branch the commit menu names is resolved off the UI
/// thread. The drain that learns the folder is a repository only asks; the
/// name is filed by a later drain, once the resolver's `git` runs answer.
#[test]
fn the_default_branch_is_resolved_off_the_ui_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().canonicalize().unwrap();
    let git = |args: &[&str]| git_ok(&p, args);
    git(&["init", "-q", "-b", "trunk"]);
    git(&["config", "user.email", "a@b"]);
    git(&["config", "user.name", "a"]);
    std::fs::write(p.join("app.py"), "x = 1\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    let mut app = App::new(p.clone()).unwrap();
    let mut asked = false;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "the git status that asks for the default branch",
        || {
            app.drain_git_responses();
            asked = app.default_branch_ask.is_some();
            asked || app.default_branch_label.is_some()
        },
    );
    assert!(asked, "the default branch was resolved on the UI thread");
    assert!(app.default_branch_label.is_none());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "the default branch to be filed",
        || {
            app.drain_git_responses();
            app.default_branch_label.is_some()
        },
    );
    assert_eq!(app.default_branch_label.as_deref(), Some("trunk"));
}

/// #1444: View Changes vs main on a branch behind a moved main shows the
/// branch's own work and names the merge base it starts from.
#[test]
fn view_changes_vs_default_branch_starts_from_the_merge_base() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().canonicalize().unwrap();
    let git = |args: &[&str]| git_ok(&p, args);
    git_init_with_identity(&p);
    std::fs::write(p.join("app.py"), "def a():\n    return 1\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    let base = git(&["rev-parse", "--short=7", "HEAD"]);
    git(&["checkout", "-qb", "feature"]);
    std::fs::write(p.join("feature.py"), "def feature():\n    return 2\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "add feature"]);
    git(&["checkout", "-q", "main"]);
    std::fs::write(p.join("teammate.py"), "def teammate():\n    return 3\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "teammate work"]);
    git(&["checkout", "-q", "feature"]);
    let mut app = App::new(p.clone()).unwrap();
    app.view_default_branch_diff_source_control();
    assert_eq!(app.status, "Showing changes since this branch left main");
    assert_eq!(
        app.editor.path.as_deref(),
        Some(std::path::Path::new(&format!(
            "git diff {base} (merge base with main)"
        )))
    );
    let diff = app.editor.diff.as_ref().expect("a diff tab opened");
    let text = format!("{:?}", diff);
    assert!(
        text.contains("feature"),
        "the branch's own file is in the view"
    );
    assert!(
        !text.contains("teammate"),
        "main's later work is not: {text}"
    );
}

#[test]
fn repositories_overview_lists_every_folder_and_a_pin_overrides_the_follow() {
    // #161: with several folders open, the panel shows a REPOSITORIES
    // overview and a clicked row pins the panel until focus crosses
    // folders again.
    let tmp = tempfile::tempdir().unwrap();
    let mk_repo = |name: &str, branch: &str| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        for args in [
            vec!["init", "-q", "-b", branch],
            vec!["config", "user.email", "a@b"],
            vec!["config", "user.name", "a"],
        ] {
            git_ok(&dir, &args);
        }
        std::fs::write(dir.join("f.txt"), "x\n").unwrap();
        dir
    };
    let a = mk_repo("repa", "main");
    let b = mk_repo("repb", "trunk");

    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    let b_canon = b.canonicalize().unwrap();

    // Both workers report their repos; the per-frame sync builds the rows.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let _ = app.drain_git_responses();
        app.sync_focus_flags();
        let rows = &app.source_control.repositories;
        if rows.len() == 2
            && rows.iter().any(|r| r.branch.as_deref() == Some("main"))
            && rows.iter().any(|r| r.branch.as_deref() == Some("trunk"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "overview rows never filled: {:?}",
            rows
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.source_control
            .repositories
            .iter()
            .all(|r| r.changes >= 1),
        "EVERY repository's untracked file shows in its change count: {:?}",
        app.source_control.repositories
    );

    // Anchor the focus in folder A first, then pin B: the pin wins for
    // as long as the focus stays inside A (further A files included).
    //
    // Compare against the root in the form the workspace holds it, not a
    // canonicalised one: `App::new` stores the primary root verbatim, and
    // on macOS a tempdir arrives as `/var/…` for a `/private/var/…`
    // directory. The app is self-consistent — the follow root derives from
    // the same workspace roots — so canonicalising only this side compares
    // two spellings of one path and fails everywhere `/var` is a symlink.
    let a_root = app
        .roots
        .iter()
        .find(|r| r.ends_with("repa"))
        .expect("folder A is in the workspace")
        .to_path_buf();
    app.editor.open_pinned(&a.join("f.txt")).unwrap();
    let _ = app.drain_git_responses();
    assert_eq!(app.active_scm_root, a_root);
    app.scm_pin = Some(b_canon.clone());
    let _ = app.drain_git_responses();
    assert_eq!(
        app.active_scm_root, b_canon,
        "the pin wins while focus stays put"
    );

    // CROSSING folders with the focus releases the pin: land in B (the
    // follow now agrees with the pinned repo), then back to A — the
    // panel follows again.
    app.editor.open_pinned(&b_canon.join("f.txt")).unwrap();
    let _ = app.drain_git_responses();
    assert!(
        app.scm_pin.is_none(),
        "the cross-folder focus released the pin"
    );
    app.editor.open_pinned(&a.join("f.txt")).unwrap();
    let _ = app.drain_git_responses();
    assert_eq!(
        app.active_scm_root, a_root,
        "after release the panel follows the focus again"
    );
}

#[test]
fn clicking_a_commit_graph_row_opens_the_commit_patch_tab() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "one\n").unwrap();
    let git = |args: &[&str]| git_succeeds(tmp.path(), args);
    git_init(tmp.path());
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first commit"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // The arming step of #103: render the DEFAULT Explorer sidebar once so
    // its bottom sections (OPEN EDITORS / TIMELINE / DEPENDENCIES) record
    // their hit rects — real sessions always do this before the user ever
    // reaches Source Control. Stale copies of those rects must not shadow
    // the COMMITS strip that paints in the same rows afterwards.
    {
        let backend = ratatui::backend::TestBackend::new(140, 44);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render(f)).unwrap();
    }
    app.set_sidebar_view(SidebarView::SourceControl);
    // Let the git worker deliver status + graph, then render so every
    // sidebar rect (including the COMMITS strip) records its hit area.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut graph_rect = Rect::default();
    let mut row = 0u16;
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        let _ = app.drain_git_responses();
        let _ = app.sync_explorer_panels();
        let backend = ratatui::backend::TestBackend::new(140, 44);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        graph_rect = app.commit_graph.last_area;
        // Border row, then the section header, then the first commit row.
        row = graph_rect.y + 2;
        if graph_rect.height > 1 && app.commit_graph.commit_at(row).is_some() {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        ready,
        "precondition: the COMMITS graph must render with a clickable row; rect {graph_rect:?}, \
         inflight {:?}, probes {:?}",
        app.graph_fetch.is_some(),
        (40u16..44)
            .map(|y| app.commit_graph.commit_at(y).map(|c| c.short_hash.clone()))
            .collect::<Vec<_>>()
    );
    let col = graph_rect.x + 6;
    let short = app
        .commit_graph
        .commit_at(row)
        .map(|c| c.short_hash.clone())
        .expect("precondition established a commit at the click row");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    // The patch is read off the UI thread.
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the commit patch",
        || {
            app.drain_git_view();
            app.git_view_job.is_none()
        },
    );
    assert!(
        app.status.contains("Opened commit"),
        "clicking a commit row must open its patch tab; status: {:?}",
        app.status
    );
    assert_eq!(
        app.editor.path.as_deref(),
        Some(Path::new(&format!("commit {short}"))),
        "the active tab must be the clicked commit's patch"
    );
    // The diff viewer, which colours added and removed lines (#3264).
    let diff = app.editor.diff.as_ref().expect("a diff, not plain text");
    let body = diff.right_lines.join("\n");
    assert!(
        body.contains("first commit") && body.contains("diff --git"),
        "the patch tab must carry the commit message and its diff"
    );
    assert!(
        diff.rows
            .iter()
            .any(|r| matches!(r, crate::diff::DiffRow::Added { .. })),
        "the commit's added lines are marked as added"
    );
}

/// The issue's repo (#1556), open on `f.py` with its blame in: line 2 was
/// raised to `b = 20` by a commit whose message has a body, and line 3,
/// `c = 3`, is not committed. The caret is on line 2.
fn blamed_line_app() -> (tempfile::TempDir, App) {
    let tmp = make_committed_repo();
    let p = tmp.path();
    std::fs::write(p.join("f.py"), "a = 1\nb = 2\n").unwrap();
    assert!(git_succeeds(p, &["add", "f.py"]));
    assert!(git_succeeds(p, &["commit", "-qm", "Initial values"]));
    std::fs::write(p.join("f.py"), "a = 1\nb = 20\n").unwrap();
    let (author, message) = (
        "--author=Bo Chen <bo@example.com>",
        "Raise b to 20\n\nThe old limit overflowed.",
    );
    assert!(git_succeeds(p, &["commit", "-qa", author, "-m", message]));
    std::fs::write(p.join("f.py"), "a = 1\nb = 20\nc = 3\n").unwrap();
    let mut app = App::new(p.to_path_buf()).unwrap();
    app.editor.open(&p.join("f.py")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the file's blame",
        || {
            app.drain_blame();
            app.editor.blame_lines.is_some()
        },
    );
    (tmp, app)
}

/// #1556: Copy Commit Hash for Line copies the full hash (refusing uncommitted
/// lines), hovering inline blame displays the full commit card and tracks/hides
/// with pointer motion, and clicking the blame or running Open Commit for Line
/// opens the commit's diff for the file.
#[test]
fn inline_blame_line_commands_and_hover_card() {
    use crate::widgets::command_palette::Command;
    use crossterm::event::{MouseButton, MouseEventKind};
    let (tmp, mut app) = blamed_line_app();
    let head = git_stdout_untrimmed(tmp.path(), &["rev-parse", "HEAD"]);

    app.run_command(Command::GitCopyLineCommitHash);
    assert_eq!(crate::clipboard::last_copy().as_deref(), Some(head.trim()));
    assert_eq!(app.status, format!("Copied commit hash {}", &head[..8]));
    app.editor.cursor_row = 2;
    app.run_command(Command::GitCopyLineCommitHash);
    assert_eq!(app.status, "Line 3 has uncommitted changes");
    assert_eq!(crate::clipboard::last_copy().as_deref(), Some(head.trim()));
    app.editor.cursor_row = 1;

    let (col, row) = draw_and_find(&mut app, 120, 44, "Raise").expect("line 2's blame is painted");
    app.handle_mouse(mouse(MouseEventKind::Moved, col, row));
    app.hover_at_cell(col, row);
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the commit's card",
        || {
            app.drain_blame_hover();
            app.hover.popup.is_some()
        },
    );
    let card = app.hover.popup.as_ref().unwrap().lines.join("\n");
    assert!(card.starts_with("Bo Chen <bo@example.com>\n"), "{card}");
    assert!(
        card.contains("Raise b to 20\n\nThe old limit overflowed."),
        "{card}"
    );
    app.handle_mouse(mouse(MouseEventKind::Moved, col + 3, row));
    assert!(app.hover.popup.is_some(), "card stays along the annotation");
    app.handle_mouse(mouse(MouseEventKind::Moved, col, row - 1));
    assert!(app.hover.popup.is_none(), "and goes off it");

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the commit's diff from click",
        || {
            app.drain_git_view();
            app.git_view_job.is_none()
        },
    );
    let diff = app.editor.diff.as_ref().expect("a click opens the commit");
    assert!(diff.right_lines.iter().any(|l| l == "b = 20"));

    // Open Commit for Line from the palette also opens the line's commit diff.
    let f_tab = app
        .editor
        .find_tab_with_path(&tmp.path().join("f.py"))
        .expect("f.py tab");
    app.editor.select(f_tab);
    app.editor.cursor_row = 1;
    app.run_command(Command::GitOpenLineCommit);
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the commit's diff",
        || {
            app.drain_git_view();
            app.git_view_job.is_none()
        },
    );
    let diff = app
        .editor
        .diff
        .as_ref()
        .expect("the commit opens as a diff");
    assert!(diff.left_lines.iter().any(|l| l == "b = 2"), "{diff:?}");
    assert!(diff.right_lines.iter().any(|l| l == "b = 20"), "{diff:?}");
    assert!(app.status.starts_with("Showing f.py at "), "{}", app.status);
}

/// #1079: inserting a line at the top of a blamed file refreshes inline blame
/// both while dirty (after the edit debounce via `git blame --contents -`) and
/// immediately on save (resetting `blame_fetched`), so untouched committed
/// lines keep their annotation without switching tabs.
#[test]
fn inline_blame_refreshes_after_inserting_a_line_while_dirty_and_on_save() {
    let tmp = make_committed_repo();
    let p = tmp.path();
    let f = p.join("f.py");
    std::fs::write(&f, "alpha = 1\nbeta = 2\ngamma = 3\n").unwrap();
    assert!(git_succeeds(p, &["add", "f.py"]));
    assert!(git_succeeds(
        p,
        &[
            "commit",
            "-qm",
            "add alpha beta gamma",
            "--author=Alice <alice@example.com>",
        ]
    ));

    let mut app = App::new(p.to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "initial blame",
        || {
            app.drain_blame();
            app.editor.blame_lines.is_some()
        },
    );
    assert!(
        app.editor
            .current_line_blame_annotation()
            .is_some_and(|s| s.contains("Alice") && s.contains("add alpha beta gamma")),
        "precondition: line 1 shows Alice's blame"
    );

    // Insert a new first line without saving yet.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    for ch in "import os".chars() {
        app.editor.insert_char(ch);
    }
    app.editor.insert_newline();
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines[1], "alpha = 1");

    // Simulate debounce elapsing so live `--contents -` blame fires while dirty.
    app.editor.last_edit_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "live dirty blame",
        || {
            app.drain_blame();
            app.editor.blame_lines.as_ref().map(|b| b.len()) == Some(4)
        },
    );
    app.editor.cursor_row = 0;
    assert_eq!(
        app.editor.current_line_blame_annotation().as_deref(),
        Some("Uncommitted changes"),
        "newly inserted line shows Uncommitted changes while dirty"
    );
    app.editor.cursor_row = 1;
    assert!(
        app.editor
            .current_line_blame_annotation()
            .is_some_and(|s| s.contains("Alice") && s.contains("add alpha beta gamma")),
        "shifted committed line keeps Alice's blame while dirty: {:?}",
        app.editor.current_line_blame_annotation()
    );

    // Insert another line and immediately save (before debounce): save must
    // invalidate `blame_fetched` so `sync_blame` refreshes right away.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    for ch in "import sys".chars() {
        app.editor.insert_char(ch);
    }
    app.editor.insert_newline();
    assert_eq!(app.editor.lines.len(), 5);
    app.save();
    assert!(!app.editor.dirty);
    assert!(
        app.blame_fetched.is_none(),
        "saving the active file must invalidate blame_fetched"
    );
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "post-save blame",
        || {
            app.drain_blame();
            app.editor.blame_lines.as_ref().map(|b| b.len()) == Some(5)
        },
    );
    app.editor.cursor_row = 2;
    assert_eq!(app.editor.lines[2], "alpha = 1");
    assert!(
        app.editor
            .current_line_blame_annotation()
            .is_some_and(|s| s.contains("Alice") && s.contains("add alpha beta gamma")),
        "committed line shows Alice's blame again after save: {:?}",
        app.editor.current_line_blame_annotation()
    );
}

/// #1079: live dirty blame preserves CRLF line endings (so untouched lines in
/// a CRLF-committed file keep their commit attribution instead of turning into
/// "Uncommitted changes") and keeps at most one blame job in flight at a time.
#[test]
fn live_blame_preserves_crlf_and_coalesces_overlapping_requests() {
    let tmp = make_committed_repo();
    let p = tmp.path();
    assert!(git_succeeds(p, &["config", "core.autocrlf", "false"]));
    let f = p.join("win.txt");
    std::fs::write(&f, "line1\r\nline2\r\nline3\r\n").unwrap();
    assert!(git_succeeds(p, &["add", "win.txt"]));
    assert!(git_succeeds(
        p,
        &[
            "commit",
            "-qm",
            "crlf commit",
            "--author=Bob <bob@example.com>",
        ]
    ));

    let mut app = App::new(p.to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "initial crlf blame",
        || {
            app.drain_blame();
            app.editor.blame_lines.is_some()
        },
    );

    // Edit only line 1 without saving; untouched lines 2 & 3 must keep Bob's
    // commit attribution because CRLF endings are preserved in `--contents -`.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 5;
    app.editor.insert_char('!');
    app.editor.last_edit_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "dirty crlf blame",
        || {
            app.drain_blame();
            app.blame_in_flight.is_none()
        },
    );
    app.editor.cursor_row = 0;
    assert_eq!(
        app.editor.current_line_blame_annotation().as_deref(),
        Some("Uncommitted changes")
    );
    app.editor.cursor_row = 1;
    assert!(
        app.editor
            .current_line_blame_annotation()
            .is_some_and(|s| s.contains("Bob") && s.contains("crlf commit")),
        "untouched CRLF line 2 must keep Bob's blame: {:?}",
        app.editor.current_line_blame_annotation()
    );

    // Single-flight coalescing: while a blame job is in flight, repeated edits
    // queue a single follow-up instead of spawning overlapping git processes.
    app.blame_in_flight = Some(app.blame_gen);
    let gen_before = app.blame_gen;
    app.editor.cursor_row = 0;
    app.editor.insert_char('?');
    app.editor.last_edit_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
    app.sync_blame();
    assert_eq!(
        app.blame_gen, gen_before,
        "must not spawn overlapping blame while one is in flight"
    );
    assert!(app.blame_refetch_queued, "follow-up refresh must be queued");

    // When the in-flight job settles, `drain_blame` launches the queued refresh.
    let _ = app
        .blame_tx
        .send((gen_before, f.clone(), crate::git::Blame::default()));
    app.drain_blame();
    assert!(
        app.blame_gen > gen_before && !app.blame_refetch_queued,
        "queued refresh should start once in-flight job completes"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "coalesced follow-up blame",
        || {
            app.drain_blame();
            app.blame_in_flight.is_none()
        },
    );
}

/// #1556: a card git is still reading when another tab's blame comes up
/// under the resting pointer is the card of a commit no longer there: it
/// must not show over the new blame, whose own card shows instead.
#[test]
fn a_blame_card_for_a_commit_no_longer_under_the_pointer_is_dropped() {
    use crossterm::event::MouseEventKind;
    let (tmp, mut app) = blamed_line_app();
    let (p, g) = (tmp.path(), tmp.path().join("g.py"));
    std::fs::write(&g, "a = 1\nb = 20\n").unwrap();
    assert!(git_succeeds(p, &["add", "g.py"]));
    let author = "--author=Ann Lee <ann@example.com>";
    assert!(git_succeeds(p, &["commit", "-q", author, "-m", "Add g"]));
    let (col, row) = draw_and_find(&mut app, 120, 44, "Bo Chen").expect("f.py's blame is painted");
    app.handle_mouse(mouse(MouseEventKind::Moved, col, row));
    app.hover_at_cell(col, row);
    app.editor.open(&g).unwrap();
    app.editor.cursor_row = 1;
    app.sync_blame();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "g.py's blame",
        || {
            app.drain_blame();
            app.editor.blame_for.as_deref() == Some(g.as_path()) && app.editor.blame_lines.is_some()
        },
    );
    assert_eq!(
        draw_and_find(&mut app, 120, 44, "Ann Lee"),
        Some((col, row))
    );
    crate::test_budget::await_spawned(std::time::Duration::from_millis(500), "f.py's card", || {
        app.drain_blame_hover();
        app.blame_hover.is_none() || app.hover.popup.is_some()
    });
    assert!(
        app.hover.popup.is_none(),
        "f.py's card shows over g.py's blame"
    );
    app.hover_at_cell(col, row);
    crate::test_budget::await_spawned(std::time::Duration::from_millis(500), "g.py's card", || {
        app.drain_blame_hover();
        app.hover.popup.is_some()
    });
    let card = app.hover.popup.as_ref().unwrap().lines.join("\n");
    assert!(card.starts_with("Ann Lee <ann@example.com>\n"), "{card}");
}

/// The issue's repo (#1627): `main` has "init app" and "update readme";
/// `feature`, off "init app", has "fix crash on empty input" (appends to
/// `app.txt`) and "add feature flag". HEAD is `main`.
fn commit_actions_repo() -> tempfile::TempDir {
    let tmp = make_committed_repo();
    let p = tmp.path();
    std::fs::write(p.join("app.txt"), "a\n").unwrap();
    assert!(git_succeeds(p, &["add", "."]) && git_succeeds(p, &["commit", "-qm", "init app"]));
    assert!(git_succeeds(p, &["checkout", "-qb", "feature"]));
    std::fs::write(p.join("app.txt"), "a\nfix\n").unwrap();
    assert!(git_succeeds(
        p,
        &["commit", "-qam", "fix crash on empty input"]
    ));
    std::fs::write(p.join("f.txt"), "f\n").unwrap();
    assert!(
        git_succeeds(p, &["add", "."]) && git_succeeds(p, &["commit", "-qm", "add feature flag"])
    );
    assert!(git_succeeds(p, &["checkout", "-q", "main"]));
    std::fs::write(p.join("b.txt"), "b\n").unwrap();
    assert!(git_succeeds(p, &["add", "."]) && git_succeeds(p, &["commit", "-qm", "update readme"]));
    tmp
}

/// An app on `p` with Source Control showing and the COMMITS graph drawn
/// from the repo's real history.
fn commit_graph_app(p: &std::path::Path) -> App {
    let mut app = App::new(p.to_path_buf()).unwrap();
    app.sidebar_view = SidebarView::SourceControl;
    app.show_tree = true;
    app.source_control.status.in_repo = true;
    app.commit_graph
        .set_rows(crate::git::layout_graph(crate::git::commit_graph(p, 100)));
    draw(&mut app, 110, 44);
    app
}

/// Whether COMMITS, drawn, shows the commit whose summary is `summary`.
fn commits_show(app: &mut App, summary: &str) -> bool {
    draw(app, 110, 44);
    let area = app.commit_graph.last_area;
    (area.y..area.y + area.height).any(|y| {
        app.commit_graph
            .commit_at(y)
            .is_some_and(|c| c.summary == summary)
    })
}

/// The ref labels COMMITS, drawn, shows on the commit whose summary is
/// `summary`.
fn commit_refs(app: &mut App, summary: &str) -> Vec<String> {
    draw(app, 110, 44);
    let area = app.commit_graph.last_area;
    (area.y..area.y + area.height)
        .find_map(|y| {
            app.commit_graph
                .commit_at(y)
                .filter(|c| c.summary == summary)
                .map(|c| c.refs.clone())
        })
        .unwrap_or_default()
}

/// One pass of the main loop's file, git and Explorer steps.
fn run_git_ticks(app: &mut App) {
    app.poll_filesystem_changes();
    app.try_install_pending_init();
    app.sync_explorer_panels();
}

/// #2577: a checkout to a new branch at the same commit and a commit made
/// outside croft both reach COMMITS without touching tracked working files.
#[test]
fn outside_commit_and_checkout_reach_commits_graph() {
    let tmp = commit_actions_repo();
    let p = tmp.path();
    let mut app = App::new(p.to_path_buf()).unwrap();
    app.show_tree = true;
    app.set_sidebar_view(SidebarView::SourceControl);
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "COMMITS to label HEAD with main",
        || {
            run_git_ticks(&mut app);
            commit_refs(&mut app, "update readme")
                .iter()
                .any(|r| r == "HEAD -> main")
        },
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the first status",
        || {
            run_git_ticks(&mut app);
            app.git.status().head_oid.is_some()
        },
    );

    app.git.refresh_if_git_moved(true);
    assert!(git_succeeds(p, &["checkout", "-q", "-b", "fresh"]));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "COMMITS to label HEAD with the new branch",
        || {
            run_git_ticks(&mut app);
            std::thread::sleep(std::time::Duration::from_millis(10));
            commit_refs(&mut app, "update readme")
                .iter()
                .any(|r| r == "HEAD -> fresh")
        },
    );

    app.git.refresh_if_git_moved(true);
    assert!(git_succeeds(
        p,
        &["commit", "-q", "--allow-empty", "-m", "made outside"]
    ));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "COMMITS to show the outside commit",
        || {
            run_git_ticks(&mut app);
            std::thread::sleep(std::time::Duration::from_millis(10));
            commits_show(&mut app, "made outside")
        },
    );
}

/// Right-click the COMMITS row whose summary is `summary`.
fn right_click_commit(app: &mut App, summary: &str) {
    use crossterm::event::{MouseButton, MouseEventKind};
    let area = app.commit_graph.last_area;
    let y = (area.y..area.y + area.height)
        .find(|&y| {
            app.commit_graph
                .commit_at(y)
                .is_some_and(|c| c.summary == summary)
        })
        .unwrap_or_else(|| panic!("{summary} is drawn in COMMITS"));
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 4,
        y,
    ));
}

/// Pick `label` from the open context menu, or `label` inside the
/// submenu `sub`, and run it.
fn pick_commit_menu(app: &mut App, sub: Option<&str>, label: &str) {
    let menu = app.context_menu.take().expect("a context menu is open");
    let items = match sub {
        None => &menu.items,
        Some(sub) => menu
            .items
            .iter()
            .find_map(|e| match e {
                MenuEntry::Submenu { label: l, items } if l == sub => Some(items),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {sub} submenu")),
    };
    let action = menu_action_of(items, label)
        .unwrap_or_else(|| panic!("no {label} in {:?}", menu_labels(items)))
        .clone();
    app.dispatch_menu_action(action, menu.target_dir.clone());
}

/// #1627: right-clicking the COMMITS header opens no commit menu, while
/// right-clicking a commit row exposes all eight actions and runs Cherry-Pick,
/// Revert, Create Tag Here, Create Branch Here, and Checkout (Detached).
#[test]
fn commit_graph_context_menu_actions_branch_tag_cherry_pick_revert_and_detach() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = commit_actions_repo();
    let p = tmp.path();
    let update_readme = git_stdout(p, &["rev-parse", "HEAD"]);
    let fix_crash = git_stdout(p, &["rev-parse", "feature~1"]);
    let feat_tip = git_stdout(p, &["rev-parse", "feature"]);
    let mut app = commit_graph_app(p);

    // Header row is not a commit.
    let area = app.commit_graph.last_area;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 4,
        area.y,
    ));
    assert!(
        app.context_menu
            .as_ref()
            .is_none_or(|m| !menu_labels(&m.items).contains(&"Cherry-Pick")),
        "the header is not a commit"
    );

    // Menu labels + Cherry-Pick.
    right_click_commit(&mut app, "fix crash on empty input");
    let labels: Vec<&str> = menu_labels(&app.context_menu.as_ref().unwrap().items)
        .into_iter()
        .filter(|l| *l != "---")
        .collect();
    assert_eq!(
        labels,
        [
            "Cherry-Pick",
            "Revert",
            "Checkout (Detached)",
            "Create Branch Here...",
            "Create Tag Here...",
            "Reset Current Branch to Here",
            "Copy Commit Hash",
            "Copy Commit Message",
        ]
    );
    pick_commit_menu(&mut app, None, "Cherry-Pick");
    wait_for_git_net(&mut app);
    assert_eq!(
        git_stdout(p, &["log", "-1", "--format=%s"]),
        "fix crash on empty input"
    );
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD~1"]), update_readme);
    assert_eq!(git_stdout(p, &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(p.join("app.txt")).unwrap(),
        "a\nfix\n"
    );
    assert!(app.status.starts_with("Cherry-picked"), "{}", app.status);

    // Revert.
    right_click_commit(&mut app, "update readme");
    pick_commit_menu(&mut app, None, "Revert");
    wait_for_git_net(&mut app);
    assert_eq!(
        git_stdout(p, &["log", "-1", "--format=%s"]),
        "Revert \"update readme\""
    );
    assert!(
        git_stdout(p, &["log", "-1", "--format=%b"])
            .contains(&format!("This reverts commit {update_readme}")),
    );
    assert!(!p.join("b.txt").exists());

    // Create Tag Here leaves HEAD untouched.
    let head_before_tag = git_stdout(p, &["rev-parse", "HEAD"]);
    right_click_commit(&mut app, "add feature flag");
    pick_commit_menu(&mut app, None, "Create Tag Here...");
    append_and_submit_prompt(&mut app, "v0.1");
    wait_for_git_net(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "v0.1^{commit}"]), feat_tip);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), head_before_tag);

    // Create Branch Here points the branch at the clicked commit and checks it out.
    right_click_commit(&mut app, "fix crash on empty input");
    pick_commit_menu(&mut app, None, "Create Branch Here...");
    append_and_submit_prompt(&mut app, "hotfix");
    assert_eq!(git_stdout(p, &["rev-parse", "hotfix"]), fix_crash);
    assert_eq!(git_stdout(p, &["branch", "--show-current"]), "hotfix");

    // Checkout (Detached) moves HEAD to the clicked commit on no branch.
    right_click_commit(&mut app, "fix crash on empty input");
    pick_commit_menu(&mut app, None, "Checkout (Detached)");
    wait_for_git_net(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), fix_crash);
    assert_eq!(git_stdout(p, &["branch", "--show-current"]), "");
}

/// #1627: a cherry-pick that conflicts stops with `CHERRY_PICK_HEAD`, so
/// Git: Continue / Abort take it from there; Abort puts HEAD back.
#[test]
fn a_conflicting_cherry_pick_from_the_graph_stops_for_continue_or_abort() {
    use crate::git::RepoOp;
    let tmp = diverged_repo();
    let p = tmp.path();
    let before = git_stdout(p, &["rev-parse", "HEAD"]);
    let mut app = commit_graph_app(p);
    right_click_commit(&mut app, "feat");
    pick_commit_menu(&mut app, None, "Cherry-Pick");
    wait_for_git_net(&mut app);
    assert_eq!(crate::git::repo_operation(p), Some(RepoOp::CherryPick));
    assert!(p.join(".git/CHERRY_PICK_HEAD").exists());
    app.run_command(crate::widgets::command_palette::Command::GitAbortOperation);
    assert_eq!(crate::git::repo_operation(p), None, "{}", app.status);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), before);
}

/// #1627: Reset Current Branch to Here runs Soft and Mixed immediately,
/// requires a second ask for Hard (never carrying a warning across commits),
/// and discards dirty work on the confirming Hard ask.
#[test]
fn commit_graph_reset_soft_mixed_and_hard_double_ask() {
    let tmp = commit_actions_repo();
    let p = tmp.path();
    let head = git_stdout(p, &["rev-parse", "HEAD"]);
    let target = git_stdout(p, &["rev-parse", "main~1"]);
    let mut app = commit_graph_app(p);
    let reset = |app: &mut App, commit: &str, mode: &str| {
        right_click_commit(app, commit);
        pick_commit_menu(app, Some("Reset Current Branch to Here"), mode);
        wait_for_git_net(app);
    };

    // A warned hard reset does not carry over to another commit; mixed resets at once.
    reset(&mut app, "init app", "Hard (discard changes)");
    reset(&mut app, "init", "Hard (discard changes)");
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), head);
    reset(&mut app, "init app", "Mixed (keep changes unstaged)");
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), target);

    // Soft reset keeps the undone commit's changes staged.
    git_ok(p, &["reset", "-q", "--hard", &head]);
    reset(&mut app, "init app", "Soft (keep changes staged)");
    assert_eq!(git_stdout(p, &["rev-parse", "main"]), target);
    assert_eq!(git_stdout(p, &["diff", "--cached", "--name-only"]), "b.txt");

    // Hard reset with dirty work warns first and discards only on the second ask.
    git_ok(p, &["reset", "-q", "--hard", &head]);
    std::fs::write(p.join("app.txt"), "a\nunsaved work\n").unwrap();
    reset(&mut app, "init app", "Hard (discard changes)");
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(p.join("app.txt")).unwrap(),
        "a\nunsaved work\n"
    );
    assert!(app.status.contains("again"), "{}", app.status);
    reset(&mut app, "init app", "Hard (discard changes)");
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), target);
    assert_eq!(std::fs::read_to_string(p.join("app.txt")).unwrap(), "a\n");
}

/// #1627 negative: a warned hard reset warns afresh if working-tree edits,
/// the checked-out branch, or staged blob content (even with unchanged `MM`
/// status) change before the second ask.
#[test]
fn warned_hard_reset_re_warns_after_new_work_branch_switch_or_index_change() {
    let tmp = commit_actions_repo();
    let p = tmp.path();
    let head = git_stdout(p, &["rev-parse", "HEAD"]);
    let target = git_stdout(p, &["rev-parse", "main~1"]);
    assert!(git_succeeds(p, &["branch", "other"]));
    std::fs::write(p.join("app.txt"), "a\nfirst\n").unwrap();
    let mut app = commit_graph_app(p);
    let hard = |app: &mut App| {
        right_click_commit(app, "init app");
        pick_commit_menu(
            app,
            Some("Reset Current Branch to Here"),
            "Hard (discard changes)",
        );
        wait_for_git_net(app);
    };

    // New working-tree edits invalidate the earlier warning.
    hard(&mut app);
    std::fs::write(p.join("app.txt"), "a\nfirst\nand much newer work\n").unwrap();
    hard(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(p.join("app.txt")).unwrap(),
        "a\nfirst\nand much newer work\n"
    );
    assert!(app.status.contains("again"), "{}", app.status);

    // Switching to another branch at the same commit invalidates the warning.
    assert!(git_succeeds(p, &["switch", "-q", "other"]));
    hard(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "other"]), head);
    assert_eq!(git_stdout(p, &["rev-parse", "main"]), head);
    assert!(app.status.contains("again"), "{}", app.status);

    // Restaging different index content with identical `MM` status invalidates too.
    assert!(git_succeeds(p, &["switch", "-q", "main"]));
    std::fs::write(p.join("app.txt"), "a\nstaged\n").unwrap();
    assert!(git_succeeds(p, &["add", "app.txt"]));
    std::fs::write(p.join("app.txt"), "a\nstaged\nunstaged\n").unwrap();
    hard(&mut app);
    std::fs::write(p.join(".git/restaged"), "a\nrestaged\n").unwrap();
    let blob = git_stdout(p, &["hash-object", "-w", ".git/restaged"]);
    let status = git_stdout(p, &["status", "--porcelain"]);
    assert!(git_succeeds(
        p,
        &[
            "update-index",
            "--cacheinfo",
            &format!("100644,{blob},app.txt")
        ]
    ));
    assert_eq!(git_stdout(p, &["status", "--porcelain"]), status);
    hard(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), head);
    assert!(app.status.contains("again"), "{}", app.status);

    // With nothing changed since that fresh warning, the next ask resets.
    hard(&mut app);
    assert_eq!(git_stdout(p, &["rev-parse", "HEAD"]), target);
}

/// #1353: clicking a conflicted entry opens the merge editor on git stages,
/// Reopen as Text switches to the marker flow, Complete Merge refuses while
/// conflicts remain, and Accept All Incoming + Complete Merge stages it.
#[test]
fn merge_editor_opens_stages_reopens_as_text_accepts_incoming_and_completes() {
    let tmp = tempfile::tempdir().unwrap();
    conflicted_repo(tmp.path());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = wait_for_conflicted_entry(&mut app);
    app.open_source_control_entry(idx);
    assert_eq!(
        app.editor.path.as_deref().map(|p| p.file_name().unwrap()),
        Some(std::ffi::OsStr::new("shared.txt")),
        "the conflicted file must open"
    );
    let mv = app.editor.merge.as_ref().expect("the merge editor is up");
    assert!(!mv.from_markers, "git stages, not marker synthesis");
    assert_eq!(mv.conflicts.len(), 2, "both overlapping hunks tracked");
    assert_eq!(mv.base[1], "base-one");
    assert_eq!(mv.conflicts[0].ours, vec!["main-one".to_string()]);
    assert_eq!(mv.conflicts[0].theirs, vec!["feature-one".to_string()]);
    assert_eq!(app.editor.lines[1], "base-one");
    assert_eq!(app.editor.cursor_row, mv.conflicts[0].result_start);
    assert!(app.status.contains("2 conflicts"), "{}", app.status);

    // "Reopen as Text" reaches the unchanged in-buffer marker flow.
    app.run_command(crate::widgets::command_palette::Command::ReopenAsText);
    assert!(app.editor.merge.is_none(), "back to a plain text tab");
    assert_eq!(app.editor.conflicts().len(), 2);

    // Reopen merge editor, verify refusal while unresolved, then accept & complete.
    app.open_source_control_entry(idx);
    app.complete_merge();
    assert!(app.status.contains("unresolved"), "{}", app.status);
    let screen = draw_screen(&mut app, 140, 40);
    assert!(screen.contains("MERGE (git stages)"), "{screen}");
    assert!(
        screen.contains("\"Merge: Complete Merge\" stages the file"),
        "{screen}"
    );
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptAllIncoming);
    assert_eq!(
        app.editor
            .merge
            .as_ref()
            .map(|mv| mv.unresolved_count())
            .unwrap_or(usize::MAX),
        0
    );
    assert_eq!(
        app.editor.lines.join("\n"),
        "alpha\nfeature-one\nm1\nm2\nm3\nm4\nm5\nfeature-two\nomega"
    );

    app.complete_merge();
    assert!(
        app.status.contains("Merge complete: staged shared.txt"),
        "{}",
        app.status
    );
    let disk = std::fs::read_to_string(tmp.path().join("shared.txt")).unwrap();
    assert!(!disk.contains("<<<<<<<"));
    let out = git_stdout_untrimmed(tmp.path(), &["status", "--porcelain"]);
    let line = out
        .lines()
        .find(|l| l.contains("shared.txt"))
        .expect("shared.txt still in status");
    assert!(line.starts_with("M "), "expected M , was {line:?}");
}

/// #989: while merge conflicts remain unresolved with conflict markers on
/// disk, Stage, Stage All, Commit, and Commit All all refuse and keep the
/// file unmerged; once resolved by hand, Stage All succeeds.
#[test]
fn unresolved_merge_conflicts_refuse_staging_commit_and_commit_all() {
    let tmp = tempfile::tempdir().unwrap();
    conflicted_repo(tmp.path());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = wait_for_conflicted_entry(&mut app);

    app.stage_source_control_entry(idx);
    assert!(
        app.status
            .contains("shared.txt still has conflict markers: resolve it before staging"),
        "{}",
        app.status
    );
    app.stage_all_source_control();
    assert!(
        app.status.contains("shared.txt still has conflict markers"),
        "{}",
        app.status
    );
    assert_eq!(
        crate::git::unmerged_paths(tmp.path()),
        vec![String::from("shared.txt")]
    );

    app.source_control.message = String::from("Merge feature");
    app.commit_source_control();
    wait_for_git_net(&mut app);
    assert!(
        !git_stdout_untrimmed(tmp.path(), &["show", "HEAD:shared.txt"]).contains("<<<<<<<"),
        "the conflict markers were committed"
    );
    let feedback = app
        .source_control
        .commit_feedback
        .clone()
        .unwrap_or_default();
    assert!(feedback.contains("Resolve 1 merge conflict"), "{feedback}");
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.source_control.message, "Merge feature",
        "the message is kept"
    );

    app.commit_all_source_control();
    assert!(!git_stdout_untrimmed(tmp.path(), &["show", "HEAD:shared.txt"]).contains("<<<<<<<"));
    assert_eq!(
        crate::git::unmerged_paths(tmp.path()),
        vec![String::from("shared.txt")],
        "nothing was staged"
    );
    assert!(
        app.status.contains("Resolve 1 merge conflict"),
        "{}",
        app.status
    );

    std::fs::write(
        tmp.path().join("shared.txt"),
        "alpha\nfeature-one\nm1\nm2\nm3\nm4\nm5\nfeature-two\nomega\n",
    )
    .unwrap();
    app.stage_all_source_control();
    assert!(app.status.starts_with("Staged all"), "{}", app.status);
    assert!(crate::git::unmerged_paths(tmp.path()).is_empty());
}

/// #906: opening a partly resolved or fully hand-resolved unmerged file in
/// the merge editor preserves the user's edits and conflict states, and
/// Complete Merge stages the hand-resolved result cleanly.
#[test]
fn hand_and_partly_resolved_conflicts_preserve_edits_in_merge_editor() {
    use crate::merge_editor::ConflictState;
    let tmp = tempfile::tempdir().unwrap();
    conflicted_repo(tmp.path());
    let file = tmp.path().join("shared.txt");
    let lines: Vec<String> = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let block = crate::merge::find_conflicts(&lines)[0];
    let mut edited = lines[..block.ours_start].to_vec();
    edited.extend(["feature-one".to_string(), "# reviewed".to_string()]);
    edited.extend_from_slice(&lines[block.theirs_end + 1..]);
    std::fs::write(&file, edited.join("\n") + "\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = wait_for_conflicted_entry(&mut app);
    app.open_source_control_entry(idx);
    let mv = app.editor.merge.as_ref().expect("the merge editor is up");
    assert_eq!(mv.conflicts.len(), 1, "only the marked block is left");
    assert_eq!(mv.conflicts[0].ours, ["main-two"]);
    assert_eq!(
        app.editor.lines[..3],
        ["alpha", "feature-one", "# reviewed"]
    );

    // Fully hand-resolved file keeps its Result, infers Manual/Incoming, and completes.
    let resolved = "alpha\nboth-one\nm1\nm2\nm3\nm4\nm5\nfeature-two\nomega\n";
    std::fs::write(&file, resolved).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = wait_for_conflicted_entry(&mut app);
    app.open_source_control_entry(idx);
    let mv = app.editor.merge.as_ref().expect("the merge editor is up");
    let states: Vec<_> = mv.conflicts.iter().map(|c| c.state).collect();
    assert_eq!(states, [ConflictState::Manual, ConflictState::Incoming]);
    assert_eq!(app.editor.lines.join("\n") + "\n", resolved);
    assert!(!app.editor.dirty, "nothing in the file was replaced");
    app.complete_merge();
    assert!(app.status.contains("staged shared.txt"), "{}", app.status);
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["show", ":shared.txt"]),
        resolved
    );
}

#[test]
fn keeping_the_modified_side_of_a_modify_delete_stages_it() {
    // Negative: the side that kept the file still wins as before.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = open_modify_delete(tmp.path(), true);
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptAllCurrent);
    app.complete_merge();
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["show", ":gone.txt"]),
        "x\ny-main\n"
    );
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["ls-files", "-u", "gone.txt"]),
        ""
    );
    assert!(tmp.path().join("gone.txt").exists());
}

/// #1113: a rename reaches the on-disk file even while its Source Control diff
/// tab is open, and reopening that diff still reuses the existing diff tab.
#[test]
fn rename_reaches_file_with_open_scm_diff_and_reopen_reuses_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let main = tmp.path().join("main.ts");
    std::fs::write(&main, "greet(1);\ngreet(2);\n// todo\n").unwrap();
    for _ in 0..2 {
        app.editor
            .open_head_diff_with_text(
                PathBuf::from("main.ts (HEAD)"),
                "greet(1);\ngreet(2);\n",
                &main,
                true,
            )
            .unwrap();
    }
    assert_eq!(
        app.editor
            .editors
            .iter()
            .filter(|e| e.diff.is_some())
            .count(),
        1
    );

    let (files, occurrences) = app.apply_rename_edits(&greet_to_welcome(&main)).unwrap();
    assert_eq!((files, occurrences), (1, 2));
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        "welcome(1);\nwelcome(2);\n// todo\n"
    );
}

/// #371: the scrubber's keys move through history, and anything else keeps
/// its normal meaning.
///
/// The consumed/not-consumed split is the point. A scrubber that swallowed
/// every key would be a mode, and the user would lose their editor to a
/// gesture they meant as a glance.
#[test]
fn the_scrubber_consumes_its_own_keys_and_no_others() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let fake = |h: &str, sum: &str| crate::git::GraphCommit {
        hash: String::from(h),
        short_hash: String::from(&h[..7]),
        parents: Vec::new(),
        refs: Vec::new(),
        summary: String::from(sum),
        author: String::from("t"),
        age_secs: 0,
    };
    app.scrub.scrubber = Some(crate::scrubber::Scrubber::new(vec![
        fake("aaaaaaa1", "newest"),
        fake("bbbbbbb2", "older"),
    ]));

    // Left steps back and lands on HEAD, not past it.
    assert!(app.handle_scrubber_key(KeyCode::Left));
    assert_eq!(
        app.scrub.scrubber.as_ref().unwrap().position(),
        crate::scrubber::Position::At(0)
    );
    assert!(app.status.contains("aaaaaaa"), "status: {}", app.status);
    assert!(
        app.status.contains("newest"),
        "the summary helps: {}",
        app.status
    );

    // Home returns to the working tree from anywhere.
    assert!(app.handle_scrubber_key(KeyCode::Left));
    assert!(app.handle_scrubber_key(KeyCode::Home));
    assert_eq!(
        app.scrub.scrubber.as_ref().unwrap().position(),
        crate::scrubber::Position::Working
    );

    // A key the scrubber does not use is NOT consumed, so it still means
    // whatever it meant before.
    assert!(
        !app.handle_scrubber_key(KeyCode::Char('x')),
        "an unrelated key must pass through"
    );
    assert!(
        app.scrub.scrubber.is_some(),
        "and must not close the scrubber"
    );

    // Esc closes, and the live buffer is simply what is there — the
    // scrubber never replaced it, so closing cannot lose unsaved work.
    assert!(app.handle_scrubber_key(KeyCode::Esc));
    assert!(app.scrub.scrubber.is_none());
    // With no scrubber open, its keys are not consumed either.
    assert!(!app.handle_scrubber_key(KeyCode::Left));
}

#[test]
fn a_staged_view_reruns_when_a_status_refresh_lands_unchanged() {
    // Replacing an already-staged file's bytes leaves porcelain status
    // identical ("M  seed.txt" before and after), so a "status changed"
    // gate would never re-run the staged view. The completed refresh is the
    // signal, and it flows through the real worker drain here.
    let (tmp, f) = repo_with_seed("alpha\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    // Let the worker's first status land so later ones can compare equal.
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the git worker's first status",
        || {
            app.try_install_pending_init();
            app.git.status().in_repo
        },
    );
    std::fs::write(&f, "alpha\nbeta\n").unwrap();
    git_ok(&root, &["add", "seed.txt"]);
    let raw = crate::git::diff_staged(&root).unwrap();
    app.editor
        .open_git_diff_side_by_side(std::path::Path::new("git diff --staged"), &raw)
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::GitCommand {
        root: root.clone(),
        kind: crate::widgets::diff::GitDiffKind::Staged,
    });
    assert!(
        app.editor
            .diff
            .as_ref()
            .unwrap()
            .right_lines
            .iter()
            .any(|l| l == "beta")
    );

    // Same porcelain status, different index bytes.
    std::fs::write(&f, "alpha\ngamma\n").unwrap();
    git_ok(&root, &["add", "seed.txt"]);
    app.active_git_bypass_debounce();
    app.refresh_git_status_debounced();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the staged view to show the re-staged bytes",
        || {
            app.try_install_pending_init();
            app.editor
                .diff
                .as_ref()
                .is_some_and(|d| d.right_lines.iter().any(|l| l == "gamma"))
        },
    );
}

#[test]
fn a_rebuild_that_changes_the_rows_drops_the_hunk_anchor() {
    // `nav_anchor` is the one input to `action_row`, which S/U/R read. Over
    // rebuilt rows the remembered index names whatever now sits there, so
    // the anchor is dropped and the actions fall back to the viewport, as
    // after a manual scroll.
    let (tmp, f) = repo_with_seed("a\nb\nc\nd\ne\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    std::fs::write(&f, "a\nB\nc\nd\nE\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "a\nb\nc\nd\ne\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: root.clone(),
        rel: String::from("seed.txt"),
    });
    app.jump_diff_change(true);
    assert!(
        app.editor.diff.as_ref().unwrap().nav_anchor.is_some(),
        "precondition: a jump anchored a hunk"
    );
    // A new hunk ABOVE the anchored one shifts every row under the index.
    rewrite_later(&f, "A\nB\nc\nd\nE\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    assert_eq!(
        app.editor.diff.as_ref().unwrap().nav_anchor,
        None,
        "the anchor does not survive rows it no longer describes"
    );
}

/// A staged pipe a LIVE croft holds survives the sweep at any age (#362),
/// while pipes from exited holders and unclaimed staged files age out and
/// files croft did not stage are never deleted.
#[test]
fn the_staging_sweep_spares_a_pipe_a_live_croft_still_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let staged = tmp.path().join("view-stdin");
    std::fs::create_dir_all(&staged).unwrap();

    // A live pid that is NOT this process, so `holder == process::id()` in
    // production cannot be what spares it and the liveness probe has to run.
    let mut peer = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let live = peer.id();
    let dead = {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    };

    let held_live = staged.join(format!("held-{live}-stdin-999999-0.csv"));
    let held_dead = staged.join(format!("held-{dead}-stdin-999999-1.csv"));
    let unclaimed = staged.join("stdin-999999-2.csv");
    let stranger = staged.join("notes.txt");
    for p in [&held_live, &held_dead, &unclaimed, &stranger] {
        std::fs::write(p, b"a,b\n1,2\n").unwrap();
    }
    let old = std::time::SystemTime::now() - (STAGED_STDIN_RETENTION * 2);
    for p in [&held_live, &held_dead, &unclaimed, &stranger] {
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    crate::app::sweep_dead_view_sockets(tmp.path());
    let live_survived = held_live.exists();
    let _ = peer.kill();
    let _ = peer.wait();

    assert!(
        live_survived,
        "a pipe held by a running croft must survive the sweep at any age"
    );
    assert!(
        !held_dead.exists(),
        "a pipe whose holder has exited, and which has aged out, is litter"
    );
    assert!(
        !unclaimed.exists(),
        "an unclaimed staged file still ages out"
    );
    assert!(
        stranger.exists(),
        "a file croft did not stage is not croft's to delete"
    );

    // Direct sweep_staged_stdin preserves non-staged files while removing ours.
    let ours = staged.join("stdin-999999-0.txt");
    std::fs::write(&ours, b"croft's").unwrap();
    let f = std::fs::File::options().write(true).open(&ours).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    crate::app::sweep_staged_stdin(tmp.path());
    assert!(stranger.exists(), "stranger survives direct sweep");
    assert!(!ours.exists(), "aged staged file is swept");
}

// ---- Interactive rebase in croft (#620) ----

const REBASE_PLAN: &str = "pick aaa111 c2\npick bbb222 c3\npick ccc333 c4\n\n# Rebase 805d070..ccc333 onto 805d070 (3 commands)\n#\n";

/// #620: interactive rebase todo keys rewrite actions, advance past comments
/// and blanks, refuse squash/fixup on the first non-dropped commit, stay
/// within the commit block on extra presses, ignore blank lines, and type
/// normally on comment lines.
#[test]
fn rebase_todo_action_keys_navigation_and_first_commit_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "git-rebase-todo", REBASE_PLAN);

    // First commit refuses squash and fixup, but accepts other actions.
    type_keys(&mut app, "s");
    assert_eq!(app.editor.lines[0], "pick aaa111 c2");
    assert_eq!(app.editor.cursor_row, 0);
    assert!(
        app.status.contains("Can't squash the first commit"),
        "{}",
        app.status
    );
    type_keys(&mut app, "f");
    assert_eq!(app.editor.lines[0], "pick aaa111 c2");
    assert!(app.status.contains("Can't fixup"), "{}", app.status);
    type_keys(&mut app, "e");
    assert_eq!(app.editor.lines[0], "edit aaa111 c2");
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(app.status, crate::rebase_todo::HINT);

    // Extra action keys clamp on the last commit; blank lines ignore actions.
    type_keys(&mut app, "sss");
    assert_eq!(
        &app.editor.lines[..4],
        &["edit aaa111 c2", "squash bbb222 c3", "squash ccc333 c4", ""]
    );
    assert_eq!(app.editor.cursor_row, 2);
    app.editor.cursor_row = 3;
    type_keys(&mut app, "psd");
    assert_eq!(app.editor.lines[3], "", "the blank line stays blank");
    assert_eq!(app.editor.cursor_row, 3);

    // Squash below only dropped commits is refused too.
    let mut app = app_with_open_file(tmp.path(), "git-rebase-todo", REBASE_PLAN);
    type_keys(&mut app, "ds");
    assert_eq!(app.editor.lines[0], "drop aaa111 c2");
    assert_eq!(app.editor.lines[1], "pick bbb222 c3");
    assert!(app.status.contains("Can't squash"), "{}", app.status);

    // Caret skips comments/blanks to the next commit; comments type normally.
    let mut app = app_with_open_file(
        tmp.path(),
        "git-rebase-todo",
        "pick aaa111 c2\n# keep this one\n\npick bbb222 c3\n",
    );
    type_keys(&mut app, "r");
    assert_eq!(app.editor.lines[0], "reword aaa111 c2");
    assert_eq!(app.editor.cursor_row, 3, "past the comment and the blank");
    type_keys(&mut app, "f");
    assert_eq!(app.editor.lines[3], "fixup bbb222 c3");
    assert_eq!(app.editor.cursor_row, 3, "stays on the last commit");
    app.editor.cursor_row = 1;
    type_keys(&mut app, "d");
    assert_eq!(
        app.editor.lines[1], "d# keep this one",
        "a comment line types normally"
    );
}

/// #620: rebase todo shortcut keys type normally in ordinary files, and the
/// sequence-editor command quotes binary paths containing spaces.
#[test]
fn rebase_keys_type_normally_outside_todo_and_sequence_editor_quotes_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "pick aaa111 first\n");
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "spick aaa111 first");
    assert_eq!(
        crate::widgets::terminal::sequence_editor_command(std::path::Path::new(
            "/opt/my croft/croft"
        )),
        "'/opt/my croft/croft' edit --wait --sequence-editor"
    );
}

/// Wait for the history scrubber's finished view of where it stands to
/// replace the plain stand-in (#371); the builder runs on its own thread.
fn settle_scrub_view(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !matches!(app.scrub.view_key, Some((_, true))) {
        assert!(
            std::time::Instant::now() < deadline,
            "the scrubber's view was never built"
        );
        app.drain_scrub_views();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// #371: scrubbing steps across commits showing each commit's text and git
/// marks, immediately reuses cached finished views on return, renders the
/// historical view in place of the live buffer, and clears state on Home/Esc.
#[test]
fn scrubbing_steps_through_history_reuses_views_and_renders_git_marks() {
    let repo = scrub_repo();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open(&repo.path().join("a.txt")).unwrap();
    app.scrub_history();

    assert!(app.handle_scrubber_key(KeyCode::Left), "to HEAD");
    settle_scrub_view(&mut app);
    let view = app.scrub.view.as_mut().expect("a historical view at HEAD");
    assert_eq!(view.lines, vec!["v1", "v2", "v3"]);
    assert_eq!(
        view.git_mark_at(2),
        Some(crate::widgets::editor::GitMark::Added { staged: false })
    );
    assert_eq!(view.git_mark_at(1), None, "unchanged in that commit");

    assert!(app.handle_scrubber_key(KeyCode::Left), "one older");
    settle_scrub_view(&mut app);
    let view = app.scrub.view.as_mut().unwrap();
    assert_eq!(view.lines, vec!["v1", "v2"]);
    assert_eq!(
        view.git_mark_at(1),
        Some(crate::widgets::editor::GitMark::Added { staged: false })
    );

    // Stepping back to HEAD reuses its finished view immediately.
    assert!(app.handle_scrubber_key(KeyCode::Right), "back to HEAD");
    assert!(
        matches!(app.scrub.view_key, Some((_, true))),
        "HEAD's finished view was kept"
    );
    assert_eq!(
        app.scrub.view.as_ref().unwrap().lines,
        vec!["v1", "v2", "v3"]
    );

    // Step all the way to the root commit and verify it paints over the live buffer.
    assert!(app.handle_scrubber_key(KeyCode::Left));
    assert!(app.handle_scrubber_key(KeyCode::Left), "the root commit");
    settle_scrub_view(&mut app);
    let view = app.scrub.view.as_mut().unwrap();
    assert_eq!(view.lines, vec!["v1"]);
    assert_eq!(
        view.git_mark_at(0),
        Some(crate::widgets::editor::GitMark::Added { staged: false }),
        "a root commit adds every line"
    );
    let screen = draw_screen(&mut app, 120, 30);
    assert!(
        screen.contains("▎v1") && !screen.contains("▎v2"),
        "only the root commit's text shows:\n{screen}"
    );

    // Home drops the view; Esc drops the kept ones with the builder.
    assert!(app.handle_scrubber_key(KeyCode::Home));
    assert!(app.scrub.view.is_none() && app.scrub.view_key.is_none());
    assert!(app.handle_scrubber_key(KeyCode::Esc));
    assert!(app.scrub.views.is_empty() && app.scrub.builder.is_none());
}

/// The repo from #1304: `old.py` gets v1 and v2, is renamed to `new.py`, an
/// unrelated commit lands, then `new.py` gets v3. Returns the repo and the
/// text after each version.
fn renamed_file_repo() -> (tempfile::TempDir, [&'static str; 3]) {
    let tmp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_ok(tmp.path(), args);
    let texts = [
        "def v1():\n    pass\n",
        "def v1():\n    pass\n\ndef v2():\n    pass\n",
        "def v1():\n    pass\n\ndef v2():\n    pass\n\ndef v3():\n    pass\n",
    ];
    git_init_with_identity(tmp.path());
    std::fs::write(tmp.path().join("old.py"), texts[0]).unwrap();
    git(&["add", "old.py"]);
    git(&["commit", "-q", "-m", "v1 in old.py"]);
    std::fs::write(tmp.path().join("old.py"), texts[1]).unwrap();
    git(&["commit", "-q", "-am", "v2"]);
    git(&["mv", "old.py", "new.py"]);
    git(&["commit", "-q", "-m", "rename"]);
    std::fs::write(tmp.path().join("notes.txt"), "unrelated\n").unwrap();
    git(&["add", "notes.txt"]);
    git(&["commit", "-q", "-m", "unrelated"]);
    std::fs::write(tmp.path().join("new.py"), texts[2]).unwrap();
    git(&["commit", "-q", "-am", "v3"]);
    (tmp, texts)
}

fn lines_of(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

/// #1304: scrubbing follows a renamed file back past the rename, marks only
/// real line edits, displays the pre-rename filename in the scrub bar, and
/// still reports newly created files as non-existent before their birth.
#[test]
fn scrubbing_follows_renames_names_old_path_and_marks_unborn_files() {
    let (repo, texts) = renamed_file_repo();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open(&repo.path().join("new.py")).unwrap();
    app.scrub_history();
    fn step(app: &mut App) -> &mut crate::widgets::editor::Editor {
        assert!(app.handle_scrubber_key(KeyCode::Left));
        settle_scrub_view(app);
        app.scrub.view.as_mut().unwrap()
    }
    let bar = |app: &mut App| {
        let buf = draw_buffer(app, 120, 30);
        let y = app.scrub.slider.y;
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };

    assert_eq!(step(&mut app).lines, lines_of(texts[2]), "v3");
    assert_eq!(step(&mut app).lines, lines_of(texts[1]), "unrelated");
    let view = step(&mut app);
    assert_eq!(view.lines, lines_of(texts[1]), "rename");
    for row in 0..view.lines.len() {
        assert_eq!(
            view.git_mark_at(row),
            None,
            "the rename changed no line, so row {row} has no mark"
        );
    }
    let at_rename = bar(&mut app);
    assert!(!at_rename.contains("old.py"), "{at_rename}");

    let view = step(&mut app);
    assert_eq!(view.lines, lines_of(texts[1]), "v2 shows old.py's text");
    assert_eq!(
        view.git_mark_at(4),
        Some(crate::widgets::editor::GitMark::Added { staged: false }),
        "v2's own change is marked against v1 in old.py"
    );
    assert_eq!(view.git_mark_at(0), None);
    let at_v2 = bar(&mut app);
    assert!(at_v2.contains("2/5 \u{b7} old.py"), "{at_v2}");
    assert_eq!(step(&mut app).lines, lines_of(texts[0]), "v1 in old.py");
    assert!(app.handle_scrubber_key(KeyCode::Esc));

    // Negative: a file created later does not invent pre-creation history.
    app.editor.open(&repo.path().join("notes.txt")).unwrap();
    app.scrub_history();
    for _ in 0..3 {
        assert!(app.handle_scrubber_key(KeyCode::Left));
    }
    settle_scrub_view(&mut app);
    let view = app.scrub.view.as_ref().unwrap();
    assert_eq!(view.lines.len(), 1, "{:?}", view.lines);
    assert!(
        view.lines[0].starts_with("(notes.txt did not exist at "),
        "{:?}",
        view.lines
    );
}

/// #371: typing while scrubbing does not touch the hidden unsaved buffer,
/// switching to another file while scrubbing shows that file at the scrubbed
/// commit, and Esc restores the live buffer with its unsaved edits painted.
#[test]
fn scrubber_protects_unsaved_edits_and_follows_tab_switches() {
    let repo = scrub_repo();
    std::fs::write(repo.path().join("new.txt"), "fresh\n").unwrap();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&repo.path().join("a.txt")).unwrap();
    app.editor.lines.push(String::from("UNSAVED LIVE EDIT"));
    app.editor.dirty = true;
    let live = app.editor.lines.clone();

    app.scrub_history();
    assert!(app.handle_scrubber_key(KeyCode::Left), "to HEAD");
    assert_eq!(
        app.scrub.view.as_ref().unwrap().lines,
        vec!["v1", "v2", "v3"]
    );
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, live, "the live buffer took no keystroke");
    assert!(app.status.contains("history"), "{}", app.status);

    // Switching tabs while scrubbing renders the new file at the scrubbed commit.
    app.editor
        .open_pinned(&repo.path().join("new.txt"))
        .unwrap();
    draw(&mut app, 120, 30);
    let view = app.scrub.view.as_ref().expect("still scrubbing");
    assert!(
        view.lines[0].contains("new.txt did not exist"),
        "{:?}",
        view.lines
    );

    // Returning to a.txt and closing the scrubber restores the unsaved live view.
    let live_tab = app
        .editor
        .find_tab_with_path(&repo.path().join("a.txt"))
        .expect("a.txt tab");
    app.editor.select(live_tab);
    app.handle_scrubber_key(KeyCode::Esc);
    assert!(app.scrub.view.is_none(), "the historical view is gone");
    assert_eq!(app.editor.lines, live);
    assert!(app.editor.dirty, "dirty state untouched");
    assert!(
        draw_screen(&mut app, 120, 30).contains("UNSAVED LIVE EDIT"),
        "the live buffer is painted again"
    );
}

#[test]
fn a_missing_file_from_a_known_repository_downloads_once_its_host_is_trusted() {
    // #577: the run's versionControlProvenance names the repository and
    // commit; nothing is fetched until the user trusts the host.
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("remote.sarif");
        std::fs::write(
            &log,
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"ci"}},
              "versionControlProvenance":[{"repositoryUri":"https://github.com/o/r","revisionId":"c0ffee"}],
              "results":[{"message":{"text":"m"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"src/gone.rs"},"region":{"startLine":2,"startColumn":3}}}]}]}]}"#,
        )
        .unwrap();
        fn fake(url: &str) -> Result<Vec<u8>, String> {
            assert_eq!(
                url,
                "https://raw.githubusercontent.com/o/r/c0ffee/src/gone.rs"
            );
            Ok(b"one\n  two\nthree\n".to_vec())
        }
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.sarif_fetch = fake;
        app.editor.open_preview(&log).unwrap();
        app.editor.sarif.as_mut().unwrap().selected = 1;
        app.open_selected_sarif_result();
        match app.input_prompt.as_ref().map(|p| &p.purpose) {
            Some(crate::widgets::input_prompt::InputPurpose::SarifTrustHost { host, .. }) => {
                assert_eq!(host, "github.com")
            }
            other => panic!("a trust prompt, not {other:?}: {}", app.status),
        }
        assert!(app.sarif_download.is_none(), "nothing fetched before trust");
        // Enter on the empty field trusts the host and downloads.
        app.submit_input_prompt();
        assert!(crate::sarif::resolve::trusted_hosts().contains(&"github.com".to_string()));
        let rx_wait = std::time::Instant::now();
        while app.sarif_download.is_some() && rx_wait.elapsed().as_secs() < 10 {
            app.poll_sarif_download();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let opened = app.editor.path.clone().expect("the download opened");
        assert!(opened.starts_with(croft_cache_dir()), "{opened:?}");
        assert_eq!(opened.file_name().unwrap(), "gone.rs");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));

        // Now trusted: the next open downloads without asking.
        let mut again = App::new(tmp.path().to_path_buf()).unwrap();
        again.sarif_fetch = fake;
        again.editor.open_preview(&log).unwrap();
        again.editor.sarif.as_mut().unwrap().selected = 1;
        again.open_selected_sarif_result();
        assert!(again.input_prompt.is_none(), "{}", again.status);
        assert!(again.sarif_download.is_some());
    });
}

/// #371: at a scrubbed commit, Enter opens that version of the file as a
/// tab of its own, and "Diff Scrubbed File to Working Tree" diffs it
/// against the file on disk. Both leave the scrubber and the live buffer
/// (dirty or not) untouched. At the working tree, Enter is ordinary typing.
#[test]
fn the_scrubber_opens_a_commits_version_here_or_diffs_it_to_the_working_tree() {
    let repo = scrub_repo();
    let file = repo.path().join("a.txt");
    // Uncommitted work on disk, and more unsaved in the buffer.
    std::fs::write(&file, "v1\nv2\nv3\nv4\n").unwrap();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open(&file).unwrap();
    app.editor.lines.push(String::from("unsaved"));
    app.editor.dirty = true;
    app.scrub_history();
    assert!(
        !app.handle_scrubber_key(KeyCode::Enter),
        "at the working tree there is nothing to open"
    );
    assert!(app.handle_scrubber_key(KeyCode::Left), "to HEAD");
    assert!(app.handle_scrubber_key(KeyCode::Left), "to v2");
    let short = app
        .scrub
        .scrubber
        .as_ref()
        .unwrap()
        .commit()
        .unwrap()
        .short_hash
        .clone();

    assert!(app.handle_scrubber_key(KeyCode::Enter));
    assert!(app.scrub.scrubber.is_none() && app.scrub.view.is_none());
    assert_eq!(
        app.editor.path.as_deref(),
        Some(Path::new(&format!("a.txt @ {short}")))
    );
    assert_eq!(app.editor.lines, vec!["v1", "v2"]);
    let live = app.editor.find_tab_with_path(&file).expect("the live tab");
    app.editor.select(live);
    assert!(app.editor.dirty, "the live buffer keeps its unsaved edit");
    assert_eq!(app.editor.lines.last().map(String::as_str), Some("unsaved"));

    app.scrub_history();
    assert!(app.handle_scrubber_key(KeyCode::Left));
    assert!(app.handle_scrubber_key(KeyCode::Left));
    app.run_command(crate::widgets::command_palette::Command::ScrubDiffToWorkingTree);
    assert!(app.scrub.scrubber.is_none());
    let diff = app.editor.diff.as_ref().expect("a diff tab");
    assert_eq!(diff.left_lines, vec!["v1", "v2"]);
    assert_eq!(
        diff.right_lines,
        vec!["v1", "v2", "v3", "v4", "unsaved"],
        "the working copy as the user has it, unsaved edit included (#1572)"
    );

    // With no scrubbed commit, the commands say so rather than guess.
    app.run_command(crate::widgets::command_palette::Command::ScrubOpenHere);
    assert!(app.status.contains("Step the scrubber"), "{}", app.status);
}

/// #371: the scrubber's slider sits on the editor's bottom row; a click at
/// its left end shows the oldest commit, and dragging to its right end
/// returns to the working tree.
#[test]
fn the_scrubber_slider_seeks_on_click_and_drag() {
    let repo = scrub_repo();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open(&repo.path().join("a.txt")).unwrap();
    app.scrub_history();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let track = app.scrub.slider;
    assert!(track.width > 10, "the slider lays out: {track:?}");
    let row: String = (0..120)
        .map(|x| term.backend().buffer()[(x, track.y)].symbol().to_string())
        .collect();
    assert!(row.contains("working tree"), "{row}");
    let mouse = |app: &mut App, kind, column| {
        app.handle_mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row: track.y,
            modifiers: KeyModifiers::NONE,
        });
    };
    mouse(
        &mut app,
        crossterm::event::MouseEventKind::Down(MouseButton::Left),
        track.x,
    );
    assert_eq!(
        app.scrub.view.as_ref().unwrap().lines,
        vec!["v1"],
        "the oldest commit"
    );
    term.draw(|f| app.render(f)).unwrap();
    let row: String = (0..120)
        .map(|x| term.backend().buffer()[(x, track.y)].symbol().to_string())
        .collect();
    // The seam under a `surfaces` theme takes the gap after the label.
    assert!(row.contains(" 1/3"), "{row}");
    // The drag keeps seeking off the row too.
    mouse(
        &mut app,
        crossterm::event::MouseEventKind::Drag(MouseButton::Left),
        track.x + track.width + 5,
    );
    assert!(app.scrub.view.is_none(), "back at the working tree");
    mouse(
        &mut app,
        crossterm::event::MouseEventKind::Up(MouseButton::Left),
        0,
    );
    assert_ne!(app.gesture, Some(Gesture::Scrub));
    assert!(app.scrub.scrubber.is_some(), "the scrubber stays open");
}

/// #371's criterion, measured: after a warm-up pass, holding an arrow key
/// back across up to 200 commits of the biggest source file in this
/// repository stays under a frame (16 ms) per step, the step and the frame
/// it paints. Highlighting a file that big takes far longer than a frame, so
/// a step shows the plain text the builder already split and swaps the
/// finished view in behind it. Needs this checkout's history, so it is
/// ignored by default.
#[test]
#[ignore]
fn scrubbing_the_biggest_file_stays_under_a_frame_per_step() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Picked at run time, so the file stays the biggest as code moves.
    let biggest = rust_files_under(&root.join("src"))
        .into_iter()
        .max_by_key(|path| std::fs::metadata(path).map_or(0, |m| m.len()))
        .expect("src holds Rust files");
    let lines = std::fs::read_to_string(&biggest).unwrap().lines().count();
    assert!(
        lines >= 20_000,
        "the biggest file, {}, has only {lines} lines: too few to measure a big file",
        biggest.display()
    );
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&biggest).unwrap();
    app.scrub_history();
    let steps = app.scrub.scrubber.as_ref().map_or(0, |s| s.len()).min(200);
    assert!(steps > 20, "only {steps} commits to scrub");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    // A held arrow key repeats about 30 times a second; between repeats the
    // main loop takes in what the builder produced.
    let repeat = std::time::Duration::from_millis(33);
    // Warm-up, as the criterion allows: one pass reads every version.
    for _ in 0..steps {
        std::thread::sleep(repeat);
        app.drain_scrub_views();
        app.handle_scrubber_key(KeyCode::Left);
        app.sync_outline();
    }
    app.handle_scrubber_key(KeyCode::Home);
    let mut times = Vec::with_capacity(steps);
    for _ in 0..steps {
        std::thread::sleep(repeat);
        app.drain_scrub_views();
        let t = std::time::Instant::now();
        app.handle_scrubber_key(KeyCode::Left);
        // What the main loop runs between the key and the frame: the
        // Outline follows the commit on screen.
        app.sync_outline();
        term.draw(|f| app.render(f)).unwrap();
        times.push(t.elapsed());
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let p95 = times[times.len() * 95 / 100];
    let max = *times.last().unwrap();
    eprintln!("{steps} steps: p50 {p50:?} p95 {p95:?} max {max:?}");
    assert!(p95 < std::time::Duration::from_millis(16), "p95 {p95:?}");
}

/// What `git push` writes to stderr for a push to GitHub: `remote:`
/// chatter, the destination, then the ref update.
const PUSH_OUTPUT_858: &str = "remote: \nremote: Create a pull request for 'main' on GitHub by visiting:\nremote:      https://github.com/o/r/pull/new/main\nremote: \nTo github.com:o/r.git\n   5a6cd5c..9f1e2d3  main -> main";

/// #858: Push and Commit & Push report one line in the status bar and panel
/// (ref update, up-to-date, chatter-only, rejected ref, or `fatal:`) while
/// keeping git's full output in the Git Output log.
#[test]
fn push_and_commit_and_push_feedback_reports_one_line_and_logs_full_output() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    app.finish_commit_and_push(
        String::from("[main 9f1e2d3] fix: one line"),
        Ok(String::from(PUSH_OUTPUT_858)),
    );
    let feedback = app.source_control.commit_feedback.clone().unwrap();
    for text in [&app.status, &feedback] {
        assert!(!text.contains('\n'), "one line: {text:?}");
        assert!(!text.contains("remote:"), "no remote chatter: {text:?}");
        assert!(text.contains("[main 9f1e2d3] fix: one line"), "{text:?}");
        assert!(text.contains("main -> main"), "{text:?}");
    }
    assert!(!app.source_control.commit_feedback_is_error);
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("Create a pull request"), "{logged:?}");

    app.finish_push(Ok(String::from(PUSH_OUTPUT_858)));
    assert_eq!(app.status, "Pushed: 5a6cd5c..9f1e2d3 main -> main");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pushed: 5a6cd5c..9f1e2d3 main -> main")
    );
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(
        logged.contains("github.com/o/r/pull/new/main"),
        "{logged:?}"
    );

    let chatter = "remote: Resolving deltas: 100% (2/2)\nremote: \nremote: Done";
    app.finish_push(Ok(String::from(chatter)));
    assert_eq!(app.status, "Pushed");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pushed")
    );
    app.finish_commit_and_push(
        String::from("[main 9f1e2d3] fix: one line"),
        Ok(String::from(chatter)),
    );
    assert_eq!(
        app.status,
        "Committed & pushed: [main 9f1e2d3] fix: one line"
    );
    app.finish_push(Ok(String::from("Everything up-to-date")));
    assert_eq!(app.status, "Pushed: Everything up-to-date");

    let rejected = "To github.com:o/r.git\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to 'github.com:o/r.git'\nhint: Updates were rejected because the remote contains work that you do\nhint: not have locally.";
    app.finish_commit_and_push(
        String::from("[main 9f1e2d3] fix: one line"),
        Err(String::from(rejected)),
    );
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Commit ok; push failed: [rejected] main -> main (fetch first)"
    );
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("commit ok; push failed: [rejected] main -> main (fetch first)")
    );
    let fatal = "fatal: 'origin' does not appear to be a git repository\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.";
    app.finish_push(Err(String::from(fatal)));
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Push failed: fatal: 'origin' does not appear to be a git repository"
    );
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("correct access rights"), "{logged:?}");
}

/// pricing.py as `main` and `feature` both start from it (#858).
const PRICING_858: &str = "TAX_RATE = 0.21\nFREE_SHIPPING_OVER = 50\n\n\ndef shipping(total):\n    if total >= FREE_SHIPPING_OVER:\n        return 0\n    return 3.99\n";

/// A repo on `main` whose `feature` branch writes `feature_pricing` to
/// pricing.py (and adds feature.txt) while `main` raises FREE_SHIPPING_OVER
/// to 75 (#858). With `feature` lowering it to 40, merging or rebasing
/// stops on a conflict in pricing.py; with [`PRICING_858`] unchanged it is
/// clean.
fn pricing_repo_858(feature_pricing: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().to_path_buf();
    let git = |args: &[&str]| git_ok(&p, args);
    git_init(&p);
    for (key, value) in [
        ("user.email", "a@b"),
        ("user.name", "a"),
        ("commit.gpgsign", "false"),
        ("merge.autoStash", "false"),
        ("rebase.autoStash", "false"),
    ] {
        git(&["config", key, value]);
    }
    std::fs::write(p.join("pricing.py"), PRICING_858).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-q", "-b", "feature"]);
    std::fs::write(p.join("pricing.py"), feature_pricing).unwrap();
    std::fs::write(p.join("feature.txt"), "feature\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "feature: lower free shipping"]);
    git(&["checkout", "-q", "main"]);
    std::fs::write(
        p.join("pricing.py"),
        PRICING_858.replace("OVER = 50", "OVER = 75"),
    )
    .unwrap();
    git(&["commit", "-qam", "main: raise free shipping"]);
    tmp
}

/// [`pricing_repo_858`] whose merge or rebase stops on a conflict.
fn conflicting_pricing_repo_858() -> tempfile::TempDir {
    pricing_repo_858(&PRICING_858.replace("OVER = 50", "OVER = 40"))
}

/// A Branch submenu verb (Merge, Rebase, Delete Branch) on `branch`, the
/// way a user runs it: the SCM menu opens the branch picker, the name is
/// typed, Enter.
fn pick_branch_858(app: &mut App, action: crate::widgets::scm_menu::ScmAction, branch: &str) {
    app.dispatch_scm_action(action);
    assert!(app.branch_picker.is_some(), "{action:?} opens the picker");
    type_keys(app, branch);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    wait_for_git_net(app);
}

/// #858: Merge and Rebase name conflicts instead of `Auto-merging` / progress
/// lines, keep both streams in the Git Output log, and report clean results
/// (auto-merged, plain disjoint, and rebased) on one line.
#[test]
fn merge_and_rebase_feedback_reports_conflicts_and_clean_results_on_one_line() {
    use crate::widgets::scm_menu::ScmAction;
    let tmp = conflicting_pricing_repo_858();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);

    pick_branch_858(&mut app, ScmAction::Merge, "feature");
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Merge: 1 conflict (pricing.py)")
    );
    assert_eq!(app.status, "Merge: 1 conflict (pricing.py)");
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.starts_with("$ git merge"), "{logged:?}");
    assert!(
        logged.contains("Auto-merging pricing.py")
            && logged.contains("CONFLICT (content): Merge conflict in pricing.py"),
        "the Git Output log keeps git's whole text: {logged:?}"
    );

    git_ok(tmp.path(), &["merge", "--abort"]);
    pick_branch_858(&mut app, ScmAction::Rebase, "feature");
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Rebase: 1 conflict (pricing.py)")
    );
    assert_eq!(app.status, "Rebase: 1 conflict (pricing.py)");
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(
        logged.contains("CONFLICT (content): Merge conflict in pricing.py")
            && logged.contains("could not apply"),
        "the Git Output log has both of git's streams: {logged:?}"
    );

    // Clean auto-merged merge and clean rebase report git's result line.
    let tmp = pricing_repo_858(&PRICING_858.replace("3.99", "4.99"));
    let orig_main = git_stdout(tmp.path(), &["rev-parse", "HEAD"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    pick_branch_858(&mut app, ScmAction::Merge, "feature");
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Merged: Merge made by the 'ort' strategy.");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Merged: Merge made by the 'ort' strategy.")
    );
    git_ok(tmp.path(), &["reset", "-q", "--hard", &orig_main]);
    pick_branch_858(&mut app, ScmAction::Rebase, "feature");
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Rebased: Successfully rebased and updated refs/heads/main."
    );

    // Disjoint clean merge reports the same one-line success and logs files.
    let tmp = pricing_repo_858(PRICING_858);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    pick_branch_858(&mut app, ScmAction::Merge, "feature");
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Merged: Merge made by the 'ort' strategy.");
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("feature.txt"), "{logged:?}");
}

/// #858: a failed op names the operation, "Merge failed" or "Rebase
/// failed", not the past tense its success uses ("Merged failed",
/// "Rebased failed"), and a failure with no conflict names git's `error:`
/// or `fatal:` line. Covers the branch picker (including Delete Branch mode),
/// an input prompt and a worker op.
#[test]
fn a_failed_scm_op_names_the_operation_and_git_s_error_line() {
    use crate::widgets::scm_menu::ScmAction;
    let tmp = conflicting_pricing_repo_858();
    // A local edit the merge would overwrite, and that rebase refuses.
    std::fs::write(tmp.path().join("pricing.py"), "TAX_RATE = 0.2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    let one_line = |app: &App| {
        assert!(app.source_control.commit_feedback_is_error);
        assert_eq!(
            app.source_control.commit_feedback.as_deref(),
            Some(app.status.as_str())
        );
        assert!(!app.status.contains('\n'), "{:?}", app.status);
    };

    pick_branch_858(&mut app, ScmAction::Merge, "feature");
    assert_eq!(
        app.status,
        "Merge failed: error: Your local changes to the following files would be overwritten by merge: pricing.py"
    );
    one_line(&app);

    pick_branch_858(&mut app, ScmAction::Rebase, "feature");
    assert_eq!(
        app.status,
        "Rebase failed: error: cannot rebase: You have unstaged changes."
    );
    one_line(&app);

    // A non-current local branch checked out in a linked worktree cannot be
    // deleted; Delete Branch still lists it and surfaces git's `error:` line.
    let wt_dir = tempfile::tempdir().unwrap();
    let wt_path = wt_dir.path().join("busy-wt");
    git_ok(
        tmp.path(),
        &["worktree", "add", "-b", "busy", wt_path.to_str().unwrap()],
    );
    pick_branch_858(&mut app, ScmAction::DeleteBranch, "busy");
    assert!(
        app.status
            .starts_with("Delete branch failed: error: cannot delete branch 'busy'"),
        "{:?}",
        app.status
    );
    one_line(&app);

    git_ok(tmp.path(), &["tag", "v1"]);
    app.dispatch_scm_action(ScmAction::CreateTag);
    append_and_submit_prompt(&mut app, "v1");
    // The optional message (#1582), left blank.
    app.submit_input_prompt();
    wait_for_git_net(&mut app);
    assert_eq!(
        app.status,
        "Create tag failed: fatal: tag 'v1' already exists"
    );
    one_line(&app);

    // No upstream: a worker op, reported when it lands.
    test_git(tmp.path())
        .args(["checkout", "-q", "--", "."])
        .status()
        .unwrap();
    app.dispatch_scm_action(ScmAction::PullRebase);
    wait_for_git_net(&mut app);
    assert_eq!(
        app.status,
        "Pull (rebase) failed: There is no tracking information for the current branch."
    );
    one_line(&app);
}

/// #858: Stash pop reports the dropped entry on one line when clean, and
/// Stash pop / Pull / Sync name conflicts on one line while logging git's
/// full text.
#[test]
fn stash_pop_and_sync_conflict_feedback_reports_one_line() {
    let tmp = make_committed_repo();
    let git = |args: &[&str]| git_ok(tmp.path(), args);
    std::fs::write(tmp.path().join("seed.txt"), "stashed\n").unwrap();
    git(&["stash", "-q"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.stash_pop_source_control();
    assert!(!app.source_control.commit_feedback_is_error);
    assert!(
        app.status
            .starts_with("Stash popped: Dropped refs/stash@{0} ("),
        "{:?}",
        app.status
    );
    assert!(
        app.source_control
            .commit_feedback
            .as_deref()
            .is_some_and(|f| f.starts_with("popped: Dropped refs/stash@{0} (")),
        "{:?}",
        app.source_control.commit_feedback
    );
    assert_one_line_858(&app);

    git(&["stash", "-q"]);
    std::fs::write(tmp.path().join("seed.txt"), "committed\n").unwrap();
    git(&["commit", "-qam", "conflicting"]);
    app.stash_pop_source_control();
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Stash pop: 1 conflict (seed.txt)");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("stash pop: 1 conflict (seed.txt)")
    );
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("Auto-merging seed.txt"), "{logged:?}");

    // Git's text for a pull that fetched, then stopped merging.
    let pull = "Auto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nAutomatic merge failed; fix conflicts and then commit the result.\nFrom github.com:o/r\n   5a6cd5c..9f1e2d3  main       -> origin/main";
    app.finish_pull(Err(String::from(pull)));
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Pull: 1 conflict (pricing.py)");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pull: 1 conflict (pricing.py)")
    );
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(logged.contains("5a6cd5c..9f1e2d3"), "{logged:?}");

    app.finish_sync(Err(String::from(pull)), None);
    assert_eq!(app.status, "Sync failed on pull: 1 conflict (pricing.py)");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("sync: pull failed: 1 conflict (pricing.py)")
    );
}

/// Draw the whole app and return the frame (#858).
fn draw_858(
    term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &mut App,
) -> ratatui::buffer::Buffer {
    term.draw(|f| app.render(f)).unwrap();
    term.backend().buffer().clone()
}

/// Assert that `feedback`, shown in the Source Control panel, changes no
/// cell of its row from the panel's right border to the screen's edge,
/// over whatever the editor shows there, and return that row (#858). Only
/// that row is compared: the feedback is one line, and the editor's other
/// rows may change between frames as the git worker reports.
fn assert_feedback_stays_in_the_panel_858(
    term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &mut App,
    feedback: &str,
) -> u16 {
    app.source_control.commit_feedback = None;
    draw_858(term, app);
    let bare = draw_858(term, app);
    app.source_control.commit_feedback = Some(feedback.to_string());
    let shown = draw_858(term, app);
    let panel = app.source_control.last_area;
    let width = shown.area.width;
    assert!(
        panel.width > 0 && panel.right() < width,
        "the panel sits left of the editor: {panel:?}"
    );
    let head: String = feedback.chars().take(12).collect();
    let row = (panel.top()..panel.bottom())
        .find(|&y| {
            (panel.left()..panel.right())
                .map(|x| shown[(x, y)].symbol())
                .collect::<String>()
                .contains(&head)
        })
        .unwrap_or_else(|| panic!("the panel shows {head:?}"));
    for x in panel.right() - 1..width {
        assert_eq!(
            shown[(x, row)].symbol(),
            bare[(x, row)].symbol(),
            "cell ({x}, {row}) from the Source Control panel's right border on changed with feedback {feedback:?}"
        );
    }
    row
}

/// Assert that `row` crosses the merge editor's source panes below their
/// titles, where the panes paint only their text and the cells between
/// show whatever was drawn there first, as in the issue's frames (#858).
fn assert_row_crosses_the_merge_panes_858(app: &App, row: u16) {
    let panes = app
        .editor
        .merge
        .as_ref()
        .expect("the merge editor is up")
        .last_panes_area;
    assert!(
        row > panes.y + 1 && row + 1 < panes.bottom(),
        "the feedback row {row} crosses the source panes {panes:?}"
    );
}

/// #858, the issue's frames: with the merge editor open, the Source
/// Control feedback, first the merge's conflict and then, once it is
/// resolved, a merge commit's long subject, paints nothing past the panel.
/// The merge editor paints only its text cells, so feedback drawn past the
/// panel showed through between them.
#[test]
fn scm_feedback_paints_nothing_over_the_merge_editor() {
    use crate::widgets::scm_menu::ScmAction;
    let tmp = conflicting_pricing_repo_858();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    pick_branch_858(&mut app, ScmAction::Merge, "feature");
    let conflict = app
        .source_control
        .commit_feedback
        .clone()
        .expect("the merge reports");
    let idx = wait_for_conflicted_entry(&mut app);
    app.open_source_control_entry(idx);
    assert!(app.editor.merge.is_some(), "the merge editor is up");
    // Tall enough that the feedback row crosses the source panes rather
    // than the RESULT bar, which the merge editor paints edge to edge.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(150, 60)).unwrap();
    let row = assert_feedback_stays_in_the_panel_858(&mut term, &mut app, &conflict);
    assert_row_crosses_the_merge_panes_858(&app, row);

    // Resolve, stage, and commit the merge with a subject longer than the
    // panel.
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptAllIncoming);
    app.complete_merge();
    assert!(app.status.contains("Merge complete"), "{:?}", app.status);
    app.set_sidebar_view(SidebarView::SourceControl);
    app.source_control.message =
        "Merge branch 'feature': keep the lower free-shipping threshold for EU customers"
            .to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    let subject = app
        .source_control
        .commit_feedback
        .clone()
        .unwrap_or_default();
    assert!(
        subject.starts_with("[main ") && subject.ends_with("for EU customers"),
        "the commit's first line: {subject:?}"
    );
    assert!(app.editor.merge.is_some(), "the merge editor is still up");
    let row = assert_feedback_stays_in_the_panel_858(&mut term, &mut app, &subject);
    assert_row_crosses_the_merge_panes_858(&app, row);
}

/// Local settings for a #858 fixture repo: an identity, no signing and
/// no push negotiation from the user's global config, and how `git pull`
/// reconciles (`pull.rebase`).
fn configure_858(dir: &std::path::Path, pull_rebase: &str) {
    for (key, value) in [
        ("user.email", "a@b"),
        ("user.name", "a"),
        ("commit.gpgsign", "false"),
        ("push.negotiate", "false"),
        ("pull.rebase", pull_rebase),
    ] {
        git_ok(dir, &["config", key, value]);
    }
}

/// A bare remote on `main`; `theirs`, a clone that pushes to it; and
/// `mine`, the clone the app opens (#858).
struct Remote858 {
    _dir: tempfile::TempDir,
    bare: std::path::PathBuf,
    theirs: std::path::PathBuf,
    mine: std::path::PathBuf,
}

/// [`Remote858`] with f.txt ("one") on `main` in all three; `mine` pulls
/// the way `pull_rebase` says.
fn remote_858(pull_rebase: &str) -> Remote858 {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("remote.git");
    let theirs = dir.path().join("theirs");
    let mine = dir.path().join("mine");
    std::fs::create_dir(&theirs).unwrap();
    git_ok(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    git_init(&theirs);
    configure_858(&theirs, "false");
    std::fs::write(theirs.join("f.txt"), "one\n").unwrap();
    git_ok(&theirs, &["add", "-A"]);
    git_ok(&theirs, &["commit", "-qm", "one"]);
    git_ok(
        &theirs,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git_ok(&theirs, &["push", "-q", "-u", "origin", "main"]);
    git_ok(dir.path(), &["clone", "-q", bare.to_str().unwrap(), "mine"]);
    configure_858(&mine, pull_rebase);
    Remote858 {
        _dir: dir,
        bare,
        theirs,
        mine,
    }
}

/// Commit `text` to `file` in `repo`.
fn commit_858(repo: &std::path::Path, file: &str, text: &str) {
    std::fs::write(repo.join(file), text).unwrap();
    git_ok(repo, &["add", "-A"]);
    git_ok(repo, &["commit", "-qm", file]);
}

/// #858: Pull and Sync report up-to-date, fast-forward, merge+push, rebasing
/// pull, non-ff failure, and merge conflicts on one line while logging git's
/// full output.
#[test]
fn pull_and_sync_feedback_reports_results_and_conflicts_on_one_line() {
    let r = remote_858("false");
    let mut app = App::new(r.mine.clone()).unwrap();

    // Up-to-date pull and sync still report both messages cleanly.
    app.pull_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(app.status, "Pulled: Already up to date.");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pulled: Already up to date.")
    );
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(
        app.status,
        "Synced: pulled: Already up to date. | pushed: Everything up-to-date"
    );

    // Fast-forward pull reports Fast-forward on one line and logs full output.
    commit_858(&r.theirs, "f.txt", "one\ntwo\n");
    git_ok(&r.theirs, &["push", "-q"]);
    app.pull_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(app.status, "Pulled: Fast-forward");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pulled: Fast-forward")
    );
    assert!(!app.source_control.commit_feedback_is_error);
    let logged = app.git_output_log.last().cloned().unwrap_or_default();
    assert!(
        logged.starts_with("$ git pull")
            && logged.contains("Updating ")
            && logged.contains("f.txt"),
        "the Git Output log keeps git's whole text: {logged:?}"
    );

    // Diverged clean Sync reports both halves on one line and logs both commands.
    commit_858(&r.theirs, "f.txt", "one\ntwo\nthree\n");
    git_ok(&r.theirs, &["push", "-q"]);
    commit_858(&r.mine, "g.txt", "mine\n");
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert!(!app.source_control.commit_feedback_is_error);
    assert!(
        app.status
            .starts_with("Synced: pulled: Merge made by the 'ort' strategy. | pushed: ")
            && app.status.ends_with(" main -> main"),
        "{:?}",
        app.status
    );
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some(app.status.replacen("Synced", "synced", 1).as_str())
    );
    assert_one_line_858(&app);
    let log = app.git_output_log.join("\n");
    assert!(
        log.contains("$ git pull") && log.contains("$ git push") && log.contains("To "),
        "{log:?}"
    );

    // Rebasing pull reports the rebase result, not the fetch URL.
    git_ok(&r.theirs, &["pull", "-q", "--ff-only"]);
    git_ok(&r.mine, &["config", "pull.rebase", "true"]);
    commit_858(&r.theirs, "f.txt", "one\ntwo\nthree\nfour\n");
    git_ok(&r.theirs, &["push", "-q"]);
    commit_858(&r.mine, "h.txt", "mine2\n");
    app.pull_source_control();
    wait_for_git_net(&mut app);
    assert_eq!(
        app.status,
        "Pulled: Successfully rebased and updated refs/heads/main."
    );
    assert_one_line_858(&app);

    // Failed ff-only pull names fatal:, then conflicted pull names the conflict.
    git_ok(&r.mine, &["config", "pull.rebase", "false"]);
    git_ok(&r.mine, &["config", "pull.ff", "only"]);
    commit_858(&r.theirs, "f.txt", "one\ntwo\nthree\nfour\ntheirs\n");
    git_ok(&r.theirs, &["push", "-q"]);
    commit_858(&r.mine, "f.txt", "one\ntwo\nthree\nfour\nmine\n");
    app.pull_source_control();
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Pull failed: fatal: Not possible to fast-forward, aborting."
    );
    assert_one_line_858(&app);

    git_ok(&r.mine, &["config", "pull.ff", "false"]);
    app.pull_source_control();
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Pull: 1 conflict (f.txt)");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pull: 1 conflict (f.txt)")
    );
}

/// #858: Fetch and Force-push report ref updates rather than remote URLs,
/// Fetch records in the Git Output log, and a Sync whose push is refused by a
/// remote hook names the rejected ref on one line.
#[test]
fn fetch_force_push_and_rejected_sync_report_ref_updates() {
    use crate::widgets::scm_menu::ScmAction;
    let r = remote_858("false");
    commit_858(&r.theirs, "f.txt", "one\ntwo\n");
    git_ok(&r.theirs, &["push", "-q"]);
    let mut app = App::new(r.mine.clone()).unwrap();
    app.dispatch_scm_action(ScmAction::Fetch);
    wait_for_git_net(&mut app);
    assert!(
        app.status.starts_with("Fetched: ") && app.status.ends_with(" main -> origin/main"),
        "{:?}",
        app.status
    );
    assert!(
        app.git_output_log.iter().any(|l| l.contains("fetch")),
        "every dispatched git op appends to the git output log; saw {:?}",
        app.git_output_log,
    );
    assert_one_line_858(&app);

    git_ok(&r.mine, &["merge", "-q", "--ff-only", "origin/main"]);
    commit_858(&r.mine, "g.txt", "mine\n");
    git_ok(&r.mine, &["push", "-q"]);
    git_ok(
        &r.mine,
        &["commit", "-q", "--amend", "-m", "g.txt, reworded"],
    );
    app.dispatch_scm_action(ScmAction::PushForce);
    wait_for_git_net(&mut app);
    assert!(
        app.status.starts_with("Force-pushed: ")
            && app.status.ends_with(" main -> main (forced update)"),
        "{:?}",
        app.status
    );
    assert_one_line_858(&app);

    let hook = r.bare.join("hooks").join("pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho 'no pushes today' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    commit_858(&r.mine, "h.txt", "rejected\n");
    app.sync_source_control();
    wait_for_git_net(&mut app);
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Sync: pull ok; push failed: [remote rejected] main -> main (pre-receive hook declined)"
    );
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("pull ok; push failed: [remote rejected] main -> main (pre-receive hook declined)")
    );
    let log = app.git_output_log.join("\n");
    assert!(log.contains("no pushes today"), "{log:?}");
}

/// #858: switching branches (clean carry-over and refused overwrite) and
/// failed clones each report a single concise line in status and feedback.
#[test]
fn branch_switch_and_failed_clone_report_one_line() {
    use crate::widgets::scm_menu::ScmAction;
    let tmp = make_committed_repo();
    configure_858(tmp.path(), "false");
    git_ok(tmp.path(), &["branch", "feature"]);
    std::fs::write(tmp.path().join("seed.txt"), "edited\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    pick_branch_858(&mut app, ScmAction::CheckoutTo, "feature");
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Switched to feature");
    assert_eq!(
        app.source_control.commit_feedback.as_deref(),
        Some("Switched to feature")
    );

    git_ok(tmp.path(), &["stash", "-q"]);
    git_ok(tmp.path(), &["checkout", "-q", "main"]);
    commit_858(tmp.path(), "seed.txt", "main moved\n");
    git_ok(tmp.path(), &["checkout", "-q", "feature"]);
    git_ok(tmp.path(), &["stash", "pop", "-q"]);
    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "Branch: error: Your local changes to the following files would be overwritten by checkout: seed.txt"
    );
    assert_one_line_858(&app);

    let clone_tmp = tempfile::tempdir().unwrap();
    let ws = clone_tmp.path().join("ws");
    let not_a_repo = clone_tmp.path().join("elsewhere").join("notrepo");
    std::fs::create_dir(&ws).unwrap();
    std::fs::create_dir_all(&not_a_repo).unwrap();
    let url = format!("file://{}", not_a_repo.display());
    let mut app = App::new(ws).unwrap();
    let err = crate::git::clone_into(clone_tmp.path(), &url)
        .map(|_| ())
        .expect_err("nothing to clone");
    assert!(err.contains('\n'), "git's text runs to lines: {err:?}");
    app.finish_clone(Err(err), clone_tmp.path());
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        format!(
            "Clone failed: fatal: '{}' does not appear to be a git repository",
            not_a_repo.display()
        )
    );
    assert_one_line_858(&app);
}

/// A repo on `feature` with a local edit to line 5 of `seed.txt`, where
/// `main` has since changed line 1: switching to `main` would overwrite
/// the edit, so git refuses (#925).
fn blocked_switch_repo_925() -> tempfile::TempDir {
    let tmp = make_committed_repo();
    configure_858(tmp.path(), "false");
    commit_858(tmp.path(), "seed.txt", "one\ntwo\nthree\nfour\nfive\n");
    git_ok(tmp.path(), &["checkout", "-qb", "feature"]);
    git_ok(tmp.path(), &["checkout", "-q", "main"]);
    commit_858(tmp.path(), "seed.txt", "ONE\ntwo\nthree\nfour\nfive\n");
    git_ok(tmp.path(), &["checkout", "-q", "feature"]);
    std::fs::write(tmp.path().join("seed.txt"), "one\ntwo\nthree\nfour\nFIVE\n").unwrap();
    tmp
}

/// #925: a switch blocked by local changes offers BlockedSwitch: Esc cancels,
/// Stash & Checkout stashes and switches, Migrate Changes brings clean edits
/// along with no stash left, and conflicting migrations name the conflict and
/// keep the stash.
#[test]
fn blocked_switch_offers_stash_and_checkout_and_migrate_changes() {
    use crate::widgets::scm_menu::ScmAction;
    let tmp = blocked_switch_repo_925();
    let seed = tmp.path().join("seed.txt");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);

    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    assert!(app.branch_picker.is_none(), "the offer replaces the picker");
    assert_eq!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(crate::widgets::list_picker::ListPurpose::BlockedSwitch)
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "feature");
    assert_eq!(git_ok(tmp.path(), &["stash", "list"]), "");

    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(&seed).unwrap(),
        "ONE\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(git_ok(tmp.path(), &["stash", "list"]).lines().count(), 1);
    assert!(!app.source_control.commit_feedback_is_error);
    assert_eq!(app.status, "Stashed your changes and switched to main");

    // Clean migration pops the edit onto main and drops the stash.
    git_ok(tmp.path(), &["switch", "-q", "feature"]);
    git_ok(tmp.path(), &["stash", "pop", "-q"]);
    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(&seed).unwrap(),
        "ONE\ntwo\nthree\nfour\nFIVE\n"
    );
    assert_eq!(git_ok(tmp.path(), &["stash", "list"]), "");
    assert_eq!(app.status, "Switched to main with your changes");

    // Conflicting migration names the conflict and preserves the stash.
    git_ok(tmp.path(), &["checkout", "-q", "--", "seed.txt"]);
    git_ok(tmp.path(), &["switch", "-q", "feature"]);
    std::fs::write(&seed, "uno\ntwo\nthree\nfour\nfive\n").unwrap();
    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "main");
    assert_eq!(
        app.status,
        "Switched to main \u{b7} Migrate changes: 1 conflict (seed.txt)"
    );
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(git_ok(tmp.path(), &["stash", "list"]).lines().count(), 1);
}

/// #925 negative: a `post-checkout` hook that pushes a stash of its own
/// during the switch leaves that stash where it is. Migrate Changes pops
/// the stash it made, which a plain `git stash pop` would have skipped for
/// the hook's newer one, leaving the edit stashed.
#[cfg(unix)]
#[test]
fn migrate_changes_pops_its_own_stash_when_a_checkout_hook_stashes_too() {
    use crate::widgets::scm_menu::ScmAction;
    use std::os::unix::fs::PermissionsExt;
    let tmp = blocked_switch_repo_925();
    let hook = tmp.path().join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\necho hook > hook.txt\ngit stash push -q -u -m hook\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
        "ONE\ntwo\nthree\nfour\nFIVE\n"
    );
    assert!(
        !tmp.path().join("hook.txt").exists(),
        "the hook's stash stays put"
    );
    let stashes = git_ok(tmp.path(), &["stash", "list"]);
    assert_eq!(stashes.lines().count(), 1, "{stashes}");
    assert!(stashes.contains("hook"), "{stashes}");
    assert_eq!(app.status, "Switched to main with your changes");
}

/// #925 / #1438: Stash & Checkout prompts to save an unsaved tab first,
/// stashes the saved buffer on Save All & Stash, and cancels cleanly if the
/// branch was switched externally while the prompt waited.
#[test]
fn stash_and_checkout_prompts_for_unsaved_tab_and_aborts_if_branch_changes() {
    use crate::widgets::scm_menu::ScmAction;
    {
        let tmp = blocked_switch_repo_925();
        let seed = tmp.path().join("seed.txt");
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.set_sidebar_view(SidebarView::SourceControl);
        app.editor.open_pinned(&seed).unwrap();
        app.editor.insert_str("zero\n");
        assert!(app.editor.dirty);
        pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        let pending = app.pending_unsaved_scm.as_ref().expect("the prompt opens");
        assert_eq!(pending.op, ScmWrite::StashAndSwitch);
        assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "feature");
        assert_eq!(git_ok(tmp.path(), &["stash", "list"]), "");
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.pending_unsaved_scm.is_none());
        assert_eq!(git_ok(tmp.path(), &["branch", "--show-current"]), "main");
        assert_eq!(
            git_ok(tmp.path(), &["show", "stash@{0}:seed.txt"]),
            "zero\none\ntwo\nthree\nfour\nFIVE"
        );
        assert_eq!(app.status, "Stashed your changes and switched to main");
    }

    {
        let tmp = blocked_switch_repo_925();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.set_sidebar_view(SidebarView::SourceControl);
        app.editor
            .open_pinned(&tmp.path().join("seed.txt"))
            .unwrap();
        app.editor.insert_str("zero\n");
        pick_branch_858(&mut app, ScmAction::CheckoutTo, "main");
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.pending_unsaved_scm.is_some(), "the prompt opens");
        git_ok(tmp.path(), &["switch", "-q", "-c", "elsewhere"]);
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(
            git_ok(tmp.path(), &["branch", "--show-current"]),
            "elsewhere"
        );
        assert_eq!(git_ok(tmp.path(), &["stash", "list"]), "");
        assert_eq!(
            app.status,
            "Stash & Checkout cancelled: the branch changed since the switch was refused"
        );
    }
}

/// #1285: Revert File drops unsaved edits in one undoable step, leaves clean
/// tabs with no undo entry, and leaves untitled buffers untouched.
#[test]
fn revert_file_restores_disk_text_supports_undo_and_handles_clean_or_untitled() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.insert_str("scratch");
    revert_file(&mut app);
    assert_eq!(app.editor.lines, vec!["scratch"]);
    assert!(app.status.contains("no file"), "{}", app.status);

    let report = tmp.path().join("report.py");
    std::fs::write(&report, "def total(xs):\n    return sum(xs)\n").unwrap();
    app.editor.open_pinned(&report).unwrap();
    app.focus = Pane::Editor;
    revert_file(&mut app);
    assert_eq!(
        app.editor.lines,
        vec!["def total(xs):", "    return sum(xs)"]
    );
    assert!(!app.editor.undo(), "clean tab adds no undo step");
    assert!(app.status.contains("no unsaved changes"), "{}", app.status);

    app.editor.insert_str("# draft ");
    assert!(app.editor.dirty);
    revert_file(&mut app);
    assert_eq!(
        app.editor.lines,
        vec!["def total(xs):", "    return sum(xs)"]
    );
    assert!(!app.editor.dirty);
    assert_eq!(app.status, "Reverted report.py");
    assert_eq!(
        std::fs::read_to_string(&report).unwrap(),
        "def total(xs):\n    return sum(xs)\n",
        "the file on disk is not touched"
    );
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines[0], "# draft def total(xs):");
    assert!(app.editor.dirty, "the restored edits are unsaved again");
    assert!(app.editor.redo());
    assert_eq!(app.editor.lines[0], "def total(xs):");
}

/// Non-UTF-8 Source Control diffs decode via the open tab's encoding
/// (Windows-1252) or BOM when closed (UTF-16), and refuse hunk staging so
/// UTF-8 patch bytes never corrupt non-UTF-8 blobs.
#[test]
fn non_utf8_source_control_diffs_decode_and_refuse_hunk_staging() {
    let (tmp, f) = encoded_repo("latin1.txt", LATIN1_HEAD, LATIN1_ADDED);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "latin1.txt")
    });
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "latin1.txt")
        .unwrap();
    app.open_source_control_entry(idx);
    let diff = app
        .editor
        .diff
        .as_ref()
        .unwrap_or_else(|| panic!("no diff opened: {}", app.status));
    assert_eq!(diff.left_lines[1], "Müller;Köln");
    assert_eq!(
        diff.right_lines.last().map(String::as_str),
        Some("Zoë;Zürich")
    );
    let changed = diff
        .rows
        .iter()
        .filter(|r| !matches!(r, crate::diff::DiffRow::Equal { .. }))
        .count();
    assert_eq!(changed, 1, "only the added line differs");
    app.stage_hunk_at_caret();
    assert!(app.status.contains("windows-1252"), "{}", app.status);
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["diff", "--cached", "--name-only"]),
        ""
    );

    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let head = [&[0xff, 0xfe][..], &utf16("one\ntwo\n")].concat();
    let (tmp, _) = encoded_repo("app.rc", &head, &utf16("three\n"));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| {
        a.source_control.entries.iter().any(|e| e.path == "app.rc")
    });
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "app.rc")
        .unwrap();
    app.open_source_control_entry(idx);
    let diff = app
        .editor
        .diff
        .as_ref()
        .unwrap_or_else(|| panic!("no diff opened: {}", app.status));
    assert_eq!(diff.left_lines, ["one", "two"]);
    assert_eq!(diff.right_lines.last().map(String::as_str), Some("three"));
}

/// Workspace `tl/` holding the repo `tl/sub/` (#1227): the workspace root
/// is in no repo, so its worker has no `repo_root`.
fn nested_repo_1227() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    git_init_with_identity(&sub);
    let f = sub.join("plain.txt");
    std::fs::write(&f, "one\ntwo\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-m", "plain", "--quiet"]] {
        let _ = git_succeeds(&sub, &args);
    }
    (tmp, f)
}

/// #1227: git gutter baselines resolve from a repository nested below the
/// workspace root and stay empty for files outside any repository.
#[test]
fn git_gutter_baseline_resolves_nested_repo_and_ignores_outside_files() {
    let (tmp, f) = nested_repo_1227();
    let loose = tmp.path().join("loose.txt");
    std::fs::write(&loose, "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    app.editor.open_pinned(&f).unwrap();
    app.sync_git_gutters();
    assert_eq!(
        app.editor.git_head_lines.as_deref(),
        Some(&crate::packed_lines::PackedLines::from(&["one", "two"][..])),
        "the committed text of sub/plain.txt is the gutter baseline"
    );

    app.editor.open_pinned(&loose).unwrap();
    app.sync_git_gutters();
    assert_eq!(app.editor.git_head_lines, None);
}

/// `app/` with a submodule `lib` whose checked-out commit moved past the
/// recorded one and whose working tree is dirty, plus a tracked `a.txt`.
fn repo_with_moved_dirty_submodule() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("libsrc");
    let app = tmp.path().join("app");
    for dir in [&lib, &app] {
        std::fs::create_dir_all(dir).unwrap();
        git_init_with_identity(dir);
    }
    std::fs::write(lib.join("lib.txt"), "v1\n").unwrap();
    git_ok(&lib, &["add", "."]);
    git_ok(&lib, &["commit", "-qm", "l1"]);
    std::fs::write(app.join("a.txt"), "one\n").unwrap();
    git_ok(
        &app,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            "../libsrc",
            "lib",
        ],
    );
    git_ok(&app, &["add", "."]);
    git_ok(&app, &["commit", "-qm", "app1"]);
    let inner = app.join("lib");
    git_ok(&inner, &["config", "user.email", "a@b"]);
    git_ok(&inner, &["config", "user.name", "a"]);
    std::fs::write(inner.join("lib.txt"), "v2\n").unwrap();
    git_ok(&inner, &["commit", "-qam", "l2"]);
    std::fs::write(inner.join("lib.txt"), "v2\ndirty\n").unwrap();
    (tmp, app)
}

/// #1235: clicking a changed submodule shows its commit range and dirty diff;
/// discarding an unstaged or staged submodule refuses without modifying it,
/// while a plain tracked sibling still discards normally.
#[test]
fn changed_submodule_shows_diff_and_refuses_discard_while_plain_file_discards() {
    let (_tmp, root) = repo_with_moved_dirty_submodule();
    let inner_head = git_stdout_untrimmed(&root.join("lib"), &["rev-parse", "HEAD"]);
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();

    app.source_control.entries = vec![crate::git::ChangeEntry {
        path: "lib".into(),
        kind: crate::git::ChangeKind::Modified,
        ..Default::default()
    }];
    app.set_sidebar_view(SidebarView::SourceControl);
    app.open_source_control_entry(0);
    assert!(!app.status.contains("failed"), "status: {}", app.status);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(std::path::Path::new("lib (submodule)"))
    );
    let text = app.editor.lines.join("\n");
    assert!(text.starts_with("Submodule lib "), "{text}");
    assert!(text.contains("> l2"), "the commit it moved to: {text}");
    assert!(
        text.contains("+dirty"),
        "and its uncommitted change: {text}"
    );

    app.pending_discard = Some(PendingDiscard {
        root: root.clone(),
        rel_path: "lib".into(),
        untracked: false,
        staged: false,
    });
    app.confirm_pending_discard();
    assert!(
        !app.status.starts_with("Discarded"),
        "status: {}",
        app.status
    );
    assert!(app.status.contains("submodule"), "status: {}", app.status);
    assert_eq!(
        git_stdout_untrimmed(&root.join("lib"), &["rev-parse", "HEAD"]),
        inner_head
    );
    assert_eq!(
        std::fs::read_to_string(root.join("lib/lib.txt")).unwrap(),
        "v2\ndirty\n"
    );

    app.pending_discard = Some(PendingDiscard {
        root: root.clone(),
        rel_path: "a.txt".into(),
        untracked: false,
        staged: false,
    });
    app.confirm_pending_discard();
    assert_eq!(app.status, "Discarded a.txt");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "one\n"
    );

    git_ok(&root, &["add", "lib"]);
    let err = crate::git::discard_path(&root, "lib", false, true).unwrap_err();
    assert!(err.contains("submodule"), "{err}");
}

/// The issue's fork setup (#1445): `up` with `main` and `feat`, cloned to
/// `clone` (so `origin`, with its `origin/HEAD`), plus `upstream` pointing
/// at `up` too, and `my/fork`, a remote whose name holds a `/`, carrying a
/// `solo` branch no other remote has.
fn clone_with_two_remotes() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let up = tmp.path().join("up");
    std::fs::create_dir(&up).unwrap();
    git_init(&up);
    git_ok(&up, &["commit", "-q", "--allow-empty", "-m", "i"]);
    git_ok(&up, &["branch", "feat"]);
    let fork = tmp.path().join("fork");
    git_ok(tmp.path(), &["clone", "-q", "up", "fork"]);
    git_ok(&fork, &["branch", "solo"]);
    git_ok(tmp.path(), &["clone", "-q", "up", "clone"]);
    let clone = tmp.path().join("clone");
    git_ok(&clone, &["remote", "add", "upstream", "../up"]);
    git_ok(&clone, &["remote", "add", "my/fork", "../fork"]);
    git_ok(&clone, &["fetch", "-q", "--all"]);
    (tmp, clone)
}

/// Open the Checkout picker on `clone`, type `query` and press Enter.
fn pick_branch(clone: &std::path::Path, query: &str) -> App {
    let mut app = App::new(clone.to_path_buf()).unwrap();
    app.open_branch_picker();
    for c in query.chars() {
        app.handle_branch_picker_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_branch_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app
}

/// #1445: the branch picker skips `origin/HEAD` pointers and remote copies of
/// local branches, tracks the exact remote picked when two remotes carry the
/// same branch, splits slash-containing remote names cleanly, and switches
/// plainly to local branches.
#[test]
fn branch_picker_filters_remote_heads_tracks_picked_remote_and_handles_slash_remotes() {
    let (_tmp, clone) = clone_with_two_remotes();
    let mut app = App::new(clone.clone()).unwrap();
    app.open_branch_picker();
    let shown: Vec<String> = app
        .branch_picker
        .as_ref()
        .expect("the picker opens")
        .branches
        .iter()
        .map(|b| b.display.clone())
        .collect();
    assert!(
        !shown.iter().any(|d| d == "origin" || d.ends_with("/HEAD")),
        "{shown:?}"
    );
    assert!(shown.contains(&"origin/feat".to_string()), "{shown:?}");
    assert!(shown.contains(&"upstream/feat".to_string()), "{shown:?}");
    assert!(
        !shown.iter().any(|d| d.ends_with("/main")),
        "local main hides remote copies: {shown:?}"
    );
    drop(app);

    let app = pick_branch(&clone, "upstream/feat");
    assert!(
        app.branch_picker.is_none(),
        "the switch worked: {}",
        app.status
    );
    assert_eq!(git_ok(&clone, &["branch", "--show-current"]), "feat");
    assert_eq!(
        git_ok(&clone, &["rev-parse", "--abbrev-ref", "feat@{upstream}"]),
        "upstream/feat"
    );

    let app = pick_branch(&clone, "my/fork/solo");
    assert!(
        app.branch_picker.is_none(),
        "the switch worked: {}",
        app.status
    );
    assert_eq!(git_ok(&clone, &["branch", "--show-current"]), "solo");
    assert_eq!(
        git_ok(&clone, &["rev-parse", "--abbrev-ref", "solo@{upstream}"]),
        "my/fork/solo"
    );

    let app = pick_branch(&clone, "main");
    assert!(app.branch_picker.is_none(), "{}", app.status);
    assert_eq!(git_ok(&clone, &["branch", "--show-current"]), "main");
}

/// Remote bases stay selectable when their local copies are behind
/// (#988). The checkout picker keeps its separate de-duplication rule.
#[test]
fn branch_picker_merges_the_fetched_upstream_even_with_a_local_copy() {
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, clone) = clone_with_two_remotes();
    let upstream = tmp.path().join("up");
    std::fs::write(upstream.join("teammate.txt"), "from upstream\n").unwrap();
    git_ok(&upstream, &["add", "teammate.txt"]);
    git_ok(&upstream, &["commit", "-m", "teammate"]);
    git_ok(&clone, &["fetch", "origin"]);
    let mut app = App::new(clone.clone()).unwrap();
    for action in [
        ScmAction::Rebase,
        ScmAction::CreateBranchFrom,
        ScmAction::Merge,
    ] {
        app.dispatch_scm_action(action);
        let picker = app.branch_picker.as_ref().unwrap();
        assert_eq!(
            picker.selected_existing_branch().as_deref(),
            Some("origin/main")
        );
        assert!(!picker.branches.iter().any(|b| b.display.ends_with("/HEAD")));
        if action == ScmAction::Merge {
            // A clone running elsewhere puts it off and keeps the choice.
            let (_running, rx) = std::sync::mpsc::channel();
            app.git_net_job = Some((String::from("clone"), clone.clone(), rx));
            app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                .unwrap();
            assert_eq!(app.status, "Git: clone is still running");
            assert!(app.branch_picker.is_some());
            app.git_net_job = None;
            app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                .unwrap();
        } else {
            app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
                .unwrap();
        }
    }
    wait_for_git_net(&mut app);
    assert_eq!(
        std::fs::read_to_string(clone.join("teammate.txt")).unwrap(),
        "from upstream\n"
    );
    assert_eq!(
        git_ok(&clone, &["rev-parse", "HEAD"]),
        git_ok(&upstream, &["rev-parse", "HEAD"])
    );
}

/// Selecting a local branch that shares its name with a tag passes
/// `refs/heads/<name>` so Merge, Rebase, and Create Branch From act on the
/// branch rather than resolving to the tag (#988).
#[test]
fn branch_picker_disambiguates_branch_from_same_named_tag() {
    use crate::widgets::scm_menu::ScmAction;
    let (tmp, _) = repo_with_seed("base\n");
    let repo = tmp.path();
    git_ok(repo, &["tag", "release"]);
    git_ok(repo, &["switch", "-c", "release"]);
    std::fs::write(repo.join("release.txt"), "from branch\n").unwrap();
    git_ok(repo, &["add", "release.txt"]);
    git_ok(repo, &["commit", "-m", "release branch commit"]);
    let branch_tip = git_ok(repo, &["rev-parse", "refs/heads/release"]);
    git_ok(repo, &["switch", "main"]);

    let mut app = App::new(repo.to_path_buf()).unwrap();
    app.dispatch_scm_action(ScmAction::Merge);
    let picker = app.branch_picker.as_mut().unwrap();
    for ch in "release".chars() {
        picker.push_char(ch);
    }
    assert_eq!(
        picker.selected_existing_branch().as_deref(),
        Some("release")
    );
    assert_eq!(
        picker.selected_existing_ref().as_deref(),
        Some("refs/heads/release")
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    wait_for_git_net(&mut app);
    assert_eq!(
        std::fs::read_to_string(repo.join("release.txt")).unwrap(),
        "from branch\n"
    );
    assert_eq!(git_ok(repo, &["rev-parse", "HEAD"]), branch_tip);
}

/// A modified file whose tab has unsaved edits, opened from Source Control
/// (#1572): `seed.txt` is `a = 2` on disk against `a = 1` at HEAD, and its
/// open tab reads `# a = 2`.
fn scm_app_with_an_unsaved_modified_file() -> (tempfile::TempDir, std::path::PathBuf, App, usize) {
    let (tmp, f) = repo_with_seed("a = 1\n");
    std::fs::write(&f, "a = 2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "# ");
    assert!(
        app.editor.dirty,
        "staging: the file's tab has unsaved edits"
    );
    assert!(wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    }));
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    (tmp, f, app, idx)
}

fn diff_tab_count(app: &App) -> usize {
    app.editor.iter_tabs().filter(|e| e.diff.is_some()).count()
}

/// #1572: opening the Source Control diff of an unsaved file shows the unsaved
/// buffer while leaving the dirty tab untouched, reuses the single diff tab,
/// refuses hunk staging until saved, and unlocks hunk staging once saved even
/// when rebuilt rows are identical.
#[test]
fn unsaved_file_scm_diff_shows_buffer_reuses_tab_and_gates_hunk_actions() {
    let (tmp, f, mut app, idx) = scm_app_with_an_unsaved_modified_file();
    app.open_source_control_entry(idx);
    app.open_source_control_entry(idx);
    app.open_source_control_entry(idx);
    assert_eq!(
        diff_tab_count(&app),
        1,
        "every click on the row must land on the one diff tab"
    );
    assert_eq!(app.editor.tab_count(), 2, "the file's tab and its diff");

    let diff = app.editor.diff.as_ref().expect("a diff view is open");
    assert_eq!(diff.left_lines, vec!["a = 1".to_string()], "HEAD on left");
    assert_eq!(
        diff.right_lines,
        vec!["# a = 2".to_string()],
        "right side shows the unsaved buffer, not disk"
    );
    assert!(diff.right_is_unsaved);

    let tab = app
        .editor
        .iter_tabs()
        .find(|e| e.diff.is_none() && e.path.as_deref() == Some(f.as_path()))
        .expect("the file's own tab is still open");
    assert!(tab.dirty, "its unsaved edits are kept");
    assert_eq!(tab.lines[0], "# a = 2");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a = 2\n");

    app.stage_hunk_at_caret();
    assert_eq!(
        app.status,
        "Save the file first: hunk actions apply to the file on disk"
    );
    assert!(
        git_stdout_untrimmed(tmp.path(), &["diff", "--cached", "--name-only"]).is_empty(),
        "unsaved text must never reach the index"
    );

    // Writing the exact displayed text keeps rows identical while clearing right_is_unsaved.
    std::fs::write(&f, "# a = 2\n").unwrap();
    let touched = std::collections::BTreeSet::from([f]);
    app.refresh_open_diff_views(false, &[], &touched);
    assert!(
        !app.editor.diff.as_ref().unwrap().right_is_unsaved,
        "the saved transition clears the marker even with identical rows"
    );
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged hunk in seed.txt");
}

/// #1572: Source Control diff finds an unsaved copy in an inactive split
/// group, while a clean file's tab is reused directly as the diff and allows
/// hunk staging.
#[test]
fn scm_diff_finds_unsaved_copy_in_inactive_split_and_reuses_clean_tab() {
    let (_tmp, _f, mut app, idx) = scm_app_with_an_unsaved_modified_file();
    app.split_editor();
    assert!(app.editor.dirty, "the split shares the live edits");
    app.open_source_control_entry(idx);
    let diff = app.editor.diff.as_ref().expect("a diff view is open");
    assert_eq!(
        diff.right_lines,
        vec!["# a = 2".to_string()],
        "the unsaved text from the other split, not the disk"
    );
    assert!(diff.right_is_unsaved, "hunk actions must refuse this view");

    let (tmp, f) = repo_with_seed("a = 1\n");
    std::fs::write(&f, "a = 2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    assert!(wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    }));
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.open_source_control_entry(idx);
    app.open_source_control_entry(idx);
    assert_eq!(app.editor.tab_count(), 1, "the clean tab becomes the diff");
    let diff = app.editor.diff.as_ref().expect("a diff view is open");
    assert_eq!(diff.right_lines, vec!["a = 2".to_string()]);
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged hunk in seed.txt");
}

/// #1610: Copy Permalink, Copy Head Link, and Open on Remote build the
/// expected GitHub line/range URLs and refuse unpushed commits or empty tabs.
#[test]
fn copy_permalink_links_selection_head_remote_and_refuses_unpushed_or_empty() {
    use crate::widgets::command_palette::Command;
    let (mut app, tmp, sha) = app_on_a_pushed_github_file();
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (1, 0),
        head: (3, 0),
    });
    app.run_command(Command::GitCopyPermalink);
    let want = format!("https://github.com/acme/widgets/blob/{sha}/src/main.rs#L2-L3");
    assert_eq!(app.status, format!("Copied {want}"));
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some(want.as_str())
    );
    app.editor.selection = None;
    app.editor.cursor_row = 3;
    app.run_command(Command::GitCopyHeadLink);
    assert_eq!(
        app.status,
        "Copied https://github.com/acme/widgets/blob/main/src/main.rs#L4"
    );
    app.run_command(Command::GitOpenOnRemote);
    assert_eq!(
        app.status,
        format!("Open https://github.com/acme/widgets/blob/{sha}/src/main.rs#L4")
    );

    let _ = git_succeeds(
        tmp.path(),
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    crate::clipboard::test_clip::mock_write("before");
    app.run_command(Command::GitCopyPermalink);
    assert_eq!(
        app.status,
        format!(
            "No link: commit {} is not on origin yet, so the link would not open: push it first",
            &sha[..7]
        )
    );
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("before")
    );

    let mut empty = App::new(tmp.path().to_path_buf()).unwrap();
    empty.run_command(Command::GitCopyPermalink);
    assert_eq!(empty.status, "Open a file to link to its lines");
}

/// #2629: the Source Control badge counts the same with and without
/// pictures, as VS Code's does: every row of every folder's repository. A
/// partly staged file is two rows (Staged Changes and Changes), and a change
/// in another workspace folder counts too (#161: work pending in a
/// background folder must never be invisible).
#[test]
fn the_source_control_badge_counts_every_row_in_every_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mk_repo = |name: &str| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "a@b"],
            vec!["config", "user.name", "a"],
        ] {
            git_ok(&dir, &args);
        }
        std::fs::write(dir.join("f.txt"), "one\n").unwrap();
        git_ok(&dir, &["add", "f.txt"]);
        git_ok(&dir, &["commit", "-q", "-m", "first"]);
        dir
    };
    // Folder A: f.txt partly staged (a staged edit and a later unstaged one).
    let a = mk_repo("repa");
    std::fs::write(a.join("f.txt"), "two\n").unwrap();
    git_ok(&a, &["add", "f.txt"]);
    std::fs::write(a.join("f.txt"), "three\n").unwrap();
    // Folder B: one unstaged edit.
    let b = mk_repo("repb");
    std::fs::write(b.join("f.txt"), "changed\n").unwrap();

    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    let b_canon = b.canonicalize().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let _ = app.drain_git_responses();
        app.sync_focus_flags();
        let a_dirty = app.git.status().dirty;
        let b_dirty = app.git_worker_for_root(&b_canon).status().dirty;
        if a_dirty && b_dirty {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "both repositories never reported their changes"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // With pictures: the count the badge picture is built for.
    app.refresh_activity_badges();
    assert_eq!(
        app.activity_badges[ActivityIcon::SourceControl as usize].count(),
        3,
        "two rows for the partly staged file in A, one for B's edit"
    );

    // Without pictures: the count drawn at the icon's bottom-right corner.
    assert!(!app.overlays.activity.has_images());
    let buf = draw_buffer(&mut app, 120, 40);
    let block = app.sidebar_areas.activity_icons[ActivityIcon::SourceControl];
    let corner = (
        block.x + block.width - 1,
        block.y + block.height.saturating_sub(1),
    );
    assert_eq!(buf[corner].symbol(), "3", "the same count as with pictures");
}

/// #2736: with two folders open, Initialize Repository initializes the folder
/// Source Control shows, transitions the panel into repo state, and never
/// re-runs `git init` when clicking where the button used to sit.
#[test]
fn initialize_repository_targets_shown_folder_and_prevents_reinit() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("repa");
    std::fs::create_dir(&a).unwrap();
    git_ok(&a, &["init", "-q"]);
    std::fs::write(a.join("f.txt"), "x\n").unwrap();
    let b = tmp.path().join("plain");
    std::fs::create_dir(&b).unwrap();
    std::fs::write(b.join("g.txt"), "y\n").unwrap();
    let mut app = App::new(a).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    let b = b.canonicalize().unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    app.editor.open_pinned(&b.join("g.txt")).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let _ = app.drain_git_responses();
        let _ = draw_buffer(&mut app, 140, 50);
        if app.active_scm_root == b && app.source_control.last_init_repo_button_area.width > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Source Control never showed the plain folder's card"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let btn = app.source_control.last_init_repo_button_area;
    let (x, y) = (btn.x + btn.width / 2, btn.y + 1);
    left_click(&mut app, x, y);
    assert!(
        b.join(".git").is_dir(),
        "the shown folder became a repository; status: {}",
        app.status
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !app.source_control.status.in_repo {
        let _ = app.drain_git_responses();
        assert!(
            std::time::Instant::now() < deadline,
            "the card stayed after Initialize"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = draw_buffer(&mut app, 140, 50);
    app.status.clear();
    left_click(&mut app, x, y);
    assert!(
        !app.status.starts_with("Initialized"),
        "a click where the button was ran git init again: {}",
        app.status
    );
}

/// Two open folders that are both repositories, with Source Control open
/// on the first and REPOSITORIES drawn: (temp dir, app, first, second).
fn scm_with_two_repositories() -> (
    tempfile::TempDir,
    App,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let tmp = tempfile::tempdir().unwrap();
    let mk_repo = |name: &str| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        crate::test_git::git_init_with_identity(&dir);
        std::fs::write(dir.join("f.txt"), "x\n").unwrap();
        dir.canonicalize().unwrap()
    };
    let (a, b) = (mk_repo("repa"), mk_repo("repb"));
    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    app.set_sidebar_view(SidebarView::SourceControl);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let _ = app.drain_git_responses();
        app.sync_focus_flags();
        draw(&mut app, 120, 40);
        if app.source_control.repo_row_areas.len() == 2 && app.source_control.status.in_repo {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "REPOSITORIES never drew both rows"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    (tmp, app, a, b)
}

/// Source Control open on `app`'s folder, drawn at `w` x `h` until git
/// has answered for it, so the no-repository card has the keys.
fn scm_card_ready(app: &mut App, w: u16, h: u16) {
    app.set_sidebar_view(SidebarView::SourceControl);
    app.sync_focus_flags();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let _ = app.drain_git_responses();
        draw(app, w, h);
        if app.source_control.status_known {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "git never answered for the folder"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    draw(app, w, h);
}

/// #871 step 5b / #161: REPOSITORIES is the first Tab stop, moves its focused
/// selection band with the keyboard cursor, switches and pins on Enter/Space
/// or row click, and hands focus back when clicking the message input.
#[test]
fn repositories_rows_keyboard_selection_band_and_click_focus() {
    let (_tmp, mut app, a, b) = scm_with_two_repositories();
    let rows = app.source_control.repo_row_areas.clone();
    let bg = |app: &mut App, row: usize| {
        let buf = draw_buffer(app, 120, 40);
        let r = rows[row].0;
        buf[(r.x + r.width / 2, r.y)].bg
    };
    let shown_unkeyed = bg(&mut app, 0);
    let other_unkeyed = bg(&mut app, 1);
    assert_ne!(shown_unkeyed, other_unkeyed, "the shown row has the band");

    assert_eq!(app.source_control.keys, KeyStop::Message);
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(app.source_control.keys, KeyStop::Repositories);
    assert_eq!(app.active_scm_root, a);
    assert_eq!(app.source_control.repo_cursor, 0, "on the shown row");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.source_control.repo_cursor, 1);

    let shown_keyed = bg(&mut app, 0);
    let cursor_keyed = bg(&mut app, 1);
    assert_eq!(shown_keyed, other_unkeyed, "the band left the shown row");
    assert_ne!(cursor_keyed, shown_unkeyed, "keyed band wears the focus");
    assert_ne!(cursor_keyed, other_unkeyed, "keyboard's row has the band");

    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.source_control.repo_cursor, 1, "stops at the last row");
    assert_eq!(app.active_scm_root, a, "moving shows nothing yet");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.active_scm_root, b, "Enter shows the row's repository");
    assert_eq!(app.scm_pin.as_ref(), Some(&b), "pinned, as a click pins");
    assert_eq!(app.source_control.keys, KeyStop::Repositories);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.source_control.repo_cursor, 0);
    press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
    assert_eq!(app.active_scm_root, a, "Space shows it too");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::Message);
    // Round the other way: from COMMITS, Tab comes back to REPOSITORIES.
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(app.source_control.keys, KeyStop::Commits);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::Repositories);

    let (rect, root) = app.source_control.repo_row_areas[1].clone();
    assert_eq!(root, b);
    left_click(&mut app, rect.x + 2, rect.y);
    let _ = app.drain_git_responses();
    assert_eq!(app.active_scm_root, b);
    assert_eq!(app.scm_pin.as_deref(), Some(b.as_path()));
    assert_eq!(app.source_control.keys, KeyStop::Repositories);
    assert_eq!(app.source_control.repo_cursor, 1);
    draw(&mut app, 120, 40);
    let input = app.source_control.last_input_area;
    left_click(&mut app, input.x + 2, input.y + 1);
    assert_eq!(app.source_control.keys, KeyStop::Message);
}

/// #871 step 5b: the no-repository card waits for git to answer before taking
/// keys, lifts its keyed button while focused on surfaces and plain themes,
/// offers Initialize when no subfolder repos exist, and hands keys to the
/// message box once initialized.
#[test]
fn no_repo_card_waits_for_git_lifts_keyed_button_and_inits_on_enter() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("plain_dir")).unwrap();
    std::fs::write(tmp.path().join("a.txt"), "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::SourceControl);
    app.sync_focus_flags();
    draw(&mut app, 120, 40);
    assert!(!app.source_control.status_known);
    assert_eq!(app.source_control.keys, KeyStop::Message);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        !tmp.path().join(".git").exists(),
        "Enter before git answered ran git init"
    );

    scm_card_ready(&mut app, 140, 50);
    assert!(app.source_control.nested_repos.is_empty());
    assert!(app.source_control.last_init_repo_button_area.width > 0);
    assert_eq!(app.source_control.keys, KeyStop::Card);
    assert_eq!(
        app.source_control.keyed_card_button(),
        Some(crate::widgets::source_control::CardButton::Initialize)
    );
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.source_control.message, "", "no hidden message box");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.keys, KeyStop::Card, "the only stop");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(tmp.path().join(".git").is_dir(), "status: {}", app.status);
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .status
        .in_repo));
    assert_eq!(app.source_control.keys, KeyStop::Message);

    for theme in [crate::theme::Theme::LOCH, crate::theme::Theme::DARK_BLUE] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme_visuals(theme);
        scm_card_ready(&mut app, 120, 40);
        let buf = draw_buffer(&mut app, 120, 40);
        let b = app.source_control.last_init_repo_button_area;
        let keyed = buf[(b.x + 1, b.y + 1)].bg;
        app.focus_pane(Pane::Editor);
        app.sync_focus_flags();
        let buf = draw_buffer(&mut app, 120, 40);
        let unkeyed = buf[(b.x + 1, b.y + 1)].bg;
        assert_ne!(keyed, unkeyed, "{theme:?}: the keys show on the button");
    }
}

/// #1227 / #871 step 5b: subfolder repos replace Initialize with Open buttons
/// (skipping hidden folders), Tab/arrows walk the buttons, and Enter or click
/// opens the chosen repository.
#[test]
fn nested_repos_card_lists_skips_hidden_walks_buttons_and_opens() {
    let (tmp, _) = nested_repo_1227();
    std::fs::create_dir(tmp.path().join("plain_dir")).unwrap();
    std::fs::create_dir_all(tmp.path().join(".hidden/.git")).unwrap();
    let other = tmp.path().join("zother");
    std::fs::create_dir(&other).unwrap();
    git_init_with_identity(&other);
    let sub_canon = tmp.path().join("sub").canonicalize().unwrap();
    let other_canon = other.canonicalize().unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    scm_card_ready(&mut app, 140, 50);
    assert_eq!(
        app.source_control.nested_repos,
        vec![
            (String::from("sub/"), sub_canon.clone()),
            (String::from("zother/"), other_canon.clone()),
        ],
        "hidden and plain folders are skipped"
    );
    assert_eq!(
        app.source_control.last_init_repo_button_area,
        Rect::default()
    );
    assert_eq!(app.source_control.nested_repo_button_areas.len(), 2);
    assert_eq!(app.source_control.keys, KeyStop::Card);
    assert_eq!(app.source_control.card_button, 0);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.card_button, 1);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.source_control.card_button, 0, "round again");
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(app.source_control.card_button, 1, "from the last");
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.source_control.card_button, 0);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), other_canon.as_path());

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    scm_card_ready(&mut app, 140, 50);
    let (btn, _) = app.source_control.nested_repo_button_areas[0].clone();
    left_click(&mut app, btn.x + btn.width / 2, btn.y + 1);
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), sub_canon.as_path());
}

/// #871: screen reader mode announces selected Source Control changes, picked
/// or collapsed COMMITS rows, REPOSITORIES rows, and the no-repository card.
#[test]
fn source_control_screen_reader_announcements_cover_changes_commits_repos_and_card() {
    use crate::git::{ChangeEntry, ChangeKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus = Pane::Tree;
    app.sidebar_view = SidebarView::SourceControl;
    let change = |path: &str, kind| ChangeEntry {
        path: path.into(),
        kind,
        additions: 1,
        deletions: 0,
    };
    app.source_control.entries = vec![
        change("app.py", ChangeKind::Modified),
        change("new.py", ChangeKind::StagedAdded),
    ];
    app.source_control.selected_change = None;
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Source Control, 2 changes");
    assert_eq!(snap.item, None, "nothing selected, nothing read");
    app.source_control.selected_change = Some(1);
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("new.py, added, staged")
    );
    app.source_control.selected_change = Some(0);
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("app.py, modified")
    );

    let (_tmp, mut app) = scm_with_history(3);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let read = |app: &App| {
        let snap = app.a11y_snapshot();
        (snap.focus, snap.item)
    };
    let picked = |app: &App| {
        let c = app.commit_graph.selected_commit().unwrap();
        format!("{}, by {}, {}", c.summary, c.author, c.short_hash)
    };
    let (focus, item) = read(&app);
    assert_eq!(focus, "Source Control, Commits, 3 commits");
    assert_eq!(item, Some(picked(&app)));
    assert!(item.unwrap().starts_with("change 2, by "));
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    let (_, item) = read(&app);
    assert!(item.as_deref().unwrap().starts_with("change 1, by "));
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        read(&app),
        (String::from("Source Control, Commits, collapsed"), None)
    );

    let (_tmp, mut app, _, _) = scm_with_two_repositories();
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    let (focus, item) = app.source_control_a11y();
    assert_eq!(focus, "Source Control, Repositories, 2 repositories");
    let item = item.unwrap();
    assert!(
        item.starts_with("repa, ") && item.ends_with(", selected"),
        "{item}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    scm_card_ready(&mut app, 120, 40);
    assert_eq!(
        app.source_control_a11y(),
        (
            String::from("Source Control, No repository detected"),
            Some(String::from("Initialize Repository, button"))
        )
    );
}

/// #871: Git: Initialize Repository from the palette refuses inside an
/// existing repository, inside a subfolder of a repository (even before
/// status arrives), and in a folder whose subfolders already hold repositories.
#[test]
fn initialize_repository_palette_guards_existing_nested_and_parent_repos() {
    use crate::command_registry::Command;
    let (_tmp, mut app) = scm_with_history(1);
    app.run_command(Command::GitInitializeRepository);
    assert!(
        app.status.ends_with("is already in a Git repository"),
        "{}",
        app.status
    );

    let tmp = make_committed_repo();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let mut app = App::new(sub.clone()).unwrap();
    assert!(!app.source_control.status_known, "git has not answered yet");
    app.run_command(Command::GitInitializeRepository);
    assert!(!sub.join(".git").exists(), "status: {}", app.status);
    assert!(
        app.status.ends_with("is already in a Git repository"),
        "{}",
        app.status
    );

    let (tmp, _) = nested_repo_1227();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(Command::GitInitializeRepository);
    assert!(!tmp.path().join(".git").exists(), "status: {}", app.status);
    assert!(app.status.contains("subfolders"), "{}", app.status);
}

/// The pointer is an I-beam over the commit message box, as over editor text,
/// and an arrow elsewhere in the Source Control view.
#[test]
fn the_pointer_is_an_i_beam_over_the_commit_message_box() {
    let (_tmp, mut app) = scm_ready_to_commit();
    draw(&mut app, 120, 40);
    let input = app.source_control.last_input_area;
    assert!(input.width > 0);
    assert_eq!(
        app.pointer_shape_at(input.x + 2, input.y + 1),
        crate::pointer_shape::PointerShape::Text
    );
    assert_eq!(
        app.pointer_shape_at(input.x + 2, input.bottom() + 3),
        crate::pointer_shape::PointerShape::Arrow
    );
}

/// A normalized match with an insertion and a deletion can add a display
/// row. A later selection must still stage only the file line shown (#1014).
#[test]
fn scm_diff_selection_after_whitespace_realignment_stages_the_shown_line() {
    use crate::widgets::diff::{DiffSide, DiffWhitespace};
    let (tmp, f) = repo_with_seed("a\nb\nc\nkeep\nlater\nlast\n");
    let root = tmp.path();
    std::fs::write(&f, "wrap\n  a\n  b\nkeep\nLATER\nLAST\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(|e| e.path == "seed.txt")));
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.open_source_control_entry(idx);
    let diff = app.editor.diff.as_mut().unwrap();
    diff.set_whitespace_mode(DiffWhitespace::Leading);
    assert_eq!(diff.total_rows(), 7);
    assert!(
        diff.raw_selection(0, 0).is_err(),
        "a split raw replacement needs an explicit choice"
    );
    diff.start_selection(DiffSide::Right, 5, 0);
    diff.extend_selection_to(5, 5);
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged selected lines in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "a\nb\nc\nkeep\nLATER\nlast\n"
    );
}

/// #1090: after staging part of a hunk via Stage Selected Ranges, both `U`
/// (unstage the staged portion) and `S` (stage the remaining unstaged portion)
/// on that hunk — and selected-line unstaging against a partially staged index
/// — must succeed instead of failing with "patch does not apply".
#[test]
fn partially_staged_hunk_supports_stage_and_unstage_hunk_and_selection() {
    let (tmp, f) = repo_with_seed("alpha\nbeta\ngamma\ndelta\nepsilon\n");
    let root = tmp.path();
    std::fs::write(&f, "alpha\nBETA\nGAMMA\nDELTA\nepsilon\n").unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    }));
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.open_source_control_entry(idx);

    // 1. Select only the GAMMA row (row 2) and stage it.
    {
        let diff = app.editor.diff.as_mut().expect("diff tab open");
        diff.start_selection(crate::widgets::diff::DiffSide::Right, 2, 0);
        diff.extend_selection_to(2, 5);
    }
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged selected lines in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nbeta\nGAMMA\ndelta\nepsilon\n"
    );

    // 2. Click inside the same hunk (row 1, zero-area selection) and press U:
    // unstages the staged GAMMA portion cleanly.
    {
        let diff = app.editor.diff.as_mut().unwrap();
        diff.start_selection(crate::widgets::diff::DiffSide::Right, 1, 0);
    }
    app.unstage_hunk_at_caret();
    assert_eq!(app.status, "Unstaged hunk in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nbeta\ngamma\ndelta\nepsilon\n",
        "U on partially staged hunk must unstage the staged portion"
    );

    // 3. Stage GAMMA again, then click row 2 (zero-area) and press S:
    // stages the remaining BETA and DELTA lines cleanly.
    {
        let diff = app.editor.diff.as_mut().unwrap();
        diff.start_selection(crate::widgets::diff::DiffSide::Right, 2, 0);
        diff.extend_selection_to(2, 5);
    }
    app.stage_hunk_at_caret();
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nbeta\nGAMMA\ndelta\nepsilon\n"
    );
    {
        let diff = app.editor.diff.as_mut().unwrap();
        diff.start_selection(crate::widgets::diff::DiffSide::Right, 2, 0);
    }
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged hunk in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nBETA\nGAMMA\nDELTA\nepsilon\n",
        "S on partially staged hunk must stage the remaining lines"
    );

    // 4. Select only GAMMA when BETA+GAMMA+DELTA are all staged, and press U:
    // unstages only GAMMA while leaving BETA and DELTA staged.
    {
        let diff = app.editor.diff.as_mut().unwrap();
        diff.start_selection(crate::widgets::diff::DiffSide::Right, 2, 0);
        diff.extend_selection_to(2, 5);
    }
    app.unstage_hunk_at_caret();
    assert_eq!(app.status, "Unstaged selected lines in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nBETA\ngamma\nDELTA\nepsilon\n",
        "U on selected line must unstage only that line even with neighbouring staged edits"
    );
}

/// Open `seed.txt`'s Source Control diff in `root` and put the caret on
/// its first hunk.
fn open_seed_diff(root: &std::path::Path) -> App {
    let mut app = App::new(root.to_path_buf()).unwrap();
    assert!(wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    }));
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.open_source_control_entry(idx);
    assert!(app.editor.diff.is_some(), "diff tab open");
    app
}

/// #1090 review: S on a diff drawn before the file changed on disk is
/// refused and redraws the diff, rather than staging the new text in the
/// place of what the reader saw; S on the redrawn diff then stages it.
#[test]
fn stage_hunk_refuses_a_view_older_than_the_file() {
    let (tmp, f) = repo_with_seed("alpha\nbeta\ngamma\n");
    let root = tmp.path();
    std::fs::write(&f, "alpha\nBETA\ngamma\n").unwrap();
    let mut app = open_seed_diff(root);
    std::fs::write(&f, "alpha\nYYYY\ngamma\n").unwrap();
    app.stage_hunk_at_caret();
    assert_eq!(app.status, crate::git::REFUSE_STALE);
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nbeta\ngamma\n",
        "nothing may reach the index"
    );
    let diff = app.editor.diff.as_ref().unwrap();
    assert!(
        diff.shows("alpha\nbeta\ngamma\n", "alpha\nYYYY\ngamma\n"),
        "the refusal redraws the view: {:?}",
        diff.right_lines
    );
    app.stage_hunk_at_caret();
    assert_eq!(app.status, "Staged hunk in seed.txt");
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nYYYY\ngamma\n"
    );
}

/// #1090 review: U on a diff drawn before HEAD moved is refused. Here a
/// commit made elsewhere records `BETA` and stages `Y` while the view still
/// shows `beta -> BETA`; unstaging off the old rows would drop `Y`.
#[test]
fn unstage_hunk_refuses_a_view_older_than_head() {
    let (tmp, f) = repo_with_seed("alpha\nbeta\ngamma\n");
    let root = tmp.path();
    std::fs::write(&f, "alpha\nBETA\ngamma\n").unwrap();
    let mut app = open_seed_diff(root);
    git_ok(root, &["commit", "-qam", "beta"]);
    std::fs::write(&f, "alpha\nY\ngamma\n").unwrap();
    git_ok(root, &["add", "seed.txt"]);
    std::fs::write(&f, "alpha\nBETA\ngamma\n").unwrap();
    app.unstage_hunk_at_caret();
    assert_eq!(app.status, crate::git::REFUSE_STALE);
    assert_eq!(
        git_stdout_untrimmed(root, &["show", ":0:seed.txt"]),
        "alpha\nY\ngamma\n",
        "the staged Y stays"
    );
}

/// Opens the Source Control row of `seed.txt` in `section`, once it is there.
fn open_seed_row(app: &mut App, section: crate::git::ChangeSection) {
    let is_row = |e: &crate::git::ChangeEntry| e.path == "seed.txt" && e.kind.section() == section;
    app.active_git_bypass_debounce();
    app.refresh_git_status_debounced();
    assert!(wait_for_changes(app, |a| a
        .source_control
        .entries
        .iter()
        .any(is_row)));
    let row = app.source_control.entries.iter().position(is_row).unwrap();
    app.open_source_control_entry(row);
}

/// #3307: a Staged Changes row shows HEAD against what is staged, not the
/// file, whose later edits the commit leaves out. A hunk can be unstaged
/// from it, and it follows the index.
#[test]
fn a_staged_row_shows_the_staged_version() {
    use crate::git::ChangeSection;
    let (tmp, f) = repo_with_seed("one\ntwo\n");
    std::fs::write(&f, "one\nTWO\n").unwrap();
    git_ok(tmp.path(), &["add", "seed.txt"]);
    std::fs::write(&f, "one\nTWO\nlater\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    open_seed_row(&mut app, ChangeSection::Staged);
    let diff = app.editor.diff.as_ref().unwrap();
    assert_eq!(diff.right_lines, ["one", "TWO"]);
    assert_eq!(diff.right_name().as_deref(), Some("seed.txt (staged)"));
    assert!(!diff.right_is_editable());
    let screen = draw_screen(&mut app, 140, 30);
    assert!(screen.contains("seed.txt (staged)"), "{screen}");

    // The file's own row still shows the file.
    open_seed_row(&mut app, ChangeSection::Changes);
    let diff = app.editor.diff.as_ref().unwrap();
    assert_eq!(diff.right_lines, ["one", "TWO", "later"]);
    assert_eq!(diff.right_name().as_deref(), Some("seed.txt"));

    // An index that moves on moves the open view with it.
    open_seed_row(&mut app, ChangeSection::Staged);
    git_ok(tmp.path(), &["add", "seed.txt"]);
    assert!(app.refresh_open_diff_views(true, &[], &no_paths()));
    let diff = app.editor.diff.as_ref().unwrap();
    assert_eq!(diff.right_lines, ["one", "TWO", "later"]);

    app.jump_diff_change(true);
    app.request_revert_hunk_at_caret();
    assert!(app.pending_revert_hunk.is_none());
    assert!(app.status.contains("staged version"), "{}", app.status);
    app.unstage_hunk_at_caret();
    assert!(app.status.starts_with("Unstaged hunk"), "{}", app.status);
    assert_eq!(
        git_stdout_untrimmed(tmp.path(), &["show", ":seed.txt"]),
        "one\ntwo\n"
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\nTWO\nlater\n");
}

/// #3308: with something staged, the unsaved-changes prompt says that the
/// edits it saves stay out of the commit; without, it does not.
#[test]
fn the_unsaved_prompt_says_saved_edits_stay_unstaged() {
    const NOTE: &str = "Saving does not stage";
    let (tmp, mut app) = scm_with_unsaved_tab();
    app.commit_source_control();
    let screen = draw_screen(&mut app, 120, 40);
    assert!(screen.contains("Save All & Commit"), "{screen}");
    assert!(!screen.contains(NOTE), "nothing is staged: {screen}");
    app.cancel_pending_unsaved_scm();

    git_ok(tmp.path(), &["add", "seed.txt"]);
    app.active_git_bypass_debounce();
    app.refresh_git_status_debounced();
    assert!(wait_for_changes(&mut app, |a| a
        .source_control
        .entries
        .iter()
        .any(|e| e.kind.section() == crate::git::ChangeSection::Staged)));
    app.commit_source_control();
    for (w, h) in [(120, 40), (70, 30)] {
        let screen = draw_screen(&mut app, w, h);
        assert!(screen.contains(NOTE), "{screen}");
        assert!(screen.contains("[Esc]"), "the keys stay in view: {screen}");
    }
    // Unstaged since, and not known yet: the commit then takes the edits too.
    let screen = draw_screen(&mut app, 160, 40);
    assert!(
        screen.contains("While anything is staged, Commit"),
        "{screen}"
    );
    app.cancel_pending_unsaved_scm();
    app.commit_all_source_control();
    assert!(!app.pending_unsaved_scm.as_ref().unwrap().staged_only);
}

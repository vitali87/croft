//! The explorer: the file tree, its marks, drag and drop, file operations and
//! explorer views.

use super::*;

/// Boot default theme + explorer gradient focus, plus Explorer filename
/// legibility on dark and light themes (#217).
#[test]
fn explorer_default_focus_and_theme_legibility() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), "").unwrap();

    // Regression: the explorer auto-focuses at startup with the default brand
    // theme's gradient focus active on the first frame.
    let boot = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(boot.theme, crate::theme::Theme::LOCH);
    assert!(boot.theme.gradient(), "the default is a brand theme");
    assert!(
        side_view_has_keys(&boot, SidebarView::Explorer),
        "explorer should boot focused"
    );

    // #217: under Croft Light, Explorer file names must be dark (not bare White);
    // under dark themes they stay white.
    for (theme, want_dark) in [
        (crate::theme::Theme::DARK_BLUE, false),
        (crate::theme::Theme::from_id("light"), true),
    ] {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme(theme);
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let buf = term.backend().buffer();
        let mut found = None;
        'rows: for y in 0..40u16 {
            for x in 0..40u16 {
                if buf[(x, y)].symbol() == "a"
                    && buf[(x + 1, y)].symbol() == "l"
                    && buf[(x + 2, y)].symbol() == "p"
                    && buf[(x + 3, y)].symbol() == "h"
                {
                    found = Some((x, y));
                    break 'rows;
                }
            }
        }
        let (x, y) = found.expect("alpha.rs must be visible in the Explorer");
        let fg = buf[(x, y)].fg;
        if want_dark {
            let ratatui::style::Color::Rgb(r, g, b) = fg else {
                panic!("light tree names must resolve to Rgb, got {fg:?}")
            };
            let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
            assert!(luma < 128.0, "tree name must be dark on white, got {fg:?}");
        } else {
            assert_eq!(
                fg,
                ratatui::style::Color::White,
                "dark themes keep the historical white tree names"
            );
        }
    }
}

/// #147 + #539: the PRIMARY instance's poll walks EVERY root's expanded rows,
/// so a multi-root workspace's secondary folders reach the noise classifier
/// matching neither of the primary's own roots. Measured whole, a secondary
/// folder at `<tmp>/build/second` had its `build` ancestor make every change
/// under it read as noise: the poll refreshed the tree but reported
/// `finder_relevant = false`, so the Cmd+P index stayed stale for that folder
/// for as long as it was open.
#[test]
fn poll_classifies_a_secondary_root_against_the_root_that_owns_it() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let secondary = tmp.path().join("build/second");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&secondary).unwrap();
    let mut app = App::new(primary.clone()).unwrap();
    // The watcher is off: this is the POLL's question, and leaving events on
    // would let them answer it instead.
    app.fs_watch.disable();
    app.tree.add_root(secondary.clone());

    // Baseline every expanded dir, so the next poll sees ONLY what moves
    // after it. Without this the primary's own row is "changed" too and
    // would set `finder_relevant` on its own, hiding the secondary entirely.
    app.fs_watch.force_poll_due();
    let _ = app.fs_watch.poll(&mut app.tree, &[], &[]);

    std::fs::write(secondary.join("a.rs"), b"fn main() {}").unwrap();
    app.fs_watch.force_poll_due();
    let poll = app.fs_watch.poll(&mut app.tree, &[], &[]);

    assert!(
        poll.dirs_changed,
        "precondition: the write moved the secondary root's mtime"
    );
    assert!(
        poll.finder_relevant,
        "a secondary workspace folder is workspace content, whatever its own \
         path is spelled under"
    );
}

/// #1486: the poll stamps every folder a compact row folds in, so a file
/// added to `main` splits `src/main/java/com/acme` with no watcher, and
/// `disable_compact_folders` lists every level again at once.
#[test]
fn the_poll_splits_a_compact_row_and_the_setting_unfolds_it() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("main/java/com/acme")).unwrap();
    std::fs::write(src.join("main/java/com/acme/App.java"), "").unwrap();
    std::fs::write(tmp.path().join("README.md"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.fs_watch.disable();
    let row = app.tree.row_of(&src).unwrap();
    app.tree.select(row);
    app.tree.expand_selected();
    assert_eq!(app.tree.nodes[row].label(), "src/main/java/com/acme");
    app.focus_pane(Pane::Tree);
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("src/main/java/com/acme"),
        "a screen reader hears the row as shown"
    );
    app.fs_watch.force_poll_due();
    let _ = app.fs_watch.poll(&mut app.tree, &[], &[]);

    std::fs::write(src.join("main/Other.java"), "").unwrap();
    app.fs_watch.force_poll_due();
    assert!(app.fs_watch.poll(&mut app.tree, &[], &[]).dirs_changed);
    let label = |app: &App, path: &Path| app.tree.nodes[app.tree.row_of(path).unwrap()].label();
    assert_eq!(label(&app, &src), "src/main");
    assert_eq!(label(&app, &src.join("main/java")), "java/com/acme");

    app.apply_merged_settings(&crate::prefs::Prefs {
        disable_compact_folders: true,
        ..Default::default()
    });
    assert_eq!(label(&app, &src), "src");
    assert_eq!(label(&app, &src.join("main/java/com")), "com");
}

fn dir_node(path: &Path) -> crate::widgets::file_tree::Node {
    crate::widgets::file_tree::Node {
        path: path.to_path_buf(),
        depth: 1,
        is_dir: true,
        expanded: false,
        loaded: false,
        folded: 0,
        symlink: None,
    }
}

/// Tree context menu entries for files, subfolders (including nested create
/// target and Make root), empty space, workspace root, clipboard Paste, and
/// Reveal in Finder placement/gating/shortcut hint.
#[test]
fn tree_context_menu_targets_clipboard_and_reveal() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("hello.txt");
    std::fs::write(&f, "hi").unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let nested = tmp.path().join("a").join("b").join("c");
    std::fs::create_dir_all(&nested).unwrap();

    fn labels_of(items: &[(String, MenuAction)]) -> Vec<&str> {
        items.iter().map(|(s, _)| s.as_str()).collect()
    }

    // Single file: full menu without Make root, plus Reveal in Finder gating.
    let fn_node = file_node(&f);
    let f_target = f.parent().unwrap().to_path_buf();
    let mut items = build_tree_context_menu_items(
        Some(&fn_node),
        tmp.path(),
        std::slice::from_ref(&f),
        &f_target,
        None,
        None,
    );
    assert_eq!(
        labels_of(&items),
        [
            "New File",
            "New Folder",
            "Open to the Side",
            "Open in Integrated Terminal",
            "Cut",
            "Copy",
            "Copy Path",
            "Copy Relative Path",
            "Rename",
            "Select for Compare",
            "Delete",
        ],
    );
    assert!(matches!(&items[0].1, MenuAction::Create(CreateKind::File)));
    assert!(matches!(
        &items[1].1,
        MenuAction::Create(CreateKind::Folder)
    ));
    assert!(
        matches!(&items[4].1, MenuAction::Cut(ps) if ps.as_slice() == std::slice::from_ref(&f))
    );
    assert!(
        matches!(&items[5].1, MenuAction::Copy(ps) if ps.as_slice() == std::slice::from_ref(&f))
    );
    assert!(matches!(&items[8].1, MenuAction::Rename(p) if p == &f));
    assert!(matches!(&items[9].1, MenuAction::SelectForCompare(p) if p == &f));
    assert!(
        matches!(&items[10].1, MenuAction::Delete { paths } if paths.as_slice() == std::slice::from_ref(&f))
    );

    // Remote SSH omits Reveal in Finder; local macOS inserts it right after New Folder.
    maybe_add_reveal_in_file_manager(&mut items, Some(f.as_path()), false, true, false);
    assert!(
        !items
            .iter()
            .any(|(_, a)| matches!(a, MenuAction::RevealInFinder(_))),
        "remote session must omit Reveal in Finder"
    );
    maybe_add_reveal_in_file_manager(&mut items, Some(f.as_path()), true, true, false);
    assert_eq!(items[2].0, "Reveal in Finder");
    assert!(matches!(&items[2].1, MenuAction::RevealInFinder(p) if p == &f));
    assert_eq!(
        shortcut_for(&MenuAction::RevealInFinder(PathBuf::from("/tmp/x"))),
        Some("⌥⌘R")
    );

    // Subfolder: offers Make root carrying its path; adds Paste when clipboard is set.
    let sub_node = dir_node(&sub);
    let sub_items = build_tree_context_menu_items(
        Some(&sub_node),
        tmp.path(),
        std::slice::from_ref(&sub),
        &sub,
        None,
        None,
    );
    assert_eq!(
        labels_of(&sub_items),
        [
            "New File",
            "New Folder",
            "Find in Folder…",
            "Open in Integrated Terminal",
            "Cut",
            "Copy",
            "Copy Path",
            "Copy Relative Path",
            "Rename",
            "Make root",
            "Delete",
        ],
    );
    assert!(
        sub_items
            .iter()
            .any(|(_, a)| matches!(a, MenuAction::MakeRoot(p) if p == &sub))
    );

    let cut_clip = ExplorerClipboard {
        mode: ExplorerClipMode::Cut,
        paths: vec![tmp.path().join("a.txt")],
    };
    let sub_paste_items = build_tree_context_menu_items(
        Some(&sub_node),
        tmp.path(),
        std::slice::from_ref(&sub),
        &sub,
        Some(&cut_clip),
        None,
    );
    assert_eq!(
        labels_of(&sub_paste_items),
        [
            "New File",
            "New Folder",
            "Find in Folder…",
            "Open in Integrated Terminal",
            "Cut",
            "Copy",
            "Paste",
            "Copy Path",
            "Copy Relative Path",
            "Rename",
            "Make root",
            "Delete",
        ],
    );

    // Deeply nested folder resolves create_target_dir_for to itself and offers create entries.
    let nested_node = dir_node(&nested);
    let resolved_target =
        crate::widgets::file_tree::create_target_dir_for(Some(&nested_node), tmp.path());
    assert_eq!(
        resolved_target, nested,
        "right-click on a nested folder must target the folder itself"
    );
    let nested_items = build_tree_context_menu_items(
        Some(&nested_node),
        tmp.path(),
        std::slice::from_ref(&nested),
        &resolved_target,
        None,
        None,
    );
    let nested_labels = labels_of(&nested_items);
    assert!(nested_labels.contains(&"New File") && nested_labels.contains(&"New Folder"));

    // Empty space: create entries only (plus Paste when clipboard set), never Reveal in Finder.
    let mut empty_items =
        build_tree_context_menu_items(None, tmp.path(), &[], tmp.path(), None, None);
    assert_eq!(labels_of(&empty_items), ["New File", "New Folder"]);
    assert!(matches!(
        empty_items[0].1,
        MenuAction::Create(CreateKind::File)
    ));
    assert!(matches!(
        empty_items[1].1,
        MenuAction::Create(CreateKind::Folder)
    ));
    maybe_add_reveal_in_file_manager(&mut empty_items, None, true, true, false);
    assert!(
        !empty_items
            .iter()
            .any(|(_, a)| matches!(a, MenuAction::RevealInFinder(_)))
    );

    let copy_clip = ExplorerClipboard {
        mode: ExplorerClipMode::Copy,
        paths: vec![tmp.path().join("x.txt")],
    };
    let empty_paste =
        build_tree_context_menu_items(None, tmp.path(), &[], tmp.path(), Some(&copy_clip), None);
    assert_eq!(labels_of(&empty_paste), ["New File", "New Folder", "Paste"]);

    // Workspace root: cannot be renamed or deleted.
    let root_node = dir_node(tmp.path());
    let root_items =
        build_tree_context_menu_items(Some(&root_node), tmp.path(), &[], tmp.path(), None, None);
    assert_eq!(
        labels_of(&root_items),
        [
            "New File",
            "New Folder",
            "Find in Folder…",
            "Open in Integrated Terminal",
            "Copy Path",
            "Copy Relative Path"
        ]
    );
}

/// #1028: Explorer context menu and actions cover Copy Path / Copy Relative
/// Path (single + multi-selection), Find in Folder…, Open in Integrated
/// Terminal, Open to the Side, and local Linux Open Containing Folder.
#[test]
fn explorer_context_menu_and_actions_cover_copy_find_terminal_side_and_linux_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let src = root.join("src");
    let other_src = root.join("other/src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&other_src).unwrap();
    let a = src.join("a.rs");
    let b = src.join("b.rs");
    std::fs::write(&a, "fn a() {}\n").unwrap();
    std::fs::write(&b, "fn b() {}\n").unwrap();
    std::fs::write(other_src.join("c.rs"), "fn c() {}\n").unwrap();

    // 1) Local Linux offers "Open Containing Folder"; remote withholds it.
    let n = file_node(&a);
    let mut linux_items =
        build_tree_context_menu_items(Some(&n), &root, std::slice::from_ref(&a), &src, None, None);
    maybe_add_reveal_in_file_manager(&mut linux_items, Some(a.as_path()), true, false, true);
    assert_eq!(linux_items[2].0, "Open Containing Folder");
    assert!(matches!(&linux_items[2].1, MenuAction::RevealInFinder(p) if p == &a));
    let mut remote_linux =
        build_tree_context_menu_items(Some(&n), &root, std::slice::from_ref(&a), &src, None, None);
    maybe_add_reveal_in_file_manager(&mut remote_linux, Some(a.as_path()), false, false, true);
    assert!(
        !remote_linux
            .iter()
            .any(|(_, act)| matches!(act, MenuAction::RevealInFinder(_)))
    );

    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&a).unwrap();

    // 2) Open to the Side creates a split when unsplit and opens the file in
    //    the side group without replacing the first file.
    assert!(!app.editor_layout.is_split());
    app.dispatch_menu_action(MenuAction::OpenToSide(b.clone()), src.clone());
    assert!(app.editor_layout.is_split(), "Open to the Side must split");
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert!(app.focus == Pane::Editor);

    // Reuse the neighbour and keep focus on the originating editor when
    // opening a stale menu target fails.
    app.open_file_to_side(root.join("gone.txt"));
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    app.open_file_to_side(a.clone());
    assert_eq!(app.editor_layout.leaf_count(), 2);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));

    // 3) Find in Folder scopes Search's "files to include" to `./src`, which
    //    matches files under `src/` and rejects `other/src/`.
    app.dispatch_menu_action(MenuAction::FindInFolder(src.clone()), src.clone());
    assert_eq!(app.sidebar_view, SidebarView::Search);
    assert!(app.search.details_open);
    assert_eq!(app.search.include, "./src");
    let filter = crate::search::PathFilter::new(&app.search.include, "");
    assert!(filter.allows(&root, &a));
    assert!(!filter.allows(&root, &other_src.join("c.rs")));

    // 4) Open in Integrated Terminal spawns a new terminal pane and focuses it.
    let panes_before = app.terminals.len();
    app.open_in_integrated_terminal(root.join("gone"));
    assert_eq!(app.terminals.len(), panes_before);
    app.bottom_panel_tab = BottomPanelTab::Problems;
    app.dispatch_menu_action(MenuAction::OpenInTerminal(src.clone()), src.clone());
    assert_eq!(app.terminals.len(), panes_before + 1);
    assert!(app.bottom_panel_tab == BottomPanelTab::Terminal);
    assert!(app.show_terminal);
    assert!(app.focus == Pane::Terminal);
    assert!(app.status.contains("Opened terminal in"));

    // 4b) With a deferred Zen terminal session, Open in Integrated Terminal
    //     restores the saved panel first instead of overwriting it.
    let session_file = tmp.path().join("terminal-sessions.json");
    app.terminal_session_path = session_file.clone();
    app.terminals[0].set_manual_name(Some(String::from("saved-pane")));
    app.save_terminal_session();
    let saved_count = app.terminals.len();
    let mut zen = App::new(root.clone()).unwrap();
    zen.terminal_session_path = session_file;
    zen.terminal_restore_respawns = true;
    zen.terminal_session_unrestored = true;
    zen.open_in_integrated_terminal(src.clone());
    assert!(!zen.terminal_session_unrestored);
    assert_eq!(zen.terminals.len(), saved_count + 1);
    assert!(
        zen.terminals.iter().any(|t| t.label() == "saved-pane"),
        "saved terminal pane must be restored before inserting new pane"
    );

    // 5) Multi-selection Copy Path & Copy Relative Path join paths with `\n`.
    app.dispatch_menu_action(
        MenuAction::CopyExplorerPaths {
            paths: vec![a.clone(), b.clone()],
            relative: false,
        },
        src.clone(),
    );
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some(format!("{}\n{}", a.display(), b.display()).as_str())
    );
    app.dispatch_menu_action(
        MenuAction::CopyExplorerPaths {
            paths: vec![a.clone(), b.clone()],
            relative: true,
        },
        src.clone(),
    );
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some("src/a.rs\nsrc/b.rs")
    );
}

/// #1028 review fix: `open_file_to_side` never opens a stale disk copy beside
/// an unsaved buffer — it focuses the live dirty tab when it is the only tab,
/// and moves the live dirty tab into the side split when another tab remains.
#[test]
fn open_file_to_side_preserves_unsaved_buffer_without_opening_stale_disk_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let a = root.join("a.rs");
    let b = root.join("b.rs");
    std::fs::write(&a, "saved_a\n").unwrap();
    std::fs::write(&b, "saved_b\n").unwrap();

    let mut app = App::new(root).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.editor.open_pinned(&a).unwrap();
    app.editor.insert_str("UNSAVED ");
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines[0], "UNSAVED saved_a");

    // Sole tab in unsplit editor: focuses the existing dirty tab without
    // opening a stale disk copy beside it.
    app.open_file_to_side(a.clone());
    assert!(!app.editor_layout.is_split());
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.lines[0], "UNSAVED saved_a");
    assert!(app.editor.dirty);

    // With another tab open in the group, opening the dirty file to the side
    // moves the live dirty buffer into the new split while keeping b.rs on the left.
    app.editor.open_pinned(&b).unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    app.open_file_to_side(a.clone());
    assert!(app.editor_layout.is_split());
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.lines[0], "UNSAVED saved_a");
    assert!(app.editor.dirty);
    let left = app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!(left.path.as_deref(), Some(b.as_path()));
}

/// #1028: Explorer keyboard chords copy absolute/relative paths (single and
/// multi-selection) and open Find in Folder.
#[test]
fn explorer_shortcuts_copy_paths_and_find_in_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let f1 = root.join("alpha.txt");
    let f2 = root.join("beta.txt");
    std::fs::write(&f1, "a\n").unwrap();
    std::fs::write(&f2, "b\n").unwrap();

    let mut app = App::new(root.clone()).unwrap();
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Tree);

    // Select `alpha.txt` and press Ctrl+Alt+C (Copy Path) and Shift+Alt+C.
    let idx1 = app.tree.nodes.iter().position(|n| n.path == f1).unwrap();
    app.tree.select_replace(idx1);
    app.handle_key(key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some(f1.display().to_string().as_str())
    );

    app.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(f1.as_path()));
    assert!(app.editor_layout.is_split());
    assert!(!app.editor.preview);
    app.focus_pane(Pane::Tree);

    // Multi-select `alpha.txt` + `beta.txt`: Shift+Alt+C copies both paths,
    // Ctrl+K Ctrl+Shift+C copies both relative paths.
    app.tree.marked.insert(f1.clone());
    app.tree.marked.insert(f2.clone());
    app.handle_key(key(
        KeyCode::Char('C'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some(format!("{}\n{}", f1.display(), f2.display()).as_str())
    );
    let primary = if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    };
    app.handle_key(key(KeyCode::Char('k'), primary)).unwrap();
    app.handle_key(key(KeyCode::Char('C'), primary | KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some("alpha.txt\nbeta.txt")
    );

    // Select `src` folder and press Shift+Alt+F -> Find in Folder.
    let src_idx = app.tree.nodes.iter().position(|n| n.path == src).unwrap();
    app.tree.select_replace(src_idx);
    app.handle_key(key(
        KeyCode::Char('F'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Search);
    assert_eq!(app.search.include, "./src");
    assert!(app.search.details_open);
}

/// Find in Folder must not widen a search (or Replace All) into a sibling
/// with a glob-looking name or into a different workspace root (#1028).
#[test]
fn explorer_folder_scope_handles_literal_names_and_workspace_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let first = base.join("one");
    let second = base.join("two");
    let special = first.join("a,b[1] *");
    for path in [&special, &first.join("src"), &second.join("src")] {
        std::fs::create_dir_all(path).unwrap();
    }
    let mut app = App::new(first.clone()).unwrap();
    app.search.exclude = "*.txt".into();
    app.find_in_folder(special.clone());
    let filter = crate::search::PathFilter::new(&app.search.include, &app.search.exclude);
    assert!(filter.allows(&first, &special.join("example.rs")));
    assert!(!filter.allows(&first, &special.join("example.txt")));
    assert!(!filter.allows(&first, &first.join("a/example.rs")));
    assert!(!filter.allows(&first, &first.join("b1 other/example.rs")));

    assert!(app.roots.add(second.clone()));
    app.find_in_folder(second.join("src"));
    let filter = crate::search::PathFilter::new(&app.search.include, "");
    assert!(!filter.is_empty());
    assert!(filter.allows(&second, &second.join("src/main.rs")));
    assert!(!filter.allows(&first, &first.join("src/main.rs")));
    assert!(!filter.allows(&second, &second.join("src2/main.rs")));
    app.copy_paths_to_clipboard(vec![first, second.join("src")], true);
    assert_eq!(crate::clipboard::last_copy().as_deref(), Some(".\nsrc"));
}

/// Tree context menu compare entries (anchor vs self, two-file selection, folder
/// exclusion), multi-selection delete count, and single-file viewer entry (#465).
#[test]
fn tree_context_menu_compare_viewer_and_multi_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    let dir = tmp.path().join("dir");
    let csv = tmp.path().join("data.csv");
    let md = tmp.path().join("notes.md");
    std::fs::write(&a, "v1").unwrap();
    std::fs::write(&b, "v2").unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(&csv, "a,b\n").unwrap();
    std::fs::write(&md, "# hi\n").unwrap();

    // Anchor present on another file offers both Compare with Selected and Select for Compare.
    let b_node = file_node(&b);
    let items = build_tree_context_menu_items(
        Some(&b_node),
        tmp.path(),
        std::slice::from_ref(&b),
        tmp.path(),
        None,
        Some(a.as_path()),
    );
    assert!(
        items
            .iter()
            .any(|(_, act)| matches!(act, MenuAction::CompareWithSelected { .. })),
        "Compare with Selected must be offered when another file is anchored"
    );
    assert!(
        items
            .iter()
            .any(|(_, act)| matches!(act, MenuAction::SelectForCompare(_))),
        "Select for Compare must always be offered for single files"
    );

    // Same file as anchor hides Compare with Selected.
    let a_node = file_node(&a);
    let self_items = build_tree_context_menu_items(
        Some(&a_node),
        tmp.path(),
        std::slice::from_ref(&a),
        tmp.path(),
        None,
        Some(a.as_path()),
    );
    assert!(
        !self_items
            .iter()
            .any(|(_, act)| matches!(act, MenuAction::CompareWithSelected { .. })),
        "Compare with Selected must not appear against itself"
    );

    // Two selected files offer Compare Selected (with payload) and Delete 2 items.
    let two_items = build_tree_context_menu_items(
        Some(&a_node),
        tmp.path(),
        &[a.clone(), b.clone()],
        tmp.path(),
        None,
        None,
    );
    let two_labels: Vec<&str> = two_items.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        two_labels,
        [
            "New File",
            "New Folder",
            "Cut",
            "Copy",
            "Copy Path",
            "Copy Relative Path",
            "Compare Selected",
            "Delete 2 items",
        ],
    );
    let compare = two_items
        .iter()
        .find(|(s, _)| s == "Compare Selected")
        .expect("Compare Selected must be offered for a two-file selection");
    assert!(matches!(
        compare.1,
        MenuAction::CompareWithSelected { ref anchor, ref other }
            if anchor == &a && other == &b
    ));

    // Selection including a folder hides Compare Selected.
    let mixed_items = build_tree_context_menu_items(
        Some(&a_node),
        tmp.path(),
        &[a.clone(), dir.clone()],
        tmp.path(),
        None,
        None,
    );
    assert!(
        !mixed_items.iter().any(|(s, _)| s == "Compare Selected"),
        "Compare Selected must not appear when a folder is selected"
    );

    // #465: external viewer entry appears right after Rename for a single matching file only.
    let viewer_for = |file: &Path| {
        (file.extension().and_then(|e| e.to_str()) == Some("csv"))
            .then(|| (String::from("Open in csvlens"), String::from("csvlens")))
    };
    let target = tmp.path().to_path_buf();
    let csv_node = file_node(&csv);
    let csv_items = build_tree_context_menu_items_with(
        Some(&csv_node),
        tmp.path(),
        std::slice::from_ref(&csv),
        &target,
        None,
        None,
        viewer_for,
    );
    let csv_labels: Vec<&str> = csv_items.iter().map(|(s, _)| s.as_str()).collect();
    let at = csv_labels
        .iter()
        .position(|l| *l == "Open in csvlens")
        .expect("a csv gets the viewer entry");
    assert_eq!(csv_labels[at - 1], "Rename", "it follows Rename");
    assert!(
        matches!(&csv_items[at].1, MenuAction::OpenInViewer(id, p) if id == "csvlens" && p == &csv)
    );

    let md_node = file_node(&md);
    let md_items = build_tree_context_menu_items_with(
        Some(&md_node),
        tmp.path(),
        std::slice::from_ref(&md),
        &target,
        None,
        None,
        viewer_for,
    );
    assert!(!md_items.iter().any(|(l, _)| l == "Open in csvlens"));

    let both = [csv.clone(), md.clone()];
    let multi_viewer_items = build_tree_context_menu_items_with(
        Some(&csv_node),
        tmp.path(),
        &both,
        &target,
        None,
        None,
        viewer_for,
    );
    assert!(
        !multi_viewer_items
            .iter()
            .any(|(l, _)| l == "Open in csvlens"),
        "a multi-selection gets no viewer entry"
    );
}

#[test]
fn explorer_shortcut_predicates_recognise_expected_keys() {
    type KeyPred = fn(KeyEvent) -> bool;
    let cmd_shift = KeyModifiers::SUPER | KeyModifiers::SHIFT;
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let cases: [(&str, KeyPred, KeyCode, KeyModifiers, bool); 23] = [
        (
            "Cmd+f new file",
            is_tree_new_file_key,
            KeyCode::Char('f'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "Ctrl+F new file",
            is_tree_new_file_key,
            KeyCode::Char('F'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "bare f not new file",
            is_tree_new_file_key,
            KeyCode::Char('f'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Cmd+Shift+F not new file (falls through to Search)",
            is_tree_new_file_key,
            KeyCode::Char('F'),
            cmd_shift,
            false,
        ),
        (
            "Cmd+Shift+N new folder",
            is_tree_new_folder_key,
            KeyCode::Char('N'),
            cmd_shift,
            true,
        ),
        (
            "Ctrl+Shift+N new folder",
            is_tree_new_folder_key,
            KeyCode::Char('N'),
            ctrl_shift,
            true,
        ),
        (
            "Cmd+n not new folder",
            is_tree_new_folder_key,
            KeyCode::Char('n'),
            KeyModifiers::SUPER,
            false,
        ),
        (
            "Cmd+Shift+F not new folder",
            is_tree_new_folder_key,
            KeyCode::Char('F'),
            cmd_shift,
            false,
        ),
        (
            "Cmd+r rename",
            is_tree_rename_key,
            KeyCode::Char('r'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "F2 rename",
            is_tree_rename_key,
            KeyCode::F(2),
            KeyModifiers::NONE,
            true,
        ),
        (
            "bare r not rename",
            is_tree_rename_key,
            KeyCode::Char('r'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Cmd+/ make root",
            is_tree_make_root_key,
            KeyCode::Char('/'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "Ctrl+/ make root",
            is_tree_make_root_key,
            KeyCode::Char('/'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "bare / not make root",
            is_tree_make_root_key,
            KeyCode::Char('/'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Cmd+Shift+/ not make root",
            is_tree_make_root_key,
            KeyCode::Char('/'),
            cmd_shift,
            false,
        ),
        (
            "Cmd+Shift+/ parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('/'),
            cmd_shift,
            true,
        ),
        (
            "Ctrl+Shift+/ parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('/'),
            ctrl_shift,
            true,
        ),
        (
            "Cmd+? parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('?'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "Ctrl+? parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('?'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Cmd+Shift+? parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('?'),
            cmd_shift,
            true,
        ),
        (
            "Cmd+/ not parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('/'),
            KeyModifiers::SUPER,
            false,
        ),
        (
            "bare / not parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('/'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "bare ? not parent root",
            is_tree_make_parent_root_key,
            KeyCode::Char('?'),
            KeyModifiers::NONE,
            false,
        ),
    ];
    for (label, pred, code, mods, expected) in cases {
        assert_eq!(pred(key(code, mods)), expected, "{label}");
    }
}

/// Explorer shortcut and command-palette routing for New File, New Folder,
/// Search jump, and Explorer jump across panes (#852).
#[test]
fn explorer_shortcut_and_palette_create_search_focus_routing() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
    let mut app = app_with_open_file(tmp.path(), "sub/a.txt", "x");
    app.focus_pane(Pane::Editor);
    let file_dir = app
        .editor
        .path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap();
    assert!(file_dir.ends_with("sub"));

    // #852: palette New File from the editor targets the active file's folder.
    app.run_command(Command::NewFile);
    match app.prompt.as_ref() {
        Some(Prompt {
            kind: PromptKind::Create(CreateKind::File),
            target_dir,
            ..
        }) => assert_eq!(target_dir, &file_dir),
        _ => panic!("File: New File… must open the New File prompt"),
    }
    app.prompt = None;

    // Outside Explorer, Cmd+Shift+F jumps to Search; Cmd+Shift+E un-collapses Explorer.
    app.sidebar_view = SidebarView::Explorer;
    app.handle_key(key(
        KeyCode::Char('F'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Search);

    app.show_tree = false;
    app.handle_key(key(
        KeyCode::Char('e'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Explorer);
    assert!(app.show_tree, "Cmd+Shift+E must un-collapse the sidebar");

    // With Explorer focused: Cmd+F opens New File (not editor Find),
    // Cmd+Shift+N and palette New Folder open New Folder, and Cmd+Shift+F jumps to Search.
    app.focus_pane(Pane::Tree);
    app.sidebar_view = SidebarView::Explorer;
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.prompt.is_some(), "Cmd+F in Explorer opens New File");
    assert!(app.editor_find.is_none(), "must not open editor Find");
    app.prompt = None;

    app.handle_key(key(
        KeyCode::Char('N'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(matches!(
        app.prompt.as_ref(),
        Some(Prompt {
            kind: PromptKind::Create(CreateKind::Folder),
            ..
        })
    ));
    assert_eq!(app.sidebar_view, SidebarView::Explorer);
    app.prompt = None;

    app.run_command(Command::NewFolder);
    let explorer_dir = app.explorer_create_target_dir();
    match app.prompt.as_ref() {
        Some(Prompt {
            kind: PromptKind::Create(CreateKind::Folder),
            target_dir,
            ..
        }) => assert_eq!(target_dir, &explorer_dir),
        _ => panic!("File: New Folder… must open the New Folder prompt"),
    }
    app.prompt = None;

    app.handle_key(key(
        KeyCode::Char('F'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.prompt.is_none(), "Cmd+Shift+F must not open New Folder");
    assert_eq!(app.sidebar_view, SidebarView::Search);
}

/// Tree typeahead: single keystroke, case-insensitivity, prefix accumulation,
/// window expiry + cycling, plain key routing, and modifier rejection.
#[test]
fn tree_typeahead_matching_cycling_and_key_routing() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("apple")).unwrap();
    std::fs::create_dir(tmp.path().join("test")).unwrap();
    std::fs::create_dir(tmp.path().join("toolbox")).unwrap();
    std::fs::write(tmp.path().join("banana.txt"), "").unwrap();
    std::fs::write(tmp.path().join("cherry.txt"), "").unwrap();
    std::fs::write(tmp.path().join("README.md"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Tree);
    app.sidebar_view = SidebarView::Explorer;

    let selected_name = |app: &App| -> String {
        app.tree.nodes[app.tree.selected]
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };

    // Modifier-held keys must neither move selection nor seed typeahead.
    let before = app.tree.selected;
    app.handle_tree_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL));
    assert_eq!(
        app.tree.selected, before,
        "Ctrl+letter must not be consumed as typeahead"
    );
    assert!(app.tree_typeahead.is_none());

    // Plain letter through handle_tree_key drives typeahead.
    app.handle_tree_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(selected_name(&app), "banana.txt");

    // Direct apply_tree_typeahead: single keystroke and case-insensitivity.
    let t0 = std::time::Instant::now() + std::time::Duration::from_secs(2);
    app.apply_tree_typeahead('c', t0);
    assert_eq!(selected_name(&app), "cherry.txt");

    let t1 = t0 + std::time::Duration::from_secs(2);
    app.apply_tree_typeahead('r', t1);
    assert_eq!(selected_name(&app), "README.md");

    // Prefix accumulation within window: 't' then 'e' lands on 'test'.
    let t2 = t1 + std::time::Duration::from_secs(2);
    app.apply_tree_typeahead('t', t2);
    app.apply_tree_typeahead('e', t2 + std::time::Duration::from_millis(100));
    assert_eq!(selected_name(&app), "test");

    // Window expiry resets and cycles to the next 't' match.
    let t3 = t2 + std::time::Duration::from_secs(2);
    app.apply_tree_typeahead('t', t3);
    let first = app.tree.selected;
    let first_name = selected_name(&app);
    app.apply_tree_typeahead('t', t3 + std::time::Duration::from_millis(1000));
    let second = app.tree.selected;
    let second_name = selected_name(&app);
    assert_ne!(first, second, "second 't' after window must cycle");
    assert!(first_name.starts_with('t') && second_name.starts_with('t'));
}

/// Re-rooting the workspace via Make root and Cmd+Shift+/ (both from the tree
/// root and from a nested folder).
#[test]
fn explorer_reroot_via_make_root_and_parent_root_shortcuts() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project_b");
    let mid = tmp.path().join("mid");
    let leaf = mid.join("leaf");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir_all(&leaf).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let original_root = app.tree.root.clone();

    // Make root changes tree root, workspace root, and root node path.
    app.dispatch_menu_action(MenuAction::MakeRoot(project.clone()), project.clone());
    app.settle_workspace_load();
    assert_ne!(app.tree.root, original_root);
    assert_eq!(app.tree.root, project);
    assert_eq!(app.workspace_root(), project);
    assert_eq!(app.tree.nodes[0].path, project);

    // Cmd+Shift+/ on the tree root walks up one filesystem level back to tmp.
    app.tree.selected = 0;
    app.focus = Pane::Tree;
    app.sidebar_view = SidebarView::Explorer;
    assert!(app.handle_explorer_shortcut(key(
        KeyCode::Char('/'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    )));
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), tmp.path());
    assert_eq!(app.tree.root, tmp.path());

    // Cmd+? on a nested folder re-roots to that folder's parent (`mid`).
    let mid_idx = app.tree.nodes.iter().position(|n| n.path == mid).unwrap();
    app.tree.selected = mid_idx;
    app.tree.expand_selected();
    let leaf_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path == leaf)
        .expect("leaf must be visible after expanding mid/");
    app.tree.selected = leaf_idx;
    assert!(app.handle_explorer_shortcut(key(KeyCode::Char('?'), KeyModifiers::SUPER)));
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), mid);
    assert_eq!(app.tree.root, mid);
}

/// Explorer clipboard Cut/Copy/Paste: same-folder cut is a no-op keeping the
/// cut (#1174), cross-folder cut moves and clears clipboard, in-place copy
/// duplicates, and Cmd+C/X/V via `handle_tree_key` copy and move into targets.
#[test]
fn explorer_clipboard_cut_copy_and_paste() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "notes\n").unwrap();
    std::fs::write(tmp.path().join("todo.txt"), "todo\n").unwrap();
    std::fs::write(tmp.path().join("src.txt"), "hello").unwrap();
    std::fs::write(tmp.path().join("move.txt"), "hello").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::create_dir(tmp.path().join("dest")).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Tree);
    let select = |app: &mut App, name: &str| {
        let idx = app
            .tree
            .nodes
            .iter()
            .position(|n| n.path.file_name().is_some_and(|f| f == name))
            .unwrap_or_else(|| panic!("{name} in the tree"));
        app.tree.select_replace(idx);
    };

    // #1174: Cut then Paste in the same folder leaves file alone and keeps cut.
    select(&mut app, "notes.txt");
    let notes = app.tree.nodes[app.tree.selected].path.clone();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(notes.exists(), "the file keeps its name");
    assert!(!notes.with_file_name("notes copy.txt").exists());
    assert_eq!(app.status, "Already in this folder: nothing to move");
    assert!(app.tree_clipboard.is_some(), "the cut is kept");

    // Pasting the kept cut into another folder moves it and clears clipboard.
    select(&mut app, "sub");
    let sub = app.tree.nodes[app.tree.selected].path.clone();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(sub.join("notes.txt").exists(), "{}", app.status);
    assert!(!notes.exists());
    assert!(app.tree_clipboard.is_none());

    // Negative (#1174): copy pasted in place still duplicates as "<name> copy".
    select(&mut app, "todo.txt");
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(tmp.path().join("todo copy.txt").exists(), "{}", app.status);
    assert!(tmp.path().join("todo.txt").exists());

    // Cmd+C then Cmd+V copies into target directory keeping source.
    select(&mut app, "src.txt");
    app.handle_tree_key(key(KeyCode::Char('c'), KeyModifiers::SUPER));
    select(&mut app, "dest");
    app.handle_tree_key(key(KeyCode::Char('v'), KeyModifiers::SUPER));
    assert!(tmp.path().join("dest/src.txt").exists());
    assert!(tmp.path().join("src.txt").exists(), "copy keeps source");

    // Cmd+X then Cmd+V moves into target directory removing source and clipboard.
    select(&mut app, "move.txt");
    app.handle_tree_key(key(KeyCode::Char('x'), KeyModifiers::SUPER));
    select(&mut app, "dest");
    app.handle_tree_key(key(KeyCode::Char('v'), KeyModifiers::SUPER));
    assert!(tmp.path().join("dest/move.txt").exists());
    assert!(!tmp.path().join("move.txt").exists(), "cut removes source");
    assert!(app.tree_clipboard.is_none(), "cut consumed on paste");
}

/// Tree keyboard selection (Shift+Down, Cmd+A, Esc) and Delete trash confirm
/// prompt (ignoring typed/pasted text, N cancels, Enter trashes all marked, #855).
#[test]
fn explorer_keyboard_marks_and_trash_confirm() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "").unwrap();
    std::fs::write(tmp.path().join("c.txt"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Tree);

    // Shift+Down extends selection; Cmd+A marks all; Esc clears marks.
    app.tree.select_replace(1);
    app.handle_tree_key(key(KeyCode::Down, KeyModifiers::SHIFT));
    app.handle_tree_key(key(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(app.tree.action_paths().len(), 3);

    app.handle_tree_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    assert_eq!(app.tree.marked.len(), app.tree.nodes.len());

    app.handle_tree_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.tree.marked.is_empty());

    // Mark a.txt + b.txt and press Delete: confirm opens, nothing trashed yet.
    let idx_of = |app: &App, name: &str| {
        app.tree
            .nodes
            .iter()
            .position(|n| n.path.ends_with(name))
            .unwrap()
    };
    let a_idx = idx_of(&app, "a.txt");
    let b_idx = idx_of(&app, "b.txt");
    app.tree.select_replace(a_idx);
    app.tree.toggle_mark(b_idx);
    app.handle_tree_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert!(app.input_prompt.is_some(), "Delete opens a confirm popup");
    assert!(tmp.path().join("a.txt").exists(), "not trashed until yes");

    // #855: non-answering keys and paste do not populate the yes/no prompt; N cancels.
    for _ in 0..5 {
        app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("no");
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL))
        .unwrap();
    let prompt = app
        .input_prompt
        .as_ref()
        .expect("non-answering keys leave the confirm up");
    assert_eq!(prompt.value, "", "nothing typed or pasted lands in it");

    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none(), "N answers no");
    assert!(tmp.path().join("a.txt").exists());
    assert!(tmp.path().join("b.txt").exists());

    // Confirming trashes every marked path.
    let a_idx = idx_of(&app, "a.txt");
    let b_idx = idx_of(&app, "b.txt");
    app.tree.select_replace(a_idx);
    app.tree.toggle_mark(b_idx);
    app.handle_tree_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert!(app.input_prompt.is_some());
    app.submit_input_prompt();
    assert!(!tmp.path().join("a.txt").exists());
    assert!(!tmp.path().join("b.txt").exists());
    assert!(tmp.path().join("c.txt").exists());
}

#[test]
fn picking_a_nested_file_via_cmd_p_expands_every_parent_dir_in_the_explorer_and_selects_the_row() {
    let tmp = tempfile::tempdir().unwrap();
    let nested_dir = tmp.path().join("packages").join("inner").join("citations");
    std::fs::create_dir_all(&nested_dir).unwrap();
    let target = nested_dir.join("storage.py");
    std::fs::write(&target, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.tree.last_inner.height = 20;
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('t'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let selected = app
        .tree
        .selected_path()
        .map(|p| p.to_path_buf())
        .expect("a row must be selected after Enter on the finder");
    assert_eq!(
        selected, target,
        "the explorer cursor must land on the picked file, not stay on whichever row was selected before — got {selected:?}"
    );
    // A compact row (#1486) shows every folder it folds in.
    let visible_paths: Vec<String> = app
        .tree
        .nodes
        .iter()
        .flat_map(|n| n.shown_paths())
        .map(|p| p.display().to_string())
        .collect();
    for expected_parent in [
        tmp.path().join("packages"),
        tmp.path().join("packages").join("inner"),
        tmp.path().join("packages").join("inner").join("citations"),
    ] {
        let s = expected_parent.display().to_string();
        assert!(
            visible_paths.contains(&s),
            "parent dir {s} must appear in the flattened node list — i.e. every ancestor of the picked file must be expanded so the row is reachable: got {visible_paths:?}"
        );
    }
}

#[test]
fn cmd_p_index_refreshes_after_a_new_file_lands_on_disk() {
    // Regression: the Cmd+P index was built once at App::new and
    // never refreshed, so files created later (by another process,
    // by a git checkout that swapped the working tree, or by an
    // in-app create) stayed invisible to Cmd+P until croft was
    // restarted. drain_fs_events now triggers kick_file_finder_index_rebuild
    // so creates and deletes propagate into the haystack the
    // finder ranks against.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), b"").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Wait for the initial background index to land.
    let mut waited = 0u32;
    loop {
        app.poll_file_finder_index();
        if app.file_finder_index.is_some() {
            break;
        }
        if waited >= 5000 {
            panic!("initial index must land within 5s");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    // Drain any startup FS-watcher noise so the next loop reacts
    // only to the file we are about to create.
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let new_dir = tmp
        .path()
        .join("packages/ant-ts-lib-noggin/src/entities/files");
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(new_dir.join("resolver.ts"), b"export {};\n").unwrap();
    let started = std::time::Instant::now();
    let mut saw = false;
    for _ in 0..400 {
        let _ = app.drain_fs_events();
        app.poll_file_finder_index();
        if let Some(idx) = app.file_finder_index.as_ref()
            && idx
                .iter()
                .any(|e| e.rel == "packages/ant-ts-lib-noggin/src/entities/files/resolver.ts")
        {
            saw = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        saw,
        "Cmd+P index must include resolver.ts within a few seconds of it being written to disk; without this, branch-new files stay invisible to Cmd+P until croft restarts"
    );
    assert!(
        started.elapsed() <= std::time::Duration::from_secs(5),
        "index refresh must finish within 5s of the FS event on a 2-file workspace"
    );
}

/// #3304: Quick Open lists a file made while the index of a large workspace is
/// still being rebuilt, and keeps it when a rebuild that missed it lands.
#[test]
fn quick_open_lists_a_new_file_before_the_rebuild_ends() {
    use crate::jobs::{Job, Start};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("alpha.rs"), b"").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let wait = std::time::Duration::from_secs(10);
    crate::test_budget::await_spawned(wait, "the watcher and the first index", || {
        app.drain_fs_events();
        app.fs_watch.watcher_installed() && app.file_finder_index.is_some()
    });
    app.open_file_finder();
    // A rebuild that takes long, and began before the file was made.
    let old = crate::file_index::build_file_index(&root);
    let (land, landed) = std::sync::mpsc::channel::<()>();
    let slow = Job::spawn("file-index", Start::Now, move || {
        let _ = landed.recv();
        old
    });
    app.file_finder_index_job = Some(slow.unwrap());

    std::fs::write(root.join("beta.rs"), b"").unwrap();
    let listed = |app: &App| {
        let finder = app.file_finder.as_ref().unwrap();
        finder.entries.iter().any(|e| e.rel == "beta.rs")
    };
    crate::test_budget::await_spawned(wait, "the new file to be listed", || {
        app.drain_fs_events();
        listed(&app)
    });
    assert!(app.file_finder_index_dirty, "the slow rebuild still runs");

    land.send(()).unwrap();
    crate::test_budget::await_spawned(wait, "both rebuilds to land", || {
        app.poll_file_finder_index();
        assert!(listed(&app), "the rebuild that missed it dropped it");
        app.file_finder_index_job.is_none()
    });
}

/// #2618: a Go to File index rebuild asked for while another was running
/// still runs when the running one crashes, instead of waiting for the next
/// file change.
#[test]
fn a_rebuild_queued_behind_a_crashed_index_build_still_runs() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), b"").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // A build whose thread crashes.
    app.file_finder_index_job = Some(
        crate::jobs::Job::spawn(
            "file-index",
            crate::jobs::Start::Now,
            || -> Vec<crate::file_index::FileEntry> {
                panic!("the index build crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    );
    // A file lands while it runs, and asks for a rebuild.
    std::fs::write(tmp.path().join("beta.rs"), b"").unwrap();
    app.kick_file_finder_index_rebuild();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the rebuild queued behind the crashed build to land",
        || {
            app.poll_file_finder_index();
            app.file_finder_index
                .as_ref()
                .is_some_and(|index| index.iter().any(|e| e.rel == "beta.rs"))
        },
    );
}

/// Clicking a tree row aligned with `terminal_splitter_y` selects the row
/// instead of arming a splitter drag, and double-clicking a directory toggles
/// it only once.
#[test]
fn explorer_click_splitter_isolation_and_folder_double_click() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub").join("child.txt"), "hi").unwrap();
    for name in [
        "alpha.txt",
        "beta.txt",
        "gamma.txt",
        "delta.txt",
        "epsilon.txt",
        "zeta.txt",
    ] {
        std::fs::write(tmp.path().join(name), b"").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.tree.last_area = Rect {
        x: 4,
        y: 0,
        width: 32,
        height: 12,
    };
    app.tree.pretend_drawn(Rect {
        x: 5,
        y: 1,
        width: 30,
        height: 10,
    });
    app.sidebar_splitter_x = Some(36);
    app.terminal_splitter_y = Some(6);

    // Click a tree row whose y equals terminal_splitter_y (in the LEFT column).
    let click_row = 6u16;
    let click_col = app.tree.last_inner.x + 2;
    let target_idx = (click_row - app.tree.last_inner.y) as usize;
    assert!(target_idx < app.tree.nodes.len());
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: click_col,
        row: click_row,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        !matches!(app.gesture, Some(Gesture::Splitter(_))),
        "click in the tree column must never arm a splitter drag"
    );
    assert_eq!(app.tree.selected, target_idx);
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
        column: click_col,
        row: click_row,
        modifiers: KeyModifiers::NONE,
    });

    // Double-clicking a directory expands it once without collapsing on the second click.
    let sub_pos = |app: &App| {
        app.tree
            .nodes
            .iter()
            .position(|node| node.path.ends_with("sub"))
            .unwrap()
    };
    let sub_row = app.tree.last_inner.y + sub_pos(&app) as u16;
    let dir_click = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: click_col,
        row: sub_row,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(dir_click);
    assert!(app.tree.nodes[sub_pos(&app)].expanded);
    let expanded_len = app.tree.nodes.len();

    app.handle_mouse(dir_click);
    assert!(app.tree.nodes[sub_pos(&app)].expanded);
    assert_eq!(app.tree.nodes.len(), expanded_len);
}

/// Explorer drag-and-drop moves paths by default and copies when Alt is held.
#[test]
fn explorer_drag_drop_move_and_alt_copy() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("move.txt"), "x").unwrap();
    std::fs::write(tmp.path().join("copy.txt"), "y").unwrap();
    std::fs::create_dir(tmp.path().join("dest")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.tree.last_area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 8,
    };
    app.tree.pretend_drawn(Rect {
        x: 1,
        y: 1,
        width: 38,
        height: 6,
    });

    let drag = |app: &mut App, src: &str, dest: &str, mods: KeyModifiers| {
        let src_idx = app
            .tree
            .nodes
            .iter()
            .position(|n| n.path.ends_with(src))
            .unwrap();
        let dest_idx = app
            .tree
            .nodes
            .iter()
            .position(|n| n.path.ends_with(dest))
            .unwrap();
        let src_row = app.tree.last_inner.y + src_idx as u16;
        let dest_row = app.tree.last_inner.y + dest_idx as u16;
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 6,
            row: src_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            column: 6,
            row: dest_row,
            modifiers: mods,
        });
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: 6,
            row: dest_row,
            modifiers: mods,
        });
    };

    drag(&mut app, "move.txt", "dest", KeyModifiers::NONE);
    assert!(tmp.path().join("dest/move.txt").exists());
    assert!(!tmp.path().join("move.txt").exists(), "plain drag moves");

    drag(&mut app, "copy.txt", "dest", KeyModifiers::ALT);
    assert!(tmp.path().join("dest/copy.txt").exists());
    assert!(
        tmp.path().join("copy.txt").exists(),
        "Alt-drag keeps source"
    );
}

/// Explorer drag cancellation: dropping onto the editor cancels without
/// selecting editor text, and a lost release followed by a new press abandons
/// the drag without moving files.
#[test]
fn explorer_drag_cancel_outside_and_lost_release() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("src.txt");
    std::fs::write(&f, "alpha\nbeta\ngamma\n").unwrap();
    std::fs::create_dir(tmp.path().join("dest")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    draw(&mut app, 120, 40);

    let src_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("src.txt"))
        .unwrap();
    let dest_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("dest"))
        .unwrap();
    let col = app.tree.last_inner.x + 2;
    let src_row = app.tree.last_inner.y + src_idx as u16;
    let dest_row = app.tree.last_inner.y + dest_idx as u16;
    let ed_col = app.editor.last_inner.x + app.editor.last_gutter_width + 2;
    let ed_row = app.editor.last_inner.y + 1;
    assert!(
        rect_contains(app.editor.last_inner, ed_col, ed_row)
            && !rect_contains(app.tree.last_area, ed_col, ed_row),
        "precondition: editor point sits outside the tree"
    );

    // Drag out of Explorer onto the editor and release: cancels drop, no selection.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, src_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col,
        dest_row,
    ));
    assert_eq!(app.tree.drag_target, Some(dest_idx));

    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        ed_col,
        ed_row,
    ));
    assert_eq!(app.tree.drag_target, None);
    assert!(
        app.editor.selection.is_none_or(|s| !s.has_area()),
        "dragging an Explorer item over the editor must not select editor text"
    );
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), ed_col, ed_row));
    assert!(tmp.path().join("src.txt").exists() && !tmp.path().join("dest/src.txt").exists());
    assert_eq!(app.status, "Drop cancelled");
    assert!(app.gesture.is_none());

    // Lost release: a new press on the sidebar splitter abandons the drag.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, src_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col,
        dest_row,
    ));
    assert_eq!(app.tree.drag_target, Some(dest_idx));

    let seam = app.sidebar_splitter_x.expect("sidebar splitter drawn");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), seam, 5));
    assert_eq!(app.tree.drag_target, None);
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));

    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), seam, 5));
    assert!(tmp.path().join("src.txt").exists() && !tmp.path().join("dest/src.txt").exists());
    assert!(app.gesture.is_none());
}

/// Mouse modifier marking in Explorer: Alt+click and Ctrl+click toggle marks on
/// release without opening the file, and Shift+click extends marks from anchor.
#[test]
fn explorer_mouse_modifier_marks_shift_alt_and_ctrl() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    let c = tmp.path().join("c.txt");
    std::fs::write(&a, "hi").unwrap();
    std::fs::write(&b, "").unwrap();
    std::fs::write(&c, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.tree.last_area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 8,
    };
    app.tree.pretend_drawn(Rect {
        x: 1,
        y: 1,
        width: 38,
        height: 6,
    });

    let row_of = |app: &App, p: &Path| {
        let idx = app.tree.nodes.iter().position(|n| n.path == p).unwrap();
        app.tree.last_inner.y + idx as u16
    };
    let click = |app: &mut App, row: u16, modifiers: KeyModifiers| {
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 6,
            row,
            modifiers,
        });
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: 6,
            row,
            modifiers,
        });
    };

    // Alt+click toggles marks on release and never opens the file.
    let row_a = row_of(&app, &a);
    click(&mut app, row_a, KeyModifiers::ALT);
    let row_b = row_of(&app, &b);
    click(&mut app, row_b, KeyModifiers::ALT);
    assert!(app.tree.marked.contains(&a));
    assert!(app.tree.marked.contains(&b));
    assert!(
        app.editor.is_blank_initial(),
        "alt-click must not open the file"
    );

    // Ctrl+click also toggles individual marks.
    let row_c = row_of(&app, &c);
    click(&mut app, row_c, KeyModifiers::CONTROL);
    assert!(app.tree.marked.contains(&c));

    // Plain click sets anchor; Shift+click extends marks across the span.
    app.tree.marked.clear();
    let first_idx = 1usize;
    let last_idx = app.tree.nodes.len() - 1;
    let first_row = app.tree.last_inner.y + first_idx as u16;
    let last_row = app.tree.last_inner.y + last_idx as u16;
    click(&mut app, first_row, KeyModifiers::NONE);
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 6,
        row: last_row,
        modifiers: KeyModifiers::SHIFT,
    });
    assert_eq!(app.tree.action_paths().len(), last_idx - first_idx + 1);
}

#[test]
fn explorer_drop_on_terminal_focus_does_not_hijack_text_paste() {
    // Regression guard: when sidebar is Explorer and focus is on the
    // embedded terminal, pasting still goes to the terminal so the
    // user can type a path into a shell command.
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let src = outside.path().join("typed.txt");
    std::fs::write(&src, "x").unwrap();
    let mut app = App::new(workspace.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Explorer);
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    app.handle_paste(&format!("{}\n", src.display()));
    assert!(
        src.exists(),
        "explorer-with-terminal-focus drop must NOT move the source",
    );
    assert!(!workspace.path().join("typed.txt").exists());
}

/// Zoxide jump popup: opens on Ctrl+Z / Cmd+Z (#1294), closes on Esc, and asks
/// before installing zoxide or wiring the shell hook (#926).
#[test]
fn zoxide_jump_popup_shortcuts_install_and_hook_offers() {
    use crate::zoxide::{InstallState, hook_requests, install_requests};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.is_explorer_focused(), "fresh app focuses Explorer");
    assert!(app.zoxide_jump.is_none(), "popup starts closed");

    // #1294: both Ctrl+Z and Cmd+Z open the popup via handle_key; Esc closes it.
    for mods in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
        app.focus_pane(Pane::Tree);
        app.sidebar_view = SidebarView::Explorer;
        app.handle_key(key(KeyCode::Char('z'), mods)).unwrap();
        assert!(app.zoxide_jump.is_some(), "{mods:?}+Z opens it");
        app.handle_zoxide_jump_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.zoxide_jump.is_none(), "Esc closes the popup");
    }
    assert!(app.handle_explorer_shortcut(key(KeyCode::Char('z'), KeyModifiers::SUPER)));
    assert!(app.zoxide_jump.is_some());
    app.close_zoxide_jump();

    // #926: on a host without zoxide, n declines and y starts install once.
    let open_without_zoxide = |app: &mut App| {
        app.handle_explorer_shortcut(key(KeyCode::Char('z'), KeyModifiers::SUPER));
        let jump = app.zoxide_jump.as_mut().expect("Cmd+Z opens the popup");
        jump.set_results(None);
        jump.install_state = InstallState::Idle;
    };
    let before = install_requests();

    open_without_zoxide(&mut app);
    app.handle_zoxide_jump_key(key(KeyCode::Char('n'), KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_none(), "n declines and closes");
    assert_eq!(install_requests(), before, "n installs nothing");

    open_without_zoxide(&mut app);
    app.handle_zoxide_jump_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(install_requests(), before + 1, "y starts the install");
    let jump = app.zoxide_jump.as_ref().expect("the popup stays open");
    assert_eq!(jump.install_state, InstallState::Running);
    assert!(jump.query.is_empty(), "answer is not typed into query");
    assert!(
        app.status.to_lowercase().contains("installing"),
        "status: {}",
        app.status
    );
    app.handle_zoxide_jump_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(
        install_requests(),
        before + 1,
        "a second y while running starts nothing"
    );
    app.close_zoxide_jump();

    // #926: with zoxide installed but unhooked, offers hook alone and treats query 'y' as text.
    let open_with_unhooked_zoxide = |app: &mut App| {
        app.handle_explorer_shortcut(key(KeyCode::Char('z'), KeyModifiers::SUPER));
        let jump = app.zoxide_jump.as_mut().expect("Cmd+Z opens the popup");
        jump.set_results(Some(Vec::new()));
        jump.hook_offer = Some(String::from("~/.bashrc"));
    };
    let (hooks, installs) = (hook_requests(), install_requests());

    open_with_unhooked_zoxide(&mut app);
    assert!(app.zoxide_jump.as_ref().unwrap().hook_offer_shown());
    app.handle_zoxide_jump_key(key(KeyCode::Char('n'), KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_none(), "n declines and closes");
    assert_eq!(hook_requests(), hooks, "n adds nothing");

    open_with_unhooked_zoxide(&mut app);
    app.handle_zoxide_jump_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(hook_requests(), hooks + 1, "y adds the hook");
    assert_eq!(install_requests(), installs, "no install when present");
    let jump = app.zoxide_jump.as_ref().expect("the popup stays open");
    assert!(jump.hook_offer.is_none(), "offered once");
    assert!(jump.query.is_empty());
    app.close_zoxide_jump();

    open_with_unhooked_zoxide(&mut app);
    app.zoxide_jump.as_mut().unwrap().push_char('p');
    app.handle_zoxide_jump_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(hook_requests(), hooks + 1, "a query's y is a letter");
    assert_eq!(app.zoxide_jump.as_ref().unwrap().query, "py");
}

/// Wait for the jump popup's folder listing to land (#949).
fn settle_path_listing(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !app.poll_zoxide_paths() {
        assert!(
            std::time::Instant::now() < deadline,
            "the folder listing never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// #949: Workspaces: Add Folder to Workspace works without zoxide by completing
/// and accepting typed filesystem paths (including paths containing `y` / `n`,
/// relative `../` paths, and Tab completion).
#[test]
fn add_folder_to_workspace_accepts_typed_paths_without_zoxide() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let new_py_proj = tmp.path().join("new_py_proj");
    let extra = tmp.path().join("extra_repo");
    std::fs::create_dir_all(&webproj).unwrap();
    std::fs::create_dir_all(&new_py_proj).unwrap();
    std::fs::create_dir_all(&extra).unwrap();

    let mut app = App::new(webproj.clone()).unwrap();
    app.open_add_folder_picker();
    {
        let jump = app.zoxide_jump.as_mut().expect("add-folder popup opens");
        assert!(jump.add_folder);
        // Simulate a host with no zoxide installed.
        jump.set_results(None);
        jump.install_state = crate::zoxide::InstallState::Failed;
    }

    // Type an absolute path containing both 'n' and 'y' — neither may close
    // the popup or trigger zoxide installation once the path query starts.
    let typed = new_py_proj.display().to_string();
    for c in typed.chars() {
        app.handle_zoxide_jump_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    // The key press only asks: a job lists the folder (#949 review).
    {
        let jump = app.zoxide_jump.as_ref().unwrap();
        assert!(jump.listing && jump.results.is_empty());
    }
    settle_path_listing(&mut app);
    let jump = app
        .zoxide_jump
        .as_ref()
        .expect("typing 'n' in path must not close the popup");
    assert_eq!(jump.query, typed);
    assert_eq!(
        jump.selected_path(),
        Some(new_py_proj.as_path()),
        "filesystem completion must surface the typed directory"
    );

    // Enter takes the row once a job has checked its folder (#949 review).
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_some(), "Enter waits for the check");
    settle_path_check(&mut app);
    assert!(app.zoxide_jump.is_none(), "the checked row closes and adds");
    let canon_py = new_py_proj.canonicalize().unwrap();
    assert!(
        app.roots.iter().any(|r| r == canon_py.as_path()),
        "workspace roots should include added folder: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );

    // Relative `../` path also works without zoxide.
    app.open_add_folder_picker();
    app.zoxide_jump.as_mut().unwrap().set_results(None);
    for c in "../extra".chars() {
        app.handle_zoxide_jump_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    settle_path_listing(&mut app);
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    settle_path_check(&mut app);
    let canon_extra = extra.canonicalize().unwrap();
    assert!(
        app.roots.iter().any(|r| r == canon_extra.as_path()),
        "relative ../ path should complete and add: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );
}

/// Wait for the check of the folder an Enter in the jump popup took, a
/// typed path or the highlighted row, to land (#949).
pub(super) fn settle_path_check(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !app.poll_zoxide_path_check() {
        assert!(
            std::time::Instant::now() < deadline,
            "the folder's check never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.settle_workspace_load();
}

/// Open Add Folder to Workspace on a host without zoxide and type `text`
/// into it, leaving the folder listing the typing started unanswered.
fn type_into_add_folder(app: &mut App, text: &str) {
    app.open_add_folder_picker();
    app.zoxide_jump.as_mut().unwrap().set_results(None);
    for c in text.chars() {
        app.handle_zoxide_jump_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let jump = app.zoxide_jump.as_ref().unwrap();
    assert!(jump.listing && jump.results.is_empty());
}

/// #949 review: Enter on a typed path while its folder is still being
/// listed (no row to take) checks the path on a job, as the path can be on
/// a mount that does not answer: the key press returns at once, the popup
/// stays open, and the folder is added once the check says it is one.
#[test]
fn enter_on_a_typed_path_waits_for_a_check_off_the_input_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let extra = tmp.path().join("extra_repo");
    std::fs::create_dir_all(&webproj).unwrap();
    std::fs::create_dir_all(&extra).unwrap();
    let canon_extra = extra.canonicalize().unwrap();
    let mut app = App::new(webproj).unwrap();

    type_into_add_folder(&mut app, "../extra_repo");
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_some(), "Enter waits for the check");
    assert!(app.zoxide_path_check.is_some(), "a job checks the path");
    assert!(!app.roots.iter().any(|r| r == canon_extra.as_path()));
    assert!(app.status.contains("checking"), "{}", app.status);
    // A second Enter on the same text waits on the same check.
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_some());

    settle_path_check(&mut app);
    assert!(
        app.zoxide_jump.is_none(),
        "the checked folder closes the popup"
    );
    assert!(
        app.roots.iter().any(|r| r == canon_extra.as_path()),
        "the checked folder is added: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );
}

/// #949 review: Esc cancels an Enter still waiting on its check, editing
/// the text drops it, and a typed path that is not a folder says so and
/// leaves the popup open.
#[test]
fn a_waiting_typed_path_check_yields_to_esc_and_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let extra = tmp.path().join("extra_repo");
    std::fs::create_dir_all(&webproj).unwrap();
    std::fs::create_dir_all(&extra).unwrap();
    let canon_extra = extra.canonicalize().unwrap();
    let mut app = App::new(webproj).unwrap();

    // Esc while the check is out closes the popup and adds nothing.
    type_into_add_folder(&mut app, "../extra_repo");
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_zoxide_jump_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_none(), "Esc closes at once");
    assert!(app.zoxide_path_check.is_none(), "Esc lets go of the check");
    assert!(!app.poll_zoxide_path_check());
    assert!(!app.roots.iter().any(|r| r == canon_extra.as_path()));

    // Typing after Enter means the Enter was for other text.
    type_into_add_folder(&mut app, "../extra_rep");
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_zoxide_jump_key(key(KeyCode::Char('o'), KeyModifiers::NONE));
    assert!(app.zoxide_path_check.is_none(), "an edit drops the Enter");
    assert!(app.zoxide_jump.is_some());

    // A path that is not a folder is reported once checked.
    app.close_zoxide_jump();
    type_into_add_folder(&mut app, "../no_such_folder");
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    settle_path_check(&mut app);
    assert!(app.zoxide_jump.is_some(), "the popup stays for another try");
    assert!(app.status.contains("not a directory"), "{}", app.status);
    assert!(!app.roots.iter().any(|r| r == canon_extra.as_path()));
}

/// What a request to the jump popup's path work names (#949): the text
/// typed, or the highlighted row's folder.
trait Named: Send + 'static {
    fn named(&self) -> String;
}

impl Named for TypedPath {
    fn named(&self) -> String {
        self.text.clone()
    }
}

impl Named for PathToCheck {
    fn named(&self) -> String {
        match self {
            PathToCheck::Typed(typed) => typed.text.clone(),
            PathToCheck::Row(row) => row.display().to_string(),
        }
    }
}

impl Named for (workspace_load::Current, workspace_load::Request) {
    fn named(&self) -> String {
        use workspace_load::Request;
        match &self.1 {
            Request::Root(p) | Request::Folder(p) | Request::File(p) | Request::Add(p) => {
                p.display().to_string()
            }
            Request::Codeql(db, _) => db.name.clone(),
            Request::Restore(paths) | Request::Launch(paths) => paths[0].display().to_string(),
        }
    }
}

/// A mount that does not answer, under the jump popup's path work (#949
/// review): the work says which path it was handed and on which thread,
/// and for a path on the mount waits until the test lets it go, then says
/// whether it had heard that nobody wants its answer.
struct StuckMount {
    asked: std::sync::mpsc::Receiver<(String, std::thread::ThreadId)>,
    heard: std::sync::mpsc::Receiver<(String, bool)>,
    go: std::sync::mpsc::Sender<()>,
}

impl StuckMount {
    /// The work, answering each path it names with `answer`, on a thread
    /// named `name`, with every path behind a mount that does not answer.
    fn under<Req: Named, T: Send + 'static>(
        name: &str,
        answer: impl Fn(&str) -> T + Send + Sync + 'static,
    ) -> (Self, crate::jobs::Latest<Req, T>) {
        Self::under_some(name, |_| true, answer)
    }

    /// [`Self::under`], with only the paths `on_mount` picks behind the
    /// mount: the rest are local, and answered at once.
    fn under_some<Req: Named, T: Send + 'static>(
        name: &str,
        on_mount: impl Fn(&str) -> bool + Send + Sync + 'static,
        answer: impl Fn(&str) -> T + Send + Sync + 'static,
    ) -> (Self, crate::jobs::Latest<Req, T>) {
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let (heard_tx, heard) = std::sync::mpsc::channel();
        let (go, let_go) = std::sync::mpsc::channel::<()>();
        let let_go = std::sync::Mutex::new(let_go);
        let work = crate::jobs::Latest::new(
            name,
            move |req: Req, unwanted: &std::sync::atomic::AtomicBool| {
                let named = req.named();
                let _ = asked_tx.send((named.clone(), std::thread::current().id()));
                if on_mount(&named) {
                    let _ = let_go.lock().unwrap().recv();
                    let told = unwanted.load(std::sync::atomic::Ordering::Relaxed);
                    let _ = heard_tx.send((named.clone(), told));
                }
                answer(&named)
            },
        );
        (Self { asked, heard, go }, work)
    }

    fn budget() -> std::time::Duration {
        crate::test_budget::spawn_budget(std::time::Duration::from_secs(1))
    }

    /// The path the work was handed next, and the thread it runs on.
    fn next_asked(&self) -> (String, std::thread::ThreadId) {
        self.asked
            .recv_timeout(Self::budget())
            .expect("the work was handed a path")
    }

    /// Let the mount answer the work stuck on it: the path it was on, and
    /// whether it had heard by then that nobody wants its answer.
    fn answer(&self) -> (String, bool) {
        self.go.send(()).unwrap();
        self.heard
            .recv_timeout(Self::budget())
            .expect("the work goes on once the mount answers")
    }
}

/// A stuck mount must not hold up editing, paint, Esc or a newer root.
/// The fake starts before even the directory check, so an inline is_dir()
/// or canonicalization of this missing folder would break the test.
#[test]
fn workspace_load_is_cancellable_and_ignores_superseded_work() {
    let tmp = tempfile::tempdir().unwrap();
    let original = tmp.path().join("work");
    std::fs::create_dir(&original).unwrap();
    let file = original.join("edit.txt");
    std::fs::write(&file, "text\n").unwrap();
    let mut app = App::new(original.clone()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    let (mount, loader) = StuckMount::under_some(
        "workspace-load",
        |path| path.ends_with("slow"),
        |path| Err(format!("rejected {path}")),
    );
    app.workspace_loader = loader;
    let slow = tmp.path().join("slow");
    app.add_workspace_folder(slow.clone());
    let (asked, worker) = mount.next_asked();
    assert_eq!(asked, slow.display().to_string());
    assert_ne!(worker, std::thread::current().id());
    assert!(!app.poll_workspace_load());
    assert!(app.status.contains("Esc to cancel"));
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(app.editor.lines[0], "atext");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.workspace_load.is_none());
    assert_eq!(mount.answer(), (asked.clone(), true));
    assert!(!app.poll_workspace_load());

    app.change_workspace_root(slow);
    assert_eq!(mount.next_asked().0, asked);
    let next = tmp.path().join("next");
    app.change_workspace_root(next.clone());
    assert_eq!(mount.next_asked().0, next.display().to_string());
    app.settle_workspace_load();
    assert_eq!(app.status, format!("rejected {}", next.display()));
    assert_eq!(mount.answer(), (asked, true));
    assert!(!app.poll_workspace_load());
    assert_eq!(app.workspace_root(), original);
    assert_eq!(app.tree.root, original);
    assert!(!app.roots.is_multi());
    assert_eq!(app.editor.lines[0], "atext");
}

/// #3121 review: a setting croft saves while the next folder is being read is
/// not undone by the settings that were read before it.
#[test]
fn a_setting_saved_during_a_workspace_load_survives_it() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("team.json");
    std::fs::write(&shared, r#"{ "render_whitespace": "none" }"#).unwrap();
    let folder = |name: &str| {
        let root = tmp.path().join(name);
        std::fs::create_dir_all(root.join(".croft")).unwrap();
        let config = serde_json::json!({ "extends": &shared });
        std::fs::write(root.join(".croft/config.json"), config.to_string()).unwrap();
        root
    };
    let (old, new) = (folder("old"), folder("new"));
    let mut app = App::new(old).unwrap();
    app.remerge_settings();
    assert!(app.config_watch.watches(&shared), "precondition");
    app.change_workspace_root(new.clone());
    let mut read = None;
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the folder", || {
        if let crate::jobs::Poll::Done(outcome) = app.workspace_loader.poll() {
            read = Some(outcome);
        }
        read.is_some()
    });
    crate::config_sync::write_own(&shared, r#"{ "render_whitespace": "all" }"#).unwrap();
    assert!(app.finish_workspace_load(read.unwrap()));
    assert_ne!(app.workspace_root(), new, "read again first");
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), new);
    assert_eq!(app.applied_settings.render_whitespace, "all");
}

/// #3121 review: adding a folder while the saved ones are still being read
/// opens all of them, and one added after that read was cancelled leaves the
/// saved ones in the store.
#[test]
fn a_folder_added_during_startup_keeps_the_saved_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| root.join(name));
    for dir in [&a, &b, &c, &d] {
        std::fs::create_dir(dir).unwrap();
    }
    let store = root.join("folders.json");
    let key = a.display().to_string();
    crate::workspace::save_folders_for_root(&store, &key, vec![b.clone()]).unwrap();
    let saved = || crate::workspace::load_folders(&store).remove(&key).unwrap();
    let start = || {
        let mut app = App::new(a.clone()).unwrap();
        app.workspace_folders_path = store.clone();
        app.restore_workspace_folders();
        app
    };

    let mut app = start();
    app.add_workspace_folder(c.clone());
    app.settle_workspace_load();
    assert_eq!(app.roots.as_slice(), [a.clone(), c.clone(), b.clone()]);
    assert!(app.status.starts_with("Restored") || app.status.starts_with("Added"));
    assert_eq!(saved(), [b.clone(), c.clone()]);

    // Cancelling the added one leaves the saved ones on their way, and the
    // workspace is not saved without them.
    let mut app = start();
    app.add_workspace_folder(d.clone());
    let file = root.join("all.code-workspace");
    app.save_workspace_file(&file);
    assert!(app.status.contains("still opening") && !file.exists());
    assert!(app.cancel_workspace_load());
    app.save_workspace_file(&file);
    assert!(!file.exists());
    app.settle_workspace_load();
    assert_eq!(app.roots.as_slice(), [a.clone(), b.clone(), c.clone()]);
    app.save_workspace_file(&file);
    assert!(file.exists(), "{}", app.status);

    let mut app = start();
    app.cancel_workspace_load();
    app.add_workspace_folder(d.clone());
    app.settle_workspace_load();
    assert_eq!(app.roots.as_slice(), [a.clone(), d.clone()]);
    assert_eq!(saved(), [b, c, d.clone()]);
    app.remove_workspace_folder(d);
    assert_eq!(saved().len(), 2);

    // A store that cannot be read is no reason to write one.
    std::fs::write(&store, "{ not json").unwrap();
    let mut app = App::new(tmp.path().join("b")).unwrap();
    app.workspace_folders_path = store.clone();
    app.change_workspace_root(a.clone());
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), a);
    assert!(!app.status.contains("not saved"), "{}", app.status);
}

/// #3121 review: a ledger that settles while its workspace is being prepared
/// makes the workspace read it again.
#[test]
fn a_ledger_settled_during_a_workspace_load_is_read_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.agent_ledger_store = Some(tmp.path().join("ledgers.json"));
    let (mount, loader) = StuckMount::under("workspace-load", |path| Err(path.to_string()));
    app.workspace_loader = loader;
    let next = tmp.path().join("next");
    app.change_workspace_root(next.clone());
    mount.next_asked();
    let owner = next.display().to_string();
    app.pending_ledgers
        .insert(owner.clone(), crate::agent_lane::AgentLedger::default());
    app.finish_baselines(&owner, Vec::new());
    assert!(app.pending_ledgers.is_empty(), "precondition: saved");
    assert_eq!(mount.next_asked().0, owner);
    // The two readings run side by side, so either can be the first let go.
    let mut heard = [mount.answer(), mount.answer()];
    heard.sort();
    assert_eq!(heard, [(owner.clone(), false), (owner, true)]);
}

/// #3121 review: a ledger whose save failed while its workspace was closed is
/// newer than what the worker read, also when leaving the open workspace
/// saves it at last.
#[test]
fn a_ledger_saved_while_its_workspace_opens_is_the_one_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [old, next] = ["old", "next"].map(|name| root.join(name));
    for dir in [&old, &next] {
        std::fs::create_dir(dir).unwrap();
    }
    let mut app = App::new(old).unwrap();
    app.agent_ledger_store = Some(root.join("ledgers.json"));
    let mut newer = crate::agent_lane::AgentLedger::default();
    assert!(newer.record_write(&next.join("a.rs"), 1, &[String::from("claude")]));
    app.pending_ledgers
        .insert(next.display().to_string(), newer.clone());
    app.change_workspace_root(next.clone());
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), next);
    assert_eq!(app.agent_ledger.generation(), newer.generation());
    assert!(!app.agent_ledger.is_empty());
}

/// #3121 review: a new lane's agent waits for its folder, so none of its
/// writes is missed. After a cancelled load it is left to the user.
#[test]
fn a_lane_agent_is_not_run_when_its_folder_is_not_added() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");
    app.agents = crate::agents::AgentTable::from_json(
        r#"[{ "name": "probe", "launch": "printf '%s%s\\n' 'lane-' 'agent'" }]"#,
    );
    app.lane_agent = Some(String::from("probe"));
    let (mount, loader) = StuckMount::under("workspace-load", |path| Err(path.to_string()));
    app.workspace_loader = loader;
    let lane = tmp.path().join("lane");
    std::fs::create_dir(&lane).unwrap();
    app.open_lane_pane(&crate::git::WorktreeLane {
        path: lane.clone(),
        branch: String::from("agent/lane"),
        base: None,
    });
    app.add_workspace_folder(lane);
    mount.next_asked();
    app.poll_workspace_load();
    assert_eq!(app.lane_launches.len(), 1, "still loading");
    app.cancel_workspace_load();
    app.poll_workspace_load();
    assert!(app.lane_launches.is_empty());
    let pane = app.active_terminal;
    assert!(app.status.contains("not started"), "{}", app.status);
    assert!(!app.terminals[pane].has_had_input());
    mount.go.send(()).unwrap();
}

/// #3121 review: restored lanes start their agents once the saved folders are
/// back, but not in a pane that was used meanwhile.
#[test]
fn restored_lane_agents_wait_for_the_saved_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [work, one, two] = ["work", "one", "two"].map(|name| root.join(name));
    for dir in [&work, &one, &two] {
        std::fs::create_dir(dir).unwrap();
    }
    let pane = |lane: &Path| crate::terminal_session::PaneRecord {
        host: None,
        cwd: lane.display().to_string(),
        name: None,
        transcript: Vec::new(),
        lane: Some(crate::terminal_session::LaneRecord {
            path: lane.display().to_string(),
            branch: String::from("agent/lane"),
            agent: Some(String::from("probe")),
            base: None,
            launch_owed: false,
        }),
    };
    let sessions = root.join("sessions.json");
    let record = crate::terminal_session::SessionRecord {
        panes: vec![pane(&one), pane(&two)],
        active: 0,
    };
    let key = work.display().to_string();
    crate::terminal_session::save_for_root(&sessions, &key, record).unwrap();
    let mut app = App::new(work).unwrap();
    app.terminal_session_path = sessions;
    app.workspace_folders_path = root.join("folders.json");
    app.agents = crate::agents::AgentTable::from_json(
        r#"[{ "name": "probe", "launch": "printf '%s%s\\n' 'lane-' 'agent'" }]"#,
    );
    let store = app.workspace_folders_path.clone();
    crate::workspace::save_folders_for_root(&store, &key, vec![one, two]).unwrap();
    app.restore_terminal_session_with(true);
    app.restore_workspace_folders();
    assert_eq!(app.lane_launches.len(), 2);
    assert!(app.terminals.iter().all(|term| !term.has_had_input()));
    app.terminals[1].write_input(b"cd /\r");
    app.settle_workspace_load();
    assert!(app.lane_launches.is_empty());
    let budget = crate::test_budget::tests::TERMINAL_PROBE_BASE;
    crate::test_budget::await_spawned(budget, "the first lane's agent", || {
        app.terminals[0].visible_text().contains("lane-agent")
    });
    assert!(!app.terminals[1].visible_text().contains("lane-"));
    assert!(app.status.contains("used meanwhile"), "{}", app.status);
}

/// #3121 review: a saved folder that cannot be read stays saved and keeps none
/// of the others closed.
#[test]
fn an_unreadable_saved_folder_does_not_hold_the_others_back() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [work, locked, fine] = ["work", "locked", "fine"].map(|name| root.join(name));
    for dir in [&work, &locked, &fine] {
        std::fs::create_dir(dir).unwrap();
    }
    let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
    mode(0o000).unwrap();
    // Root reads any folder.
    let unreadable = std::fs::read_dir(&locked).is_err();
    let mut app = App::new(work.clone()).unwrap();
    app.workspace_folders_path = root.join("folders.json");
    let store = app.workspace_folders_path.clone();
    let key = work.display().to_string();
    let saved = vec![locked.clone(), fine.clone()];
    crate::workspace::save_folders_for_root(&store, &key, saved.clone()).unwrap();
    app.restore_workspace_folders();
    app.settle_workspace_load();
    mode(0o755).unwrap();
    assert!(app.roots.iter().any(|root| root == fine), "{}", app.status);
    assert_eq!(crate::workspace::load_folders(&store)[&key], saved);
    if unreadable {
        assert!(app.status.contains("Could not open"), "{}", app.status);
        assert!(!app.roots.iter().any(|root| root == locked));
    }
}

/// #1373, #3121 review: a folder opens with its saved interpreter, looked up
/// before it is installed.
#[test]
fn an_added_folder_has_its_saved_python_at_once() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [work, added, env] = ["work", "added", "oenv"].map(|name| root.join(name));
    for dir in [&work, &added, &env.join("bin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let python = env.join("bin/python");
    std::fs::write(&python, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(env.join("pyvenv.cfg"), "version = 3.11.4\n").unwrap();
    let mut app = App::new(work).unwrap();
    app.config_dir = root.join("cfg");
    let store = app.python_interpreters_store_path();
    crate::python_env::save_workspace_interpreter(&store, &added, Some(&python)).unwrap();
    app.add_workspace_folder(added.clone());
    app.settle_workspace_load();
    assert_eq!(
        crate::python_env::explicit_interpreter(&added),
        Some(python)
    );
    let status = &app.python_interpreter_statuses[&added];
    assert!(status.contains("oenv"), "{status}");
    crate::python_env::clear_workspace(&added);

    // A workspace whose settings name no interpreter opens without the one
    // the last had.
    app.apply_python_interpreter_setting(&crate::prefs::Prefs {
        python_interpreter: Some(env.join("bin/python").display().to_string()),
        ..Default::default()
    });
    let next = root.join("next");
    std::fs::create_dir(&next).unwrap();
    app.change_workspace_root(next.clone());
    app.settle_workspace_load();
    assert_eq!(app.python_interpreter_setting, None);
    assert_eq!(crate::python_env::configured_user_default(), None);
    let status = &app.python_interpreter_statuses[&next];
    assert!(!status.contains("oenv"), "{status}");
}

#[test]
fn workspace_load_keeps_live_state_until_a_successful_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let start = tmp.path().join("old");
    let next = tmp.path().join("new");
    std::fs::create_dir(&start).unwrap();
    std::fs::create_dir_all(next.join(".croft")).unwrap();
    std::fs::write(next.join("visible.txt"), "").unwrap();
    std::fs::write(next.join("excluded.txt"), "").unwrap();
    std::fs::write(
        next.join(".croft/config.json"),
        r#"{"files_exclude":["excluded.txt"]}"#,
    )
    .unwrap();
    let mut app = App::new(start.clone()).unwrap();
    app.change_workspace_root(next.clone());
    assert_eq!(app.tree.root, start);
    assert_eq!(app.workspace_root(), start);
    app.settle_workspace_load();
    assert_eq!(app.tree.root, next);
    assert_eq!(app.workspace_root(), next);
    assert!(
        app.tree
            .nodes
            .iter()
            .any(|n| n.path.ends_with("visible.txt"))
    );
    assert!(
        !app.tree
            .nodes
            .iter()
            .any(|n| n.path.ends_with("excluded.txt"))
    );
    assert!(app.config_watch.watches(&next.join(".croft/snippets.json")));
    app.change_workspace_root(next.join("visible.txt"));
    app.settle_workspace_load();
    assert!(app.status.contains("Not a folder"));
    assert_eq!(app.workspace_root(), next);
    assert!(
        app.tree
            .nodes
            .iter()
            .any(|n| n.path.ends_with("visible.txt"))
    );
}

/// #949 review: typing over folder listings stuck on a mount that does not
/// answer starts at most two more listings, each on a thread of its own;
/// past that, each key only replaces the query waiting. Once the mount
/// answers, the stuck listings (told nobody wants them) are dropped, and
/// only the newest query is listed and shown.
#[test]
fn typing_over_a_stuck_folder_listing_starts_at_most_two_more_and_lists_only_the_newest() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let (mount, lister) = StuckMount::under("path-complete", |text| {
        (text.to_string(), vec![PathBuf::from(text).join("listed")])
    });
    app.zoxide_path_lister = lister;

    type_into_add_folder(&mut app, "/mnt");
    let newest = "/mnt/slow/project/src";
    for c in newest["/mnt".len()..].chars() {
        app.handle_zoxide_jump_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        assert!(!app.poll_zoxide_paths(), "nothing lands while stuck");
    }
    let jump = app.zoxide_jump.as_ref().unwrap();
    assert!(jump.listing && jump.results.is_empty());
    assert_eq!(jump.query, newest);
    let stuck: std::collections::HashSet<(String, std::thread::ThreadId)> =
        (0..3).map(|_| mount.next_asked()).collect();
    let queries: std::collections::HashSet<String> =
        stuck.iter().map(|(query, _)| query.clone()).collect();
    let threads: std::collections::HashSet<_> = stuck.iter().map(|(_, thread)| *thread).collect();
    assert_eq!(
        queries,
        std::collections::HashSet::from(["/", "/m", "/mn"].map(String::from)),
        "the first keys' listings, and no more"
    );
    assert_eq!(threads.len(), 3, "each on a thread of its own");

    for _ in 0..3 {
        let (query, told) = mount.answer();
        assert!(queries.contains(&query) && told, "it was told");
    }
    let mut next = None;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the newest query's listing to start",
        || {
            assert!(!app.poll_zoxide_paths(), "an old listing is not shown");
            next = mount.asked.try_recv().ok();
            next.is_some()
        },
    );
    assert_eq!(
        next.map(|(query, _)| query).as_deref(),
        Some(newest),
        "only the newest query is listed next"
    );
    assert_eq!(mount.answer(), (newest.to_string(), false));
    settle_path_listing(&mut app);
    let jump = app.zoxide_jump.as_ref().unwrap();
    assert!(!jump.listing);
    assert_eq!(jump.results, vec![PathBuf::from(newest).join("listed")]);
    assert!(mount.asked.try_recv().is_err(), "no other query was listed");
}

/// #949 review: Enters on typed paths whose checks are stuck on a mount
/// that does not answer start at most two more checks, each on a thread of
/// its own; past that, editing and pressing Enter again only replaces the
/// Enter waiting. Once the mount answers, only the newest Enter's path is
/// checked, and its folder added.
#[test]
fn enters_over_a_stuck_path_check_start_at_most_two_more_and_check_only_the_newest() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let extra = tmp.path().join("extra_repo");
    std::fs::create_dir_all(&webproj).unwrap();
    std::fs::create_dir_all(&extra).unwrap();
    let canon_extra = extra.canonicalize().unwrap();
    let mut app = App::new(webproj).unwrap();
    let folder = canon_extra.clone();
    let (mount, checker) = StuckMount::under("path-check", move |text| {
        (text == "../extra_repo").then(|| folder.clone())
    });
    app.zoxide_path_checker = checker;
    let press = |app: &mut App, code: KeyCode| {
        app.handle_zoxide_jump_key(key(code, KeyModifiers::NONE));
        assert!(!app.poll_zoxide_path_check(), "nothing lands while stuck");
    };

    type_into_add_folder(&mut app, "../extra_r");
    press(&mut app, KeyCode::Enter);
    for c in "epo".chars() {
        press(&mut app, KeyCode::Char(c));
        assert!(app.zoxide_path_check.is_none(), "an edit drops the Enter");
        press(&mut app, KeyCode::Enter);
    }
    assert_eq!(
        app.zoxide_path_check.as_ref().map(|w| w.query.as_str()),
        Some("../extra_repo")
    );
    assert!(app.zoxide_jump.is_some(), "the newest Enter waits");
    let stuck: std::collections::HashSet<(String, std::thread::ThreadId)> =
        (0..3).map(|_| mount.next_asked()).collect();
    let paths: std::collections::HashSet<String> =
        stuck.iter().map(|(path, _)| path.clone()).collect();
    let threads: std::collections::HashSet<_> = stuck.iter().map(|(_, thread)| *thread).collect();
    assert_eq!(
        paths,
        std::collections::HashSet::from(
            ["../extra_r", "../extra_re", "../extra_rep"].map(String::from)
        ),
        "the first Enters' checks, and no more"
    );
    assert_eq!(threads.len(), 3, "each on a thread of its own");

    for _ in 0..3 {
        let (path, told) = mount.answer();
        assert!(paths.contains(&path) && told, "it was told");
    }
    let mut next = None;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the newest Enter's check to start",
        || {
            assert!(!app.poll_zoxide_path_check(), "an old check is dropped");
            next = mount.asked.try_recv().ok();
            next.is_some()
        },
    );
    assert_eq!(next.map(|(path, _)| path).as_deref(), Some("../extra_repo"));
    assert_eq!(mount.answer(), (String::from("../extra_repo"), false));
    settle_path_check(&mut app);
    assert!(app.zoxide_jump.is_none(), "the checked folder closes it");
    assert!(
        app.roots.iter().any(|r| r == canon_extra.as_path()),
        "the newest Enter's folder is added: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );
    assert!(mount.asked.try_recv().is_err(), "no other path was checked");
}

/// #949 review: Enter on a highlighted row hands the row's folder to the
/// path check, as a row can name a folder on a mount that does not answer
/// (a zoxide entry, or a listing that read only the mount's parent): the
/// key press returns at once and the popup stays open. Esc lets go of the
/// waiting Enter, a newer Enter on another row takes its place without
/// waiting for the one still stuck, and the folder the check hands back is
/// added once it answers.
#[test]
fn enter_on_a_highlighted_row_waits_for_a_check_off_the_input_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let share = tmp.path().join("share");
    let other = tmp.path().join("other");
    for dir in [&webproj, &share, &other] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut app = App::new(webproj).unwrap();
    let (mount, checker) = StuckMount::under("path-check", |named| Some(PathBuf::from(named)));
    app.zoxide_path_checker = checker;
    // The popup shows two rows, as zoxide or a listing of `tmp` would.
    let show_rows = |app: &mut App| {
        app.open_add_folder_picker();
        let jump = app.zoxide_jump.as_mut().unwrap();
        jump.set_results(Some(vec![share.clone(), other.clone()]));
    };
    let press = |app: &mut App, code: KeyCode| {
        app.handle_zoxide_jump_key(key(code, KeyModifiers::NONE));
        assert!(!app.poll_zoxide_path_check(), "nothing lands while stuck");
    };
    let next_asked = |app: &mut App| {
        let mut next = None;
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(1),
            "the next row's check to start",
            || {
                assert!(!app.poll_zoxide_path_check(), "an old check is dropped");
                next = mount.asked.try_recv().ok();
                next.is_some()
            },
        );
        next.unwrap()
    };
    let added = |app: &App, dir: &Path| {
        let dir = dir.canonicalize().unwrap();
        app.roots.iter().any(|r| r == dir.as_path())
    };
    let named = |dir: &Path| dir.display().to_string();

    show_rows(&mut app);
    press(&mut app, KeyCode::Enter);
    let (first, _) = mount.next_asked();
    assert_eq!(first, named(&share), "a job checks the row's folder");
    assert!(app.zoxide_jump.is_some(), "Enter waits for the check");
    assert!(app.status.contains("checking"), "{}", app.status);
    // A second Enter on the same row waits on the same check.
    press(&mut app, KeyCode::Enter);
    assert!(app.zoxide_jump.is_some());

    // Esc while the mount is stuck closes the popup and adds nothing.
    press(&mut app, KeyCode::Esc);
    assert!(app.zoxide_jump.is_none(), "Esc closes at once");
    assert!(app.zoxide_path_check.is_none(), "Esc lets go of the check");
    assert_eq!(mount.answer(), (named(&share), true), "it was told");
    assert!(!app.poll_zoxide_path_check());
    assert!(!added(&app, &share));

    // An Enter on another row takes the place of the one still stuck,
    // without waiting for it: it is checked on a thread of its own.
    show_rows(&mut app);
    press(&mut app, KeyCode::Enter);
    let (again, stuck) = next_asked(&mut app);
    assert_eq!(again, named(&share));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.zoxide_path_check
            .as_ref()
            .and_then(|w| w.row.as_deref()),
        Some(other.as_path())
    );
    let (newest, fresh) = next_asked(&mut app);
    assert_eq!(newest, named(&other), "the newest Enter's row is checked");
    assert_ne!(fresh, stuck, "on a thread of its own");
    assert!(app.zoxide_jump.is_some(), "the newest Enter waits");
    // The mount answers both, in whichever order: only the newest counts.
    let answered: std::collections::HashSet<(String, bool)> =
        (0..2).map(|_| mount.answer()).collect();
    assert_eq!(
        answered,
        std::collections::HashSet::from([(named(&share), true), (named(&other), false)])
    );
    settle_path_check(&mut app);
    assert!(
        app.zoxide_jump.is_none(),
        "the checked row closes the popup"
    );
    assert!(
        added(&app, &other),
        "the checked row's folder is added: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );
    assert!(!added(&app, &share));
    assert!(mount.asked.try_recv().is_err(), "no other path was checked");
}

/// #949 review: Esc on an Enter whose typed path is stuck on a mount that
/// does not answer gives the popup back: reopened, a local folder's row is
/// checked and added at once, while the mount is still stuck.
#[test]
fn after_esc_on_a_stuck_check_a_local_row_is_added_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let local = tmp.path().join("local");
    for dir in [&webproj, &local] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut app = App::new(webproj).unwrap();
    let on_mount = "/mnt/unavailable/project";
    let (mount, checker) = StuckMount::under_some(
        "path-check",
        move |named| named == on_mount,
        |named| Some(PathBuf::from(named)),
    );
    app.zoxide_path_checker = checker;

    type_into_add_folder(&mut app, on_mount);
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(mount.next_asked().0, on_mount, "the check is stuck");
    app.handle_zoxide_jump_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.zoxide_jump.is_none(), "Esc closes at once");

    // Reopened, a local folder's row (zoxide's, say) is taken.
    app.open_add_folder_picker();
    app.zoxide_jump
        .as_mut()
        .unwrap()
        .set_results(Some(vec![local.clone()]));
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    settle_path_check(&mut app);
    assert_eq!(mount.next_asked().0, local.display().to_string());
    assert!(app.zoxide_jump.is_none(), "the local row closes the popup");
    let canon_local = local.canonicalize().unwrap();
    assert!(
        app.roots.iter().any(|r| r == canon_local.as_path()),
        "the local row's folder is added with the mount still stuck: {:?}",
        app.roots.iter().collect::<Vec<_>>()
    );

    // The mount answers at last; its Enter was let go of.
    assert_eq!(mount.answer(), (on_mount.to_string(), true));
    assert!(!app.poll_zoxide_path_check());
    assert_eq!(app.roots.iter().count(), 2);
}

/// #949 review: the workspace changing under an open Add Folder popup (a
/// clone that lands and opens its folder) closes it, and the folder listing
/// and the Enter it was waiting on, both asked for in the old workspace,
/// are dropped: neither fills the popup reopened in the new workspace nor
/// adds a folder to it.
#[test]
fn a_new_primary_root_drops_the_popups_pending_listing_and_check() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_a = tmp.path().join("a");
    let ws_c = tmp.path().join("c");
    let folder_b = tmp.path().join("b");
    for dir in [&ws_a, &ws_c, &folder_b] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut app = App::new(ws_a).unwrap();
    let (list_mount, lister) = StuckMount::under("path-complete", |text| {
        (text.to_string(), vec![PathBuf::from(text).join("listed")])
    });
    let (check_mount, checker) =
        StuckMount::under("path-check", |named| Some(PathBuf::from(named)));
    app.zoxide_path_lister = lister;
    app.zoxide_path_checker = checker;
    let typed = "../b";
    let type_in = |app: &mut App| {
        app.open_add_folder_picker();
        let jump = app.zoxide_jump.as_mut().unwrap();
        jump.set_results(None);
        jump.query = typed.to_string();
    };

    type_in(&mut app);
    app.refresh_zoxide_results();
    assert_eq!(list_mount.next_asked().0, typed, "the listing is out");
    app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(check_mount.next_asked().0, typed, "the check is out");

    app.change_workspace_root(ws_c.clone());
    app.settle_workspace_load();
    assert!(app.zoxide_jump.is_none(), "the popup closes");
    assert!(app.zoxide_path_check.is_none(), "its Enter is let go of");

    // Reopened in the new workspace on the same text, the popup is not
    // filled from the old one, and the old Enter adds nothing.
    type_in(&mut app);
    assert_eq!(list_mount.answer(), (typed.to_string(), true));
    assert_eq!(check_mount.answer(), (typed.to_string(), true));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the old answers to come in",
        || {
            assert!(!app.poll_zoxide_paths(), "the old listing is not shown");
            assert!(!app.poll_zoxide_path_check(), "the old Enter is not taken");
            app.zoxide_path_lister.is_idle() && app.zoxide_path_checker.is_idle()
        },
    );
    assert!(app.zoxide_jump.as_ref().unwrap().results.is_empty());
    assert_eq!(app.roots.as_slice(), [ws_c].as_slice());
}

/// #949 review: Enter on a row whose folder was removed, or replaced by a
/// file, since it was listed is refused: the check says it is not a
/// directory and the popup stays open for another try, in Add Folder and
/// in the jump alike.
#[test]
fn enter_on_a_row_whose_folder_is_gone_or_now_a_file_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let webproj = tmp.path().join("webproj");
    let gone = tmp.path().join("gone");
    let filed = tmp.path().join("filed");
    for dir in [&webproj, &gone, &filed] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut app = App::new(webproj).unwrap();
    let roots_before = app.roots.as_slice().to_vec();
    // The rows were listed, then the folders changed under them.
    std::fs::remove_dir(&gone).unwrap();
    std::fs::remove_dir(&filed).unwrap();
    std::fs::write(&filed, "not a folder").unwrap();

    for add_folder in [true, false] {
        for row in [&gone, &filed] {
            if add_folder {
                app.open_add_folder_picker();
            } else {
                app.open_zoxide_jump();
            }
            app.zoxide_jump
                .as_mut()
                .unwrap()
                .set_results(Some(vec![row.clone()]));
            app.handle_zoxide_jump_key(key(KeyCode::Enter, KeyModifiers::NONE));
            settle_path_check(&mut app);
            assert!(
                app.zoxide_jump.is_some(),
                "the popup stays for another try: {}",
                row.display()
            );
            assert!(app.status.contains("not a directory"), "{}", app.status);
            assert_eq!(app.roots.as_slice(), roots_before.as_slice());
            app.close_zoxide_jump();
        }
    }
}

/// #1345: the Explorer hides a `files.exclude` folder, and only that:
/// `search.exclude` leaves the fixtures listed, as in VS Code.
#[test]
fn the_explorer_hides_files_exclude_folders_only() {
    let (app, t) = app_with_vscode_excludes();
    let listed: Vec<_> = app.tree.nodes.iter().map(|n| n.path.clone()).collect();
    assert!(!listed.contains(&t.path().join("generated")), "{listed:?}");
    assert!(listed.contains(&t.path().join("tests")), "{listed:?}");
    assert!(listed.contains(&t.path().join("src")), "{listed:?}");
}

/// #360: the built-in secret rules sit in the trigger set by default,
/// leave it when the setting is switched off, and come back on; a reveal
/// window lasts ten seconds and asks for a redraw when it closes.
#[test]
fn secret_redaction_toggles_the_builtin_rules_and_reveal_expires() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.secret_redaction, "on by default");
    assert!(
        app.triggers.has_redactions(),
        "the built-in rules are loaded"
    );
    assert_eq!(
        crate::triggers::mask_text("AKIAIOSFODNN7EXAMPLE", &app.triggers, false),
        "\u{2022}".repeat(20)
    );
    app.toggle_secret_redaction();
    assert!(!app.secret_redaction);
    assert!(
        !app.triggers.has_redactions(),
        "off means no built-in rules"
    );
    app.toggle_secret_redaction();
    assert!(app.triggers.has_redactions());

    assert!(!app.redactions_revealed());
    app.reveal_redacted_secrets();
    assert!(app.redactions_revealed());
    assert!(
        !app.tick_redaction_reveal(),
        "still inside the window: no change"
    );
    app.redaction_reveal_until = Some(std::time::Instant::now());
    assert!(
        app.tick_redaction_reveal(),
        "the window closing is a redraw"
    );
    assert!(!app.redactions_revealed());
    assert!(app.status.contains("masked again"));

    // The chip reads what was PAINTED: a hidden panel paints nothing, so a
    // stale count from the last visible frame must not survive it.
    if let Some(t) = app.terminals.first_mut() {
        t.redacted_on_screen = 3;
    }
    assert_eq!(app.redacted_on_screen(), 3);
    app.show_terminal = false;
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.redacted_on_screen(), 0, "a hidden pane counts nothing");
    app.show_terminal = true;

    // The clipboard keeps the real value unless a rule says otherwise; the
    // scrollback dump always masks.
    assert_eq!(
        app.terminal_text_for_copy(String::from("k=AKIAIOSFODNN7EXAMPLE")),
        "k=AKIAIOSFODNN7EXAMPLE"
    );
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json(
        r#"[{ "regex": "AKIA[0-9A-Z]{16}", "action": "redact", "copy": "masked" }]"#,
    ));
    assert_eq!(
        app.terminal_text_for_copy(String::from("k=AKIAIOSFODNN7EXAMPLE")),
        format!("k={}", "\u{2022}".repeat(20))
    );
}

/// Explorer views menu omits Dependencies without a manifest, labels it for a
/// detected Cargo ecosystem, keeps checkmarks in sync, and toggles visibility.
#[test]
fn explorer_views_menu_ecosystem_detection_and_toggle() {
    // Plain folder: no Dependencies entry, remaining views show accurate checkmarks.
    let plain = tempfile::tempdir().unwrap();
    std::fs::write(plain.path().join("main.rs"), "fn main() {}\n").unwrap();
    let mut app = App::new(plain.path().to_path_buf()).unwrap();
    app.open_explorer_views_menu();
    let menu = app.context_menu.as_ref().expect("menu must open");
    assert_eq!(menu.items.len(), ExplorerView::ALL.len() - 1);
    assert!(
        !menu
            .items
            .iter()
            .any(|e| menu_label(e).contains("Dependencies")),
        "no dependency toggle in a manifest-less folder: {:?}",
        menu.items
    );
    for entry in &menu.items {
        let label = menu_label(entry);
        let checked = label.starts_with('\u{2713}');
        let view = ExplorerView::ALL
            .iter()
            .find(|v| label.contains(v.label()))
            .unwrap_or_else(|| panic!("unrecognized menu row {label:?}"));
        assert_eq!(checked, app.explorer_views.is_visible(*view));
    }

    // Toggling a view flips its visibility.
    let before = app.explorer_views.is_visible(ExplorerView::Outline);
    app.toggle_explorer_view(ExplorerView::Outline);
    assert_eq!(
        app.explorer_views.is_visible(ExplorerView::Outline),
        !before
    );

    // Cargo folder: includes Dependencies labeled for Rust.
    let cargo = tempfile::tempdir().unwrap();
    std::fs::write(
        cargo.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let mut app = App::new(cargo.path().to_path_buf()).unwrap();
    app.open_explorer_views_menu();
    let menu = app.context_menu.as_ref().expect("menu must open");
    assert_eq!(menu.items.len(), ExplorerView::ALL.len());
    assert!(
        menu.items
            .iter()
            .any(|e| menu_label(e).contains("Rust Dependencies")),
        "a Cargo root labels the view 'Rust Dependencies': {:?}",
        menu.items
    );
}

/// An app on a Node folder whose `package.json` lists `left-pad`, with the
/// DEPENDENCIES section shown and open.
fn left_pad_app() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("package.json"),
        r#"{ "dependencies": { "left-pad": "1.3.0" } }"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    if !app.explorer_views.is_visible(ExplorerView::Dependencies) {
        app.explorer_views.toggle(ExplorerView::Dependencies);
    }
    app.dependencies.collapsed = false;
    (tmp, app)
}

/// The DEPENDENCIES section as it draws.
fn dependencies_text(app: &mut App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 40, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let cx = app.view_cx(app.focus == Pane::Tree && app.sidebar_view == SidebarView::Explorer);
    app.dependencies.draw(&cx, area, &mut buf);
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

/// #2572 + #2573: a crashed DEPENDENCIES lookup settles to an error instead of
/// spinning on "Loading", and a stale lookup from a previous folder is dropped.
#[test]
fn explorer_dependencies_lookup_crash_and_stale_drop() {
    let (_tmp, mut app) = left_pad_app();
    app.sync_explorer_panels();
    app.deps_fetch = Some(
        crate::jobs::Job::spawn(
            "dependencies",
            crate::jobs::Start::Now,
            || -> Vec<crate::dependencies::Dependency> {
                panic!("the lookup crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed lookup to settle",
        || {
            app.sync_explorer_panels();
            app.deps_fetch.is_none()
        },
    );
    let text = dependencies_text(&mut app);
    assert!(text.contains("Could not list dependencies"), "got:\n{text}");
    assert!(!text.contains("Loading"), "got:\n{text}");

    // #2573: a lookup answered for the folder just left never lands in the new one.
    app.deps_fetch = Some(crate::jobs::Job::finished(vec![
        crate::dependencies::Dependency {
            name: "serde".into(),
            version: "1.0.0".into(),
            ecosystem: crate::dependencies::Ecosystem::Rust,
        },
    ]));
    app.deps_fetched = None;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "this folder's list to land",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("left-pad")
        },
    );
    let text = dependencies_text(&mut app);
    assert!(!text.contains("serde"), "got:\n{text}");
}

/// #1074: saving a manifest in croft (e.g. pyproject.toml) immediately
/// invalidates the Dependencies section so newly added packages appear on the
/// next sync, while unrelated files leave it untouched. External manifest
/// changes also refresh once their debounce elapses.
#[test]
fn dependencies_view_refreshes_on_manifest_save_and_debounced_external_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let manifest = root.join("pyproject.toml");
    let unrelated = root.join("main.py");
    std::fs::write(
        &manifest,
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"requests>=2.31\"]\n",
    )
    .unwrap();
    std::fs::write(&unrelated, "x = 1\n").unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    if !app.explorer_views.is_visible(ExplorerView::Dependencies) {
        app.explorer_views.toggle(ExplorerView::Dependencies);
    }
    app.dependencies.collapsed = false;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "initial dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("requests")
        },
    );
    assert!(!dependencies_text(&mut app).contains("rich"));

    // Saving an unrelated file does not invalidate `deps_fetched`.
    app.editor.open_pinned(&unrelated).unwrap();
    app.editor.insert_char('#');
    app.save();
    assert_eq!(app.deps_fetched.as_deref(), Some(root));

    // Editing and saving pyproject.toml invalidates and refreshes immediately.
    app.editor.open_pinned(&manifest).unwrap();
    app.editor.lines[3] = String::from("dependencies = [\"requests>=2.31\", \"rich>=13.7\"]");
    app.editor.mark_dirty();
    app.save();
    assert!(app.deps_fetched.is_none());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "post-save dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("rich")
        },
    );

    // External update (e.g. `uv add httpx`) scheduled via debounced refresh
    // updates once the debounce window passes.
    std::fs::write(
        &manifest,
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"requests>=2.31\", \"rich>=13.7\", \"httpx>=0.27\"]\n",
    )
    .unwrap();
    app.schedule_dependencies_refresh();
    app.deps_refresh_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_millis(10));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "debounced external dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("httpx")
        },
    );

    // If a manifest save arrives while a lookup is still in flight for the
    // same root, it queues one follow-up refresh instead of dropping the
    // running job and stacking another concurrent process.
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    app.deps_fetch = Some(
        crate::jobs::Job::spawn("test-deps-hold", crate::jobs::Start::Now, move || {
            let _ = gate_rx.recv();
            vec![crate::dependencies::Dependency {
                name: String::from("stale"),
                version: String::from("0.1.0"),
                ecosystem: crate::dependencies::Ecosystem::Python,
            }]
        })
        .unwrap(),
    );
    app.editor.open_pinned(&manifest).unwrap();
    // Sync the tab's mtime with the external write above so save isn't held
    // by the external-modification conflict guard.
    app.editor.revert_to_disk().unwrap();
    app.editor.lines[3] = String::from(
        "dependencies = [\"requests>=2.31\", \"rich>=13.7\", \"httpx>=0.27\", \"pydantic>=2.0\"]",
    );
    app.editor.mark_dirty();
    app.save();
    assert_eq!(
        app.deps_fetched.as_deref(),
        Some(root),
        "in-flight lookup must not be replaced mid-run"
    );
    assert!(
        app.deps_refetch_queued,
        "refresh must be queued behind the in-flight lookup"
    );
    assert!(app.deps_fetch.is_some());

    // Releasing the in-flight job settles it and automatically triggers the
    // queued refresh for the updated manifest.
    let _ = gate_tx.send(());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "queued follow-up dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("pydantic")
        },
    );
}

/// #1074: on macOS a repo root holding `.git`, `target/` or `node_modules/`
/// gets no watch at all, so an in-place write to a root manifest (which does
/// not move the root's mtime) reaches croft only through the poll. The poll
/// stamps the root manifests and feeds a change into the same debounced
/// Dependencies refresh as a watcher event.
#[test]
fn the_poll_refreshes_dependencies_when_a_root_manifest_changes_unwatched() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let manifest = root.join("pyproject.toml");
    std::fs::write(
        &manifest,
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"requests>=2.31\"]\n",
    )
    .unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    // No watcher, as for a macOS boundary root: only the poll can see it.
    app.fs_watch.disable();
    if !app.explorer_views.is_visible(ExplorerView::Dependencies) {
        app.explorer_views.toggle(ExplorerView::Dependencies);
    }
    app.dependencies.collapsed = false;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "initial dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("requests")
        },
    );
    // An idle poll reports nothing and schedules nothing.
    app.fs_watch.force_poll_due();
    app.poll_filesystem_changes();
    assert!(app.deps_refresh_at.is_none());

    std::fs::write(
        &manifest,
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"requests>=2.31\", \"rich>=13.7\"]\n",
    )
    .unwrap();
    app.fs_watch.force_poll_due();
    app.poll_filesystem_changes();
    assert!(
        app.deps_refresh_at.is_some(),
        "the poll must schedule a Dependencies refresh for a root manifest write"
    );
    app.deps_refresh_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_millis(10));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "polled dependencies",
        || {
            app.sync_explorer_panels();
            dependencies_text(&mut app).contains("rich")
        },
    );
    // The refresh restamped the manifests, so the change is not seen twice.
    app.fs_watch.force_poll_due();
    app.poll_filesystem_changes();
    assert!(app.deps_refresh_at.is_none());
}

/// An app on a repo whose committed `seed.txt` is open, with the TIMELINE
/// section shown and open.
fn seed_timeline_app() -> (tempfile::TempDir, App, PathBuf) {
    let tmp = make_committed_repo();
    let file = tmp.path().join("seed.txt");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    if !app.explorer_views.is_visible(ExplorerView::Timeline) {
        app.explorer_views.toggle(ExplorerView::Timeline);
    }
    app.timeline.collapsed = false;
    (tmp, app, file)
}

/// The TIMELINE section as it draws.
fn timeline_text(app: &mut App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 40, 8);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let cx = app.view_cx(app.focus == Pane::Tree && app.sidebar_view == SidebarView::Explorer);
    app.timeline.draw(&cx, area, &mut buf);
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

/// #2574 + #2575: a crashed TIMELINE lookup settles to an error instead of
/// spinning on "Loading", and an older in-flight lookup never replaces a newer one.
#[test]
fn explorer_timeline_lookup_crash_and_stale_drop() {
    let (_tmp, mut app, file) = seed_timeline_app();
    app.sync_explorer_panels();
    app.timeline_fetch = Some(
        crate::jobs::Job::spawn(
            "timeline",
            crate::jobs::Start::Now,
            || -> super::explorer::TimelineFetched {
                panic!("the lookup crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed lookup to settle",
        || {
            app.sync_explorer_panels();
            app.timeline_fetch.is_none()
        },
    );
    let text = timeline_text(&mut app);
    assert!(text.contains("Could not load history"), "got:\n{text}");
    assert!(!text.contains("Loading"), "got:\n{text}");

    // #2575: starting a newer lookup drops any older answered one.
    let resolved = crate::history::resolved_path(&file);
    app.timeline_fetch = Some(crate::jobs::Job::finished((
        file,
        Some(resolved),
        vec![crate::git::FileHistoryEntry {
            short_hash: "0ld0ld0".into(),
            summary: "an older list".into(),
            author: "someone".into(),
            age_secs: 60,
        }],
    )));
    app.timeline_fetched = None;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the newer list to land",
        || {
            app.sync_explorer_panels();
            timeline_text(&mut app).contains("init")
        },
    );
    let text = timeline_text(&mut app);
    assert!(!text.contains("an older list"), "got:\n{text}");
}

/// #1608: clicking the `src` crumb lists the folder, folders first, and
/// Enter on `f3.rs` opens it.
#[test]
fn clicking_a_folder_crumb_lists_it_and_enter_opens_a_file() {
    let (mut app, tmp) = app_on_src_f2("// f2.rs\n");
    click_crumb(&mut app, 0);
    let menu = app.context_menu.as_ref().expect("the src picker");
    assert_eq!(
        menu_labels(&menu.items),
        ["sub/", "f1.rs", "f2.rs", "f3.rs"]
    );
    assert_eq!(menu.selected, 0);
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none());
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("src/f3.rs").as_path())
    );
}

#[test]
fn opening_a_workspace_file_installs_its_exact_folder_set() {
    // #163: an explicitly opened .code-workspace defines the arrangement
    // exactly — the automatic per-primary store is not merged in.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
    let c = tmp.path().join("gamma");
    for d in [&a, &b, &c] {
        std::fs::create_dir(d).unwrap();
    }
    let file = tmp.path().join("proj.code-workspace");
    crate::workspace::write_workspace_file(&file, &[b.clone(), c.clone()]).unwrap();

    let mut app = App::new(a.clone()).unwrap();
    // Poison the auto-store for primary B with a DIFFERENT folder: the
    // file must win, so alpha never joins.
    let b_canon = b.canonicalize().unwrap();
    crate::workspace::save_folders_for_root(
        &app.workspace_folders_path.clone(),
        &b_canon.display().to_string(),
        vec![a.clone()],
    )
    .unwrap();

    app.open_workspace_file(&file);
    app.settle_workspace_load();

    let roots: Vec<PathBuf> = app.roots.iter().map(Path::to_path_buf).collect();
    assert_eq!(
        app.workspace_root(),
        b_canon,
        "first folder becomes primary"
    );
    assert!(
        roots.contains(&c.canonicalize().unwrap()),
        "the file's second folder joins: {roots:?}"
    );
    assert!(
        !roots.contains(&a.canonicalize().unwrap()),
        "the auto-store's folder does NOT merge in: {roots:?}"
    );

    // Save Workspace As round-trips the live set through the prompt path.
    let dest = tmp.path().join("saved.code-workspace");
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    app.open_input_prompt(
        InputPrompt::new(
            InputPurpose::SaveWorkspaceAs,
            String::from("Save Workspace As"),
            "",
        )
        .with_value(dest.display().to_string()),
    );
    app.submit_input_prompt();
    let saved = crate::workspace::parse_workspace_file(&dest).unwrap();
    assert_eq!(saved, roots, "the saved file names the live folder set");

    // A malformed file refuses with the error in the status.
    let bad = tmp.path().join("bad.code-workspace");
    std::fs::write(&bad, "{ nope").unwrap();
    let before: Vec<PathBuf> = app.roots.iter().map(Path::to_path_buf).collect();
    app.open_workspace_file(&bad);
    app.settle_workspace_load();
    assert!(app.status.starts_with("Workspace file:"), "{}", app.status);
    let after: Vec<PathBuf> = app.roots.iter().map(Path::to_path_buf).collect();
    assert_eq!(before, after, "a bad file changes nothing");
}

/// Removes a path made relative to the process directory, if a run made it:
/// a path that was already there when the guard was made is never touched.
struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn new(path: PathBuf) -> Self {
        Self((!path.exists()).then_some(path))
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// #1602: typed path resolution (`~/` expansion, workspace-relative, absolute,
/// missing home) and Save Workspace As for suggested, bare, and relative paths.
#[test]
fn save_workspace_as_path_resolution_and_writing() {
    // Pure resolution rules.
    let home = std::path::Path::new("/home/h");
    let root = std::path::Path::new("/work/ws");
    for (label, input, maybe_home, expected) in [
        (
            "~/ expands home",
            "~/team.code-workspace",
            Some(home),
            Some(home.join("team.code-workspace")),
        ),
        (
            "relative trimmed under workspace",
            " sub/x.code-workspace ",
            Some(home),
            Some(root.join("sub/x.code-workspace")),
        ),
        (
            "absolute kept",
            "/abs/x.code-workspace",
            Some(home),
            Some(PathBuf::from("/abs/x.code-workspace")),
        ),
        (
            "only ~/ is home, not ~user",
            "~user/x",
            Some(home),
            Some(root.join("~user/x")),
        ),
        (
            "~/ refused with no home",
            "~/team.code-workspace",
            None,
            None,
        ),
    ] {
        assert_eq!(
            resolve_typed_path(input, maybe_home, root),
            expected,
            "{label}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Suggested absolute path writes in place without "created folder".
    app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
    let suggested = PathBuf::from(&app.input_prompt.as_ref().unwrap().value);
    app.submit_input_prompt();
    assert!(suggested.is_file(), "{}", app.status);
    assert!(!app.status.contains("created folder"), "{}", app.status);

    // A bare name gets the `.code-workspace` extension.
    app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
    app.input_prompt.as_mut().unwrap().value = tmp.path().join("team").display().to_string();
    app.submit_input_prompt();
    assert!(
        tmp.path().join("team.code-workspace").is_file(),
        "{}",
        app.status
    );
    assert!(!tmp.path().join("team").exists());

    // A relative path writes under the workspace root (not process cwd) and creates dirs.
    let rel = format!("croft-1602-{}", std::process::id());
    let _cleanup = RemoveOnDrop::new(std::env::current_dir().unwrap().join(&rel));
    app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
    app.input_prompt.as_mut().unwrap().value = format!("{rel}/team.code-workspace");
    app.submit_input_prompt();
    let dest = tmp.path().join(&rel).join("team.code-workspace");
    assert!(dest.is_file(), "{}", app.status);
    assert!(
        !std::env::current_dir().unwrap().join(&rel).exists(),
        "nothing under the launch directory"
    );
    assert!(
        app.status.contains(&dest.display().to_string()),
        "{}",
        app.status
    );
    assert!(app.status.contains("created folder"), "{}", app.status);
}

/// #1012: Save Workspace As suggests the team's committed file. Listing the
/// same folders, it is left alone; with another folder, saving asks first,
/// and a yes changes only `folders`, keeping names, configs and comments.
#[test]
fn save_workspace_as_asks_before_changing_a_team_file_and_keeps_the_rest_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for d in ["wsx", "wsx_lib", "extra"] {
        std::fs::create_dir(root.join(d)).unwrap();
    }
    let file = root.join("wsx/wsx.code-workspace");
    let team = "{\n  \"folders\": [ { \"path\": \".\" }, { \"path\": \"../wsx_lib\", \"name\": \"shared lib\" } ],\n  // F5 runs the app\n  \"launch\": { \"configurations\": [ { \"name\": \"Run app\" } ] }\n}\n";
    std::fs::write(&file, team).unwrap();
    let mut app = App::new(root.join("wsx")).unwrap();
    app.open_workspace_file(&file);
    app.settle_workspace_load();
    let save = |app: &mut App| {
        app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
        assert_eq!(
            app.input_prompt.as_ref().unwrap().value,
            file.display().to_string()
        );
        app.submit_input_prompt();
    };
    save(&mut app);
    assert!(app.input_prompt.is_none(), "nothing to ask: {}", app.status);
    assert!(app.status.contains("already up to date"), "{}", app.status);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), team);

    app.add_workspace_folder(root.join("extra"));
    app.settle_workspace_load();
    save(&mut app);
    assert!(app.input_prompt.as_ref().is_some_and(|p| p.confirm));
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        team,
        "Esc keeps it"
    );

    save(&mut app);
    app.submit_input_prompt();
    let out = std::fs::read_to_string(&file).unwrap();
    assert!(
        app.status.starts_with("Saved workspace (3 folders)"),
        "{}",
        app.status
    );
    assert_eq!(
        out,
        team.replace(
            "\"shared lib\" }",
            "\"shared lib\" }, {\"path\":\"../extra\"}"
        )
    );
}

#[test]
fn workspace_folder_set_persists_across_sessions_and_reroots() {
    // #153: the folder set lived only in memory — reopening the same
    // workspace came back single-folder.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let c = tmp.path().join("c");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::create_dir(&c).unwrap();
    let store = tmp.path().join("folders.json");

    let mut app = App::new(a.clone()).unwrap();
    app.workspace_folders_path = store.clone();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    app.add_workspace_folder(c.clone());
    app.settle_workspace_load();

    // A fresh session on the same primary restores the arrangement.
    let mut app2 = App::new(a.clone()).unwrap();
    app2.workspace_folders_path = store.clone();
    app2.restore_workspace_folders();
    app2.settle_workspace_load();
    let b_canon = b.canonicalize().unwrap();
    let c_canon = c.canonicalize().unwrap();
    let roots: Vec<PathBuf> = app2.roots.iter().map(Path::to_path_buf).collect();
    assert!(
        roots.contains(&b_canon) && roots.contains(&c_canon),
        "both folders come back: {roots:?}"
    );

    // A vanished folder is dropped from the record, not restored.
    std::fs::remove_dir_all(&c).unwrap();
    let mut app3 = App::new(a.clone()).unwrap();
    app3.workspace_folders_path = store.clone();
    app3.restore_workspace_folders();
    app3.settle_workspace_load();
    let roots: Vec<PathBuf> = app3.roots.iter().map(Path::to_path_buf).collect();
    assert!(roots.contains(&b_canon) && !roots.contains(&c_canon));
    let map = crate::workspace::load_folders(&store);
    assert_eq!(
        map.get(&a.display().to_string()),
        Some(&vec![b_canon.clone()]),
        "the record rewrites to what survived"
    );

    // Removing the last secondary folder prunes the key.
    app3.remove_workspace_folder(b_canon.clone());
    assert!(
        !crate::workspace::load_folders(&store).contains_key(&a.display().to_string()),
        "a single-folder workspace never lingers in the store"
    );

    // Re-rooting into a workspace with a saved set restores it.
    crate::workspace::save_folders_for_root(
        &store,
        &b_canon.display().to_string(),
        vec![a.clone()],
    )
    .unwrap();
    app3.change_workspace_root(b_canon.clone());
    app3.settle_workspace_load();
    let roots: Vec<PathBuf> = app3.roots.iter().map(Path::to_path_buf).collect();
    assert!(
        roots.contains(&a.canonicalize().unwrap()),
        "the new primary's saved folders come back with the re-root: {roots:?}"
    );
}

#[test]
fn focusing_a_secondary_roots_file_rebinds_the_test_runner_and_tasks() {
    // #151: the runner gate and the worker resolved against the primary
    // only — from a secondary folder's file, Run All refused with "no
    // test runner" even when that folder is a cargo project.
    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain");
    let proj = tmp.path().join("proj");
    std::fs::create_dir(&plain).unwrap();
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(
        proj.join("Cargo.toml"),
        "[package]\nname = \"proj\"\nversion = \"0.0.1\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("src/main.rs"),
        "fn main() {}\n#[test]\nfn proj_truth() {}\n",
    )
    .unwrap();
    std::fs::write(proj.join("Makefile"), "build:\n\techo hi\n").unwrap();

    let mut app = App::new(plain.clone()).unwrap();
    app.add_workspace_folder(proj.clone());
    app.settle_workspace_load();
    let proj_canon = proj.canonicalize().unwrap();

    // Primary focused: no runner, the gate refuses.
    app.status.clear();
    app.run_all_tests();
    assert_eq!(app.status, crate::testing::NO_RUNNER_STATUS);

    // Focus the cargo project's file: the follow tick rebinds the
    // Testing stack and the gate passes.
    app.editor
        .open_pinned(&proj_canon.join("src/main.rs"))
        .unwrap();
    settle_test_root(&mut app);
    assert_eq!(
        app.active_test_root, proj_canon,
        "the Testing stack follows"
    );
    app.status.clear();
    app.run_all_tests();
    assert_ne!(
        app.status,
        crate::testing::NO_RUNNER_STATUS,
        "the secondary folder's cargo runner is found"
    );

    // The open-Testing-view path discovers against the active folder:
    // this is the exact live sequence, and the discovery gate had its own
    // primary-root check the entry-point gates didn't cover.
    app.open_testing_view();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let _ = app.test_worker.drain(&mut app.testing);
        if app
            .testing
            .cases_for_test()
            .iter()
            .any(|(name, _)| name.contains("proj_truth"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "discovery never returned the secondary project's tests; cases: {:?}",
            app.testing.cases_for_test()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Drain the discovery's Finished before running: breaking out on the
    // first case leaves the panel busy, and run_all_tests refuses while a
    // discovery is in flight.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.testing.is_busy() {
        let _ = app.test_worker.drain(&mut app.testing);
        assert!(
            std::time::Instant::now() < deadline,
            "discovery never reported Finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // And a full RUN executes in that folder: the case must go green,
    // which only happens if cargo built and ran the secondary project.
    app.run_all_tests();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let _ = app.test_worker.drain(&mut app.testing);
        if app.testing.cases_for_test().iter().any(|(name, status)| {
            name.contains("proj_truth") && *status == crate::testing::model::TestStatus::Passed
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the secondary project's test never passed; cases: {:?}",
            app.testing.cases_for_test()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Tasks discover against the active folder too.
    let tasks = crate::tasks::discover_tasks(&app.active_workspace_root());
    assert!(
        tasks.iter().any(|t| t.command.contains("make")),
        "the secondary folder's Makefile tasks are offered: {:?}",
        tasks.iter().map(|t| t.command.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn focusing_a_secondary_roots_file_flips_source_control_to_its_repo() {
    // #149: git state was singular (one worker at the primary), so a
    // secondary root's repository was invisible — no branch, no panel
    // entries, no scm_root for its operations.
    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&plain).unwrap();
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q", "-b", "trunk"],
        vec!["config", "user.email", "a@b"],
        vec!["config", "user.name", "a"],
    ] {
        git_ok(&repo, &args);
    }
    std::fs::write(repo.join("seed.txt"), "one\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-qm", "init"]] {
        git_ok(&repo, &args);
    }
    std::fs::write(repo.join("seed.txt"), "one\ntwo\n").unwrap();

    // Primary is NOT a repo; the repo joins as a secondary folder.
    let mut app = App::new(plain.clone()).unwrap();
    app.add_workspace_folder(repo.clone());
    app.settle_workspace_load();
    let repo_canon = repo.canonicalize().unwrap();

    // Focus the secondary root's file: the SCM surfaces must follow.
    app.editor
        .open_pinned(&repo_canon.join("seed.txt"))
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut flipped = false;
    while std::time::Instant::now() < deadline {
        let _ = app.drain_git_responses();
        if app.source_control.status.branch.as_deref() == Some("trunk")
            && app
                .source_control
                .entries
                .iter()
                .any(|e| e.path == "seed.txt")
        {
            flipped = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        flipped,
        "the panel must show the secondary root's repo (branch + changes); saw {:?} / {:?}",
        app.source_control.status.branch,
        app.source_control
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        app.scm_root().canonicalize().unwrap(),
        repo_canon,
        "panel operations address the active repo's toplevel"
    );

    // The mutation path must hit the SAME repository the panel shows
    // (#150 review: staging addressed the active repo while commit still
    // ran against the primary — stage in B, commit in A).
    app.stage_all_source_control();
    app.source_control.message = String::from("from the panel");
    app.commit_staged_source_control();
    wait_for_git_net(&mut app);
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert!(
        log.contains("from the panel"),
        "the commit lands in the ACTIVE repo, the one the panel shows"
    );
}

#[test]
fn add_and_remove_workspace_folder_fan_out_across_tree_index_and_search() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::write(a.join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(b.join("util.rs"), "pub fn u() {}\n").unwrap();
    let mut app = App::new(a.clone()).unwrap();

    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();

    let b_canon = b.canonicalize().unwrap();
    assert!(app.roots.is_multi(), "the model grew");
    assert!(
        app.tree.root_paths().any(|r| r == b_canon),
        "the Explorer gained the section"
    );
    assert_eq!(app.search.roots.len(), 2, "the search panel spans both");
    assert_eq!(
        app.fs_watch_extra.len(),
        1,
        "the added root gets its own watcher share"
    );
    // The Cmd+P index rebuild runs on a walker thread: poll it in, then
    // both roots' files must appear under root-name prefixes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        app.try_install_pending_init();
        if let Some(idx) = app.file_finder_index.as_ref() {
            let rels: Vec<&str> = idx.iter().map(|e| e.rel.as_str()).collect();
            if rels.contains(&"alpha/main.rs") && rels.contains(&"beta/util.rs") {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the multi-root Cmd+P index never landed; entries: {:?}",
            app.file_finder_index
                .as_ref()
                .map(|i| i.iter().map(|e| e.rel.clone()).collect::<Vec<_>>())
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Adding it again is a no-op with an explanation.
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    assert_eq!(app.status, "Folder is already in the workspace");

    // The primary is not removable; the secondary is, and everything
    // collapses back to single-root.
    let a_canon = a.canonicalize().unwrap();
    app.remove_workspace_folder(a_canon);
    assert!(app.roots.is_multi(), "removing the primary is refused");
    app.remove_workspace_folder(b_canon.clone());
    assert!(!app.roots.is_multi());
    assert!(
        !app.tree.root_paths().any(|r| r == b_canon),
        "the section left the Explorer"
    );
    assert_eq!(app.search.roots.len(), 1);
    assert!(app.fs_watch_extra.is_empty());
}

/// #146 + #968: primary and secondary workspace roots are filtered out of
/// batch deletes and refused by both F2 and direct `FileMove::Rename`, while
/// child files still open the rename prompt normally.
#[test]
fn workspace_roots_cannot_be_deleted_or_renamed() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("root-a");
    let b = tmp.path().join("root-b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let app_py = a.join("app.py");
    std::fs::write(&app_py, "print('hi')\n").unwrap();

    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    app.focus_pane(Pane::Tree);

    // #146: mixed delete filters both workspace roots; roots-only batch refuses outright.
    app.delete_paths(vec![app_py.clone(), a.clone(), b.clone()]);
    let prompt = app.input_prompt.as_ref().expect("the confirm opens");
    match &prompt.purpose {
        crate::widgets::input_prompt::InputPurpose::TreeDelete { paths } => {
            assert_eq!(paths.as_slice(), std::slice::from_ref(&app_py));
        }
        other => panic!("wrong prompt purpose: {other:?}"),
    }
    app.input_prompt = None;

    app.delete_paths(vec![a.clone(), b.clone()]);
    assert!(app.input_prompt.is_none());
    assert_eq!(app.status, "Workspace roots cannot be deleted");

    // #968: F2 refuses both primary and secondary workspace root rows.
    let b_canon = b.canonicalize().unwrap();
    for (label, primary_match, fallback_match) in
        [("primary root", &a, &a), ("secondary root", &b_canon, &b)]
    {
        let idx = app
            .tree
            .nodes
            .iter()
            .position(|n| &n.path == primary_match || &n.path == fallback_match)
            .unwrap_or_else(|| panic!("{label} row"));
        app.tree.select(idx);
        app.handle_key(key(KeyCode::F(2), KeyModifiers::NONE))
            .unwrap();
        assert!(app.prompt.is_none(), "F2 on {label} must not open prompt");
        assert_eq!(app.status, "Workspace roots cannot be renamed");
    }

    // Direct FileMove::Rename refuses both roots without touching the filesystem.
    for root_path in [a.clone(), b.clone()] {
        assert!(!app.run_file_move(FileMove::Rename {
            parent: tmp.path().to_path_buf(),
            old: root_path,
            new_name: String::from("renamed-root"),
        }));
        assert_eq!(app.status, "Workspace roots cannot be renamed");
    }
    assert!(a.exists() && b.exists());
    assert!(!tmp.path().join("renamed-root").exists());

    // Non-root child entry still opens the rename prompt normally.
    let file_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path == app_py)
        .expect("child file row");
    app.tree.select(file_idx);
    app.handle_key(key(KeyCode::F(2), KeyModifiers::NONE))
        .unwrap();
    assert!(app.prompt.is_some(), "F2 on a regular file opens rename");
}

/// #1000: a file click starts browsing. Rename, delete and arrows act on
/// tree rows until a double-click or Enter hands the file to the editor.
#[test]
fn clicked_file_keeps_row_actions_and_previews_neighbours() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    std::fs::write(&a, "first\nunchanged\n").unwrap();
    std::fs::write(&b, "second\nunchanged\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    let press = |app: &mut App, code| app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
    app.terminal_maximized = true;
    click_open_in_explorer(&mut app, "a.txt");
    assert!(!app.terminal_maximized);
    assert!(app.is_explorer_focused() && !app.editor.focused && app.editor.preview);
    assert_eq!(app.tree.selected_path(), Some(a.as_path()));
    press(&mut app, KeyCode::F(2));
    assert!(matches!(&app.prompt.as_ref().unwrap().kind, PromptKind::Rename(p) if p == &a));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Delete);
    assert!(
        app.input_prompt
            .as_ref()
            .is_some_and(|p| p.confirm && p.title.contains("a.txt"))
    );
    press(&mut app, KeyCode::Char('n'));
    assert!(a.exists());
    assert!(!app.editor.dirty);
    assert_eq!(app.editor.lines[0], "first");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.selected_path(), Some(b.as_path()));
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 0);
    assert!(app.is_explorer_focused() && app.editor.preview);
    assert_eq!(app.editor.tab_count(), 1);
    app.handle_key(key(KeyCode::Up, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.tree.action_paths().len(), 2);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    assert!(app.focus == Pane::Editor && !app.editor.preview);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.editor.cursor_row, 1);
    app.focus_pane(Pane::Tree);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    app.tree_click.clear();
    click_open_in_explorer(&mut app, "b.txt");
    click_open_in_explorer(&mut app, "b.txt");
    assert!(app.focus == Pane::Editor && !app.editor.preview);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.tab_count(), 2);
}

/// Explorer open/click focus handoff across all supported file types, folder
/// clicks staying in the tree, Right-arrow preview keeping tree focus, and
/// arrow navigation in opened text files and Markdown preview.
#[test]
fn explorer_open_preview_and_click_focus_handoff() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    let md_body: String = (0..200).map(|i| format!("line {i}\n")).collect();
    std::fs::write(tmp.path().join("plain.txt"), "alpha\nbeta\n").unwrap();
    std::fs::write(tmp.path().join("code.rs"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(tmp.path().join("notes.md"), md_body).unwrap();
    std::fs::write(tmp.path().join("data.csv"), csv_body(5)).unwrap();
    std::fs::write(tmp.path().join("data.tsv"), "a\tb\n1\t2\n").unwrap();
    std::fs::write(tmp.path().join("conf.json"), "{\"a\": 1}\n").unwrap();
    std::fs::write(tmp.path().join("peek.txt"), "hello\n").unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/lib.rs"), "fn main() {}\n").unwrap();
    write_test_png(&tmp.path().join("shot.png"));
    write_three_page_pdf(&tmp.path().join("doc.pdf"));

    // Right arrow previews without stealing focus from the Explorer.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let peek_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.file_name().is_some_and(|f| f == "peek.txt"))
        .expect("peek.txt in the tree");
    app.tree.selected = peek_idx;
    app.focus_pane(Pane::Tree);
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "hello");
    assert!(matches!(app.focus, Pane::Tree));

    // Opened text file takes arrow keys without moving Explorer selection.
    open_from_explorer(&mut app, "code.rs");
    let before = app.tree.selected;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(app.tree.selected, before);

    // Opened Markdown file scrolls its rendered preview on Down.
    open_from_explorer(&mut app, "notes.md");
    assert!(matches!(app.focus, Pane::Editor));
    app.toggle_markdown_preview();
    assert!(app.editor.markdown_preview.is_some());
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.markdown_preview.as_ref().unwrap().scroll > 0);

    // Opening any previewable file type via Enter lands keyboard focus in Editor.
    for name in [
        "plain.txt",
        "code.rs",
        "notes.md",
        "data.csv",
        "data.tsv",
        "conf.json",
        "shot.png",
        "doc.pdf",
    ] {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        open_from_explorer(&mut app, name);
        assert!(
            matches!(app.focus, Pane::Editor),
            "{name}: opening must hand keyboard to the editor"
        );
    }

    // Single-click previews keep Explorer focus, including non-text viewers.
    for name in ["plain.txt", "data.csv", "notes.md", "shot.png", "doc.pdf"] {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        click_open_in_explorer(&mut app, name);
        assert!(
            app.is_explorer_focused() && app.editor.preview,
            "{name}: clicking must keep the keys in the Explorer"
        );
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.focus == Pane::Editor && !app.editor.preview);
        assert_eq!(app.editor.tab_count(), 1);
    }
    let mut folder_app = App::new(tmp.path().to_path_buf()).unwrap();
    click_open_in_explorer(&mut folder_app, "src");
    assert!(
        matches!(folder_app.focus, Pane::Tree),
        "clicking a folder keeps keyboard in the Explorer"
    );
}

/// Reveal-in-Explorer expands an auto-hidden sidebar (#302) and keeps the
/// Cmd+K E chord bound to reveal rather than terminal pane restore.
#[test]
fn reveal_in_explorer_shows_collapsed_sidebar_and_keeps_cmd_k_e() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_auto_hide = true;
    app.show_tree = true;
    app.focus_pane(Pane::Editor);
    // #302: auto-hide collapses on the dwell tick.
    app.tick_sidebar_auto_hide_at(
        std::time::Instant::now() + crate::app::sidebar_dwell::AUTO_HIDE_DWELL,
    );
    assert!(!app.show_tree, "collapsed first");

    app.reveal_in_explorer(f);
    assert!(app.show_tree, "reveal shows a collapsed sidebar");

    // Cmd+K E still routes to Reveal in Explorer without un-collapsing terminals.
    let (_tmp, mut app, _term) = app_with_terminal_panes(2);
    app.toggle_terminal_collapse(1);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('e'), KeyModifiers::NONE)));
    assert_eq!(
        app.status, "Reveal in Explorer View: no active file",
        "Cmd+K E must still reach reveal-in-Explorer"
    );
    assert!(
        app.terminals[1].collapsed,
        "and must not un-collapse terminal panes"
    );
}

/// #345: the Explorer's unreviewed dots track the ledger on every path that
/// changes it — real FS watcher drain, single-file review, whole-lane review,
/// and removing a workspace folder whose files are queued.
#[test]
fn the_explorer_dots_follow_the_agent_ledger() {
    let tmp = tempfile::tempdir().unwrap();
    let touched = tmp.path().join("touched.rs");
    std::fs::write(&touched, "fn a() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        app.tree.agent_touched.is_empty(),
        "staging: nothing decorated before an agent writes"
    );

    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));

    // Let the watcher establish itself first so the write is reliably delivered.
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Through the real drain (no manual sync): write the file and wait for the dot.
    std::fs::write(&touched, "fn a() { todo!() }\n").unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the watcher event to reach the tree",
        || {
            app.drain_fs_events();
            app.tree.agent_touched.contains(&touched)
        },
    );
    assert!(
        app.tree.agent_touched.contains(&touched),
        "the drain must light the row it attributed (ledger has {} unreviewed)",
        app.agent_ledger.unreviewed_files()
    );
    assert!(app.tree.is_agent_touched(&touched));
    assert_eq!(
        app.agent_ledger.unreviewed_files(),
        app.tree.agent_touched.len(),
        "the badge and the dots must be the same number"
    );

    // Reviewing one file clears its dot without a further nudge.
    assert!(app.mark_agent_file_reviewed("claude", &touched));
    assert!(!app.tree.agent_touched.contains(&touched));

    // Reviewing the whole lane clears every dot.
    let mut changed = std::collections::BTreeSet::new();
    changed.insert(touched.clone());
    std::fs::write(&touched, "fn a() { 1 }\n").unwrap();
    assert!(app.attribute_writes_to_working_agents(&changed));
    app.sync_agent_lane_decorations();
    assert!(app.tree.agent_touched.contains(&touched));
    app.mark_agent_lane_reviewed("claude");
    assert!(app.tree.agent_touched.is_empty());

    // Removing a workspace folder drops its queued rows from both tree and ledger.
    let secondary = tempfile::tempdir().unwrap();
    let in_second = secondary.path().join("s.rs");
    std::fs::write(&in_second, "fn s() {}\n").unwrap();
    app.roots.add(secondary.path().to_path_buf());
    let mut second_changed = std::collections::BTreeSet::new();
    second_changed.insert(in_second);
    assert!(app.attribute_writes_to_working_agents(&second_changed));
    app.sync_agent_lane_decorations();
    assert_eq!(app.tree.agent_touched.len(), 1);

    app.remove_workspace_folder(secondary.path().to_path_buf());
    assert!(
        app.tree.agent_touched.is_empty(),
        "removed folder's rows outlived it: {:?}",
        app.tree.agent_touched
    );
    assert_eq!(app.agent_ledger.unreviewed_files(), 0);
}

/// While a session is shown the tree carries the list as its last section;
/// a change swaps that section rather than stacking a second one.
#[test]
fn the_tree_breakpoint_section_follows_changes_without_duplicating() {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    let (_tmp, mut app, a, _b) = app_with_breakpoints();
    app.run_debug.debug_active = true;
    app.run_debug.debug_rows = vec![DebugRow {
        indent: 0,
        kind: DebugRowKind::Header {
            title: String::from("CALL STACK"),
        },
    }];
    app.sync_breakpoint_list();
    let count = |app: &App| {
        (
            app.run_debug
                .debug_rows
                .iter()
                .filter(
                    |r| matches!(&r.kind, DebugRowKind::Header { title } if title == "BREAKPOINTS"),
                )
                .count(),
            app.run_debug
                .debug_rows
                .iter()
                .filter(|r| matches!(r.kind, DebugRowKind::Breakpoint { .. }))
                .count(),
        )
    };
    assert_eq!(count(&app), (1, 3));
    app.editor.breakpoints.get_mut(&a).unwrap().insert(2);
    app.sync_breakpoint_list();
    assert_eq!(count(&app), (1, 4), "one header, one more row");
    assert!(matches!(
        &app.run_debug.debug_rows[0].kind,
        DebugRowKind::Header { title } if title == "CALL STACK"
    ));
}

/// #969: both prompts reveal the result and a nested rename goes through
/// the normal open-tab and history updates, including a move up one level.
#[test]
fn nested_explorer_prompts_reveal_and_retarget_the_open_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (mut app, _hist) = app_with_history(&root);
    new_file_prompt(&mut app, &root);
    type_into_prompt(&mut app, "pkg/src/app.txt");
    app.commit_prompt();
    let first = root.join("pkg/src/app.txt");
    assert_eq!(app.editor.path.as_deref(), Some(first.as_path()));
    assert_eq!(app.tree.nodes[app.tree.selected].path, first);
    crate::history::record_in(&app.history_root, &first, b"version", 1_000).unwrap();

    app.open_rename_prompt(first.clone());
    app.prompt.as_mut().unwrap().buffer = "../../../escape.txt".into();
    app.commit_prompt();
    assert!(app.prompt.as_ref().unwrap().error.is_some());
    assert!(first.exists());
    app.prompt.as_mut().unwrap().buffer = "../lib/main.txt".into();
    app.commit_prompt();
    let moved = root.join("pkg/lib/main.txt");
    assert!(!first.exists());
    assert!(moved.is_file());
    assert_eq!(app.editor.path.as_deref(), Some(moved.as_path()));
    assert_eq!(app.tree.nodes[app.tree.selected].path, moved);
    assert_eq!(
        crate::history::entries_in(&app.history_root, &moved).len(),
        1
    );
}

/// #969: creating beside an open file outside the workspace uses that file's
/// parent directory as the boundary instead of the unrelated workspace root.
#[test]
fn create_prompt_allows_siblings_beside_outside_workspace_file() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_dir = outside.path().canonicalize().unwrap();
    let outside_file = outside_dir.join("note.txt");
    std::fs::write(&outside_file, "hi\n").unwrap();

    let (mut app, _hist) = app_with_history(ws.path());
    app.editor.open_pinned(&outside_file).unwrap();
    app.focus_pane(Pane::Editor);

    let target_dir = app.palette_create_target_dir();
    assert_eq!(target_dir, outside_dir);

    new_file_prompt(&mut app, &target_dir);
    type_into_prompt(&mut app, "sibling.txt");
    app.commit_prompt();
    assert!(app.prompt.is_none());
    let created = outside_dir.join("sibling.txt");
    assert!(created.is_file());
    assert_eq!(app.editor.path.as_deref(), Some(created.as_path()));

    // Escaping above the outside target directory is still refused.
    new_file_prompt(&mut app, &target_dir);
    type_into_prompt(&mut app, "../escape.txt");
    app.commit_prompt();
    assert!(app.prompt.as_ref().unwrap().error.is_some());
}

#[test]
fn explorer_undo_and_redo_rename_via_ctrl_z_and_keeps_dirty_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("renamed.toml");
    let new_path = tmp.path().join("settings.toml");
    std::fs::write(&old, "k = 1\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.explorer_trash_dir = Some(tmp.path().join(".test-trash"));
    app.editor.open_pinned(&old).unwrap();
    app.editor.lines[0] = String::from("k = 2");
    app.editor.dirty = true;
    app.focus_pane(Pane::Tree);

    assert!(app.run_file_move(FileMove::Rename {
        parent: tmp.path().to_path_buf(),
        old: old.clone(),
        new_name: String::from("settings.toml"),
    }));
    assert!(!old.exists() && new_path.exists());
    assert_eq!(app.editor.path.as_deref(), Some(new_path.as_path()));
    assert!(app.editor.dirty);

    // Context menu now offers Undo Rename.
    let menu = app.tree_context_menu_items(app.tree.nodes.get(app.tree.selected), &[], tmp.path());
    assert!(
        menu.iter()
            .any(|(label, a)| label == "Undo Rename" && *a == MenuAction::ExplorerUndo),
        "context menu must include Undo Rename: {menu:?}"
    );

    // Ctrl+Z with Explorer focused undoes the rename instead of opening zoxide.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.zoxide_jump.is_none());
    assert!(old.exists() && !new_path.exists());
    assert_eq!(app.editor.path.as_deref(), Some(old.as_path()));
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines[0], "k = 2");

    // Ctrl+Shift+Z redoes the rename.
    assert!(is_tree_redo_key(key(
        KeyCode::Char('Z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    )));
    assert!(is_tree_redo_key(key(
        KeyCode::Char('z'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    )));
    assert!(!is_tree_redo_key(key(
        KeyCode::Char('z'),
        KeyModifiers::CONTROL,
    )));
    app.handle_key(key(
        KeyCode::Char('Z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(!old.exists() && new_path.exists());
    assert_eq!(app.editor.path.as_deref(), Some(new_path.as_path()));
    assert!(app.editor.dirty);

    // Undo again so stack is empty, then Ctrl+Z falls back to zoxide jump.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(old.exists());
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        app.zoxide_jump.is_some(),
        "Ctrl+Z falls back to zoxide jump once the Explorer undo stack is empty"
    );
}

#[test]
fn explorer_undo_refuses_when_disk_changed_since_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("a.txt");
    let new_path = tmp.path().join("b.txt");
    std::fs::write(&old, "original\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Tree);
    assert!(app.run_file_move(FileMove::Rename {
        parent: tmp.path().to_path_buf(),
        old: old.clone(),
        new_name: String::from("b.txt"),
    }));

    // Create a conflicting file at the original path.
    std::fs::write(&old, "replacement\n").unwrap();
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        app.status.contains("already exists"),
        "status: {}",
        app.status
    );
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "replacement\n");
    assert_eq!(std::fs::read_to_string(&new_path).unwrap(), "original\n");

    // Removing the renamed file also refuses cleanly.
    std::fs::remove_file(&old).unwrap();
    std::fs::remove_file(&new_path).unwrap();
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        app.status.contains("no longer exists"),
        "status: {}",
        app.status
    );
}

#[test]
fn explorer_undo_redo_move_copy_and_create_and_confirm_multi_item() {
    let tmp = tempfile::tempdir().unwrap();
    let trash_dir = tmp.path().join(".test-trash");
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let f1 = tmp.path().join("one.txt");
    let f2 = tmp.path().join("two.txt");
    std::fs::write(&f1, "1\n").unwrap();
    std::fs::write(&f2, "2\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.explorer_trash_dir = Some(trash_dir);
    app.focus_pane(Pane::Tree);

    // 1. Multi-item move asks confirmation before undoing.
    assert!(app.apply_paste_or_drop(&sub, &[f1.clone(), f2.clone()], ExplorerClipMode::Cut));
    assert!(sub.join("one.txt").exists() && sub.join("two.txt").exists());
    assert!(!f1.exists() && !f2.exists());

    app.undo_explorer_op();
    let confirm = app
        .input_prompt
        .as_ref()
        .expect("multi-item move undo must open confirmation");
    assert_eq!(confirm.title, "Undo move of 2 items?");
    // Declining keeps files moved and keeps op on stack.
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(sub.join("one.txt").exists());

    // Confirming restores both files to root.
    app.undo_explorer_op();
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    assert!(f1.exists() && f2.exists());
    assert!(!sub.join("one.txt").exists() && !sub.join("two.txt").exists());

    // Redo moves them back into sub.
    app.redo_explorer_op();
    assert!(sub.join("one.txt").exists() && sub.join("two.txt").exists());

    // 2. Single copy undo moves copy to Trash and redo restores it.
    assert!(app.apply_paste_or_drop(tmp.path(), &[sub.join("one.txt")], ExplorerClipMode::Copy));
    let copied = tmp.path().join("one.txt");
    assert!(copied.exists());
    app.undo_explorer_op();
    assert!(
        app.input_prompt.is_none(),
        "single copy undo runs immediately"
    );
    assert!(!copied.exists());
    app.redo_explorer_op();
    assert!(copied.exists());
    assert_eq!(std::fs::read_to_string(&copied).unwrap(), "1\n");

    // 3. New File prompt creates a file; undo moves it to Trash; redo restores it.
    new_file_prompt(&mut app, tmp.path());
    type_into_prompt(&mut app, "brand_new.rs");
    app.commit_prompt();
    let created = tmp.path().join("brand_new.rs");
    assert!(created.exists());
    // Palette command works even after Create focused the Editor!
    assert!(app.focus == Pane::Editor);
    app.run_command(crate::widgets::command_palette::Command::ExplorerUndo);
    assert!(!created.exists());
    app.run_command(crate::widgets::command_palette::Command::ExplorerRedo);
    assert!(created.exists());
}

#[test]
fn explorer_undo_delete_confirms_and_restores_from_trash() {
    let tmp = tempfile::tempdir().unwrap();
    let trash_dir = tmp.path().join(".test-trash");
    let f1 = tmp.path().join("alpha.txt");
    let f2 = tmp.path().join("beta.txt");
    std::fs::write(&f1, "alpha body\n").unwrap();
    std::fs::write(&f2, "beta body\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.explorer_trash_dir = Some(trash_dir);
    app.focus_pane(Pane::Tree);

    app.perform_delete_paths(vec![f1.clone(), f2.clone()]);
    assert!(!f1.exists() && !f2.exists());

    // Undoing delete ALWAYS asks confirmation.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    let confirm = app
        .input_prompt
        .as_ref()
        .expect("delete undo must ask confirmation");
    assert_eq!(confirm.title, "Restore 2 items from Trash?");

    // Cancel keeps them in Trash.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!f1.exists() && !f2.exists());

    // Accept restores both files with original contents.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(std::fs::read_to_string(&f1).unwrap(), "alpha body\n");
    assert_eq!(std::fs::read_to_string(&f2).unwrap(), "beta body\n");

    // Redo trashes them again cleanly.
    app.handle_key(key(
        KeyCode::Char('Z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(!f1.exists() && !f2.exists());
}

#[test]
fn explorer_undo_protects_changed_descendants_and_invalidates_redo_on_new_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source = root.join("folder");
    let dir = root.join("out");
    std::fs::create_dir_all(source.join(".nested")).unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(source.join(".nested/file"), "first").unwrap();
    let (mut app, _hist) = app_with_history(&root);
    app.explorer_trash_dir = Some(root.join(".test-trash"));
    assert!(app.apply_paste_or_drop(&dir, &[source], ExplorerClipMode::Copy));
    app.undo_explorer_op();
    assert!(!dir.join("folder").exists());
    app.redo_explorer_op();
    let file = dir.join("folder/.nested/file");
    std::fs::write(&file, "edited after copy").unwrap();
    app.undo_explorer_op();
    assert!(app.status.contains("changed since"), "{}", app.status);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "edited after copy");

    for new_name in ["a.txt", "b.txt"] {
        new_file_prompt(&mut app, &root);
        type_into_prompt(&mut app, new_name);
        app.commit_prompt();
        if new_name == "a.txt" {
            app.undo_explorer_op();
            assert!(app.explorer_undo.redo_label().is_some());
        }
    }
    app.redo_explorer_op();
    assert_eq!(app.status, "Nothing to redo");
    assert!(!root.join("a.txt").exists() && root.join("b.txt").exists());
}

#[test]
fn explorer_undo_rechecks_whole_batch_after_confirmation_and_rejects_stale_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (mut app, _hist) = app_with_history(&root);
    app.explorer_trash_dir = Some(root.join(".test-trash"));
    let a = root.join("a");
    let b = root.join("b");
    std::fs::write(&a, "original a").unwrap();
    std::fs::write(&b, "original b").unwrap();
    app.perform_delete_paths(vec![a.clone(), b.clone()]);
    app.undo_explorer_op();
    std::fs::write(&b, "new b").unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("already exists"), "{}", app.status);
    assert!(!a.exists());
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "new b");

    std::fs::remove_file(&b).unwrap();
    app.undo_explorer_op();
    app.explorer_undo.clear();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("history changed"), "{}", app.status);
    assert!(!a.exists() && !b.exists());
}

#[test]
fn explorer_undo_keeps_successes_and_failures_separate_after_partial_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (mut app, _hist) = app_with_history(&root);
    let a = root.join("a");
    let b = root.join("b");
    let old = root.join("old");
    std::fs::write(&a, "from a").unwrap();
    std::fs::write(&b, "from b").unwrap();
    // Both destinations are free at preflight, but the first move
    // occupies the second's destination before it can be applied.
    app.explorer_undo.record_moves(
        "Move",
        vec![
            crate::app::explorer_undo::PendingMoveStamp::capture(old.clone()).into_moved(a.clone()),
            crate::app::explorer_undo::PendingMoveStamp::capture(old.clone()).into_moved(b.clone()),
        ],
    );
    app.undo_explorer_op();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("failed after 1"), "{}", app.status);
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "from a");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "from b");
    assert_eq!(app.explorer_undo.undo_label().as_deref(), Some("Move"));
    assert_eq!(app.explorer_undo.redo_label().as_deref(), Some("Move"));
    app.redo_explorer_op();
    assert_eq!(std::fs::read_to_string(a).unwrap(), "from a");
    assert!(!old.exists());
}

/// Renaming files and moving folders preserves local history entries and
/// updates every open background/active editor tab path along with them.
#[test]
fn explorer_rename_and_move_preserve_history_and_open_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join("archive")).unwrap();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::create_dir_all(root.join("dest")).unwrap();
    std::fs::write(root.join("notes.txt"), "v3\n").unwrap();
    std::fs::write(root.join("docs/a.md"), "a\n").unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join("dir/b.txt"), "b").unwrap();
    std::fs::write(root.join("c.txt"), "c").unwrap();

    let (mut app, _hist) = app_with_history(&root);

    // Renaming a file moves its local history.
    crate::history::record_in(&app.history_root, &root.join("notes.txt"), b"v1\n", 1_000).unwrap();
    crate::history::record_in(&app.history_root, &root.join("notes.txt"), b"v2\n", 60_000).unwrap();
    assert!(app.run_file_move(FileMove::Rename {
        parent: root.clone(),
        old: root.join("notes.txt"),
        new_name: String::from("journal.txt"),
    }));
    let moved = crate::history::entries_in(&app.history_root, &root.join("journal.txt"));
    assert_eq!(
        moved.iter().map(|s| s.millis).collect::<Vec<_>>(),
        [60_000, 1_000]
    );
    assert!(crate::history::entries_in(&app.history_root, &root.join("notes.txt")).is_empty());

    // Moving a folder into another keeps its descendant files' history.
    let old_doc = root.join("docs/a.md");
    crate::history::record_in(&app.history_root, &old_doc, b"a0\n", 1_000).unwrap();
    assert!(app.run_file_move(FileMove::Paste {
        dest_dir: root.join("archive"),
        paths: vec![root.join("docs")],
    }));
    let new_doc = root.join("archive/docs/a.md");
    assert!(new_doc.exists());
    assert_eq!(
        crate::history::entries_in(&app.history_root, &new_doc).len(),
        1
    );
    assert!(crate::history::entries_in(&app.history_root, &old_doc).is_empty());

    // Moving files and folders via Cut carries open background tabs along.
    app.editor.open_pinned(&root.join("a.txt")).unwrap();
    app.editor.open_in_new_tab(&root.join("dir/b.txt")).unwrap();
    app.editor.open_in_new_tab(&root.join("c.txt")).unwrap();
    assert!(app.apply_paste_or_drop(
        &root.join("dest"),
        &[root.join("a.txt"), root.join("dir")],
        ExplorerClipMode::Cut
    ));
    let paths: Vec<_> = app
        .editor
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(paths.contains(&root.join("dest/a.txt")), "{paths:?}");
    assert!(paths.contains(&root.join("dest/dir/b.txt")), "{paths:?}");
}

#[test]
fn the_explorer_dims_files_missing_from_the_scrubbed_commit() {
    // #371: at a commit, a file its tree lacks dims; the working tree and
    // closing the scrubber clear it.
    let repo = scrub_repo();
    std::fs::write(repo.path().join("new.txt"), "fresh\n").unwrap();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    let new = repo.path().join("new.txt");
    let old = repo.path().join("a.txt");
    app.scrub_history();
    assert!(app.tree.scrub_tree.is_none(), "opening parks at the tree");
    app.handle_scrubber_key(KeyCode::Left);
    assert!(app.tree.is_absent_at_scrub(&new), "new.txt is not in HEAD");
    assert!(!app.tree.is_absent_at_scrub(&old), "a.txt is");
    app.handle_scrubber_key(KeyCode::Home);
    assert!(
        !app.tree.is_absent_at_scrub(&new),
        "Home clears the dimming"
    );
    app.handle_scrubber_key(KeyCode::Left);
    assert!(app.tree.is_absent_at_scrub(&new));
    app.handle_scrubber_key(KeyCode::Right);
    assert!(
        !app.tree.is_absent_at_scrub(&new),
        "stepping to the working tree clears it"
    );
    app.handle_scrubber_key(KeyCode::Left);
    app.handle_scrubber_key(KeyCode::Esc);
    assert!(app.tree.scrub_tree.is_none(), "closing clears it");
}

/// Saving a file whose parent folder was removed recreates the folder unless
/// a regular file now occupies that path, in which case save fails cleanly.
#[test]
fn saving_with_removed_parent_folder_recreates_dir_unless_blocked_by_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_plan_whose_folder_was_removed(tmp.path());
    app.save();
    if app.editor.dirty {
        app.save();
    }
    assert!(!app.editor.dirty, "still unsaved: {}", app.status);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("notes/plan.md")).unwrap(),
        "# Plan\n\n- step one\n- step two\n"
    );

    // Negative: a regular file sitting where the folder was blocks save cleanly.
    let tmp2 = tempfile::tempdir().unwrap();
    let mut app = app_with_plan_whose_folder_was_removed(tmp2.path());
    std::fs::write(tmp2.path().join("notes"), "a file, not a folder\n").unwrap();
    app.save();
    app.save();
    assert!(app.editor.dirty, "edits stay only in the buffer");
    assert!(app.status.starts_with("Save failed"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(tmp2.path().join("notes")).unwrap(),
        "a file, not a folder\n"
    );
}

#[test]
fn a_click_on_the_explorer_outline_still_jumps_with_the_secondary_bar_up() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = secondary_outline_app(&tmp, 30);
    let backend = ratatui::backend::TestBackend::new(160, 45);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (left, _) = outline_hosts(&app);
    let (x, y) = find_painted(&term, "sym_004", left).expect("sym_004 in the Explorer");
    left_click(&mut app, x + 2, y);
    assert_eq!(
        app.editor.cursor_row, 8,
        "the caret moves to sym_004's line"
    );
}

fn new_file_prompt(app: &mut App, tmp: &std::path::Path) {
    app.open_create_prompt(CreateKind::File, tmp.to_path_buf());
}

fn type_into_prompt(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
}

/// #1123: Explorer Rename selects a file stem or an entire folder name.
/// A paste with no printable text leaves the initial selection intact.
#[test]
fn explorer_rename_selects_the_stem_and_accepts_a_whole_name_too() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir(root.join("api.v2")).unwrap();
    for file in ["main.test.rs", ".env", ".env.local", "数据.txt", "LICENSE"] {
        std::fs::write(root.join(file), "original").unwrap();
    }
    let mut app = App::new(root.to_path_buf()).unwrap();
    for (old, expected) in [
        ("main.test.rs", "new.rs"),
        (".env", "new"),
        (".env.local", "new.local"),
        ("数据.txt", "new.txt"),
        ("LICENSE", "new"),
        ("api.v2", "new"),
    ] {
        app.open_rename_prompt(root.join(old));
        app.handle_paste("\r\n");
        type_into_prompt(&mut app, "new");
        assert_eq!(app.prompt.as_ref().unwrap().buffer, expected, "{old}");
    }
    let path = root.join("main.test.rs");
    app.open_rename_prompt(path.clone());
    let prompt = app.prompt.as_ref().unwrap();
    let line = app.prompt_field_line(prompt, 36, Color::Yellow);
    let selected: String = line
        .spans
        .iter()
        .filter(|span| {
            span.style.add_modifier.contains(Modifier::REVERSED)
                && span.style.fg != Some(Color::Yellow)
        })
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(selected, "main.test");
    app.handle_paste("名\n前");
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "名前.rs");
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .unwrap();
    app.clipboard_reader = || Some("next.md".into());
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "next.md");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_to_string(root.join("next.md")).unwrap(),
        "original"
    );
}

/// Selection uses grapheme boundaries even when its anchor is on the right.
/// Navigation collapses to the requested edge and deletion removes only the
/// selected text (#1123).
#[test]
fn small_prompt_selection_walks_copies_cuts_and_deletes_whole_clusters() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let press = |app: &mut App, code, mods| app.handle_key(key(code, mods)).unwrap();
    let value = |app: &App| app.prompt.as_ref().unwrap().buffer.clone();
    let shift = KeyModifiers::SHIFT;
    let ctrl = KeyModifiers::CONTROL;
    new_file_prompt(&mut app, tmp.path());
    app.handle_paste("Café e\u{301}👍🏽");
    press(&mut app, KeyCode::Left, shift);
    press(&mut app, KeyCode::Left, shift);
    press(&mut app, KeyCode::Char('c'), ctrl);
    assert_eq!(crate::clipboard::last_copy().as_deref(), Some("e\u{301}👍🏽"));
    press(&mut app, KeyCode::Char('x'), ctrl);
    assert_eq!(value(&app), "Café ");
    press(&mut app, KeyCode::Home, shift);
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    type_into_prompt(&mut app, "name");
    assert_eq!(value(&app), "Café name");
    press(&mut app, KeyCode::Left, shift | ctrl);
    press(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(value(&app), "Café ");
    press(&mut app, KeyCode::Char('a'), KeyModifiers::SUPER);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    type_into_prompt(&mut app, "x");
    assert_eq!(value(&app), "xCafé ");
    press(&mut app, KeyCode::End, shift);
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(value(&app), "x");
}

/// Explorer New File prompt: caret movement/deletion, word navigation/deletion,
/// bracketed paste and Ctrl+V paste at caret, and overlay paste isolation
/// (Quick Open and shortcuts modal over the prompt).
#[test]
fn new_file_prompt_caret_editing_and_paste_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Caret-based editing (Left, Delete, Right, Home, End, Backspace).
    new_file_prompt(&mut app, tmp.path());
    type_into_prompt(&mut app, "mian.rs");
    for _ in 0..6 {
        app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    type_into_prompt(&mut app, "i");
    assert_eq!(app.prompt.as_ref().expect("prompt open").buffer, "main.rs");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "ain.r");

    // Word delete/walk and bracketed paste stripping newlines at the caret.
    new_file_prompt(&mut app, tmp.path());
    type_into_prompt(&mut app, "docs/old name.md");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "docs/old name.");
    app.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL))
        .unwrap();
    app.handle_paste("X\nY");
    assert_eq!(
        app.prompt.as_ref().unwrap().buffer,
        "docs/old XYname.",
        "paste drops newline and lands at caret"
    );

    // Ctrl+V as a key reads the clipboard and pastes at the caret.
    app.clipboard_reader = || Some(String::from("lib\n"));
    new_file_prompt(&mut app, tmp.path());
    type_into_prompt(&mut app, "src/.rs");
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "src/lib.rs");

    // Quick Open over the prompt captures paste without mutating the hidden prompt.
    new_file_prompt(&mut app, tmp.path());
    type_into_prompt(&mut app, "main.rs");
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.file_finder.is_some(), "Ctrl+P opens Quick Open");
    assert!(app.prompt.is_some(), "prompt stays open underneath");
    app.handle_paste("lib.rs");
    assert_eq!(app.file_finder.as_ref().unwrap().query, "lib.rs");
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "main.rs");
    app.file_finder = None;

    // A non-text modal over the prompt swallows paste without leaking to prompt or editor.
    app.open_shortcuts_modal();
    app.handle_paste("lib.rs");
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "main.rs");
    assert!(
        !app.editor.lines.join("\n").contains("lib.rs"),
        "paste must not fall through to the editor behind"
    );
}

/// A move of `names` from the workspace root into its `sub` folder, waiting
/// for the language servers.
fn pending_move_into_sub(app: &App, root: &Path, names: &[&str]) -> PendingFileMove {
    PendingFileMove {
        request_id: 1,
        op: FileMove::Paste {
            dest_dir: root.join("sub"),
            paths: names.iter().map(|n| root.join(n)).collect(),
        },
        renames: names
            .iter()
            .map(|n| crate::lsp::manager::FileRenameOp {
                old: root.join(n),
                new: root.join("sub").join(n),
                is_dir: false,
            })
            .collect(),
        sources: crate::app::explorer_undo::MoveSources::capture(
            names.iter().map(|n| root.join(n)),
        ),
        deadline: std::time::Instant::now(),
        baseline: app.edit_seqs_in_every_group(),
    }
}

/// The servers' edit prefixing the text at `col` of the first line of `path`.
fn insert_sub(path: &Path, col: usize) -> (PathBuf, Vec<crate::widgets::editor::TextSpanEdit>) {
    let edit = crate::widgets::editor::TextSpanEdit {
        start: (0, col),
        end: (0, col),
        new_text: String::from("sub."),
        utf16: false,
    };
    (path.to_path_buf(), vec![edit])
}

/// #984: references in an open buffer come back through undo and redo in the
/// buffer's own encoding, byte-order mark and all.
#[test]
fn explorer_undo_restores_references_in_any_encoding() {
    let utf16 = |text: &str| -> Vec<u8> {
        std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    let text = "import util  # café\n";
    let (utf8_bom, wide) = (format!("\u{feff}{text}").into_bytes(), utf16(text));
    let latin: Vec<u8> = text.chars().map(|c| c as u8).collect();
    for (bytes, declared) in [
        (utf8_bom, None),
        (wide, None),
        (latin, Some(encoding_rs::WINDOWS_1252)),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let importer = root.join("main.py");
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("util.py"), "").unwrap();
        std::fs::write(&importer, &bytes).unwrap();
        let mut app = App::new(root.clone()).unwrap();
        app.editor.open_pinned(&importer).unwrap();
        if let Some(encoding) = declared {
            app.editor.reopen_with_encoding(encoding).unwrap();
        }
        assert_eq!(app.editor.lines[0], "import util  # café");

        let pending = pending_move_into_sub(&app, &root, &["util.py"]);
        app.finish_file_move(pending, vec![insert_sub(&importer, 7)]);
        assert_eq!(app.editor.lines[0], "import sub.util  # café");
        assert!(app.editor.dirty);

        app.undo_explorer_op();
        assert!(root.join("util.py").exists(), "{}", app.status);
        assert_eq!(app.editor.lines[0], "import util  # café");
        assert_eq!(app.editor.bytes_for_disk().unwrap(), bytes);
        app.redo_explorer_op();
        assert_eq!(app.editor.lines[0], "import sub.util  # café");
    }
}

/// #984: when only part of a grouped move is undone, the references wait for
/// the rest of it, and follow once a retry gets there.
#[test]
fn explorer_undo_keeps_references_across_a_partly_undone_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let importer = root.join("main.py");
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("a.py"), "import b\n").unwrap();
    std::fs::write(root.join("b.py"), "b").unwrap();
    std::fs::write(&importer, "import a, b\n").unwrap();
    let moved_a = root.join("sub/a.py");
    let mut app = App::new(root.clone()).unwrap();
    let pending = pending_move_into_sub(&app, &root, &["a.py", "b.py"]);
    app.finish_file_move(
        pending,
        vec![insert_sub(&importer, 7), insert_sub(&moved_a, 7)],
    );
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(&importer), "import sub.a, b\n");

    // Something takes the place of b.py once a.py is back in its own.
    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(true);
    crate::widgets::file_tree::AFTER_CROSS_DEVICE_COPY.set(Some(|source| {
        let root = source.parent().unwrap().parent().unwrap();
        std::fs::write(root.join("b.py"), "in the way").unwrap();
    }));
    app.undo_explorer_op();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(false);
    assert!(app.status.contains("failed after 1"), "{}", app.status);
    assert!(root.join("a.py").exists() && root.join("sub/b.py").exists());
    assert_eq!(read(&importer), "import sub.a, b\n", "not half changed");

    std::fs::remove_file(root.join("b.py")).unwrap();
    app.undo_explorer_op();
    assert!(app.status.contains("complete"), "{}", app.status);
    assert_eq!(read(&root.join("b.py")), "b");
    assert_eq!(read(&importer), "import a, b\n");
    assert_eq!(read(&root.join("a.py")), "import b\n");

    // Both halves redo as one, references included.
    app.redo_explorer_op();
    assert!(root.join("sub/a.py").exists() && root.join("sub/b.py").exists());
    assert_eq!(read(&importer), "import sub.a, b\n");
    assert_eq!(read(&moved_a), "import sub.b\n");
    assert_eq!(app.explorer_undo.redo_label(), None);

    // An edit by someone else since is still theirs to keep.
    std::fs::write(&moved_a, "mine\n").unwrap();
    app.undo_explorer_op();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("changed since"), "{}", app.status);
    assert_eq!(read(&moved_a), "mine\n");
    assert!(root.join("sub/b.py").exists());
}

/// #984: a reference the servers' edit couldn't reach doesn't lose the way
/// back for those it did, and a move still waiting for the servers when the
/// workspace changes never lands in the new history.
#[test]
fn explorer_undo_reverts_partial_reference_edits_and_drops_stale_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let other = tempfile::tempdir().unwrap();
    let importer = root.join("main.py");
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("util.py"), "").unwrap();
    std::fs::write(&importer, "import util\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&importer).unwrap();
    let pending = pending_move_into_sub(&app, &root, &["util.py"]);
    // The buffer changes first; the closed file has since been deleted.
    let edits = vec![
        insert_sub(&importer, 7),
        insert_sub(&root.join("gone.py"), 0),
    ];
    app.finish_file_move(pending, edits);
    assert!(
        app.status.contains("could not update references"),
        "{}",
        app.status
    );
    let edited = app.editor.lines[0].clone();
    app.undo_explorer_op();
    assert!(root.join("util.py").exists(), "{}", app.status);
    assert_eq!(app.editor.lines[0], "import util", "was {edited:?}");

    app.add_workspace_folder(other.path().canonicalize().unwrap());
    app.settle_workspace_load();
    app.pending_file_move = Some(pending_move_into_sub(&app, &root, &["util.py"]));
    app.remove_workspace_folder(other.path().canonicalize().unwrap());
    app.tick_file_moves();
    assert!(root.join("util.py").exists());
    assert_eq!(app.explorer_undo.undo_label(), None);
}

/// #984: the item a pending move carries lands beside a file that has taken its
/// name meanwhile, and the servers' edits, which use that name, are not made.
#[test]
fn a_pending_move_finding_its_name_taken_leaves_the_references_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let importer = root.join("main.py");
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("util.py"), "import main\n").unwrap();
    std::fs::write(&importer, "import util\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let pending = pending_move_into_sub(&app, &root, &["util.py"]);
    let restored = root.join("sub/util.py");
    std::fs::write(&restored, "import main  # restored\n").unwrap();

    let edits = vec![
        insert_sub(&importer, 7),
        insert_sub(&root.join("util.py"), 7),
    ];
    app.finish_file_move(pending, edits);
    assert!(app.status.contains("name was taken"), "{}", app.status);
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(read(&restored), "import main  # restored\n");
    assert_eq!(read(&importer), "import util\n");
    assert!(!root.join("util.py").exists());
    app.undo_explorer_op();
    assert_eq!(read(&root.join("util.py")), "import main\n");
}

/// #984: a pending move leaves a file alone that has come to the path of the
/// one it was for.
#[test]
fn a_pending_move_leaves_a_file_that_replaced_its_source() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let importer = root.join("main.py");
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("util.py"), "picked\n").unwrap();
    std::fs::write(&importer, "import util\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let pending = pending_move_into_sub(&app, &root, &["util.py"]);
    std::fs::rename(root.join("util.py"), root.join("picked.py")).unwrap();
    std::fs::write(root.join("util.py"), "another\n").unwrap();
    app.finish_file_move(pending, vec![insert_sub(&importer, 7)]);
    assert!(app.status.contains("was replaced"), "{}", app.status);
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    assert_eq!(read("util.py"), "another\n");
    assert_eq!(read("main.py"), "import util\n");
    assert!(!root.join("sub/util.py").exists());
}

/// #984: an undo that stopped halfway comes back together with its other half,
/// references and all. Once a new operation has dropped that half, the rest can
/// still be undone, but no redo then names files that stay where they are.
#[test]
fn a_partial_undo_redoes_references_only_as_a_whole() {
    for branched in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (mut app, _hist) = app_with_history(&root);
        let importer = root.join("main.py");
        let [a, b, old, extra] = ["a.py", "b.py", "old.py", "extra"].map(|n| root.join(n));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        std::fs::write(&importer, "before\n").unwrap();
        let before = app.ref_version(&importer).unwrap();
        std::fs::write(&importer, "after\n").unwrap();
        let after = app.ref_version(&importer).unwrap();
        // Both go back to one name, so that the second can't.
        let capture = crate::app::explorer_undo::PendingMoveStamp::capture;
        app.explorer_undo.record_moves(
            "Move",
            vec![
                capture(old.clone()).into_moved(a.clone()),
                capture(old.clone()).into_moved(b.clone()),
            ],
        );
        app.explorer_undo.attach_move_ref_edits(
            crate::app::explorer_undo::RefEdit::reverting(importer.clone(), before, after)
                .into_iter()
                .collect(),
        );
        app.confirm_explorer_undo(app.explorer_undo.revision());
        assert!(app.status.contains("failed after 1"), "{}", app.status);
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(&importer), "after\n");

        if !branched {
            app.redo_explorer_op();
            assert!(a.exists() && b.exists() && !old.exists());
            assert_eq!(
                app.explorer_undo.undo_label().as_deref(),
                Some("Move (2 items)")
            );
            assert_eq!(app.explorer_undo.redo_label(), None);
            continue;
        }
        std::fs::write(&extra, "").unwrap();
        app.explorer_undo.record_moves(
            "Rename",
            vec![capture(root.join("extra0")).into_moved(extra.clone())],
        );
        app.undo_explorer_op();
        std::fs::remove_file(&old).unwrap();
        app.undo_explorer_op();
        assert!(app.status.contains("can't be redone"), "{}", app.status);
        assert_eq!(read(&old), "b");
        assert_eq!(read(&importer), "before\n");
        assert_eq!(app.explorer_undo.redo_label().as_deref(), Some("Rename"));
    }
}

/// #984: undoing a move into the shared folder can't have a guest write there,
/// though the file its references are in is outside it until then.
#[test]
fn a_guests_undo_leaves_shared_references_to_the_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().canonicalize().unwrap().join("shared");
    let own = shared.with_file_name("own");
    std::fs::create_dir_all(shared.join("sub")).unwrap();
    std::fs::create_dir(&own).unwrap();
    std::fs::write(shared.join("util.py"), "import main\n").unwrap();
    let mut app = App::new(shared.clone()).unwrap();
    let mut pending = pending_move_into_sub(&app, &shared, &["util.py"]);
    pending.op = FileMove::Paste {
        dest_dir: own.clone(),
        paths: vec![shared.join("util.py")],
    };
    pending.renames[0].new = own.join("util.py");
    app.finish_file_move(pending, vec![insert_sub(&shared.join("util.py"), 7)]);
    let moved = own.join("util.py");
    assert_eq!(
        std::fs::read_to_string(&moved).unwrap(),
        "import sub.main\n"
    );

    app.collab.config = Some((shared.join("no.sock"), crate::collab::CollabRole::Guest));
    app.undo_explorer_op();
    assert!(
        app.status.contains("only the session owner"),
        "{}",
        app.status
    );
    assert!(moved.exists() && !shared.join("util.py").exists());
}

/// #984: a folder selected along with what is in it is one item to trash, and
/// one to restore.
#[test]
fn trashing_a_folder_with_its_own_rows_is_one_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let folder = root.join("folder");
    let inside = folder.join("inside");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&inside, "x").unwrap();
    let mut app = App::new(root).unwrap();
    let trash_dir = tempfile::tempdir().unwrap();
    app.explorer_trash_dir = Some(trash_dir.path().to_path_buf());
    app.trash_explorer_entries(vec![folder.clone(), inside.clone()]);
    assert!(!folder.exists());
    assert!(app.status.starts_with("Moved "), "{}", app.status);
    let undo = app.explorer_undo.undo_label();
    assert_eq!(undo.as_deref(), Some("Delete"));
}

/// #984: a folder moved to another filesystem and back can still be trashed by
/// undoing its creation, but not with work added to it in between.
#[test]
fn work_added_after_a_cross_device_move_keeps_its_folder_out_of_the_trash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let trash_dir = tempfile::tempdir().unwrap();
    app.explorer_trash_dir = Some(trash_dir.path().to_path_buf());
    let across = |app: &mut App, undo: bool, folder: &Path| {
        crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(true);
        if undo {
            app.undo_explorer_op();
        } else {
            assert!(app.run_file_move(FileMove::Paste {
                dest_dir: root.join("sub"),
                paths: vec![folder.to_path_buf()],
            }));
        }
        crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(false);
    };
    for added in [false, true] {
        let folder = root.join(format!("folder-{added}"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("first"), "1").unwrap();
        app.explorer_undo
            .record_created("New Folder", std::slice::from_ref(&folder));
        across(&mut app, false, &folder);
        if added {
            let moved = root.join("sub").join(folder.file_name().unwrap());
            std::fs::write(moved.join("later"), "2").unwrap();
        }
        across(&mut app, true, &folder);
        assert!(folder.join("first").exists(), "{}", app.status);
        app.undo_explorer_op();
        assert_eq!(folder.exists(), added, "{}", app.status);
    }
    assert!(root.join("folder-true/later").exists());
}

/// #984: Explorer Undo/Redo reverts and reapplies LSP reference edits from
/// `finish_file_move`, refreshes the moved file's stamp after self-edits,
/// refuses undo when an importer changed externally, and reconciles older
/// history stamps after verified cross-device undo without masking external edits.
#[test]
fn explorer_undo_reverts_lsp_reference_edits_refreshes_moved_stamps_and_reconciles_cross_device_moves()
 {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let util = root.join("util.py");
    let helpers = root.join("helpers.py");
    let main_py = root.join("main.py");
    let open_py = root.join("open_caller.py");
    std::fs::write(&util, "# module util\n").unwrap();
    std::fs::write(&main_py, "import util\n").unwrap();
    std::fs::write(&open_py, "from util import x\n").unwrap();

    let mut app = App::new(root.clone()).unwrap();
    let trash_dir = tempfile::tempdir().unwrap();
    app.explorer_trash_dir = Some(trash_dir.path().to_path_buf());
    app.editor.open_pinned(&open_py).unwrap();

    let pending = PendingFileMove {
        sources: Default::default(),
        request_id: 1,
        op: FileMove::Rename {
            parent: root.clone(),
            old: util.clone(),
            new_name: String::from("helpers.py"),
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: util.clone(),
            new: helpers.clone(),
            is_dir: false,
        }],
        deadline: std::time::Instant::now(),
        baseline: app.edit_seqs_in_every_group(),
    };
    let edits = vec![
        // Edit inside the moved closed file itself (must not invalidate undo stamp).
        (
            util.clone(),
            vec![crate::widgets::editor::TextSpanEdit {
                start: (0, 9),
                end: (0, 13),
                new_text: String::from("helpers"),
                utf16: false,
            }],
        ),
        // Closed importer on disk.
        (
            main_py.clone(),
            vec![crate::widgets::editor::TextSpanEdit {
                start: (0, 7),
                end: (0, 11),
                new_text: String::from("helpers"),
                utf16: false,
            }],
        ),
        // Open importer buffer.
        (
            open_py.clone(),
            vec![crate::widgets::editor::TextSpanEdit {
                start: (0, 5),
                end: (0, 9),
                new_text: String::from("helpers"),
                utf16: false,
            }],
        ),
    ];
    app.finish_file_move(pending, edits);
    assert!(helpers.exists() && !util.exists());
    assert_eq!(
        std::fs::read_to_string(&helpers).unwrap(),
        "# module helpers\n"
    );
    assert_eq!(
        std::fs::read_to_string(&main_py).unwrap(),
        "import helpers\n"
    );
    assert_eq!(app.editor.lines[0], "from helpers import x");

    // External edit to an importer blocks undo without moving the file back.
    std::fs::write(&main_py, "import helpers  # user edit\n").unwrap();
    app.undo_explorer_op();
    assert!(app.status.starts_with("Undo failed:"), "{}", app.status);
    assert!(helpers.exists() && !util.exists());

    // Restore importer and verify Undo reverts both path and all reference edits.
    std::fs::write(&main_py, "import helpers\n").unwrap();
    app.undo_explorer_op();
    assert!(util.exists() && !helpers.exists(), "{}", app.status);
    assert_eq!(std::fs::read_to_string(&util).unwrap(), "# module util\n");
    assert_eq!(std::fs::read_to_string(&main_py).unwrap(), "import util\n");
    assert_eq!(app.editor.lines[0], "from util import x");

    // Redo moves back to `helpers.py` and reapplies every reference edit.
    app.redo_explorer_op();
    assert!(helpers.exists() && !util.exists(), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&helpers).unwrap(),
        "# module helpers\n"
    );
    assert_eq!(
        std::fs::read_to_string(&main_py).unwrap(),
        "import helpers\n"
    );
    assert_eq!(app.editor.lines[0], "from helpers import x");

    // Cross-device undo reconciles chained older rename + create stamps.
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let created = root.join("fresh.txt");
    std::fs::write(&created, "hello\n").unwrap();
    app.explorer_undo
        .record_created("New File", std::slice::from_ref(&created));
    assert!(app.run_file_move(FileMove::Rename {
        parent: root.clone(),
        old: created.clone(),
        new_name: String::from("renamed.txt"),
    }));
    let renamed = root.join("renamed.txt");
    assert!(app.run_file_move(FileMove::Paste {
        dest_dir: sub.clone(),
        paths: vec![renamed.clone()],
    }));
    let moved = sub.join("renamed.txt");
    assert!(moved.exists());

    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(true);
    app.undo_explorer_op();
    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(false);
    assert!(renamed.exists() && !moved.exists(), "{}", app.status);

    // Next Undo (rename) and following Undo (create -> Trash) both succeed.
    app.undo_explorer_op();
    assert!(created.exists() && !renamed.exists(), "{}", app.status);
    app.undo_explorer_op();
    assert!(!created.exists(), "{}", app.status);

    // A genuine external edit before a cross-device move must STILL block older undo.
    let guarded = root.join("guarded.txt");
    std::fs::write(&guarded, "v1\n").unwrap();
    app.explorer_undo
        .record_created("New File", std::slice::from_ref(&guarded));
    std::fs::write(&guarded, "v2 external edit\n").unwrap();
    assert!(app.run_file_move(FileMove::Paste {
        dest_dir: sub.clone(),
        paths: vec![guarded.clone()],
    }));
    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(true);
    app.undo_explorer_op();
    crate::widgets::file_tree::FORCE_CROSS_DEVICE_MOVE.set(false);
    assert!(guarded.exists(), "{}", app.status);
    app.undo_explorer_op();
    assert!(
        app.status.starts_with("Undo failed:"),
        "external edit before cross-device move must still refuse trashing: {}",
        app.status
    );
    assert!(guarded.exists());
}

/// #3313: a move or copy that had to take another name says which.
#[test]
fn a_move_onto_a_taken_name_says_the_new_one() {
    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().join("to");
    std::fs::create_dir(&to).unwrap();
    for name in ["item.txt", "other.txt", "free.txt"] {
        std::fs::write(tmp.path().join(name), "mine").unwrap();
    }
    std::fs::write(to.join("item.txt"), "theirs").unwrap();
    std::fs::write(to.join("other.txt"), "theirs").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let item = tmp.path().join("item.txt");

    assert!(app.apply_paste_or_drop(&to, &[tmp.path().join("free.txt")], ExplorerClipMode::Cut));
    assert_eq!(app.status, "Moved 1 item to to");
    assert!(app.apply_paste_or_drop(&to, std::slice::from_ref(&item), ExplorerClipMode::Copy));
    assert_eq!(
        app.status,
        "Copied 1 item to to; item.txt was already there, so it is now item copy.txt"
    );
    assert!(app.apply_paste_or_drop(
        &to,
        &[item, tmp.path().join("other.txt")],
        ExplorerClipMode::Cut
    ));
    assert_eq!(
        app.status,
        "Moved 2 items to to; 2 names were already there, so those are now \
         item copy 2.txt, other copy.txt"
    );
}

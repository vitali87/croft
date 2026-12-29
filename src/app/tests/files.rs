//! Opening, saving and reloading files: encodings, external changes, the
//! filesystem watcher and `croft view`.

use super::*;

// ---- Launch open -----------------------------------------------------------

/// #1157, #1193: `open_file_at_launch` handles existing absolute and relative
/// paths, opens an uncreated file in an existing folder (creating it on save),
/// and reports why when the parent folder is missing.
#[test]
fn open_file_at_launch_handles_existing_relative_uncreated_and_missing_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let hi = root.join("hi.rs");
    std::fs::write(&hi, "fn main() {}").unwrap();
    std::fs::create_dir_all(root.join("pkg")).unwrap();
    std::fs::write(root.join("pkg/util.py"), "x = 1\n").unwrap();

    let mut app = App::new(root.clone()).unwrap();

    // Existing absolute file opens and focuses the editor.
    app.open_file_at_launch(&hi);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(hi.as_path()),
        "`croft --open-file <path>` opens that file on launch"
    );
    assert!(
        app.focus == Pane::Editor,
        "the editor takes focus on launch open"
    );

    // Relative launch path resolves under the workspace root (#1193).
    app.focus_pane(Pane::Tree);
    app.open_file_at_launch(std::path::Path::new("pkg/util.py"));
    assert_eq!(
        app.editor.path.as_deref(),
        Some(root.join("pkg/util.py").as_path()),
        "relative path opens the absolute file under the workspace"
    );
    assert!(app.focus == Pane::Editor);

    // Uncreated file in an existing folder opens a tab whose save creates it (#1157).
    let notes = root.join("notes.md");
    app.open_file_at_launch(&notes);
    assert_eq!(app.editor.path.as_deref(), Some(notes.as_path()));
    assert!(app.status.contains("saving creates it"), "{}", app.status);
    assert!(!notes.exists());
    app.editor.insert_str("# Notes");
    app.write_current_to_disk();
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap().trim_end(),
        "# Notes"
    );

    // Negative: missing parent folders (absolute and relative) open nothing and say why.
    let mut app = App::new(root.clone()).unwrap();
    app.open_file_at_launch(&root.join("gone/new.md"));
    assert!(app.editor.path.is_none());
    assert!(app.status.contains("Couldn't open"), "{}", app.status);

    app.open_file_at_launch(std::path::Path::new("absent/missing.py"));
    assert!(app.editor.path.is_none());
    assert!(
        app.status.starts_with("Couldn't open ") && app.status.contains("absent/missing.py"),
        "status: {:?}",
        app.status
    );
}

// ---- Filesystem watcher & drain_fs_events ----------------------------------

/// Drain initial watcher startup chatter so subsequent assertions see only test writes.
fn flush_watcher_events(
    rx: &std::sync::mpsc::Receiver<notify_debouncer_full::DebounceEventResult>,
) {
    for _ in 0..30 {
        while rx.try_recv().is_ok() {}
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Collect any debounced event paths matching a prefix in `prefixes`.
fn collect_watcher_paths_under(
    rx: &std::sync::mpsc::Receiver<notify_debouncer_full::DebounceEventResult>,
    prefixes: &[&std::path::Path],
) -> Vec<std::path::PathBuf> {
    let mut matched = Vec::new();
    while let Ok(batch) = rx.try_recv() {
        for ev in batch.unwrap_or_default() {
            for path in &ev.event.paths {
                if prefixes.iter().any(|p| path.starts_with(p)) {
                    matched.push(path.clone());
                }
            }
        }
    }
    matched
}

/// Poll until at least one debounced event arrives under each prefix in `prefixes`, or timeout.
fn wait_for_watcher_paths_under(
    rx: &std::sync::mpsc::Receiver<notify_debouncer_full::DebounceEventResult>,
    prefixes: &[&std::path::Path],
) -> Vec<std::path::PathBuf> {
    let started = std::time::Instant::now();
    let mut seen = Vec::new();
    while started.elapsed() < std::time::Duration::from_millis(1500) {
        seen.extend(collect_watcher_paths_under(rx, prefixes));
        if prefixes
            .iter()
            .all(|p| seen.iter().any(|s| s.starts_with(p)))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    seen
}

/// Protected top-level dirs (`Library`, mode 000 on Unix to guard the macOS TCC
/// prompt) and top-level build/package noise dirs (`target/`, `node_modules/`)
/// are never watched, while sibling `src/` writes still deliver events.
#[test]
fn fs_watcher_skips_protected_and_top_level_noise_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let src_raw = tmp.path().join("src");
    let target_raw = tmp.path().join("target");
    let node_modules_raw = tmp.path().join("node_modules");
    let library = tmp.path().join("Library");
    std::fs::create_dir(&src_raw).unwrap();
    std::fs::write(src_raw.join("seed.txt"), "hi").unwrap();
    std::fs::create_dir(&target_raw).unwrap();
    std::fs::create_dir(&node_modules_raw).unwrap();
    std::fs::create_dir_all(library.join("Containers")).unwrap();
    std::fs::write(library.join("Containers").join("payload"), "x").unwrap();

    let src = src_raw.canonicalize().unwrap();
    let target = target_raw.canonicalize().unwrap();
    let node_modules = node_modules_raw.canonicalize().unwrap();

    // Mode 000 makes any descent into Library fail during watcher init.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let result = super::fs_watch::FsWatch::spawn_watcher(tmp.path());
    // Restore perms immediately so tempdir cleanup always works.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o755));
    }
    let (_debouncer, rx) =
        result.expect("watcher must skip protected and noise dirs and start cleanly");

    flush_watcher_events(&rx);

    for i in 0..50 {
        std::fs::write(target.join(format!("cargo_{i}.o")), b"x").unwrap();
        std::fs::write(node_modules.join(format!("pkg_{i}.js")), b"x").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(400));

    let noise_events = collect_watcher_paths_under(&rx, &[&target, &node_modules]);
    assert!(
        noise_events.is_empty(),
        "writes under target/ and node_modules/ must not produce debouncer events; got {noise_events:?}"
    );

    std::fs::write(src.join("a.rs"), b"fn main() {}").unwrap();
    let signal_events = wait_for_watcher_paths_under(&rx, &[&src]);
    assert!(
        !signal_events.is_empty(),
        "writes under src/ must still produce debouncer events after the noise-dir split"
    );
}

/// Depth-aware pruning skips nested repo noise dirs (`repo/node_modules/`,
/// `repo/.git/`) and component-run caches (`go/pkg/mod/`) even when the
/// workspace root itself has no top-level noise dirs, while sibling source
/// subtrees (`go/cmd/`, `repo/src/`) still deliver events.
#[test]
fn fs_watcher_prunes_nested_noise_and_go_mod_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_raw = tmp.path().join("go/pkg/mod/golang.org/x");
    let go_src_raw = tmp.path().join("go/cmd");
    let repo_raw = tmp.path().join("repo");
    let repo_src_raw = repo_raw.join("src");
    let node_modules_raw = repo_raw.join("node_modules");
    let git_raw = repo_raw.join(".git");
    for d in [
        &cache_raw,
        &go_src_raw,
        &repo_src_raw,
        &node_modules_raw,
        &git_raw,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let cache = cache_raw.canonicalize().unwrap();
    let go_src = go_src_raw.canonicalize().unwrap();
    let repo_src = repo_src_raw.canonicalize().unwrap();
    let node_modules = node_modules_raw.canonicalize().unwrap();
    let git = git_raw.canonicalize().unwrap();

    let (_debouncer, rx) = super::fs_watch::FsWatch::spawn_watcher(tmp.path())
        .expect("watcher must start cleanly with nested noise and go module cache");

    flush_watcher_events(&rx);

    for i in 0..50 {
        std::fs::write(cache.join(format!("mod_{i}.go")), b"x").unwrap();
        std::fs::write(node_modules.join(format!("pkg_{i}.js")), b"x").unwrap();
        std::fs::write(git.join(format!("obj_{i}")), b"x").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(400));

    let noise_events = collect_watcher_paths_under(&rx, &[&cache, &node_modules, &git]);
    assert!(
        noise_events.is_empty(),
        "writes under go/pkg/mod, repo/node_modules, and repo/.git must not produce events; got {noise_events:?}"
    );

    std::fs::write(go_src.join("main.go"), b"package main").unwrap();
    std::fs::write(repo_src.join("a.rs"), b"fn main() {}").unwrap();
    let signal_events = wait_for_watcher_paths_under(&rx, &[&go_src, &repo_src]);
    assert!(
        signal_events.iter().any(|p| p.starts_with(&go_src)),
        "writes under go/cmd must still produce events; got {signal_events:?}"
    );
    assert!(
        signal_events.iter().any(|p| p.starts_with(&repo_src)),
        "writes under nested repo/src must still produce events; got {signal_events:?}"
    );
}

/// #539 review: the WATCHER stopped rooting streams at or above a
/// noise-named ancestor, but `drain` still classified EVENT paths whole. A
/// workspace living under `build/` therefore had every one of its own events
/// read as noise: `changed_files` never filled, so the agent-lane ledger saw
/// nothing, and `finder_relevant` never went true, so the Cmd+P index never
/// rebuilt. That is the same freeze the branch fixes, reached from the other
/// side.
#[test]
fn drain_reports_writes_in_a_workspace_under_a_noise_named_ancestor() {
    let tmp = tempfile::tempdir().unwrap();
    let src_raw = tmp.path().join("build/myapp/src");
    std::fs::create_dir_all(&src_raw).unwrap();
    let root = tmp
        .path()
        .join("build/myapp")
        .canonicalize()
        .expect("the workspace root exists");
    let src = src_raw.canonicalize().unwrap();

    let mut app = App::new(root.clone()).unwrap();
    // Let the watcher thread hand its debouncer over, then swallow whatever
    // the install itself produced, so the only events left are the write's.
    for _ in 1..=FS_SYNC_TICKS {
        app.try_install_pending_init();
        let _ = app.fs_watch.drain(&mut app.tree, &app.editor);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let signal = src.join("a.rs");
    std::fs::write(&signal, b"fn main() {}").unwrap();

    let mut changed: std::collections::BTreeSet<std::path::PathBuf> =
        std::collections::BTreeSet::new();
    let mut finder_relevant = false;
    for _ in 1..=FS_SYNC_TICKS {
        let d = app.fs_watch.drain(&mut app.tree, &app.editor);
        changed.extend(d.changed_files);
        finder_relevant |= d.finder_relevant;
        if changed.contains(&signal) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        changed.contains(&signal),
        "a write inside a workspace under a build/ ancestor is the workspace's \
         own content, not noise; got {changed:?}"
    );
    assert!(
        finder_relevant,
        "and it is worth a finder index rebuild, since the finder indexes it"
    );
}

/// A directory made after the watcher started is watched too: on Linux
/// every directory needs its own watch, installed once at startup, so a
/// write inside a new folder used to go unreported.
#[test]
fn writes_inside_a_directory_made_after_startup_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut app = App::new(root.clone()).unwrap();
    for _ in 1..=FS_SYNC_TICKS {
        app.try_install_pending_init();
        let _ = app.fs_watch.drain(&mut app.tree, &app.editor);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let dir = root.join("newdir");
    std::fs::create_dir(&dir).unwrap();
    let early = dir.join("early.rs");
    std::fs::write(&early, b"1").unwrap();
    let mut changed: std::collections::BTreeSet<std::path::PathBuf> =
        std::collections::BTreeSet::new();
    for _ in 1..=FS_SYNC_TICKS {
        changed.extend(app.fs_watch.drain(&mut app.tree, &app.editor).changed_files);
        if changed.contains(&early) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(changed.contains(&early), "{changed:?}");
    let late = dir.join("late.rs");
    std::fs::write(&late, b"2").unwrap();
    for _ in 1..=FS_SYNC_TICKS {
        changed.extend(app.fs_watch.drain(&mut app.tree, &app.editor).changed_files);
        if changed.contains(&late) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        changed.contains(&late),
        "the new folder is watched: {changed:?}"
    );
}

/// On macOS, watch targets never root a recursive FSEvents stream at or above
/// any noise dir while covering clean leaves, and the discovery walk stops
/// once its dir-visit budget is spent.
#[cfg(target_os = "macos")]
#[test]
fn macos_watch_targets_prune_noise_ancestors_and_honor_dir_budget() {
    use crate::file_index::is_noise_dir;

    // Dir-visit budget caps discovery on large parent-of-repos trees.
    {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        for i in 0..300 {
            std::fs::create_dir_all(tmp.path().join(format!("d{i}/sub"))).unwrap();
        }
        let mut targets: Vec<(std::path::PathBuf, notify::RecursiveMode)> = Vec::new();
        let mut budget = 50usize;
        super::fs_watch::collect_macos_watch_targets(
            tmp.path(),
            tmp.path(),
            &mut targets,
            &mut budget,
        );
        assert_eq!(
            budget, 0,
            "the walk must spend its whole budget and stop, not visit every dir"
        );
        assert!(
            targets.len() < 300,
            "once the budget caps, not every clean subtree is watched; got {}",
            targets.len()
        );
    }

    // No watch target may be an ancestor of a noise dir, while clean subtrees stay covered.
    {
        let tmp = tempfile::tempdir().unwrap();
        for repo in ["alpha", "beta"] {
            let r = tmp.path().join(repo);
            std::fs::create_dir_all(r.join("src/inner")).unwrap();
            std::fs::create_dir_all(r.join("target/debug/incremental")).unwrap();
            std::fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
            std::fs::create_dir_all(r.join(".git/objects")).unwrap();
        }
        let mut targets: Vec<(std::path::PathBuf, notify::RecursiveMode)> = Vec::new();
        let mut budget = usize::MAX;
        super::fs_watch::collect_macos_watch_targets(
            tmp.path(),
            tmp.path(),
            &mut targets,
            &mut budget,
        );
        for (path, _mode) in &targets {
            for entry in walkdir_noise(path) {
                if let Some(name) = entry.file_name() {
                    assert!(
                        !is_noise_dir(name),
                        "watch target {path:?} roots an FSEvents stream over noise dir {entry:?}"
                    );
                }
            }
        }
        assert!(
            targets.iter().any(|(p, _)| p.ends_with("alpha/src")
                || p.canonicalize()
                    .map(|c| c.ends_with("alpha/src"))
                    .unwrap_or(false)),
            "the clean repo subtree (alpha/src) must still be watched; got {targets:?}"
        );
    }
}

#[cfg(target_os = "macos")]
fn walkdir_noise(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.filter_map(Result::ok) {
            let p = entry.path();
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                out.push(p.clone());
                stack.push(p);
            }
        }
    }
    out
}

/// How many drain ticks an external filesystem change may take to reach the
/// Explorer: the 200 ms fs-sync invariant, expressed in croft's own work
/// rather than in wall clock (#483). Each tick is one `drain_fs_events` and
/// a 10 ms pause, so twenty ticks is 200 ms of croft's own opportunities to
/// notice the change; a suite that starves this thread for 300 ms between
/// two ticks stretches the clock but not the count. On a quiet machine the
/// change lands in one or two ticks, and the poll fallback alone would land
/// it in about five at `FS_POLL_INTERVAL`'s floor (more once `back_off`
/// widens the interval), so this bound catches a gross regression (a
/// watcher and a poll that both stopped delivering), not drift; the
/// wall-clock figure itself is measured by the `#[ignore]`d serial test
/// below.
const FS_SYNC_TICKS: usize = 20;

/// External file creation and deletion reach Explorer within `FS_SYNC_TICKS`,
/// and `drain_fs_events` returns false once nothing is pending (#483).
#[test]
fn drain_fs_events_tracks_writes_deletions_and_idle_state() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join(".gitignore"), "*.txt\n").unwrap();
    let doomed = tmp.path().join("doomed.txt");
    std::fs::write(&doomed, "bye").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        app.tree.nodes.iter().any(|n| n.path == doomed),
        "precondition: initial tree contains the file"
    );
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Creation lands and signals dirty.
    let new_file = tmp.path().join("new.txt");
    std::fs::write(&new_file, "hi").unwrap();
    let mut saw = false;
    let mut landed = false;
    for _ in 1..=FS_SYNC_TICKS {
        if app.drain_fs_events() {
            saw = true;
        }
        if app.tree.nodes.iter().any(|n| n.path == new_file) {
            landed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(saw, "workspace write should propagate as a dirty signal");
    assert!(
        landed,
        "created file should appear in Explorer within {FS_SYNC_TICKS} drain ticks (never landed)"
    );

    // Deletion leaves Explorer within FS_SYNC_TICKS.
    std::fs::remove_file(&doomed).unwrap();
    let mut gone = false;
    for _ in 1..=FS_SYNC_TICKS {
        let _ = app.drain_fs_events();
        if !app.tree.nodes.iter().any(|n| n.path == doomed) {
            gone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        gone,
        "deleted file should disappear from Explorer within {FS_SYNC_TICKS} drain ticks (never left)"
    );

    // Idle returns false when nothing is pending.
    app.fs_watch.disable();
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!app.drain_fs_events(), "no fs events => no redraw needed");
}

/// The 200 ms invariant as wall clock, for a serial run on a quiet machine
/// (pass `--ignored` with the filter `fs_sync_reflects`). Ignored by default
/// because a full parallel suite is itself the load (#483): the scheduler,
/// not croft, decides whether this thread runs again inside 200 ms while
/// thousands of neighbours spawn shells, so a failure here in that setting
/// says nothing about the watcher. The tick-counted pair above carries the
/// check in the suite; this one measures the invariant itself.
#[test]
#[ignore = "wall clock: run serially on a quiet machine"]
fn fs_sync_reflects_external_changes_within_200ms_wall_clock() {
    let tmp = tempfile::tempdir().unwrap();
    let doomed = tmp.path().join("doomed.txt");
    std::fs::write(&doomed, "bye").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let budget = std::time::Duration::from_millis(200);

    let new_file = tmp.path().join("new.txt");
    std::fs::write(&new_file, "hi").unwrap();
    // The budget is checked after every drain as well as before: a drain
    // that lands the change past the deadline must still fail, not end the
    // loop quietly on the next condition check.
    let started = std::time::Instant::now();
    while !app.tree.nodes.iter().any(|n| n.path == new_file) {
        let _ = app.drain_fs_events();
        assert!(
            started.elapsed() <= budget,
            "created file should appear in Explorer within {budget:?} (deadline passed mid-drain)"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        started.elapsed() <= budget,
        "created file should appear in Explorer within {budget:?} (deadline passed at the last check)"
    );

    std::fs::remove_file(&doomed).unwrap();
    let started = std::time::Instant::now();
    while app.tree.nodes.iter().any(|n| n.path == doomed) {
        let _ = app.drain_fs_events();
        assert!(
            started.elapsed() <= budget,
            "deleted file should disappear from Explorer within {budget:?} (deadline passed mid-drain)"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        started.elapsed() <= budget,
        "deleted file should disappear from Explorer within {budget:?} (deadline passed at the last check)"
    );
}

/// With the watcher disabled, the polling fallback refreshes Explorer on new
/// files and reloads clean open files in both focused and inactive split groups.
#[test]
fn polling_fallback_refreshes_tree_and_reloads_open_and_inactive_split_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let side = tmp.path().join("side.txt");
    let front = tmp.path().join("front.txt");
    std::fs::write(&side, "old\n").unwrap();
    std::fs::write(&front, "front\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&side).unwrap();
    app.split_editor(); // side.txt is now open in BOTH groups; right is focused
    app.editor.open_pinned(&front).unwrap(); // focused group moves to front.txt
    app.sync_open_file_poll_mtime();
    app.fs_watch.disable();
    app.fs_watch.force_poll_due();
    let _ = app.drain_fs_events();

    // Tree refresh via polling fallback.
    let new_file = tmp.path().join("new.txt");
    std::fs::write(&new_file, "hi").unwrap();
    app.fs_watch.clear_dir_mtimes();
    app.fs_watch.force_poll_due();
    assert!(app.drain_fs_events());
    assert!(
        app.tree.nodes.iter().any(|n| n.path == new_file),
        "polling fallback should refresh the tree when no watcher event arrives"
    );

    // Clean open file reload in both active and inactive split groups.
    std::fs::write(&front, "new front\n").unwrap();
    std::fs::write(&side, "new side\n").unwrap();
    app.fs_watch.force_poll_due();
    assert!(app.drain_fs_events());
    assert_eq!(app.editor.lines, ["new front"]);
    assert!(!app.editor.dirty);

    let inactive: Vec<String> = app
        .editor_layout
        .inactive_groups()
        .flat_map(|g| g.editors.iter())
        .filter(|e| e.path.as_deref() == Some(side.as_path()))
        .map(|e| e.lines.join("\n"))
        .collect();
    assert!(
        !inactive.is_empty(),
        "the inactive group still holds a tab on side.txt"
    );
    for text in inactive {
        assert_eq!(
            text, "new side",
            "a tab in an inactive split group must reload too"
        );
    }
}

/// #908: what the language servers hear for a directory renamed away, a
/// file saved by renaming a temporary file over it, and a file moved into
/// a new place. The watcher reports the directory alone, so the files it
/// held come from the Quick Open index as it was; and the rename onto a
/// file the index knew is a change, or a server watching changes only
/// would never hear of the save.
#[test]
fn watched_file_events_cover_a_moved_directory_and_an_atomic_save() {
    use crate::app::fs_watch::watched_file_changes;
    use lsp_types::FileChangeType;
    use notify::Event as NotifyEvent;
    use notify::event::{EventKind, ModifyKind, RenameMode};
    use notify_debouncer_full::DebouncedEvent;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("old/sub")).unwrap();
    for f in ["old/a.rs", "old/sub/b.rs", "old2.rs", "lib.rs"] {
        std::fs::write(root.join(f), "x").unwrap();
    }
    let index = crate::file_index::build_file_index(root);
    let mut app = App::new(root.to_path_buf()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    app.fs_watch.set_test_events(rx);
    std::fs::rename(root.join("old"), root.join("new")).unwrap();
    std::fs::write(root.join("fresh.rs"), "y").unwrap();
    let rename = |mode, paths: &[&str]| {
        let mut ev = NotifyEvent::new(EventKind::Modify(ModifyKind::Name(mode)));
        for p in paths {
            ev = ev.add_path(root.join(p));
        }
        DebouncedEvent::new(ev, std::time::Instant::now())
    };
    tx.send(Ok(vec![
        rename(RenameMode::Both, &["old", "new"]),
        rename(RenameMode::To, &["lib.rs"]),
        rename(RenameMode::To, &["fresh.rs"]),
    ]))
    .unwrap();
    let drain = app.fs_watch.drain(&mut app.tree, &app.editor);
    let got = watched_file_changes(&drain, &index);
    let typ = |rel: &str| {
        let path = root.join(rel);
        got.iter().find(|(p, _)| *p == path).map(|(_, t)| *t)
    };
    assert_eq!(
        typ("lib.rs"),
        Some(FileChangeType::CHANGED),
        "an atomic save"
    );
    assert_eq!(typ("fresh.rs"), Some(FileChangeType::CREATED));
    assert_eq!(typ("old/a.rs"), Some(FileChangeType::DELETED));
    assert_eq!(typ("old/sub/b.rs"), Some(FileChangeType::DELETED));
    assert_eq!(
        typ("old2.rs"),
        None,
        "a sibling sharing the prefix is not in it"
    );
}

/// #898: read-only Access and Metadata events do not trigger tree/git work or
/// wipe editor selection, while Close(Write) counts as a change and
/// Modify(Data(Content)) reloads both background and active tabs.
#[test]
fn drain_fs_events_filters_non_mutating_events_and_reloads_modified_tabs() {
    use notify::Event as NotifyEvent;
    use notify::event::{AccessKind, AccessMode, DataChange, EventKind, MetadataKind, ModifyKind};
    use notify_debouncer_full::DebouncedEvent;
    use std::sync::mpsc;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let bg = root.join("background.txt");
    let fg = root.join("foreground.txt");
    std::fs::write(&bg, "bg old\n").unwrap();
    std::fs::write(&fg, "fg old\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&bg).unwrap();
    app.editor.open_pinned(&fg).unwrap();
    app.editor.select_all();
    assert!(
        app.editor.selection.is_some(),
        "precondition: selection set after select_all"
    );

    let (tx, rx) = mpsc::channel();
    app.fs_watch.set_test_events(rx);
    app.sync_open_file_poll_mtime();

    let ev = |kind: EventKind, path: &std::path::Path| {
        DebouncedEvent::new(
            NotifyEvent::new(kind).add_path(path.to_path_buf()),
            std::time::Instant::now(),
        )
    };

    // Read-only access events from croft's own reads produce no work (#898).
    tx.send(Ok(vec![
        ev(EventKind::Access(AccessKind::Open(AccessMode::Any)), &root),
        ev(
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            &root,
        ),
        ev(EventKind::Access(AccessKind::Open(AccessMode::Any)), &fg),
        ev(EventKind::Access(AccessKind::Read), &fg),
        ev(EventKind::Access(AccessKind::Close(AccessMode::Read)), &fg),
    ]))
    .unwrap();
    let drained = app.fs_watch.drain(&mut app.tree, &app.editor);
    assert!(!drained.got_any, "reading root/file is not a change");
    assert!(!drained.dirs_changed, "must not re-list tree or run git");
    assert!(!drained.finder_relevant, "nor rebuild Quick Open index");

    // Access(Read) and Modify(Metadata) must not clobber active editor selection.
    for (label, kind) in [
        (
            "Access(Open(Read))",
            EventKind::Access(AccessKind::Open(AccessMode::Read)),
        ),
        (
            "Modify(Metadata(AccessTime))",
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)),
        ),
    ] {
        tx.send(Ok(vec![ev(kind, &fg)])).unwrap();
        app.drain_fs_events();
        assert!(
            app.editor.selection.is_some(),
            "{label} on the open file must not clobber editor selection"
        );
    }

    // Close(Write) still counts because the closed file may hold new content (#898).
    tx.send(Ok(vec![ev(
        EventKind::Access(AccessKind::Close(AccessMode::Write)),
        &fg,
    )]))
    .unwrap();
    let drained = app.fs_watch.drain(&mut app.tree, &app.editor);
    assert!(
        drained.got_any && drained.dirs_changed,
        "a close after writing may mean new content, so it still counts"
    );

    // Content mutation reloads a background tab without disturbing the active tab.
    std::fs::write(&bg, "bg NEW content\n").unwrap();
    tx.send(Ok(vec![ev(
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
        &bg,
    )]))
    .unwrap();
    app.drain_fs_events();
    let bg_tab = app
        .editor
        .iter_tabs()
        .find(|e| e.path.as_deref() == Some(bg.as_path()))
        .unwrap();
    assert_eq!(
        bg_tab.lines,
        ["bg NEW content"],
        "a background tab must reload when its file changes on disk"
    );
    assert_eq!(app.editor.lines, ["fg old"], "active tab untouched");

    // Content mutation reloads the active tab too.
    std::fs::write(&fg, "fg NEW content\n").unwrap();
    tx.send(Ok(vec![ev(
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
        &fg,
    )]))
    .unwrap();
    app.drain_fs_events();
    assert_eq!(app.editor.lines, ["fg NEW content"]);
}

/// #345: the watcher's three ledger-facing behaviours, driven through the
/// real drain rather than asserted about by reading it.
///
/// A rescan means events were DROPPED, so the queue is a lower bound and
/// the ledger must record that durably; a removed directory is not a file
/// and must not enter a file-only ledger; and a removed FILE must still be
/// reported, so the row can leave the queue.
#[test]
fn the_watcher_reports_rescans_and_keeps_directories_out_of_the_ledger() {
    use notify::Event as NotifyEvent;
    use notify::event::{EventKind, ModifyKind, RemoveKind};
    use notify_debouncer_full::DebouncedEvent;
    use std::sync::mpsc;

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("touched.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let doomed_dir = tmp.path().join("subdir");
    std::fs::create_dir(&doomed_dir).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));

    let (tx, rx) = mpsc::channel();
    app.fs_watch.set_test_events(rx);

    // A removed directory, a removed file, and an ordinary write.
    let mut dir_gone = NotifyEvent::new(EventKind::Remove(RemoveKind::Folder));
    dir_gone = dir_gone.add_path(doomed_dir.clone());
    let mut written = NotifyEvent::new(EventKind::Modify(ModifyKind::Any));
    written = written.add_path(file.clone());
    let now = std::time::Instant::now();
    tx.send(Ok(vec![
        DebouncedEvent::new(dir_gone, now),
        DebouncedEvent::new(written, now),
    ]))
    .unwrap();
    app.drain_fs_events();

    assert!(
        app.agent_ledger.is_unreviewed(&file),
        "the written file is attributed to the working agent"
    );
    assert!(
        !app.agent_ledger.is_unreviewed(&doomed_dir),
        "a removed DIRECTORY must not enter a file-only ledger"
    );
    assert!(
        !app.agent_ledger.may_be_incomplete(),
        "no rescan yet, so the queue is not a lower bound"
    );

    // A removed FILE that IS in a lane leaves it the moment the removal is
    // seen: a deleted file generates no later write, so a guard that
    // excluded its event would strand the row in the queue forever.
    let doomed = tmp.path().join("doomed.rs");
    std::fs::write(&doomed, "fn gone() {}\n").unwrap();
    let mut doomed_set = std::collections::BTreeSet::new();
    doomed_set.insert(doomed.clone());
    assert!(app.attribute_writes_to_working_agents(&doomed_set));
    assert!(app.agent_ledger.is_unreviewed(&doomed));
    std::fs::remove_file(&doomed).unwrap();
    let (tx3, rx3) = mpsc::channel();
    app.fs_watch.set_test_events(rx3);
    // `Any` is what kqueue, the Windows watcher and the poll fallback emit
    // for every removal, so this is the shape three of five backends send.
    let removed = NotifyEvent::new(EventKind::Remove(RemoveKind::Any)).add_path(doomed.clone());
    tx3.send(Ok(vec![DebouncedEvent::new(
        removed,
        std::time::Instant::now(),
    )]))
    .unwrap();
    app.drain_fs_events();
    assert!(
        !app.agent_ledger.is_unreviewed(&doomed),
        "the removed file's row leaves the queue rather than stranding"
    );

    // Now a rescan: the watcher overflowed and dropped events.
    let (tx2, rx2) = mpsc::channel();
    app.fs_watch.set_test_events(rx2);
    let rescan = NotifyEvent::new(EventKind::Modify(ModifyKind::Any))
        .add_path(file.clone())
        .set_flag(notify::event::Flag::Rescan);
    tx2.send(Ok(vec![DebouncedEvent::new(
        rescan,
        std::time::Instant::now(),
    )]))
    .unwrap();
    app.drain_fs_events();
    assert!(
        app.agent_ledger.may_be_incomplete(),
        "a rescan makes every count a lower bound, durably"
    );

    // And the doubt survives an unrelated status change, which is the
    // point of holding it in the ledger rather than the status line.
    app.status = String::from("something else entirely");
    assert!(app.agent_ledger.may_be_incomplete());
}

/// A same-length rewrite with a preserved mtime bypasses the poll stamp gate
/// when the watcher names the path directly, refreshing open diff views.
#[test]
fn a_same_length_rewrite_with_a_preserved_mtime_refreshes_on_the_watcher_path() {
    let (tmp, f) = repo_with_seed("one\ntwo\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    std::fs::write(&f, "one\ntwo\nAAA\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "one\ntwo\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: root.clone(),
        rel: String::from("seed.txt"),
    });
    let mtime = std::fs::metadata(&f).unwrap().modified().unwrap();
    std::fs::write(&f, "one\ntwo\nBBB\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert_eq!(
        std::fs::metadata(&f).unwrap().modified().unwrap(),
        mtime,
        "precondition: the rewrite preserved the mtime"
    );
    assert!(
        !app.refresh_open_diff_views(false, &[], &no_paths()),
        "the poll's stamp gate cannot see this rewrite"
    );
    let mut written = std::collections::BTreeSet::new();
    written.insert(f.clone());
    assert!(
        app.refresh_open_diff_views(false, &[], &written),
        "the watcher naming the path rebuilds the view regardless of the stamp"
    );
    assert!(
        app.editor
            .diff
            .as_ref()
            .unwrap()
            .right_lines
            .iter()
            .any(|l| l == "BBB"),
        "the view shows the rewritten bytes"
    );
}

// ---- Encodings & Reopen with Encoding --------------------------------------

/// #1432: `.vscode/settings.json` `files.encoding` decodes legacy files under
/// that root, and `change_workspace_root` into a nested folder without its own
/// encoding drops the parent's default so UTF-8 files don't turn to mojibake.
#[test]
fn vs_code_files_encoding_applies_to_root_and_clears_on_change_workspace_root() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/settings.json"),
        r#"{ "files.encoding": "windows1252" }"#,
    )
    .unwrap();
    let legacy = tmp.path().join("notes.txt");
    std::fs::write(&legacy, b"Gr\xfc\xdfe aus K\xf6ln\n").unwrap();
    let inner = tmp.path().join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let utf8_file = inner.join("notes.txt");
    std::fs::write(&utf8_file, "Grüße aus Köln\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&legacy).unwrap();
    assert_eq!(app.editor.lines[0], "Grüße aus Köln");
    assert_eq!(app.editor.encoding, encoding_rs::WINDOWS_1252);

    app.change_workspace_root(inner);
    app.settle_workspace_load();
    app.editor.open_pinned(&utf8_file).unwrap();
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert_eq!(app.editor.lines[0], "Grüße aus Köln");
}

/// #1088: "Save with Encoding" converts and writes a dirty (or clean) buffer
/// in the chosen encoding without discarding edits, the status-bar encoding
/// menu offers both Reopen and Save submenus, palette commands reach both,
/// an unmappable target encoding refuses without changing the buffer's
/// encoding, and `U` in the lossy-save modal saves directly as UTF-8.
#[test]
fn save_with_encoding_converts_dirty_legacy_buffer_to_utf8_and_exposes_menus() {
    let tmp = tempfile::tempdir().unwrap();
    let sjis_path = tmp.path().join("sjis.txt");
    let (sjis_bytes, _, had_err) = encoding_rs::SHIFT_JIS.encode("日本語のテキストです。\n");
    assert!(!had_err);
    std::fs::write(&sjis_path, sjis_bytes.as_ref()).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&sjis_path).unwrap();
    app.editor
        .reopen_with_encoding(encoding_rs::SHIFT_JIS)
        .unwrap();
    assert_eq!(app.editor.encoding, encoding_rs::SHIFT_JIS);

    // Status-bar pill offers VS Code's two actions: Reopen and Save with Encoding.
    app.open_status_encoding_menu(10, 10);
    let menu = app.context_menu.as_ref().expect("encoding menu opens");
    let top_labels: Vec<&str> = menu
        .items
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Submenu { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        top_labels,
        vec!["Reopen with Encoding", "Save with Encoding"]
    );
    app.context_menu = None;

    // Palette commands open their respective encoding menus.
    app.run_command(crate::widgets::command_palette::Command::SaveWithEncoding);
    assert!(app.context_menu.is_some());
    app.context_menu = None;
    app.run_command(crate::widgets::command_palette::Command::ReopenWithEncoding);
    assert!(app.context_menu.is_some());
    app.context_menu = None;

    // Type an emoji Shift_JIS cannot hold: normal save opens lossy modal,
    // Save with Encoding -> UTF-8 writes the buffer intact as UTF-8.
    app.editor.lines[0].push_str(" 😀");
    app.editor.dirty = true;
    app.save();
    assert!(app.pending_lossy_save.is_some());
    app.pending_lossy_save = None;

    app.dispatch_menu_action(
        MenuAction::SaveWithEncoding(encoding_rs::UTF_8),
        tmp.path().to_path_buf(),
    );
    assert!(!app.editor.dirty);
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert_eq!(
        std::fs::read_to_string(&sjis_path).unwrap(),
        "日本語のテキストです。 😀\n"
    );

    // Negative: Save with Encoding into a legacy encoding that cannot represent
    // the emoji refuses without mutating the buffer's encoding or disk bytes.
    app.dispatch_menu_action(
        MenuAction::SaveWithEncoding(encoding_rs::SHIFT_JIS),
        tmp.path().to_path_buf(),
    );
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert!(
        app.status.contains("Shift_JIS") && app.status.contains('😀'),
        "refusal should name the target encoding and unmappable char: {}",
        app.status
    );
    assert_eq!(
        std::fs::read_to_string(&sjis_path).unwrap(),
        "日本語のテキストです。 😀\n"
    );

    // Converting a clean windows-1252 file to UTF-8 rewrites bytes on disk,
    // and pressing `U` in the lossy-save modal converts directly to UTF-8.
    let win_path = tmp.path().join("win.txt");
    std::fs::write(&win_path, b"caf\xe9\n").unwrap();
    app.editor.open_pinned(&win_path).unwrap();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    assert!(!app.editor.dirty);
    app.dispatch_menu_action(
        MenuAction::SaveWithEncoding(encoding_rs::UTF_8),
        tmp.path().to_path_buf(),
    );
    assert_eq!(std::fs::read_to_string(&win_path).unwrap(), "café\n");

    // Convert back in the editor, add unmappable kanji, then choose U.
    app.save_with_encoding(encoding_rs::WINDOWS_1252);
    assert_eq!(std::fs::read(&win_path).unwrap(), b"caf\xe9\n");
    app.editor.lines[0].push('日');
    app.editor.dirty = true;
    app.save();
    assert!(app.pending_lossy_save.is_some());
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_lossy_save.is_none());
    assert!(!app.editor.dirty);
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert_eq!(std::fs::read_to_string(&win_path).unwrap(), "café日\n");
}

/// #1088: encoding is the only change, even with save cleanup enabled.
#[test]
fn save_with_encoding_preserves_endings_and_handles_boms() {
    use encoding_rs::{UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    let text = "café  \r\nlast ";
    let mut app = app_with_open_file(tmp.path(), "note.txt", &format!("\u{feff}{text}"));
    app.save_cleanup.trim_trailing_whitespace = true;
    app.save_cleanup.insert_final_newline = true;
    app.save_with_encoding(UTF_8);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("\u{feff}{text}")
    );
    for enc in [UTF_16LE, UTF_16BE] {
        app.save_with_encoding(enc);
        let bytes: Vec<_> = format!("\u{feff}{text}")
            .encode_utf16()
            .flat_map(|c| {
                if enc == UTF_16LE {
                    c.to_le_bytes()
                } else {
                    c.to_be_bytes()
                }
            })
            .collect();
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert_eq!(app.editor.content_for_disk(), text);
        assert!(!app.editor.dirty);
    }
    app.save_with_encoding(UTF_8);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    app.save_with_encoding(WINDOWS_1252);
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9  \r\nlast ");
    let mut reopened = App::new(tmp.path().to_path_buf()).unwrap();
    reopened.editor.open_pinned(&file).unwrap();
    assert_eq!(reopened.editor.encoding, WINDOWS_1252);
    assert_eq!(reopened.editor.content_for_disk(), text);
}

/// #1088: a conversion refused for data loss or a conflict cannot edit
/// the buffer, strand the wrong BOM or arm the next ordinary save.
#[test]
fn failed_encoding_conversion_preserves_text_bom_and_disk_guards() {
    use encoding_rs::{UTF_8, UTF_16BE, WINDOWS_1252};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    let original = "\u{feff}x\n";
    let mut app = app_with_open_file(tmp.path(), "note.txt", original);
    app.editor.lines[0].push_str("🎈  ");
    app.editor.dirty = true;
    app.save_cleanup.trim_trailing_whitespace = true;
    app.editor.lossy_save_armed = true;
    app.save_with_encoding(WINDOWS_1252);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    assert!(app.editor.dirty);
    assert_eq!(app.editor.encoding, UTF_8);
    assert_eq!(
        app.editor.bytes_for_disk().unwrap(),
        "\u{feff}x🎈  \n".as_bytes()
    );
    assert!(!app.editor.lossy_save_armed);

    std::fs::write(&file, "outside edit").unwrap();
    app.save_with_encoding(UTF_16BE);
    assert!(app.status.contains("changed on disk"), "{}", app.status);
    assert!(app.editor.dirty);
    assert_eq!(app.editor.encoding, UTF_8);
    assert!(!app.force_save_armed);
    app.save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "outside edit");
    assert!(app.force_save_armed);
}

/// #1088: a new tab has no path to bind the encoding to until Save As succeeds.
#[test]
fn save_with_encoding_on_untitled_waits_for_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "café  ");
    app.save_cleanup.trim_trailing_whitespace = true;
    app.save_with_encoding(encoding_rs::WINDOWS_1252);
    assert!(matches!(
        app.prompt.as_ref().unwrap().kind,
        PromptKind::SaveAs
    ));
    assert!(app.editor.dirty);
    assert!(app.editor.path.is_none());
    let file = tmp.path().join("new.txt");
    app.save_as(&file).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9  ");
    let mut reopened = App::new(tmp.path().to_path_buf()).unwrap();
    reopened.editor.open_pinned(&file).unwrap();
    assert_eq!(reopened.editor.lines, ["café  "]);
}

/// #1088: an old prompt cannot convert another tab showing the same file.
#[test]
fn convert_to_utf8_consent_is_specific_to_one_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    let mut app = app_with_open_file(tmp.path(), "note.txt", "hello");
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.editor.insert_char('日');
    app.save();
    assert!(app.pending_lossy_save.is_some());
    app.editor.tab_id += 1;
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_lossy_save.is_none());
    assert!(app.editor.dirty);
    assert_eq!(app.editor.encoding, encoding_rs::WINDOWS_1252);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
}

#[cfg(unix)]
#[test]
fn save_with_encoding_cannot_arm_a_write_protected_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_protected_file(tmp.path(), "original\n");
    app.editor.insert_char('x');
    app.save_with_encoding(encoding_rs::UTF_16LE);
    assert!(app.status.contains("write-protected"));
    assert!(app.editor.dirty);
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert!(!app.editor.overwrite_protected_armed);
    app.save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "original\n");
    assert_eq!(file_mode(&file), 0o444);
}

/// #1432: without a declared encoding a legacy file opens lossily as UTF-8,
/// Reopen with Encoding refuses to discard unsaved edits (pointing to undo,
/// never "save first"), and a clean status-bar encoding pick survives closing
/// and reopening the tab.
#[test]
fn reopen_with_encoding_persists_across_close_and_refuses_dirty_buffer() {
    let tmp = tempfile::tempdir().unwrap();
    let dirty_file = tmp.path().join("dirty.txt");
    std::fs::write(&dirty_file, "keep me\n").unwrap();
    let legacy = tmp.path().join("notes.txt");
    std::fs::write(&legacy, b"Gr\xfc\xdfe aus K\xf6ln\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Dirty buffer: SetEncoding refuses to discard unsaved edits.
    app.editor.open_pinned(&dirty_file).unwrap();
    app.editor.cursor_col = 0;
    app.editor.insert_char('X');
    assert!(app.editor.dirty, "the buffer has unsaved work");
    app.dispatch_menu_action(
        MenuAction::SetEncoding(encoding_rs::UTF_8),
        tmp.path().to_path_buf(),
    );
    assert!(
        app.editor.lines[0].starts_with('X'),
        "the unsaved edit must survive, got {:?}",
        app.editor.lines[0]
    );
    assert!(app.editor.dirty, "and the buffer is still dirty");
    let msg = app.status.to_lowercase();
    assert!(
        msg.contains("undo"),
        "the refusal must point at the non-destructive route, got {:?}",
        app.status
    );
    assert!(
        !msg.contains("save the file first") && !msg.contains("save first"),
        "must not advise the destructive route, got {:?}",
        app.status
    );

    // Clean legacy file: defaults to lossy UTF-8, then status-bar pick survives close/reopen.
    app.editor.open_pinned(&legacy).unwrap();
    assert_eq!(app.editor.encoding, encoding_rs::UTF_8);
    assert!(app.editor.decode_lossy);
    app.dispatch_menu_action(
        MenuAction::SetEncoding(encoding_rs::WINDOWS_1252),
        tmp.path().to_path_buf(),
    );
    assert_eq!(app.editor.lines[0], "Grüße aus Köln");
    app.editor.close_active();
    app.editor.open_pinned(&legacy).unwrap();
    assert_eq!(app.editor.encoding, encoding_rs::WINDOWS_1252);
    assert_eq!(app.editor.lines[0], "Grüße aus Köln");
}

// ---- Save keys -------------------------------------------------------------

/// #857: `is_save_key` matches save chords and rejects non-save keys, and
/// where no Shift is reported (or outside the kitty keyboard protocol) Ctrl+S
/// and Ctrl+uppercase-S still save without jumping to Source Control.
#[test]
fn save_key_predicate_and_ctrl_s_without_reported_shift() {
    for (label, ch, mods, kitty, expected) in [
        (
            "Ctrl+s (non-kitty)",
            's',
            KeyModifiers::CONTROL,
            false,
            true,
        ),
        ("Ctrl+s (kitty)", 's', KeyModifiers::CONTROL, true, true),
        ("Cmd+s (non-kitty)", 's', KeyModifiers::SUPER, false, true),
        ("Cmd+s (kitty)", 's', KeyModifiers::SUPER, true, true),
        (
            "Ctrl+Shift+S (non-kitty)",
            'S',
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            false,
            true,
        ),
        (
            "Ctrl+S (non-kitty)",
            'S',
            KeyModifiers::CONTROL,
            false,
            true,
        ),
        ("Ctrl+S (kitty)", 'S', KeyModifiers::CONTROL, true, true),
        ("plain s", 's', KeyModifiers::NONE, true, false),
        ("Ctrl+q", 'q', KeyModifiers::CONTROL, true, false),
        ("Alt+s", 's', KeyModifiers::ALT, true, false),
    ] {
        assert_eq!(
            is_save_key(key(KeyCode::Char(ch), mods), kitty),
            expected,
            "{label}"
        );
    }

    let cases = [
        (true, KeyCode::Char('s'), KeyModifiers::CONTROL),
        (true, KeyCode::Char('S'), KeyModifiers::CONTROL),
        (
            false,
            KeyCode::Char('s'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
    ];
    for (kitty, code, mods) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("notes.txt");
        std::fs::write(&path, "on disk").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.kitty_keys = kitty;
        app.editor.open_pinned(&path).unwrap();
        app.focus_pane(Pane::Editor);
        let before = app.sidebar_view;
        app.editor.insert_str("edited ");
        app.handle_key(key(code, mods)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim_end(),
            "edited on disk",
            "{code:?} {mods:?} kitty={kitty} saves"
        );
        assert_eq!(app.sidebar_view, before, "{code:?} {mods:?}: no jump");
        assert_ne!(app.sidebar_view, SidebarView::SourceControl);
    }
}

// ---- Explorer shortcuts, workspace-relative paths & prompts ----------------

/// `Cmd+Shift+/` on a file in the Explorer changes the workspace root to that
/// file's parent directory.
#[test]
fn cmd_shift_slash_on_a_file_changes_workspace_root_to_the_file_s_parent_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let inner = tmp.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let file = inner.join("note.txt");
    std::fs::write(&file, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let target_idx = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path == file)
        .or_else(|| {
            let i = app.tree.nodes.iter().position(|n| n.path == inner).unwrap();
            app.tree.selected = i;
            app.tree.expand_selected();
            app.tree.nodes.iter().position(|n| n.path == file)
        })
        .expect("file node must be visible after expanding inner/");
    app.tree.selected = target_idx;
    app.focus = Pane::Tree;
    app.sidebar_view = SidebarView::Explorer;

    let handled = app.handle_explorer_shortcut(key(
        KeyCode::Char('/'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ));

    assert!(
        handled,
        "Cmd+Shift+/ must be handled by the Explorer dispatcher"
    );
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), inner);
    assert_eq!(app.tree.root, inner);
}

/// #105, #1075: `status_path`, create-prompt titles, and multi-root Save As
/// pre-fills render paths relative to the workspace/target directory rather
/// than leaking deep absolute prefixes or duplicating multi-root names.
#[test]
fn status_path_and_prompt_labels_speak_workspace_relative() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    let inside = tmp.path().join("src").join("main.rs");
    assert_eq!(
        app.status_path(&inside),
        format!("src{}main.rs", std::path::MAIN_SEPARATOR),
        "paths under the workspace root must render root-relative"
    );
    assert_eq!(
        app.status_path(std::path::Path::new("/etc/hosts")),
        "/etc/hosts",
        "paths outside the root keep their absolute form"
    );

    // Create prompt labels (#105).
    app.open_create_prompt(CreateKind::File, tmp.path().join("src"));
    assert_eq!(app.prompt.as_ref().unwrap().label, "New File in src");
    app.prompt = None;
    app.open_create_prompt(CreateKind::Folder, tmp.path().to_path_buf());
    assert_eq!(app.prompt.as_ref().unwrap().label, "New Folder in .");

    // Multi-root Save As pre-fills relative to target_dir, not `api/main.rs` (#1075).
    let api = tmp.path().join("api");
    let web = tmp.path().join("web");
    std::fs::create_dir_all(&api).unwrap();
    std::fs::create_dir_all(&web).unwrap();
    let api_main = api.join("main.rs");
    std::fs::write(&api_main, "fn main() {}\n").unwrap();
    let mut multi = App::new(api.clone()).unwrap();
    multi.roots.add(web);
    multi.editor.open_pinned(&api_main).unwrap();
    assert_eq!(
        multi.status_path(&api_main),
        format!("api{}main.rs", std::path::MAIN_SEPARATOR)
    );
    multi.open_save_as_prompt();
    let prompt = multi.prompt.as_ref().expect("save as prompt");
    assert_eq!(prompt.target_dir, api);
    assert_eq!(prompt.buffer, "main.rs");
}

/// #1601: Save Workspace As pre-selects its suggestion so typing replaces it,
/// prompt editing chords (Alt+Backspace, Ctrl+W, Ctrl+U, Ctrl+A) and paste work
/// inside the prompt, and chords never leak to the editor behind it.
#[test]
fn save_workspace_as_prompt_editing_chords_and_paste_leave_editor_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "alpha beta");

    app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
    for c in "team.code-workspace".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "team.code-workspace"
    );

    // Reopen prompt to exercise editing chords and paste replacement.
    app.input_prompt = None;
    app.run_command(crate::widgets::command_palette::Command::SaveWorkspaceAs);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::ALT))
        .unwrap();
    let v = app.input_prompt.as_ref().unwrap().value.clone();
    assert!(v.ends_with('/') || v.ends_with('\\'), "{v}");
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.input_prompt.as_ref().unwrap().value.len() < v.len());
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.input_prompt.as_ref().unwrap().value, "");
    app.handle_paste("/tmp/x.code-workspace");
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_paste("/tmp/y.code-workspace");
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "/tmp/y.code-workspace"
    );

    // Chords in the prompt never reach the editor behind it.
    for (c, m) in [('a', KeyModifiers::CONTROL), ('u', KeyModifiers::CONTROL)] {
        app.handle_key(key(KeyCode::Char(c), m)).unwrap();
    }
    assert_eq!(app.editor.lines, ["alpha beta"]);
    assert!(app.editor.selection.is_none_or(|s| !s.has_area()));
}

// ---- Unsaved exit prompts, scratch tabs & SCM unsaved guard ----------------

/// #862: Save All on quit refuses to quit for an untitled buffer (D still
/// quits), refuses on a disk conflict without overwriting, refuses when two
/// split groups hold different unsaved text for the same file, and writes once
/// and quits when two split groups hold identical edits.
#[test]
fn unsaved_quit_prompt_guards_untitled_conflict_and_split_group_saves() {
    // Untitled buffer: Save All keeps croft open; D discards and quits.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.focus_pane(Pane::Editor);
        type_keys(&mut app, "note");
        assert!(app.editor.path.is_none() && app.editor.dirty, "setup");
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.quit, "the untitled text would be lost");
        assert!(app.status.contains("untitled"), "{}", app.status);
        assert_eq!(app.editor.lines, ["note"]);
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Char('D'), KeyModifiers::SHIFT))
            .unwrap();
        assert!(app.quit);
    }

    // Disk conflict: Save All neither overwrites nor quits.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_unsaved_file(tmp.path());
        std::fs::write(&a, "changed elsewhere\n").unwrap();
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(!app.quit);
        assert!(
            app.status.contains("a.txt (changed on disk)"),
            "{}",
            app.status
        );
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "changed elsewhere\n",
            "the other writer's change is not overwritten"
        );
        assert!(app.editor.dirty, "the edits are still in the buffer");
    }

    // Two split groups: divergent edits refuse both; identical edits write once and quit.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_unsaved_file(tmp.path());
        let edited = app.editor.lines.clone();
        app.split_editor();
        app.editor.lines = vec![String::from("yalpha"), String::new()];
        app.editor.dirty = true;
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(!app.quit);
        assert!(
            app.status
                .contains("a.txt (open in 2 editor groups with different unsaved text)"),
            "{}",
            app.status
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");
        let mut texts: Vec<String> = app
            .editor_layout
            .all_groups(&app.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| e.path.as_deref() == Some(a.as_path()))
            .inspect(|e| assert!(e.dirty, "both copies stay unsaved"))
            .map(|e| e.lines[0].clone())
            .collect();
        texts.sort();
        assert_eq!(texts, ["xalpha", "yalpha"]);

        // Once both copies agree, Save All writes once and quits.
        app.editor.lines = edited;
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.quit, "{}", app.status);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "xalpha\n");
    }
}

/// #862: at the close-tab unsaved prompt, S saves then closes (without quitting)
/// and D discards without saving so the tab can be reopened from disk.
#[test]
fn unsaved_close_prompt_saves_on_s_and_discards_on_d() {
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_unsaved_file(tmp.path());
        app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
            .unwrap();
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "xalpha\n");
        assert_eq!(app.editor.path, None, "the tab closed");
        assert_eq!(app.status, "Saved and closed tab");
        assert!(!app.quit, "closing a tab never quits");
    }

    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_unsaved_file(tmp.path());
        app.run_command(crate::widgets::command_palette::Command::CloseEditor);
        assert!(app.pending_unsaved.is_some(), "View: Close Editor asks too");
        app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.path, None, "the tab closed");
        assert_eq!(app.status, "Closed tab without saving");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");
        app.reopen_closed_tab();
        assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
        assert_eq!(app.editor.lines[0], "alpha", "reopened from disk");
    }
}

/// #951: a Search Editor for `query`, typed into, and its label.
fn app_with_edited_search_editor(tmp: &std::path::Path, query: &str) -> (App, String) {
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.search.query = query.to_string();
    app.run_command(crate::widgets::command_palette::Command::OpenSearchEditor);
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "x");
    assert!(app.editor.scratch && app.editor.dirty, "setup");
    (app, format!("Search: {query}"))
}

/// #951: whether a file named after the scratch tab `label` was written,
/// in the workspace or in croft's working directory, where the relative
/// label landed. It is removed, so a failing run leaves no junk behind.
fn scratch_label_written(workspace: &std::path::Path, label: &str) -> bool {
    let mut written = false;
    for p in [workspace.join(label), PathBuf::from(label)] {
        written |= std::fs::remove_file(&p).is_ok();
    }
    written
}

/// #951: scratch tabs refuse direct Ctrl+S (pointing to Save As, which promotes
/// the tab to a real file), are skipped by auto-save, Save All, hot exit and
/// unsaved-quit tracking, and close on Cmd+W without prompting.
#[test]
fn scratch_tabs_never_write_directly_skip_auto_save_and_close_without_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let ctrl_s = key(KeyCode::Char('s'), KeyModifiers::CONTROL);

    // Direct Ctrl+S refuses; unsaved/hot-exit/Save All ignore it; Cmd+W closes silently.
    {
        let (mut app, label) = app_with_edited_search_editor(tmp.path(), "issue951 close");
        assert!(app.unsaved_files().is_empty(), "a quit has nothing to ask");
        assert!(
            app.capture_hot_exit().buffers.is_empty(),
            "nor hot exit to keep"
        );
        app.run_command(crate::widgets::command_palette::Command::SaveAll);
        assert_eq!(app.status, "Save All: nothing to save");
        app.handle_key(ctrl_s).unwrap();
        assert!(!scratch_label_written(tmp.path(), &label));
        assert_eq!(app.status, crate::widgets::editor::SCRATCH_SAVE_REFUSAL);
        assert!(app.editor.dirty, "the edits stay in the tab");
        app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
            .unwrap();
        assert!(app.pending_unsaved.is_none(), "no prompt offers to save it");
        assert_ne!(
            app.editor.path.as_deref(),
            Some(std::path::Path::new(&label)),
            "the tab closed"
        );
        assert!(!scratch_label_written(tmp.path(), &label));
    }

    // Save As keeps a copy and turns the scratch tab into a normal saveable file.
    {
        let (mut app, label) = app_with_edited_search_editor(tmp.path(), "issue951 ctrl-s");
        save_as(&mut app, "results.txt");
        let kept = tmp.path().join("results.txt");
        assert!(
            std::fs::read_to_string(&kept)
                .unwrap()
                .contains("Query: issue951 ctrl-s"),
            "{}",
            app.status
        );
        assert_eq!(app.editor.path.as_deref(), Some(kept.as_path()));
        assert!(!scratch_label_written(tmp.path(), &label));
        type_keys(&mut app, "y");
        app.handle_key(ctrl_s).unwrap();
        assert!(!app.editor.dirty, "the file now saves: {}", app.status);
    }

    // Auto-save writes real files in the same sweep while skipping scratch tabs.
    {
        let mut app = app_with_open_file(tmp.path(), "a.txt", "hello");
        app.auto_save = true;
        type_keys(&mut app, "x");
        let label = "commit 951a5e7";
        app.editor
            .open_text_buffer(std::path::Path::new(label), "commit 951a5e7\n")
            .unwrap();
        type_keys(&mut app, "y");
        assert!(app.editor.scratch && app.editor.dirty, "setup");
        app.editor.editors.iter_mut().for_each(age_last_edit);
        assert!(app.tick_auto_save(), "a.txt is due");
        assert!(!scratch_label_written(tmp.path(), label));
        assert!(app.editor.dirty, "the scratch tab keeps its edits");
        let on_disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
        assert!(on_disk.contains('x'), "a.txt is written: {on_disk:?}");
    }
}

/// #1438, #1581: SCM Commit and Stash prompt to save dirty tabs first; Save All
/// writes the editor text before committing or stashing.
#[test]
fn save_all_before_scm_commit_and_stash_writes_dirty_tab() {
    // Save All & Commit.
    {
        let (tmp, mut app) = scm_with_unsaved_tab();
        app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        wait_for_git_net(&mut app);
        assert!(app.pending_unsaved_scm.is_none());
        assert!(!app.editor.dirty, "the tab was saved");
        assert_eq!(
            git_stdout_untrimmed(tmp.path(), &["show", "HEAD:seed.txt"]),
            "edited changed\n"
        );
        assert_eq!(last_commit_message(tmp.path()), "bump seed\n\n");
    }

    // Save All & Stash (#1438, #1581).
    {
        let (tmp, mut app) = scm_with_unsaved_tab();
        app.stash_source_control();
        let pending = app.pending_unsaved_scm.as_ref().expect("the prompt opens");
        assert_eq!(pending.op, ScmWrite::Stash);
        assert_eq!(
            git_stdout_untrimmed(tmp.path(), &["stash", "list"]),
            "",
            "nothing stashed yet"
        );
        let rendered = draw_screen(&mut app, 120, 40);
        assert!(rendered.contains("Save All & Stash"), "{rendered}");
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.pending_unsaved_scm.is_none());
        assert!(!app.editor.dirty, "the tab was saved");
        app.submit_input_prompt();
        assert_eq!(
            git_stdout_untrimmed(tmp.path(), &["stash", "list", "--format=%gs"]),
            "On main: bump seed\n"
        );
        assert_eq!(
            git_stdout_untrimmed(tmp.path(), &["show", "stash@{0}:seed.txt"]),
            "edited changed\n"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("seed.txt")).unwrap(),
            "seed\n",
            "the stash put the work aside"
        );
    }
}

// ---- Local history & undo history persistence ------------------------------

/// Local history lists snapshots for files outside the workspace root, records
/// byte-exact snapshots for non-UTF-8 (Windows-1252) files, and keeps history
/// with the original when a file is copied.
#[test]
fn local_history_covers_out_of_root_non_utf8_and_copied_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let outside_file = outside.path().join("note.txt");
    let latin = root.join("latin.txt");
    let orig = root.join("a.txt");
    std::fs::write(&outside_file, "v2\n").unwrap();
    std::fs::write(&latin, b"caf\xE9\n").unwrap();
    std::fs::write(&orig, "a\n").unwrap();

    let (mut app, _hist) = app_with_history(&root);

    // Out-of-root file still lists its local snapshots in TIMELINE.
    crate::history::record_in(&app.history_root, &outside_file, b"v1\n", 1000).unwrap();
    app.editor.open(&outside_file).unwrap();
    app.focus_pane(Pane::Editor);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let target = loop {
        app.sync_explorer_panels();
        if let Some(t) = app.timeline.diff_target(0) {
            break Some(t);
        }
        if std::time::Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let (file, row) = target.expect("the out-of-root file's snapshot in the TIMELINE");
    assert_eq!(file, outside_file);
    assert_eq!(crate::history::snapshot_millis(&row), Some(1_000));

    // Saving a Windows-1252 file records a byte-exact snapshot.
    app.editor.open(&latin).unwrap();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    app.save();
    let snaps = wait_for_snapshots(&app.history_root, &latin);
    assert_eq!(
        snaps.len(),
        1,
        "a non-UTF-8 file's save must record history"
    );
    let disk = std::fs::read(&latin).unwrap();
    assert!(disk.contains(&0xE9), "staging: the save re-encoded to 1252");
    assert_eq!(
        std::fs::read(&snaps[0].file).unwrap(),
        disk,
        "the snapshot must hold the exact on-disk bytes"
    );

    // Copying a file leaves its history with the original.
    crate::history::record_in(&app.history_root, &orig, b"a0\n", 1_000).unwrap();
    assert!(app.apply_paste_or_drop(
        &root.join("sub"),
        std::slice::from_ref(&orig),
        ExplorerClipMode::Copy
    ));
    let copied = root.join("sub").join("a.txt");
    assert!(copied.exists());
    assert_eq!(
        crate::history::entries_in(&app.history_root, &orig).len(),
        1
    );
    assert!(crate::history::entries_in(&app.history_root, &copied).is_empty());
}

/// #1568: opening the file again from the Explorer (a new tab, not Reopen
/// Closed Editor) finds the history too.
#[test]
fn opening_a_closed_file_again_brings_back_the_undo_history() {
    let (_tmp, a, mut app) = app_with_a_saved_edit();
    app.run_command(crate::widgets::command_palette::Command::CloseEditor);
    app.editor.open_preview(&a).unwrap();
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines[0], "value = 1");
}

// ---- Cmd+P / Quick Open ----------------------------------------------------

/// The Cmd+P file index is built in the background (including `.croft/lsp.log`)
/// and rebuilds against the new root after `change_workspace_root`.
#[test]
fn cmd_p_index_builds_in_background_and_rebuilds_on_workspace_root_change() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("root_a");
    let b = tmp.path().join("root_b");
    std::fs::create_dir_all(a.join(".croft")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("only_in_a.rs"), b"").unwrap();
    std::fs::write(a.join(".croft/lsp.log"), b"").unwrap();
    std::fs::write(b.join("only_in_b.rs"), b"").unwrap();

    let mut app = App::new(a).unwrap();
    let mut waited = 0u32;
    loop {
        app.poll_file_finder_index();
        if let Some(idx) = app.file_finder_index.as_ref()
            && idx.iter().any(|e| e.rel == "only_in_a.rs")
        {
            break;
        }
        assert!(
            waited < 5000,
            "initial background file index against root_a must land within 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    let rels: Vec<&str> = app
        .file_finder_index
        .as_ref()
        .unwrap()
        .iter()
        .map(|e| e.rel.as_str())
        .collect();
    assert!(
        rels.contains(&".croft/lsp.log"),
        "background index must contain .croft/lsp.log; got {rels:?}"
    );

    app.change_workspace_root(b);
    app.settle_workspace_load();
    let mut saw_b = false;
    for _ in 0..400 {
        app.poll_file_finder_index();
        if let Some(idx) = app.file_finder_index.as_ref() {
            let rels: Vec<&str> = idx.iter().map(|e| e.rel.as_str()).collect();
            if rels.contains(&"only_in_b.rs") && !rels.contains(&"only_in_a.rs") {
                saw_b = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        saw_b,
        "after change_workspace_root(b), the Cmd+P index must reflect root_b's files"
    );
}

/// #1010, #1306: Go to File / Quick Open keeps later `@`/`>` characters as part
/// of a file query, opens picks pinned by default (including `file:line` without
/// clobbering an existing preview tab), and honors `quick_open_preview: true`.
#[test]
fn quick_open_opens_pinned_by_default_and_honors_quick_open_preview_setting() {
    let tmp = tempfile::tempdir().unwrap();
    let p1 = tmp.path().join("pricing.py");
    let p2 = tmp.path().join("notes.py");
    let p3 = tmp.path().join("README.md");
    let p4 = tmp.path().join("browse.txt");
    std::fs::write(&p1, "price = 1\n").unwrap();
    let notes_body: String = (1..=20).map(|i| format!("y = {i}\n")).collect();
    std::fs::write(&p2, notes_body).unwrap();
    std::fs::write(&p3, "# readme\n").unwrap();
    std::fs::write(&p4, "previewed\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // A later `@` or `>` stays in the file finder rather than switching palettes (#1306).
    quick_open_typing(&mut app, "b@>");
    assert!(
        app.file_finder.is_some(),
        "a later @ or > is part of the name"
    );
    assert!(app.command_palette.is_none() && app.go_to_symbol.is_none());
    app.file_finder = None;

    for query in ["pricing.py", "notes.py", "README.md"] {
        quick_open_typing(&mut app, query);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.editor.editors.len(),
        3,
        "three Quick Open picks must all remain open as pinned tabs"
    );
    assert!(
        (0..3).all(|i| !app.editor.is_preview(i)),
        "none of the Quick Open tabs should be in the replaceable preview slot"
    );

    // An existing preview tab is preserved when Quick Open opens a `file:line` pick.
    app.editor.open_preview(&p4).unwrap();
    assert_eq!(app.editor.editors.len(), 4);
    assert!(app.editor.is_preview(3));
    quick_open_typing(&mut app, "notes.py:12");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(p2.as_path()));
    assert_eq!(app.editor.cursor_row, 11);
    assert_eq!(
        app.editor.editors.len(),
        4,
        "existing preview tab must not be clobbered by a pinned Quick Open pick"
    );
    assert!(app.editor.is_preview(3));

    // Opting into `quick_open_preview: true` routes Quick Open through the preview slot.
    let mut preview_app = App::new(tmp.path().to_path_buf()).unwrap();
    preview_app
        .apply_merged_settings(&serde_json::from_str(r#"{"quick_open_preview": true}"#).unwrap());
    quick_open_typing(&mut preview_app, "pricing.py");
    preview_app
        .handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    quick_open_typing(&mut preview_app, "notes.py");
    preview_app
        .handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        preview_app.editor.editors.len(),
        1,
        "with quick_open_preview enabled, consecutive picks replace the preview tab"
    );
    assert!(preview_app.editor.is_preview(0));
}

// ---- Auto Save -------------------------------------------------------------

/// Auto Save (`afterDelay`) defaults off, flips cleanly via `ToggleAutoSave`,
/// waits until the edit ages before writing, and sweeps dirty background tabs.
#[test]
fn auto_save_after_delay_default_toggle_timing_and_background_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "hello");
    app.auto_save_on_focus_change = false;

    // Off by default: aged edit does not save.
    assert!(!app.auto_save, "auto save defaults off, like VS Code");
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    age_last_edit(&mut app.editor);
    assert!(!app.tick_auto_save());
    assert!(app.editor.dirty, "nothing saves while the pref is off");

    // ToggleAutoSave flips and reports the state.
    app.run_command(crate::widgets::command_palette::Command::ToggleAutoSave);
    assert!(app.auto_save);
    assert_eq!(app.status, "Auto Save: on");
    app.run_command(crate::widgets::command_palette::Command::ToggleAutoSave);
    assert!(!app.auto_save);
    assert_eq!(app.status, "Auto Save: off");
    app.run_command(crate::widgets::command_palette::Command::ToggleAutoSave);
    assert!(app.auto_save);

    // Fresh edit waits for the delay, then writes once aged.
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !app.tick_auto_save(),
        "a buffer edited a moment ago must not save yet"
    );
    assert!(app.editor.dirty);
    age_last_edit(&mut app.editor);
    assert!(app.tick_auto_save(), "the aged buffer must save");
    assert!(!app.editor.dirty);
    let on_disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert!(
        on_disk.contains('x') && on_disk.contains('y'),
        "edits must be on disk, got: {on_disk:?}"
    );

    // Sweeps dirty background tabs too.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::NONE))
        .unwrap();
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "second").unwrap();
    app.editor.open_pinned(&b).unwrap();
    for e in app.editor.editors.iter_mut() {
        age_last_edit(e);
    }
    assert!(app.tick_auto_save(), "the background tab must save");
    let on_disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert!(
        on_disk.contains('z'),
        "the background tab's edit must be on disk, got: {on_disk:?}"
    );
}

/// Auto Save refuses to overwrite an external disk change or perform a lossy
/// encoding write, surfacing each refusal once on the transition tick and
/// latching quietly afterward.
#[test]
fn auto_save_surfaces_disk_conflict_and_encoding_refusal_without_overwriting() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "hello");
    app.auto_save = true;
    app.auto_save_on_focus_change = false;

    // External disk conflict: refuses overwrite, latches conflict, surfaces prompt/status.
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    std::fs::write(tmp.path().join("a.txt"), "external change wins\n").unwrap();
    age_last_edit(&mut app.editor);
    assert!(
        app.tick_auto_save(),
        "a conflict-only tick must signal a redraw"
    );
    assert!(app.editor.disk_conflict, "the conflict latches");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "external change wins\n",
        "auto save must keep the external content"
    );
    assert!(
        app.input_prompt.is_some() || app.status.to_lowercase().contains("conflict"),
        "the collision must be surfaced; status: {:?}",
        app.status
    );

    // Lossy encoding refusal: never writes mangled bytes, reports once, latches quiet.
    app.input_prompt = None;
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "plain").unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.editor.lines = vec![String::from("日本語")];
    app.editor.dirty = true;
    age_last_edit(&mut app.editor);
    assert!(
        app.tick_auto_save(),
        "a refusal-only tick must signal a redraw so the message shows now"
    );
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "plain",
        "auto save must never write the substituted bytes"
    );
    assert!(app.editor.encoding_loss, "the refusal latches");
    assert!(
        !app.editor.lossy_save_armed,
        "auto save must never consent to the lossy write on the user's behalf"
    );
    assert!(
        app.status.contains("b.txt") && app.status.contains("windows-1252"),
        "the stall must be surfaced with the tab and its encoding; status: {:?}",
        app.status
    );
    assert!(
        !app.tick_auto_save(),
        "the latch keeps later ticks quiet instead of re-refusing every second"
    );
}

#[test]
fn deferred_launch_keeps_recovered_text_dirty_until_a_real_focus_change() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("draft.txt");
    std::fs::write(&path, "original").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = true;
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    crate::app::finish_deferred_launch(&mut app, |app| {
        app.editor.open_pinned(&path).unwrap();
        app.focus_pane(Pane::Editor);
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
            .unwrap();
        app.focus_pane(Pane::Tree);
    });
    assert!(!app.tick_auto_save());
    assert!(app.editor.dirty);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    app.focus_pane(Pane::Terminal);
    assert!(app.tick_auto_save());
    assert!(!app.editor.dirty);
    assert!(std::fs::read_to_string(&path).unwrap().contains('x'));
}

/// #213: `files.autoSave: onFocusChange` writes when the editor loses focus to
/// another pane or switches away from a dirty tab, and does nothing when off.
#[test]
fn auto_save_on_focus_change_saves_pane_and_tab_switches_only_when_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "hello").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Pin both modes off explicitly so machine prefs cannot affect the test.
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.editor.open_pinned(&a).unwrap();

    // Off: moving focus away never writes.
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.focus_pane(Pane::Terminal);
    assert!(!app.tick_auto_save(), "the mode is off");
    assert!(app.editor.dirty, "the buffer stays dirty");

    // On: moving focus off the editor writes immediately; staying focused does not.
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    app.auto_save_on_focus_change = true;
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !app.tick_auto_save(),
        "no focus change yet, and delay mode is off"
    );
    assert!(app.editor.dirty);
    app.focus_pane(Pane::Terminal);
    assert!(app.tick_auto_save(), "losing focus saves the buffer");
    assert!(!app.editor.dirty);
    let on_disk = std::fs::read_to_string(&a).unwrap();
    assert!(
        on_disk.contains('x') && on_disk.contains('y'),
        "the edit must be on disk: {on_disk:?}"
    );

    // Switching tabs saves the tab that lost focus.
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    app.handle_key(key(KeyCode::Char('Z'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.dirty, "a.txt is dirty");
    app.editor.open_pinned(&b).unwrap();
    assert!(app.tick_auto_save(), "the tab that lost focus is saved");
    let on_disk = std::fs::read_to_string(&a).unwrap();
    assert!(
        on_disk.contains('Z'),
        "a.txt must be written when it lost focus: {on_disk:?}"
    );
}

/// #1622: `on_window_focus_lost` (`onWindowChange`) saves active and background
/// dirty tabs when focus-change auto-save is on, does nothing when the mode is
/// off (even with `afterDelay` aged), and never rewrites clean buffers.
#[test]
fn auto_save_on_window_focus_lost_saves_all_dirty_tabs_and_respects_mode_and_clean_state() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "hello").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);

    // Clean buffer is not rewritten when the window loses focus.
    app.auto_save = false;
    app.auto_save_on_focus_change = true;
    let before = std::fs::metadata(&a).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(!app.on_window_focus_lost(), "nothing to save");
    assert_eq!(
        before,
        std::fs::metadata(&a).unwrap().modified().unwrap(),
        "a clean file is not rewritten"
    );

    // With focus-change off, window focus loss writes nothing even if afterDelay is aged.
    app.auto_save = true;
    app.auto_save_on_focus_change = false;
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    age_last_edit(&mut app.editor);
    assert!(!app.on_window_focus_lost(), "the mode is off");
    assert!(app.editor.dirty);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "hello");

    // With focus-change on, the active buffer being edited saves on window blur.
    app.auto_save = false;
    app.auto_save_on_focus_change = true;
    app.tick_auto_save();
    assert!(!app.tick_auto_save(), "focus inside croft has not moved");
    assert!(app.on_window_focus_lost(), "the window lost focus");
    assert!(!app.editor.dirty, "the active buffer is saved");
    assert!(std::fs::read_to_string(&a).unwrap().contains('x'));

    // Every dirty open tab (background + active) is written on window blur.
    app.auto_save_on_focus_change = false;
    app.handle_key(key(KeyCode::Char('A'), KeyModifiers::NONE))
        .unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.handle_key(key(KeyCode::Char('B'), KeyModifiers::NONE))
        .unwrap();
    app.tick_auto_save();
    app.auto_save_on_focus_change = true;
    assert!(app.on_window_focus_lost());
    assert!(std::fs::read_to_string(&a).unwrap().contains('A'));
    assert!(std::fs::read_to_string(&b).unwrap().contains('B'));
}

/// #369: auto-save deduplicates a file that also has a symbol tab open: writing
/// once and cleaning both tabs, reporting a disk conflict once, and naming the
/// file once on an encoding refusal.
#[test]
fn auto_save_with_symbol_tab_deduplicates_writes_conflicts_and_encoding_refusals() {
    use crate::widgets::input_prompt::InputPurpose;

    // Clean write cleans both tabs without raising a conflict.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
        app.auto_save = true;
        app.sync_symbol_views();
        app.editor.cursor_row = 4;
        app.editor.cursor_col = 5;
        app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
            .unwrap();
        app.sync_symbol_views();
        let past = std::time::Instant::now() - std::time::Duration::from_secs(5);
        for e in app.editor.editors.iter_mut() {
            assert!(e.dirty, "fixture: both tabs hold the edit");
            e.last_edit_at = Some(past);
        }
        assert!(app.tick_auto_save());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn a() {\n    1\n}\nfn b() {\n    27\n}"
        );
        for e in &app.editor.editors {
            assert!(!e.dirty && !e.disk_conflict, "both tabs are saved");
        }
        assert!(app.input_prompt.is_none(), "no conflict prompt");
        assert!(!app.reload_open_file_after_external_change());
    }

    // Disk conflict latches both tabs and names the file once in the prompt.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
        app.auto_save = true;
        app.sync_symbol_views();
        app.editor.cursor_row = 4;
        app.editor.cursor_col = 5;
        app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
            .unwrap();
        app.sync_symbol_views();
        std::fs::write(
            &file,
            "fn a() {\n    1\n}\nfn b() {\n    changed elsewhere\n}",
        )
        .unwrap();
        let past = std::time::Instant::now() - std::time::Duration::from_secs(5);
        for e in app.editor.editors.iter_mut() {
            e.last_edit_at = Some(past);
        }
        assert!(app.tick_auto_save());
        assert!(
            app.editor.editors.iter().all(|e| e.disk_conflict),
            "both tabs latch the conflict"
        );
        match app.input_prompt.as_ref().map(|p| &p.purpose) {
            Some(InputPurpose::ReloadConflict { paths }) => {
                assert_eq!(paths.as_slice(), std::slice::from_ref(&file));
            }
            _ => panic!("a conflict prompt"),
        }
    }

    // Encoding refusal latches both tabs and names the file once.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _file) = app_with_symbol_tab_on_b(&tmp);
        app.auto_save = true;
        app.sync_symbol_views();
        let past = std::time::Instant::now() - std::time::Duration::from_secs(5);
        for e in app.editor.editors.iter_mut() {
            e.encoding = encoding_rs::WINDOWS_1252;
            e.lines[4] = String::from("    \u{65e5}\u{672c}");
            e.dirty = true;
            e.last_edit_at = Some(past);
        }
        assert!(app.tick_auto_save());
        assert!(app.editor.editors.iter().all(|e| e.encoding_loss));
        assert_eq!(app.status.matches("two.rs").count(), 1, "{}", app.status);
    }
}

// ---- Lossy save modal ------------------------------------------------------

/// #1053: saving over invalid UTF-8 opens a modal rendered whole at 160 cols
/// and read out whole to screen readers; only S consents while a second Cmd+S,
/// d, Enter, and Esc leave the original bytes intact.
#[test]
fn lossy_utf8_save_modal_renders_announces_and_requires_s_consent() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("latin1.txt");
    std::fs::write(&file, b"caf\xe9 alpha_beta\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_col = app.editor.lines[0].chars().count();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    let ctrl_s = key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    app.handle_key(ctrl_s).unwrap();

    // Rendered modal text.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let screen = screen_text(&term);
    for part in [
        "SAVE WOULD LOSE DATA",
        "latin1.txt has bytes that are not valid UTF-8, shown as \u{fffd}.",
        "Saving writes \u{fffd} in their place: the original bytes are lost for good.",
        "[S] save anyway   [Esc] keep the file as it is",
    ] {
        assert!(screen.contains(part), "{part:?} missing:\n{screen}");
    }

    // Screen-reader announcement is whole within the announcement cap.
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Save would lose data");
    assert_eq!(
        snap.item.as_deref(),
        Some(
            "latin1.txt has invalid UTF-8 bytes. Saving turns them into \u{fffd} for good. \
             To keep them, undo, then Reopen with Encoding. S, save anyway. Escape, cancel"
        )
    );

    assert!(!screen.contains("Press U"));
    for answer in [
        ctrl_s,
        key(KeyCode::Char('d'), KeyModifiers::NONE),
        key(KeyCode::Char('u'), KeyModifiers::NONE),
    ] {
        app.handle_key(answer).unwrap();
        assert!(app.pending_lossy_save.is_some(), "{answer:?} is no answer");
    }
    for cancel in [KeyCode::Enter, KeyCode::Esc] {
        app.handle_key(key(cancel, KeyModifiers::NONE)).unwrap();
        assert!(app.pending_lossy_save.is_none());
        assert_eq!(app.status, "Not saved: the file on disk is unchanged");
        assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9 alpha_beta\n");
        app.handle_key(ctrl_s).unwrap();
    }
    app.handle_key(key(KeyCode::Char('S'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        "caf\u{fffd} alpha_betax\n".as_bytes()
    );
}

/// #41, #1053: explicit save asks before a lossy Windows-1252 write (sitting
/// above an unsaved-exit prompt when both exist), consents only on S, and
/// chains cleanly with a disk-conflict overwrite prompt.
#[test]
fn lossy_encoding_save_prompt_handles_consent_disk_conflict_and_modal_stacking() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    let mut app = app_with_open_file(tmp.path(), "a.txt", "plain");
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.editor.lines = vec![String::from("日本語 costs 5€")];
    app.editor.dirty = true;

    // Stacked above an unsaved-exit prompt: Esc dismisses only the top lossy modal.
    app.pending_unsaved = Some(UnsavedExit::Quit);
    app.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "plain",
        "the first Cmd+S must refuse, leaving the file untouched"
    );
    let [what, ..] = app.pending_lossy_save.as_ref().expect("it asks").text();
    assert_eq!(what, "windows-1252 cannot represent 日 本 語 in a.txt.");
    assert!(app.pending_lossy_save.as_ref().unwrap().text()[2].contains("Press U"));
    assert!(
        app.a11y_snapshot()
            .item
            .unwrap()
            .contains("U saves as UTF-8")
    );
    assert!(
        !app.editor.lossy_save_armed,
        "nothing is consented to until the prompt is answered"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_lossy_save.is_none(), "Esc answered the top one");
    assert_eq!(app.pending_unsaved, Some(UnsavedExit::Quit));
    assert_eq!(app.a11y_snapshot().focus, "Unsaved changes");
    app.pending_unsaved = None;

    // Explicit S consent performs the lossy write.
    app.save();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"&#26085;&#26412;&#35486; costs 5\x80",
        "S in the prompt is explicit consent to the lossy write"
    );
    assert!(!app.editor.dirty, "the consented save completes normally");
    assert!(app.pending_lossy_save.is_none());

    // Chained with an external disk conflict: Esc drops both, S writes both.
    app.editor.lines = vec![String::from("日")];
    app.editor.dirty = true;
    std::fs::write(&file, "changed elsewhere").unwrap();
    for (answer, on_disk) in [
        (KeyCode::Esc, &b"changed elsewhere"[..]),
        (KeyCode::Char('s'), b"&#26085;"),
    ] {
        app.save();
        assert!(app.status.contains("changed on disk"), "{}", app.status);
        app.save();
        assert!(app.pending_lossy_save.is_some(), "{}", app.status);
        app.handle_key(key(answer, KeyModifiers::NONE)).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), on_disk, "{}", app.status);
    }
}

// ---- Write-protected files & Sudo save (#1379) -----------------------------

/// #1379: a file its owner `chmod 444`ed, open in the editor.
#[cfg(unix)]
fn app_with_protected_file(tmp: &std::path::Path, body: &str) -> (App, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    let f = tmp.join("nginx.conf");
    std::fs::write(&f, body).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    (app, f)
}

#[cfg(unix)]
fn file_mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// #1379: a writable file shows no lock and saves on first press; a `chmod 444`
/// write-protected file shows the lock and Read-only indicator, is skipped by
/// auto-save, asks on first Cmd+S, and overwrites while restoring mode 0o444 on
/// the second Cmd+S.
#[cfg(unix)]
#[test]
fn write_protected_file_ui_auto_save_refusal_and_double_save_overwrite() {
    // Writable file: no lock, saves on first press.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "site.conf", "a\n");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let screen = screen_text(&term);
        assert!(!screen.contains('\u{f023}'), "{screen}");
        assert!(!screen.contains("Read-only"), "{screen}");
        app.editor.insert_char('b');
        app.save();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("site.conf")).unwrap(),
            "ba\n"
        );
        assert!(!app.editor.dirty);
        assert_eq!(app.sudo_save_armed, None);
    }

    // Write-protected file: lock/Read-only UI, auto-save refusal, double-save overwrite.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, f) = app_with_protected_file(tmp.path(), "listen 80;\n");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("nginx.conf \u{f023}"), "{screen}");
        assert!(screen.contains("Read-only"), "{screen}");

        app.auto_save = true;
        app.handle_key(key(KeyCode::Char('#'), KeyModifiers::NONE))
            .unwrap();
        age_last_edit(&mut app.editor);
        app.tick_auto_save();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "listen 80;\n");
        assert!(app.editor.dirty);
        assert!(
            !app.editor.overwrite_protected_armed,
            "only an explicit save may consent"
        );

        app.auto_save = false;
        app.save();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "listen 80;\n");
        assert!(app.editor.dirty);
        assert!(
            app.status.contains("write-protected") && app.status.contains("Cmd+S again"),
            "{}",
            app.status
        );
        app.save();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "#listen 80;\n");
        assert_eq!(file_mode(&f), 0o444, "its permissions are put back");
        assert!(!app.editor.dirty);
    }
}

/// #1379: `sudo_save_command` quotes both paths, staged payload files are
/// owner-only (`0o600` on Unix), and a permission-denied save arms sudo,
/// stages a `"sudo save"` terminal on the next press, keeps waiting across
/// unrelated disk writes, and settles with local-history follow-ups once `tee`
/// writes the expected bytes.
#[test]
fn sudo_save_lifecycle_permission_escalation_completion_and_follow_ups() {
    assert_eq!(
        sudo_save_command("/etc/it's here.conf", "/tmp/croft-sudo-save-1"),
        "sudo tee -- '/etc/it'\\''s here.conf' < '/tmp/croft-sudo-save-1' > /dev/null; rm -f -- '/tmp/croft-sudo-save-1'"
    );
    #[cfg(unix)]
    {
        let staged = stage_sudo_save(b"secret\n").unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"secret\n");
        assert_eq!(file_mode(&staged), 0o600);
        std::fs::remove_file(&staged).unwrap();
    }

    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "hosts", "127.0.0.1 localhost\n");
    app.history_root = hist.path().to_path_buf();
    let f = tmp.path().join("hosts");
    app.editor.insert_char('#');
    app.report_save_error(anyhow::Error::from(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )));
    assert!(
        app.status.contains("Cmd+S again to save it with sudo"),
        "{}",
        app.status
    );
    assert_eq!(app.sudo_save_armed.as_ref(), Some(&f));

    let panes = app.terminals.len();
    app.save();
    assert_eq!(app.terminals.len(), panes + 1, "sudo runs in its own pane");
    assert_eq!(app.terminal().label(), "sudo save");
    assert!(
        app.focus == Pane::Terminal,
        "sudo's password prompt has the keys"
    );
    let pending: Vec<_> = app
        .pending_sudo_saves
        .iter()
        .map(|(p, bytes, _)| (p.clone(), bytes.clone()))
        .collect();
    assert_eq!(
        pending,
        vec![(f.clone(), b"#127.0.0.1 localhost\n".to_vec())]
    );
    assert!(app.editor.dirty, "nothing is saved until tee writes it");
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "127.0.0.1 localhost\n"
    );

    // An unrelated write to the file does not settle the pending sudo save.
    std::fs::write(&f, "someone else\n").unwrap();
    app.reload_open_file_after_external_change();
    assert!(app.editor.dirty, "another write is not this save");
    assert_eq!(app.pending_sudo_saves.len(), 1, "still waiting on tee");

    // Once tee lands the expected bytes, the tab settles and records a history snapshot.
    std::fs::write(&f, b"#127.0.0.1 localhost\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert!(!app.editor.dirty);
    assert!(!app.editor.disk_conflict);
    assert!(app.pending_sudo_saves.is_empty());
    assert_eq!(app.status, "Saved hosts with sudo");
    let snaps = wait_for_snapshots(&app.history_root, &f);
    assert_eq!(snaps.len(), 1, "a sudo save records a snapshot");
    assert_eq!(
        std::fs::read_to_string(&snaps[0].file).unwrap(),
        "#127.0.0.1 localhost\n"
    );
}

/// #1379: sudo save refuses untitled tabs, does not arm on non-permission errors,
/// serializes behind an existing sudo terminal until closed, and asks before
/// overwriting an external disk change.
#[test]
fn sudo_save_guards_non_permission_errors_untitled_conflict_and_concurrent_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Untitled buffer needs Save As first.
    app.editor.insert_char('a');
    let panes = app.terminals.len();
    app.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    assert_eq!(app.terminals.len(), panes);
    assert!(app.pending_sudo_saves.is_empty());
    assert!(app.status.contains("Save As"), "{}", app.status);

    // Non-permission error offers no sudo and does not arm sudo_save_armed.
    let plain = tmp.path().join("a.txt");
    std::fs::write(&plain, "a\n").unwrap();
    app.editor.open_pinned(&plain).unwrap();
    app.editor.insert_char('b');
    app.report_save_error(anyhow::Error::from(std::io::Error::from(
        std::io::ErrorKind::StorageFull,
    )));
    assert!(app.status.starts_with("Save failed: "), "{}", app.status);
    assert!(!app.status.contains("sudo"), "{}", app.status);
    assert_eq!(app.sudo_save_armed, None);
    let panes = app.terminals.len();
    app.save();
    assert_eq!(app.terminals.len(), panes, "a plain save, no terminal");
    assert!(!app.editor.dirty);

    // A second sudo save on the same file waits until the first sudo terminal closes.
    let hosts1 = tmp.path().join("hosts1");
    std::fs::write(&hosts1, "a\n").unwrap();
    app.editor.open_pinned(&hosts1).unwrap();
    app.editor.insert_char('b');
    app.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    let panes = app.terminals.len();
    let first = app.pending_sudo_saves.clone();
    assert_eq!(first.len(), 1);
    app.focus_pane(Pane::Editor);
    app.editor.insert_char('c');
    app.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    assert_eq!(app.terminals.len(), panes, "no second sudo prompt");
    assert_eq!(app.pending_sudo_saves, first);
    assert!(app.status.contains("still waiting"), "{}", app.status);
    let pane = first[0].2;
    let idx = app
        .terminals
        .iter()
        .position(|t| t.shell_pid() == pane)
        .unwrap();
    app.close_terminal_at(idx);
    app.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    assert_eq!(app.pending_sudo_saves.len(), 1);
    assert_eq!(app.pending_sudo_saves[0].1, b"bca\n".to_vec());

    // Sudo save over an external disk change asks first, then overwrites on second Cmd+S.
    app.focus_pane(Pane::Editor);
    let hosts2 = tmp.path().join("hosts2");
    std::fs::write(&hosts2, "a\n").unwrap();
    app.editor.open_pinned(&hosts2).unwrap();
    app.editor.insert_char('b');
    std::fs::write(&hosts2, "someone else's longer line\n").unwrap();
    let panes = app.terminals.len();
    let pending_before = app.pending_sudo_saves.len();
    app.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    assert_eq!(app.terminals.len(), panes, "nothing staged yet");
    assert_eq!(app.pending_sudo_saves.len(), pending_before);
    assert!(app.editor.disk_conflict);
    let expected_save = if cfg!(target_os = "macos") {
        "Cmd+S again"
    } else {
        "Ctrl+S again"
    };
    assert!(
        app.status.contains("changed on disk") && app.status.contains(expected_save),
        "{}",
        app.status
    );
    app.save();
    assert_eq!(
        app.terminals.len(),
        panes + 1,
        "the second press overwrites"
    );
    assert_eq!(app.pending_sudo_saves.len(), pending_before + 1);
}

// ---- External reload failures, deleted-on-disk & -wal stamps ---------------

/// #37, #900: an externally deleted file is reported once without a modal and
/// recreated by a single save, a failed reload keeps its last good buffer and
/// reports once, and a sweep seeing both reports both together.
#[test]
fn external_deletions_and_failed_reloads_report_once_and_combine_in_one_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "alpha\n");
    let notes = tmp.path().join("notes.txt");

    // Deleted dirty file: reported once, no modal, one save recreates it.
    app.editor.insert_char('x');
    std::fs::remove_file(&notes).unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(
        app.status,
        "notes.txt was deleted on disk; save to recreate it"
    );
    assert!(app.input_prompt.is_none(), "nothing to reload: no modal");
    app.status = String::from("Deleted 1 line");
    assert!(!app.reload_open_file_after_external_change());
    assert_eq!(app.status, "Deleted 1 line", "a later status stays visible");
    app.save();
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "xalpha\n");
    assert!(!app.editor.dirty);
    assert!(app.status.starts_with("Saved"), "{}", app.status);

    // Failed reload (file replaced by dir): keeps buffer and reports once.
    let f = tmp.path().join("f.txt");
    std::fs::write(&f, "one\n").unwrap();
    app.editor.open_pinned(&f).unwrap();
    std::fs::remove_file(&f).unwrap();
    std::fs::create_dir(&f).unwrap();
    assert!(
        app.reload_open_file_after_external_change(),
        "a failed reload is redraw-worthy, not an empty sweep"
    );
    assert!(
        app.status.contains("Reload failed"),
        "the status line must name the failure; got: {}",
        app.status
    );
    assert_eq!(
        app.editor.lines[0], "one",
        "the last good buffer survives the failed reload"
    );
    app.status = String::from("Saved g.txt");
    assert!(!app.reload_open_file_after_external_change());
    assert_eq!(app.status, "Saved g.txt");
    app.editor.close_active();

    // Deletion and failed reload in the same sweep report both together.
    let gone = tmp.path().join("gone.txt");
    let bad = tmp.path().join("bad.txt");
    std::fs::write(&gone, "a\n").unwrap();
    std::fs::write(&bad, "b\n").unwrap();
    app.editor.open_pinned(&gone).unwrap();
    app.editor.open_pinned(&bad).unwrap();
    std::fs::remove_file(&gone).unwrap();
    std::fs::remove_file(&bad).unwrap();
    std::fs::create_dir(&bad).unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(
        app.status,
        "gone.txt was deleted on disk; save to recreate it; \
         reload failed for bad.txt, keeping its last good view"
    );
}

/// Negative (#1643): only a SQLite tab's stamp covers a `-wal` file. A plain
/// text file whose `<name>-wal` sibling changes is not changed on disk, and
/// the sweep neither reloads it nor flags a conflict.
#[test]
fn a_text_files_wal_named_sibling_is_not_part_of_its_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let txt = tmp.path().join("notes.txt");
    std::fs::write(&txt, "x\n").unwrap();
    let sibling = tmp.path().join("notes.txt-wal");
    std::fs::write(&sibling, "one").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&txt).unwrap();
    app.editor.insert_char('y');
    std::fs::write(&sibling, "a longer second write").unwrap();
    assert!(!app.editor.disk_changed_externally());
    assert!(!app.reload_open_file_after_external_change());
    assert!(!app.editor.disk_conflict);
    assert_eq!(app.editor.lines[0], "yx");
}

// ---- Save As, Save clean-up settings & Save All ----------------------------

/// A new file saved with nothing in it stays open as an empty file (#3321):
/// the caret of a tab with no lines at all was looked up, and croft went down.
#[test]
fn a_new_file_can_be_saved_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "b.txt", "keep\n");
    app.new_untitled_file();
    assert_eq!(app.editor.lines, [""]);
    save_as(&mut app, "empty.html");
    let path = tmp.path().join("empty.html");
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("empty.html"))
    );
    assert_eq!(app.editor.cursor_position_utf16(), (0, 0));
    draw(&mut app, 100, 30);
    type_keys(&mut app, "hi");
    assert_eq!(app.editor.lines, ["hi"]);
}

/// Save As pre-fills the tab's path, refuses existing files, blank answers, and
/// unwritable paths while keeping the tab intact, and moves the tab to a valid
/// new path so subsequent saves go there.
#[test]
fn save_as_guards_existing_blank_and_unwritable_targets_before_moving_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_plan_whose_folder_was_removed(tmp.path());
    std::fs::write(tmp.path().join("README.md"), "# app\n").unwrap();
    std::fs::write(tmp.path().join("blocker"), "").unwrap();

    // Command pre-fills the tab's current relative path.
    let cmd = crate::widgets::command_palette::Command::from_id("save_as")
        .expect("there is a File: Save As… command");
    app.run_command(cmd);
    assert_eq!(
        app.prompt.as_ref().map(|p| p.buffer.as_str()),
        Some("notes/plan.md"),
        "the prompt starts from the tab's own path"
    );
    app.prompt = None;

    // Negative: refuses to overwrite an existing file.
    save_as(&mut app, "README.md");
    let error = app.prompt.as_ref().and_then(|p| p.error.clone());
    assert!(
        error
            .as_deref()
            .is_some_and(|e| e.contains("already exists")),
        "{error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("README.md")).unwrap(),
        "# app\n"
    );
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("notes/plan.md").as_path())
    );
    assert!(app.editor.dirty);

    // Negative: refuses a blank answer.
    save_as(&mut app, "  ");
    assert!(app.prompt.as_ref().is_some_and(|p| p.error.is_some()));
    assert!(app.editor.dirty);

    // Negative: an unwritable path leaves the tab on its own path with its edits.
    save_as(&mut app, "blocker/plan.md");
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("notes/plan.md").as_path())
    );
    assert!(app.editor.dirty);
    assert!(
        app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some(),
        "the prompt stays open with the reason"
    );

    // Positive: writes the buffer to the new path and moves the tab there.
    app.prompt = None;
    save_as(&mut app, "drafts/plan.txt");
    let saved = tmp.path().join("drafts/plan.txt");
    assert!(
        app.prompt.is_none(),
        "{:?}",
        app.prompt.as_ref().map(|p| &p.error)
    );
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "# Plan\n\n- step one\n- step two\n"
    );
    assert_eq!(app.editor.path.as_deref(), Some(saved.as_path()));
    assert!(!app.editor.dirty);
    assert!(
        app.editor.language().is_none(),
        "a .txt file has no grammar"
    );
    assert!(
        !tmp.path().join("notes").exists(),
        "the old path is not recreated"
    );

    // Subsequent saves go to the new path.
    app.editor.insert_str("!");
    app.save();
    assert!(!app.editor.dirty, "{}", app.status);
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .contains("- step two!")
    );
}

/// #1657: an app with `f.txt` holding `text`, open with the caret at the end
/// of line `row`, `settings` (config.json keys) applied, then one character
/// typed and Cmd+S pressed. Returns the bytes on disk.
fn save_with_settings(
    text: &str,
    editorconfig: Option<&str>,
    settings: &str,
    row: usize,
) -> String {
    let tmp = tempfile::tempdir().unwrap();
    if let Some(ec) = editorconfig {
        std::fs::write(tmp.path().join(".editorconfig"), ec).unwrap();
    }
    let f = tmp.path().join("f.txt");
    std::fs::write(&f, text).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_merged_settings(&serde_json::from_str(settings).unwrap());
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = row;
    app.editor.cursor_col = app.editor.lines[row].chars().count();
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty, "saved: {}", app.status);
    std::fs::read_to_string(&f).unwrap()
}

/// #992: creating or editing `.editorconfig` (either from croft's own editor
/// or externally) reaches already-open tabs on tab switch, save, and FS sync.
#[test]
fn adding_or_editing_editorconfig_updates_already_open_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let shop = tmp.path().join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    let cart = shop.join("cart.py");
    let report = shop.join("report.py");
    std::fs::write(&cart, "def cart():\n    sku = 1").unwrap();
    std::fs::write(&report, "def report():\n    total = 2\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&cart).unwrap();
    app.editor.open_in_new_tab(&report).unwrap();
    assert_eq!(app.editor.indent_style().label(), "Spaces: 4");

    // 1. Pre-first-frame sync skips statting ancestor `.editorconfig` paths;
    //    post-first-frame sync baselines them separately from open files.
    let ec = tmp.path().join(".editorconfig");
    app.sync_open_file_poll_mtime_with_pending(true);
    assert!(
        app.fs_watch.editorconfig_baseline_is_empty(),
        "must not stat ancestor .editorconfig before first frame"
    );
    app.sync_open_file_poll_mtime_with_pending(false);
    let polled = app.polled_editorconfig_paths();
    assert!(
        polled.contains(&ec),
        "polled editorconfig paths should include ancestor .editorconfig: {polled:?}"
    );
    assert!(
        !app.polled_open_file_paths().contains(&ec),
        "unopened .editorconfig stays out of open-file poll paths"
    );
    std::fs::write(
        &ec,
        "root = true\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\n[*.py]\nindent_style = space\nindent_size = 2\n",
    )
    .unwrap();
    // An unrelated open-file reload (as happens when a watched file changes at
    // the same time as an unwatched ancestor `.editorconfig`) must not wipe
    // the pending `.editorconfig` diff before the poll observes it.
    std::fs::write(&cart, "def cart():\n    sku = 9\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.fs_watch.force_poll_due();
    assert!(
        app.poll_filesystem_changes(),
        "external .editorconfig creation must refresh open tabs even after an unrelated file reload"
    );
    assert_eq!(app.editor.indent_style().label(), "Spaces: 2");
    assert!(app.editor.select(0));
    assert_eq!(app.editor.indent_style().label(), "Spaces: 2");

    // Saving `cart.py` trims trailing spaces and enforces final newline.
    app.editor.lines = vec!["def cart():".into(), "    sku = 1   ".into()];
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.mark_dirty();
    app.save();
    assert_eq!(
        std::fs::read_to_string(&cart).unwrap(),
        "def cart():\n    sku = 1\n"
    );

    // 2. Edit and save `.editorconfig` inside croft: open tabs update immediately
    //    without waiting on the filesystem watcher or reopening.
    app.editor.open_in_new_tab(&ec).unwrap();
    app.editor.lines = vec![
        "root = true".into(),
        "[*.py]".into(),
        "indent_style = tab".into(),
        "indent_size = 4".into(),
        "end_of_line = crlf".into(),
    ];
    app.editor.mark_dirty();
    app.save();
    for path in [&cart, &report] {
        let tab = app
            .editor
            .iter_tabs()
            .find(|tab| tab.path.as_ref() == Some(path))
            .unwrap();
        assert_eq!(tab.indent_style().label(), "Tab Size: 4", "{}", app.status);
        assert_eq!(tab.eol, crate::widgets::editor::LineEnding::Crlf);
    }

    // Switching tabs also works before the watcher sees an external edit.
    std::fs::write(
        &ec,
        "root = true\n[*.py]\nindent_size = 3\nindent_style = space\n",
    )
    .unwrap();
    assert!(app.editor.select(0));
    assert_eq!(app.editor.indent_style().label(), "Spaces: 3");
    assert_eq!(app.editor.eol, crate::widgets::editor::LineEnding::Lf);
}

/// #1553: `.vscode/settings.json` indentation & save-cleanup settings apply to
/// new files (2-space indent, trim trailing whitespace, final newline), and
/// per-language `[python]` overrides apply only to Python files while
/// `.editorconfig` still takes precedence over settings.
#[test]
fn vscode_indent_settings_per_language_overrides_and_editorconfig_precedence() {
    let tmp = tempfile::tempdir().unwrap();
    let vscode = tmp.path().join(".vscode");
    std::fs::create_dir(&vscode).unwrap();
    std::fs::write(
        vscode.join("settings.json"),
        r#"{
            "editor.tabSize": 2,
            "editor.insertSpaces": true,
            "files.trimTrailingWhitespace": true,
            "files.insertFinalNewline": true,
            "[python]": {
                "editor.tabSize": 4
            },
            "[go]": {
                "editor.insertSpaces": false,
                "editor.tabSize": 4
            },
            "[markdown]": {
                "files.trimTrailingWhitespace": false
            }
        }"#,
    )
    .unwrap();
    let js_file = tmp.path().join("app.js");
    std::fs::write(&js_file, "function f() {\n").unwrap();
    let py_file = tmp.path().join("a.py");
    std::fs::write(&py_file, "def f():\n").unwrap();
    let go_file = tmp.path().join("main.go");
    std::fs::write(&go_file, "func main() {\n").unwrap();
    let md_file = tmp.path().join("notes.md");
    std::fs::write(&md_file, "keep two spaces  \nnext").unwrap();

    let merged = crate::config_layers::load_merged_from(
        &tmp.path().join("no-user-config"),
        Some(tmp.path()),
        "linux",
    );
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_merged_settings(&merged.prefs);

    // JS inherits global tabSize=2, insertSpaces=true.
    app.editor.open_pinned(&js_file).unwrap();
    app.focus_pane(Pane::Editor);
    assert_eq!(app.editor.indent_style().label(), "Spaces: 2");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = app.editor.lines[0].len();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    for ch in "return 1   ".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
    }
    app.save();
    assert_eq!(
        std::fs::read_to_string(&js_file).unwrap(),
        "function f() {\n  return 1\n"
    );

    // Python overrides tabSize to 4 while keeping spaces + save cleanups.
    app.editor.open_pinned(&py_file).unwrap();
    app.focus_pane(Pane::Editor);
    assert_eq!(app.editor.indent_style().label(), "Spaces: 4");

    // Go overrides insertSpaces to false (tabs).
    app.editor.open_pinned(&go_file).unwrap();
    app.focus_pane(Pane::Editor);
    assert_eq!(app.editor.indent_style().label(), "Tab Size: 4");
    assert!(!app.editor.indent_style().use_spaces);

    // Markdown disables trimTrailingWhitespace per language.
    app.editor.open_pinned(&md_file).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 4;
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    app.save();
    assert_eq!(
        std::fs::read_to_string(&md_file).unwrap(),
        "keep two spaces  \nnext!\n"
    );

    // .editorconfig still overrides workspace settings for its files.
    let sub = tmp.path().join("ec");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(
        sub.join(".editorconfig"),
        "root = true\n[*]\nindent_style = space\nindent_size = 3\n",
    )
    .unwrap();
    let ec_js = sub.join("x.js");
    std::fs::write(&ec_js, "function g() {\n").unwrap();
    app.editor.open_pinned(&ec_js).unwrap();
    app.focus_pane(Pane::Editor);
    assert_eq!(app.editor.indent_style().label(), "Spaces: 3");

    // A change to EditorConfig takes effect over the current workspace layer.
    std::fs::remove_file(sub.join(".editorconfig")).unwrap();
    assert!(app.refresh_open_tabs_editorconfig());
    assert_eq!(app.editor.indent_style().label(), "Spaces: 2");
}

/// #1553: `detect_indentation` keeps detected indentation on existing files
/// when true (default), and lets `tab_size` / `insert_spaces` override it when
/// set to false.
#[test]
fn detect_indentation_setting_controls_file_sniff_precedence() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("indented.py");
    std::fs::write(&f, "def f():\n    x = 1\n    return x\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_merged_settings(
        &serde_json::from_str(r#"{"tab_size": 2, "insert_spaces": true}"#).unwrap(),
    );
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    assert_eq!(
        app.editor.indent_style().label(),
        "Spaces: 4",
        "detect_indentation defaults to true and preserves the file's 4-space indent"
    );

    app.apply_merged_settings(
        &serde_json::from_str(
            r#"{"tab_size": 2, "insert_spaces": false, "detect_indentation": false}"#,
        )
        .unwrap(),
    );
    assert_eq!(
        app.editor.indent_style().label(),
        "Tab Size: 2",
        "detect_indentation: false applies tab_size and insert_spaces over detected indent"
    );
    assert!(!app.editor.indent_style().use_spaces);
}

/// #1553: `vscode_settings::map_settings` maps all four core VS Code formatting
/// settings plus `editor.detectIndentation` both globally and in language
/// blocks.
#[test]
fn vscode_indent_settings_and_language_blocks_import() {
    let (settings, unmapped, _) = crate::vscode_settings::map_settings(
        serde_json::json!({
            "editor.tabSize": 2,
            "editor.insertSpaces": true,
            "editor.detectIndentation": false,
            "files.trimTrailingWhitespace": true,
            "files.insertFinalNewline": true,
            "[python]": {
                "editor.tabSize": 4,
                "editor.insertSpaces": true,
                "files.trimTrailingWhitespace": false
            }
        })
        .as_object()
        .unwrap(),
    );
    assert!(unmapped.is_empty(), "{unmapped:?}");
    assert_eq!(settings["tab_size"], serde_json::json!(2));
    assert_eq!(settings["insert_spaces"], serde_json::json!(true));
    assert_eq!(settings["detect_indentation"], serde_json::json!(false));
    assert_eq!(
        settings["languages"]["python"]["tab_size"],
        serde_json::json!(4)
    );
    assert_eq!(
        settings["languages"]["python"]["insert_spaces"],
        serde_json::json!(true)
    );
    assert_eq!(
        settings["languages"]["python"]["trim_trailing_whitespace"],
        serde_json::json!(false)
    );
    for invalid in [
        serde_json::json!(0),
        serde_json::json!(17),
        serde_json::json!("auto"),
    ] {
        let doc = serde_json::json!({ "editor.tabSize": invalid });
        let (mapped, _, _) = crate::vscode_settings::map_settings(doc.as_object().unwrap());
        assert!(!mapped.contains_key("tab_size"));
    }
}

/// #1657: save clean-up settings (`insert_final_newline`,
/// `trim_trailing_whitespace`, `trim_final_newlines`), their default-off
/// behavior, `.editorconfig` precedence in both directions, and VS Code import.
#[test]
fn save_clean_up_settings_editorconfig_precedence_and_vscode_import() {
    let ec_off =
        "root = true\n[*]\ninsert_final_newline = false\ntrim_trailing_whitespace = false\n";
    let ec_on = "root = true\n[*]\ninsert_final_newline = true\n";
    let cases = [
        (
            "insert_final_newline on",
            "hello world   \nsecond line",
            None,
            r#"{"insert_final_newline": true}"#,
            1,
            "hello world   \nsecond liney\n",
        ),
        (
            "trim_trailing_whitespace on",
            "hello world   \nsecond line",
            None,
            r#"{"trim_trailing_whitespace": true}"#,
            1,
            "hello world\nsecond liney",
        ),
        (
            "trim_final_newlines keeps one",
            "a\n\n\n",
            None,
            r#"{"trim_final_newlines": true}"#,
            0,
            "ay\n",
        ),
        (
            "trim_final_newlines + insert_final_newline keeps one",
            "a\n\n\n",
            None,
            r#"{"trim_final_newlines": true, "insert_final_newline": true}"#,
            0,
            "ay\n",
        ),
        (
            "defaults off preserve spaces and missing newline",
            "hello world   \nsecond line",
            None,
            "{}",
            1,
            "hello world   \nsecond liney",
        ),
        (
            "defaults off preserve trailing blank lines",
            "a\n\n\n",
            None,
            "{}",
            0,
            "ay\n\n\n",
        ),
        (
            "editorconfig overrides global on -> off",
            "hello world   \nsecond line",
            Some(ec_off),
            r#"{"insert_final_newline": true, "trim_trailing_whitespace": true}"#,
            1,
            "hello world   \nsecond liney",
        ),
        (
            "editorconfig overrides global off -> on",
            "second line",
            Some(ec_on),
            "{}",
            0,
            "second liney\n",
        ),
    ];
    for (label, text, ec, settings, row, expected) in cases {
        assert_eq!(
            save_with_settings(text, ec, settings, row),
            expected,
            "{label}"
        );
    }

    // VS Code `files.*` save clean-up settings map onto croft keys.
    let (settings, unmapped, _) = crate::vscode_settings::map_settings(
        serde_json::json!({
            "files.insertFinalNewline": true,
            "files.trimTrailingWhitespace": true,
            "files.trimFinalNewlines": false
        })
        .as_object()
        .unwrap(),
    );
    assert!(unmapped.is_empty(), "{unmapped:?}");
    assert_eq!(settings["insert_final_newline"], serde_json::json!(true));
    assert_eq!(
        settings["trim_trailing_whitespace"],
        serde_json::json!(true)
    );
    assert_eq!(settings["trim_final_newlines"], serde_json::json!(false));
}

/// An app on `app.txt` in a project whose `.editorconfig` trims trailing
/// whitespace, with `  # TODO   ` typed at the end of line 1 (#1455).
fn app_with_trailing_spaces_typed() -> (App, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".editorconfig"),
        "root = true\n[*]\ntrim_trailing_whitespace = true\n",
    )
    .unwrap();
    let mut app = app_with_open_file(tmp.path(), "app.txt", "def f():\n    return 1\n");
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "  # TODO   ");
    (app, tmp)
}

/// #1455, #1657: explicit Cmd+S trims trailing spaces on the caret line,
/// auto-save spares the caret line, and `trim_final_newlines` spares a freshly
/// opened caret line at EOF.
#[test]
fn save_clean_ups_caret_line_behavior_for_explicit_save_auto_save_and_final_newlines() {
    // Explicit save trims the caret line (#1455).
    {
        let (mut app, tmp) = app_with_trailing_spaces_typed();
        app.save();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("app.txt")).unwrap(),
            "def f():  # TODO\n    return 1\n"
        );
        assert!(!app.editor.dirty);
    }

    // Auto-save spares the caret line (#1455).
    {
        let (mut app, tmp) = app_with_trailing_spaces_typed();
        app.auto_save = true;
        age_last_edit(&mut app.editor);
        assert!(app.tick_auto_save());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("app.txt")).unwrap(),
            "def f():  # TODO   \n    return 1\n"
        );
    }

    // `trim_final_newlines` spares the caret line opened with Enter (#1657).
    {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f.txt");
        std::fs::write(&f, "a\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_merged_settings(
            &serde_json::from_str(r#"{"trim_final_newlines": true}"#).unwrap(),
        );
        app.editor.open_pinned(&f).unwrap();
        app.focus_pane(Pane::Editor);
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 1;
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
            .unwrap();
        assert_eq!(app.editor.cursor_row, 1);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "a\n\n");
    }
}

/// #852, #1491: Save All writes every dirty tab via `Ctrl+Alt+S` and the OPEN
/// EDITORS header icon (without collapsing the section), refuses to overwrite
/// external disk changes while saving non-conflicted tabs, rejects non-matching
/// key chords, and formats formatter-pending summaries accurately.
#[test]
fn save_all_writes_dirty_tabs_via_key_and_header_and_skips_conflicts() {
    // Formatter-pending status summaries (#1491).
    for (saved, skipped, formatting, expected) in [
        (1, 0, Some("m.py"), "Formatting m.py before saving it"),
        (
            3,
            0,
            Some("m.py"),
            "Saved 2 editors; formatting m.py before saving it",
        ),
        (2, 0, None, "Saved 2 editors"),
        (1, 0, None, "Saved 1 editor"),
    ] {
        assert_eq!(
            save_all_summary(saved, skipped, formatting, String::new()),
            expected
        );
    }
    assert!(!is_save_all_key(key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT
    )));
    assert!(!is_save_all_key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL
    )));

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "aaa").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;

    // Ctrl+Alt+S saves all dirty tabs; second Save All reports nothing to save.
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.handle_key(key(KeyCode::Char('Y'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.unsaved_count(), 2);
    app.handle_key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(app.unsaved_count(), 0, "{}", app.status);
    assert!(std::fs::read_to_string(&a).unwrap().contains('X'));
    assert!(std::fs::read_to_string(&b).unwrap().contains('Y'));
    assert_eq!(app.status, "Saved 2 editors");
    app.run_command(crate::widgets::command_palette::Command::SaveAll);
    assert_eq!(app.status, "Save All: nothing to save");

    // Clicking the OPEN EDITORS Save All icon writes all tabs without collapsing.
    app.handle_key(key(KeyCode::Char('2'), KeyModifiers::NONE))
        .unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.handle_key(key(KeyCode::Char('1'), KeyModifiers::NONE))
        .unwrap();
    app.explorer_views = Default::default();
    app.explorer_views.toggle(ExplorerView::OpenEditors);
    app.open_editors.collapsed = false;
    app.sidebar_view = SidebarView::Explorer;
    app.show_tree = true;
    let buf = draw_buffer(&mut app, 120, 40);
    let hdr = app.open_editors.last_area;
    assert!(hdr.height > 0, "OPEN EDITORS is on screen");
    let save_all_x = (hdr.x..hdr.x + hdr.width)
        .find(|&x| buf[(x, hdr.y)].symbol() == "\u{eb49}")
        .expect("the OPEN EDITORS header paints a Save All (codicon save-all) action");
    left_click(&mut app, save_all_x, hdr.y);
    assert!(std::fs::read_to_string(&a).unwrap().contains('1'));
    assert!(std::fs::read_to_string(&b).unwrap().contains('2'));
    assert!(
        !app.open_editors.collapsed,
        "the button's click does not also collapse the section"
    );

    // External disk conflict: keeps external content, saves other tab, reports leftover.
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('3'), KeyModifiers::NONE))
        .unwrap();
    std::fs::write(&a, "external change wins\n").unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.handle_key(key(KeyCode::Char('4'), KeyModifiers::NONE))
        .unwrap();
    app.run_command(crate::widgets::command_palette::Command::SaveAll);
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "external change wins\n",
        "Save All must not write over a file changed on disk"
    );
    assert!(std::fs::read_to_string(&b).unwrap().contains('4'));
    assert_eq!(app.unsaved_count(), 1, "the conflicted tab stays dirty");
    assert!(
        app.status.contains("1 editor still unsaved"),
        "the leftover tab is reported: {:?}",
        app.status
    );
}

/// #852: a file dirty in two split groups or mirrored by a symbol tab is counted
/// and reported once by `unsaved_count` and Save All.
#[test]
fn save_all_deduplicates_split_views_and_symbol_tabs() {
    // Two split groups dirtying the same file count as 1 unsaved file.
    {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.txt");
        std::fs::write(&a, "aaa").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.auto_save = false;
        app.auto_save_on_focus_change = false;
        app.editor.open_pinned(&a).unwrap();
        app.focus_pane(Pane::Editor);
        app.split_editor();
        app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
            .unwrap();
        app.focus_editor_group(true);
        app.handle_key(key(KeyCode::Char('Y'), KeyModifiers::NONE))
            .unwrap();
        let dirty_buffers = app
            .editor
            .editors
            .iter()
            .chain(
                app.editor_layout
                    .inactive_groups()
                    .flat_map(|g| g.editors.iter()),
            )
            .filter(|e| e.dirty && e.path.as_deref() == Some(a.as_path()))
            .count();
        assert_eq!(dirty_buffers, 2, "fixture: a.txt is dirty in both splits");
        assert_eq!(app.unsaved_count(), 1, "one file, counted once");
    }

    // A file with a symbol tab writes once and says "Saved 1 editor".
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
        app.auto_save = false;
        app.auto_save_on_focus_change = false;
        app.format_on_save = false;
        app.sync_symbol_views();
        app.editor.cursor_row = 4;
        app.editor.cursor_col = 5;
        app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
            .unwrap();
        app.sync_symbol_views();
        assert!(
            app.editor.editors.iter().all(|e| e.dirty),
            "fixture: both tabs hold the edit"
        );
        app.run_command(crate::widgets::command_palette::Command::SaveAll);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn a() {\n    1\n}\nfn b() {\n    27\n}"
        );
        assert_eq!(app.status, "Saved 1 editor");
    }
}

// ---- Workspace file threshold (#256) & File moves (#610) -------------------

/// #256: `workspace_exceeds`, `project_check_auto_enabled`, and
/// `project_scope_mode` enforce the strict file-count boundary, normalize
/// settings, stop early on large trees, and ignore `node_modules`.
#[test]
fn project_check_auto_scope_threshold_mode_normalization_and_noise_exclusion() {
    for (raw, normalized) in [
        (" Off ", "off"),
        ("ON", "on"),
        ("always", "on"),
        ("never", "off"),
        ("wat", "off"),
        ("", "off"),
        (" Auto ", "auto"),
    ] {
        assert_eq!(App::project_scope_mode(raw), normalized, "mode {raw:?}");
    }

    // Exact boundary (12 files) and mode overrides.
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..12 {
        std::fs::write(tmp.path().join(format!("f{i}.ts")), "export const x = 1;\n").unwrap();
    }
    assert!(!App::workspace_exceeds(tmp.path(), 100));
    assert!(
        !App::workspace_exceeds(tmp.path(), 12),
        "exact limit does not exceed"
    );
    assert!(App::workspace_exceeds(tmp.path(), 11));
    assert!(App::workspace_exceeds(tmp.path(), 5));

    for (label, mode, limit, expected) in [
        ("auto under cap", "auto", 100, true),
        ("auto over cap", "auto", 5, false),
        ("auto over zero cap", "auto", 0, false),
        ("auto under max cap", "auto", usize::MAX, true),
        ("on overrides over-cap", "on", 5, true),
        ("on overrides zero cap", "on", 0, true),
        ("off overrides under-cap", "off", 100, false),
        ("off overrides max cap", "off", usize::MAX, false),
        ("padded off overrides max cap", " Off ", usize::MAX, false),
        (
            "unknown disables auto (over)",
            "definitely-not-a-mode",
            5,
            false,
        ),
        (
            "unknown disables auto (under)",
            "definitely-not-a-mode",
            100,
            false,
        ),
    ] {
        assert_eq!(
            App::project_check_auto_enabled(tmp.path(), mode, limit),
            expected,
            "{label}"
        );
    }

    // Counting stops early on a 500-file tree; node_modules is excluded.
    let deep = tempfile::tempdir().unwrap();
    for d in 0..10 {
        let dir = deep.path().join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..50 {
            std::fs::write(dir.join(format!("f{i}.ts")), "x\n").unwrap();
        }
    }
    assert!(
        App::workspace_exceeds(deep.path(), 3),
        "500 files exceeds 3"
    );

    let clean = tempfile::tempdir().unwrap();
    let heavy = clean.path().join("node_modules").join("pkg");
    std::fs::create_dir_all(&heavy).unwrap();
    for i in 0..200 {
        std::fs::write(heavy.join(format!("m{i}.js")), "x\n").unwrap();
    }
    std::fs::write(clean.path().join("a.ts"), "export const a = 1;\n").unwrap();
    assert!(
        !App::workspace_exceeds(clean.path(), 10),
        "node_modules is not the user's code and must not trip the cap"
    );
}

/// An Explorer rename of `calc.srn` to `sums.srn` whose server answer also
/// renames `total` inside the moved file, which is open in a tab.
fn move_calc_to_sums(app: &App, file: &Path) -> PendingFileMove {
    let root = app.tree.root.clone();
    PendingFileMove {
        sources: Default::default(),
        request_id: 9,
        op: FileMove::Rename {
            parent: root.clone(),
            old: file.to_path_buf(),
            new_name: String::from("sums.srn"),
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: file.to_path_buf(),
            new: root.join("sums.srn"),
            is_dir: false,
        }],
        deadline: std::time::Instant::now(),
        baseline: app.editor.edit_seqs(),
    }
}

/// #610: a file move updates an untouched open buffer with LSP edits, but
/// leaves a buffer edited since the request untouched while still moving the file.
#[test]
fn file_move_applies_server_edits_to_untouched_buffers_and_skips_stale_edits() {
    // Untouched open buffer receives server edits and follows the new path.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_calc_open(&tmp);
        let pending = move_calc_to_sums(&app, &file);
        app.finish_file_move(pending, rename_total_to_sum(&file));
        assert_eq!(
            app.editor.path.as_deref(),
            Some(app.tree.root.join("sums.srn").as_path())
        );
        assert_eq!(app.editor.lines.join("\n"), "sum = 1\nprint(sum)\nsum += 2");
        assert!(
            app.status.contains("references updated in 1 file"),
            "{}",
            app.status
        );
    }

    // Buffer typed into since the request: file moves, stale server edits skipped.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_calc_open(&tmp);
        let pending = move_calc_to_sums(&app, &file);
        type_a_header_line(&mut app);
        app.finish_file_move(pending, rename_total_to_sum(&file));
        assert!(
            app.tree.root.join("sums.srn").exists(),
            "the move still ran"
        );
        assert_eq!(
            app.editor.lines.join("\n"),
            "# header\ntotal = 1\nprint(total)\ntotal += 2"
        );
        assert!(
            app.status.ends_with(
                "; references not updated: sums.srn changed while the server was working"
            ),
            "{}",
            app.status
        );
    }
}

/// #610: a file move applies LSP reference edits to sibling files before
/// renaming, and a pending move proceeds when its deadline expires without a
/// server reply.
#[test]
fn file_move_updates_on_disk_references_and_proceeds_on_server_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("util.py"), "def f(): pass\n").unwrap();
    std::fs::write(root.join("main.py"), "import util\n").unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    let mut app = App::new(root.clone()).unwrap();

    // Server edits applied alongside rename.
    let pending = PendingFileMove {
        sources: Default::default(),
        request_id: 7,
        op: FileMove::Rename {
            parent: root.clone(),
            old: root.join("util.py"),
            new_name: String::from("helpers.py"),
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: root.join("util.py"),
            new: root.join("helpers.py"),
            is_dir: false,
        }],
        deadline: std::time::Instant::now(),
        baseline: Vec::new(),
    };
    let edits = vec![(
        root.join("main.py"),
        vec![crate::widgets::editor::TextSpanEdit {
            start: (0, 7),
            end: (0, 11),
            new_text: String::from("helpers"),
            utf16: false,
        }],
    )];
    app.finish_file_move(pending, edits);
    assert!(root.join("helpers.py").exists(), "the file moved");
    assert!(!root.join("util.py").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("main.py")).unwrap(),
        "import helpers\n",
        "the import followed it"
    );
    assert!(
        app.status.contains("references updated in 1 file"),
        "{}",
        app.status
    );

    // Expired deadline proceeds without blocking on a silent server.
    app.pending_file_move = Some(PendingFileMove {
        sources: Default::default(),
        request_id: u64::MAX,
        op: FileMove::Rename {
            parent: root.clone(),
            old: root.join("a.txt"),
            new_name: String::from("b.txt"),
        },
        renames: Vec::new(),
        deadline: std::time::Instant::now() - std::time::Duration::from_millis(1),
        baseline: Vec::new(),
    });
    assert!(app.tick_file_moves());
    assert!(app.pending_file_move.is_none());
    assert!(
        root.join("b.txt").exists(),
        "a silent server cannot block the move"
    );
}

// ---- `croft view` / `croft edit` IPC (#362, #1606) -------------------------

/// #362: view requests refuse directories (relayed over the socket) and
/// relative paths, and `view_status` reports bind failures with their cause.
#[test]
fn view_request_refuses_directories_and_relative_paths_and_formats_bind_status() {
    assert_eq!(
        crate::app::view_status(None),
        "Ready",
        "a croft whose bind succeeded says nothing about it"
    );
    let said = crate::app::view_status(Some("Permission denied (os error 13)"));
    assert!(said.contains("croft view"), "{said:?}");
    assert!(said.contains("Permission denied (os error 13)"), "{said:?}");

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("subdir");
    std::fs::create_dir(&dir).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Relative paths are refused rather than resolved against croft's cwd.
    match app.apply_view_request(std::path::Path::new("relative.txt")) {
        crate::view_ipc::ViewReply::Err { message } => assert!(
            message.contains("absolute"),
            "the refusal must name the invariant it is enforcing, got {message:?}"
        ),
        other => panic!("a relative path must not be resolved here: {other:?}"),
    }

    // Directories are refused over IPC with a reason the client prints.
    let sock = seat_view_listener(&mut app, tmp.path());
    let client = view_from_a_pane(&sock, &dir);
    drain_until_answered(&mut app, &client);
    match client.join().unwrap() {
        crate::view_ipc::ViewReply::Err { message } => assert!(
            message.contains("is a directory"),
            "the reason must name what went wrong, got {message:?}"
        ),
        other => panic!("a directory must not open as a file: {other:?}"),
    }
}

/// #362: the socket sweep removes dead crofts' sockets, locks, staging dirs,
/// and expired staged stdin pipes while sparing live crofts' files, fresh
/// staged stdin pipes, lookalike staging dirs, and unrelated files.
#[test]
fn the_socket_sweep_cleans_dead_sockets_and_stale_stdin_while_sparing_live_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let dead = {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    };
    // A live peer PID distinct from our own exercises the `kill(pid, 0)` probe.
    let mut peer = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let live = peer.id();

    let dead_sock = tmp.path().join(format!("view-{dead}.sock"));
    let dead_nonce_sock = tmp.path().join(format!("view-{dead}-a1b2c3d4.sock"));
    let live_sock = tmp.path().join(format!("view-{live}-e5f6a7b8.sock"));
    let stranger = tmp.path().join("not-a-view-socket");
    let dead_lock = tmp.path().join(format!("view-{dead}-a1b2c3d4.bind.lock"));
    let live_lock = tmp.path().join(format!("view-{live}-e5f6a7b8.bind.lock"));
    let orphan_lock = tmp.path().join(format!("view-{dead}-99887766.bind.lock"));
    let dead_stage = tmp.path().join(format!(".s{dead}-0"));
    let live_stage = tmp.path().join(format!(".s{live}-0"));
    let stage_lookalike = tmp.path().join(format!(".s{dead}-notanumber"));
    for d in [&dead_stage, &live_stage, &stage_lookalike] {
        std::fs::create_dir(d).unwrap();
        std::fs::write(d.join("s"), b"").unwrap();
    }
    for p in [
        &dead_sock,
        &dead_nonce_sock,
        &live_sock,
        &stranger,
        &dead_lock,
        &live_lock,
        &orphan_lock,
    ] {
        std::fs::write(p, b"").unwrap();
    }

    // Fresh staged stdin survives; staged stdin older than retention window is removed.
    let fresh_stdin = crate::view_ipc::stage_stdin(tmp.path(), b"a,b\n1,2\n", None).unwrap();
    let stale_stdin = crate::view_ipc::stage_stdin(tmp.path(), b"secret", Some("txt")).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60 * 30);
    std::fs::File::options()
        .write(true)
        .open(&stale_stdin)
        .unwrap()
        .set_modified(old)
        .unwrap();

    crate::app::sweep_dead_view_sockets(tmp.path());
    let live_survived = live_sock.exists();
    let live_lock_survived = live_lock.exists();
    let live_stage_survived = live_stage.exists();
    let _ = peer.kill();
    let _ = peer.wait();

    assert!(!dead_sock.exists(), "a dead croft's socket must be cleared");
    assert!(
        !dead_nonce_sock.exists(),
        "nonce-shaped dead socket must be cleared"
    );
    assert!(
        !dead_lock.exists(),
        "the lock beside a dead croft's socket goes with it"
    );
    assert!(
        !orphan_lock.exists(),
        "an orphan bind lock must be swept too"
    );
    assert!(live_survived, "a live croft's socket must survive");
    assert!(live_lock_survived, "a live croft's bind lock must survive");
    assert!(!dead_stage.exists(), "a dead croft's staging dir is swept");
    assert!(
        live_stage_survived,
        "a live croft's staging dir must survive"
    );
    assert!(
        stage_lookalike.exists(),
        "non-numeric staging lookalike must be untouched"
    );
    assert!(stranger.exists(), "unrelated files must be untouched");
    assert!(
        fresh_stdin.exists(),
        "a just-staged pipe must survive: a pane may be showing it"
    );
    assert!(
        !stale_stdin.exists(),
        "a staged pipe older than the retention window must be removed"
    );
}

/// #362: opening a staged stdin pipe claims it with this croft's PID before
/// opening, while an ordinary file outside the staging dir keeps its name even
/// if it looks like a staged filename.
#[test]
fn view_request_claims_staged_stdin_without_renaming_ordinary_files() {
    let tmp = tempfile::tempdir().unwrap();
    let staged = crate::view_ipc::stage_stdin(tmp.path(), b"a,b\n1,2\n", None).unwrap();
    let decoy = tmp.path().join("stdin-1-0.txt");
    std::fs::write(&decoy, b"mine").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Staged pipe is renamed/claimed with this PID.
    let reply = app.apply_view_request(&staged);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok, "the pipe must open");
    assert!(
        !staged.exists(),
        "the staged name must be gone: it is the name the sweep judges by age"
    );
    let open = app.editor.editors[app.editor.active_index()]
        .path
        .clone()
        .expect("a file is open");
    let name = open.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        crate::view_ipc::holder_of_staged(name),
        Some(std::process::id()),
        "the EDITOR must hold the claimed path: {name}"
    );
    assert!(open.exists(), "the claimed file must exist on disk");

    // Ordinary file named like a staged pipe is never renamed.
    let reply = app.apply_view_request(&decoy);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok, "it must still open");
    assert!(decoy.exists(), "a user file must keep its name");
    assert_eq!(
        app.editor.editors[app.editor.active_index()]
            .path
            .as_deref(),
        Some(decoy.as_path()),
        "the editor holds the path the user asked for"
    );
}

/// Probe wire serialization omits `probe` on plain requests and includes it on
/// probes, and `probe_view_path` reports open vs closed tabs.
#[test]
fn view_probe_wire_format_and_open_status_reporting() {
    let json = serde_json::to_string(&crate::view_ipc::ViewRequest::new(std::path::Path::new(
        "/a",
    )))
    .unwrap();
    assert!(!json.contains("probe"), "{json}");
    let probe = serde_json::to_string(&crate::view_ipc::ViewRequest::probe(std::path::Path::new(
        "/a",
    )))
    .unwrap();
    assert!(probe.contains("\"probe\":true"));

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "git-rebase-todo", "pick a b\n");
    let path = app.editor.path.clone().unwrap();
    assert_eq!(
        app.probe_view_path(&path),
        crate::view_ipc::ViewReply::Err {
            message: String::from(crate::view_ipc::PROBE_OPEN)
        }
    );
    app.run_command(crate::widgets::command_palette::Command::CloseEditor);
    assert_eq!(
        app.probe_view_path(&path),
        crate::view_ipc::ViewReply::Err {
            message: String::from(crate::view_ipc::PROBE_CLOSED)
        }
    );
}

/// Serve one `croft edit` request for `path` at `at` through a socket pair.
fn serve_view_request_1606(
    app: &mut App,
    path: &std::path::Path,
    at: Option<(usize, usize)>,
) -> crate::view_ipc::ViewReply {
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut line = serde_json::to_vec(&crate::view_ipc::ViewRequest::at(path, at)).unwrap();
    line.push(b'\n');
    std::io::Write::write_all(&mut client, &line).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    app.answer_view_client(server, deadline).0
}

/// #1606: a view request with a location jumps and scrolls the caret there,
/// clamps out-of-range coordinates to the file's end, and defaults to `(0, 0)`
/// when no location is supplied.
#[test]
fn view_request_at_location_jumps_clamps_and_defaults_to_top() {
    let tmp = tempfile::tempdir().unwrap();
    let big = tmp.path().join("big.txt");
    let text: String = (1..=300).map(|n| format!("line {n}\n")).collect();
    std::fs::write(&big, text).unwrap();
    let small = tmp.path().join("small.txt");
    std::fs::write(&small, "one\ntwo\n").unwrap();
    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "alpha\nbeta\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(
        serve_view_request_1606(&mut app, &big, Some((149, 2))),
        crate::view_ipc::ViewReply::Ok
    );
    assert_eq!(app.editor.path.as_deref(), Some(big.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (149, 2));
    assert!(app.editor.scroll > 0 && app.editor.scroll <= 149);
    assert!(app.focus == Pane::Editor);

    serve_view_request_1606(&mut app, &small, Some((99, 99)));
    let last = app.editor.lines.len() - 1;
    assert_eq!(app.editor.cursor_row, last);
    assert!(app.editor.cursor_col <= app.editor.lines[last].chars().count());

    serve_view_request_1606(&mut app, &other, None);
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
}

/// One drain serves EVERY client waiting, not just the first (#362).
///
/// `drain_view_requests` loops on accept under a shared 20ms deadline
/// precisely so a frame that finds three `croft view` calls queued answers
/// all three. Nothing pinned that: every other fixture hands it exactly one
/// connection, so replacing the loop body's tail with `return changed` after
/// the first client passes the whole suite.
///
/// Both requests are written SYNCHRONOUSLY from this thread before the drain
/// runs, so "both were pending in the same frame" is a property of the
/// fixture rather than of the scheduler.
#[test]
fn one_drain_answers_every_client_already_waiting() {
    use std::io::{BufRead, Write};
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("first.txt");
    let second = tmp.path().join("second.txt");
    std::fs::write(&first, "one").unwrap();
    std::fs::write(&second, "two").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.view_drain_budget =
        crate::test_budget::spawn_budget(crate::test_budget::tests::VIEW_DRAIN_BASE);
    let sock = seat_view_listener(&mut app, tmp.path());

    let mut clients = Vec::new();
    for target in [&first, &second] {
        let mut c = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        c.set_read_timeout(Some(crate::test_budget::spawn_budget(
            crate::test_budget::tests::VIEW_DRAIN_BASE,
        )))
        .unwrap();
        let req = crate::view_ipc::ViewRequest::new(target);
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        c.write_all(line.as_bytes()).unwrap();
        c.flush().unwrap();
        clients.push(c);
    }

    assert!(
        app.drain_view_requests(),
        "one drain, with two complete requests already on the socket"
    );

    for (i, c) in clients.iter().enumerate() {
        let mut reply = String::new();
        std::io::BufReader::new(c)
            .read_line(&mut reply)
            .unwrap_or_else(|e| {
                panic!(
                    "client {i} was never answered ({e}): one drain must serve \
                     every client already waiting, not just the first"
                )
            });
        let reply: crate::view_ipc::ViewReply = serde_json::from_str(reply.trim())
            .unwrap_or_else(|e| panic!("client {i} got no parseable reply: {e}"));
        assert_eq!(
            reply,
            crate::view_ipc::ViewReply::Ok,
            "client {i} must be answered by the SAME drain as client 0"
        );
    }
    let open: Vec<_> = app
        .editor
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(
        open.contains(&first) && open.contains(&second),
        "both files must be open, got {open:?}"
    );
}

/// A slowloris view client that trickles bytes without a newline is cut off by
/// the overall frame-budget deadline rather than re-arming `SO_RCVTIMEO` forever.
#[test]
fn a_client_that_never_sends_a_newline_is_refused_by_the_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sock = seat_view_listener(&mut app, tmp.path());

    let sock2 = sock.clone();
    let served = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dribbling = std::sync::Arc::clone(&served);
    let dribbler = std::thread::spawn(move || {
        let Ok(mut c) = std::os::unix::net::UnixStream::connect(&sock2) else {
            return;
        };
        let _ = std::io::Write::write_all(&mut c, br#"{"path":[47"#);
        let _ = std::io::Write::flush(&mut c);
        while !dribbling.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
            if std::io::Write::write_all(&mut c, b",47").is_err() {
                return;
            }
            let _ = std::io::Write::flush(&mut c);
        }
    });

    let listener = app.view_listener.as_ref().unwrap();
    let stream = accept_when_ready(listener);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(20);
    let (reply, opened) = app.answer_view_client(stream, deadline);
    served.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = dribbler.join();

    assert!(
        !opened,
        "nothing was ever named, so nothing can have opened"
    );
    match reply {
        crate::view_ipc::ViewReply::Err { message } => assert!(
            message.contains("did not arrive within the frame budget"),
            "the DEADLINE must be what refuses this client: {message}"
        ),
        other => panic!("a request with no newline cannot succeed: {other:?}"),
    }
}

/// Production clears `O_NONBLOCK` on an accepted view stream (inherited from
/// the listener on macOS) and still answers a delayed client request.
#[test]
fn a_non_blocking_accepted_stream_is_still_answered() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sock = seat_view_listener(&mut app, tmp.path());
    let target = tmp.path().join("seen.txt");
    std::fs::write(&target, b"hello").unwrap();

    let sock2 = sock.clone();
    let target2 = target.clone();
    let client = std::thread::spawn(move || {
        let mut c = std::os::unix::net::UnixStream::connect(&sock2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let req = crate::view_ipc::ViewRequest::new(&target2);
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        let _ = std::io::Write::write_all(&mut c, line.as_bytes());
        let _ = std::io::Write::flush(&mut c);
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    std::thread::sleep(std::time::Duration::from_millis(30));

    let listener = app.view_listener.as_ref().unwrap();
    let stream = accept_when_ready(listener);
    stream.set_nonblocking(true).unwrap();
    let probe = stream.try_clone().expect("a dup of the accepted stream");

    let deadline = std::time::Instant::now()
        + crate::test_budget::spawn_budget(crate::test_budget::tests::VIEW_SERVER_DEADLINE_BASE);
    let (reply, opened) = app.answer_view_client(stream, deadline);
    let _ = client.join();

    let flags = unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&probe), libc::F_GETFL) };
    assert!(
        flags >= 0,
        "F_GETFL on the dup failed: {}",
        std::io::Error::last_os_error()
    );
    assert_eq!(
        flags & libc::O_NONBLOCK,
        0,
        "production must clear O_NONBLOCK on an accepted stream"
    );
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    assert!(opened, "and the file must actually have been opened");
}

// NOT a test: `a_client_that_never_reads_its_reply` was written for the
// missing write timeout and removed rather than kept green. Measured, the
// drain returned in 13ms because the reply is bounded by MAX_REQUEST_BYTES
// (~16KB of path) while Linux's default unix-socket buffer is an order of
// magnitude larger, so `write_all` never blocks here whatever the timeout is.
// The fix (`set_write_timeout` in `answer_view_client`) is correct on macOS,
// whose buffers are small enough to hit it and which is croft's primary
// platform - but a test that passes identically with and without it is not
// evidence, and keeping one would misrepresent this as covered.

/// Architectural invariant: `App::new` binds the view socket before spawning
/// the startup PTY pane so the pane inherits the socket env var.
#[test]
fn the_view_socket_is_bound_before_the_first_pane_is_spawned() {
    let files = app_source_files();
    let src = files
        .iter()
        .map(|(_, text)| text.as_str())
        .find(|text| text.contains("pub fn new(root: PathBuf)"))
        .expect("App::new must exist for this guard to mean anything");
    let ctor = src.find("pub fn new(root: PathBuf)").unwrap();
    let end = src[ctor..]
        .find("\n    }\n")
        .map(|i| ctor + i)
        .expect("App::new's body must end in its closing brace");
    let body = &src[ctor..end];
    for marker in ["Self::bind_view_socket()", "PtyTerminal::new(&root)"] {
        assert_eq!(
            files
                .iter()
                .map(|(_, text)| text.matches(marker).count())
                .sum::<usize>(),
            1,
            "{marker} must appear exactly once, or this guard measures whichever \
             copy comes first rather than the one that runs"
        );
    }
    let bind = body
        .find("Self::bind_view_socket()")
        .expect("App::new must bind the view socket");
    let pane = body
        .find("PtyTerminal::new(&root)")
        .expect("App::new must spawn the first pane");
    assert!(
        bind < pane,
        "the view socket must be bound BEFORE the first pane is spawned: \
         portable-pty snapshots the environment when a pane's CommandBuilder \
         is built"
    );
}

/// A view request naming a FIFO is refused without opening (which would block
/// the frame loop forever waiting for a writer).
#[test]
fn a_view_request_for_a_fifo_is_refused_rather_than_opened() {
    let tmp = tempfile::tempdir().unwrap();
    let fifo = tmp.path().join("pipe");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(
        unsafe { libc::mkfifo(c.as_ptr(), 0o600) },
        0,
        "precondition: the fixture must actually create a FIFO"
    );
    assert!(fifo.exists(), "and `exists()` must say yes");

    let root = tmp.path().to_path_buf();
    let target = fifo.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut app = App::new(root).unwrap();
        let _ = tx.send(app.apply_view_request(&target));
    });
    let reply = rx
        .recv_timeout(crate::test_budget::spawn_budget(
            crate::test_budget::tests::VIEW_FIFO_RECV_BASE,
        ))
        .expect("opening a FIFO must not block the frame loop forever");
    assert!(
        matches!(reply, crate::view_ipc::ViewReply::Err { .. }),
        "a FIFO is not a regular file and must be refused, got {reply:?}"
    );
}

// ---- Security, protocol & domain regression tests --------------------------

/// The private write must never re-mode something it did not create through
/// a link: `set_permissions` follows symlinks, so a scrollback dir that is a
/// link is refused and its target keeps its mode. A real dir left loose by
/// an older run is tightened, and so is a stale dump file.
#[cfg(unix)]
#[test]
fn write_private_refuses_a_symlinked_dir_and_tightens_a_loose_one() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let loose = tmp.path().join("loose");
    std::fs::create_dir(&loose).unwrap();
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stale = loose.join("old.log");
    std::fs::write(&stale, "old").unwrap();
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_private(&loose, &stale, "new").expect("a real dir is written");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode(&loose),
        0o700,
        "a loose dir from an older run is tightened"
    );
    assert_eq!(mode(&stale), 0o600, "and so is a stale dump file");
    assert_eq!(std::fs::read_to_string(&stale).unwrap(), "new");

    let target = tmp.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let outcome = write_private(&link, &link.join("x.log"), "x");
    assert!(
        outcome.is_err(),
        "a symlinked dir is refused, not written through"
    );
    assert_eq!(mode(&target), 0o755, "the link's target keeps its mode");
    assert!(!target.join("x.log").exists(), "and gains no file");

    // The same for the dump FILE: a link planted where the dump goes must
    // not have its target truncated, overwritten and re-moded.
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
    let planted = loose.join("planted.log");
    std::os::unix::fs::symlink(&outside, &planted).unwrap();
    let outcome = write_private(&loose, &planted, "new");
    assert!(outcome.is_err(), "a symlinked dump file is refused");
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "secret",
        "its target is untouched"
    );
    assert_eq!(mode(&outside), 0o644, "and keeps its mode");
}

/// Lexical containment is not enough: a normal-looking wire key can name a
/// symlink inside the workspace whose target lies outside it, and the
/// owner-side open would follow the link — disclosing (and editing) files
/// beyond the share. Symlinked keys must resolve inside the workspace or be
/// declined; intra-workspace symlinks keep working.
#[test]
fn a_symlinked_wire_file_key_cannot_escape_the_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(tmp.path().join("secret.txt"), "SECRET").unwrap();
    std::fs::write(root.join("inner.txt"), "inner").unwrap();
    std::os::unix::fs::symlink(tmp.path().join("secret.txt"), root.join("leak.txt")).unwrap();
    std::fs::create_dir(tmp.path().join("outside")).unwrap();
    std::fs::write(tmp.path().join("outside").join("deep.txt"), "DEEP").unwrap();
    std::os::unix::fs::symlink(tmp.path().join("outside"), root.join("sub")).unwrap();
    std::os::unix::fs::symlink(root.join("inner.txt"), root.join("alias.txt")).unwrap();
    let mut app = App::new(root.clone()).unwrap();
    assert_eq!(
        app.owner_buffer_text(&root, "leak.txt"),
        None,
        "a symlink to a file outside the workspace must be declined"
    );
    assert_eq!(
        app.owner_buffer_text(&root, "sub/deep.txt"),
        None,
        "a path through a symlinked directory must not escape the workspace"
    );
    assert_eq!(
        app.owner_buffer_text(&root, "alias.txt").as_deref(),
        Some("inner"),
        "a symlink resolving inside the workspace still works"
    );
}

/// Cmd+K Y yields the active file to the navigator (a COMMENT-ONLY turn
/// carrying the numbered buffer). Commentary normally lands as a comment
/// box; here no owner serves the file (the host was seated by hand, no
/// self-appointment), so the words fall back to the Navigator OUTPUT
/// channel rather than being lost.
#[test]
fn cmd_k_y_yields_the_active_file_and_commentary_reaches_output() {
    use std::time::{Duration, Instant};
    if !crate::lsp::manager::is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "a\nb\nc").unwrap();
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

    // Without a host the chord hints instead of panicking.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('y'), KeyModifiers::NONE)));
    assert!(
        app.status.to_lowercase().contains("not active"),
        "got: {}",
        app.status
    );

    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&script).arg(&log).arg("notes");
    app.pair.host =
        Some(crate::pair_host::PairHost::spawn_cmd(&socket, "navigator", None, cmd).unwrap());
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('y'), KeyModifiers::NONE)));
    assert!(
        app.status.to_lowercase().contains("yielded"),
        "got: {}",
        app.status
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sent = std::fs::read_to_string(&log).unwrap_or_default();
        if sent.contains("COMMENT-ONLY") && sent.contains("0|a") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "yield turn never reached claude; log: {sent}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let baseline = crate::output::snapshot("Navigator")
        .unwrap_or_default()
        .len();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_pair();
        let lines = crate::output::snapshot("Navigator").unwrap_or_default();
        if lines
            .iter()
            .skip(baseline)
            .any(|l| l.text.contains("Reviewing."))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "commentary never reached OUTPUT; got {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A post-draw overlay whose rect does not fit the screen is not emitted
/// (#513). The flush block writes with absolute CUP straight to stdout,
/// so an out-of-range origin cannot panic and ratatui cannot repair it --
/// the payload has to be refused before it is written.
#[test]
fn an_overlay_past_the_screen_edge_is_refused_before_it_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    assert!(
        app.overlay_fits_on_screen(0, 0, 80, 24),
        "a payload filling the screen exactly must be allowed"
    );
    assert!(app.overlay_fits_on_screen(10, 5, 20, 10), "well inside");

    assert!(
        !app.overlay_fits_on_screen(70, 0, 20, 5),
        "past the right edge (70+20 > 80)"
    );
    assert!(
        !app.overlay_fits_on_screen(0, 20, 10, 10),
        "past the bottom edge (20+10 > 24)"
    );
    assert!(
        !app.overlay_fits_on_screen(u16::MAX - 1, 0, 4, 4),
        "a wild origin must saturate rather than wrap into range"
    );

    assert!(!app.overlay_fits_on_screen(0, 0, 0, 5), "zero width");
    assert!(!app.overlay_fits_on_screen(0, 0, 5, 0), "zero height");
}

/// Scrubbing history back before a file existed shows a message explaining it
/// did not exist at that commit.
#[test]
fn a_file_that_did_not_exist_yet_says_so() {
    let repo = scrub_repo();
    std::fs::write(repo.path().join("new.txt"), "fresh\n").unwrap();
    let mut app = App::new(repo.path().to_path_buf()).unwrap();
    app.editor.open(&repo.path().join("new.txt")).unwrap();
    app.scrub_history();
    app.handle_scrubber_key(KeyCode::Left);
    let view = app
        .scrub
        .view
        .as_ref()
        .expect("a view even for a missing file");
    assert!(view.lines[0].contains("did not exist"), "{:?}", view.lines);
}

/// #577: a SARIF finding whose file is missing prompts to Locate it, refuses
/// mismatched filenames, learns the prefix mapping, and remembers it in later
/// sessions.
#[test]
fn a_missing_file_asks_to_locate_it_and_the_mapping_is_learned_and_kept() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::create_dir_all(tmp.path().join("lib")).unwrap();
        std::fs::write(tmp.path().join("src/a.rs"), "a1\na2\n").unwrap();
        std::fs::write(tmp.path().join("lib/b.rs"), "b1\nb2\nb3\n").unwrap();
        let log = tmp.path().join("ci.sarif");
        std::fs::write(
            &log,
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"ci"}},"results":[
                {"message":{"text":"in a"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"file:///home/runner/work/app/src/a.rs"},"region":{"startLine":2}}}]},
                {"message":{"text":"in b"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"file:///home/runner/work/app/lib/b.rs"},"region":{"startLine":3}}}]}
            ]}]}"#,
        )
        .unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_preview(&log).unwrap();
        app.handle_sarif_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(
                app.input_prompt.as_ref().map(|p| &p.purpose),
                Some(crate::widgets::input_prompt::InputPurpose::SarifLocate { .. })
            ),
            "a Locate prompt: {}",
            app.status
        );
        assert_eq!(
            app.editor
                .sarif
                .as_ref()
                .unwrap()
                .selected_entry()
                .map(|e| e.message.clone())
                .as_deref(),
            Some("in b")
        );
        app.submit_sarif_locate(&tmp.path().join("src/a.rs").display().to_string());
        assert!(app.status.contains("names must match"), "{}", app.status);
        app.submit_sarif_locate(&tmp.path().join("lib/b.rs").display().to_string());
        assert_eq!(
            app.editor.path.as_deref(),
            Some(tmp.path().join("lib/b.rs").as_path())
        );
        assert_eq!(app.editor.cursor_row, 2);

        let mut again = App::new(tmp.path().to_path_buf()).unwrap();
        again.editor.open_preview(&log).unwrap();
        let rows = again.editor.sarif.as_ref().unwrap().rows();
        let a_row = rows
            .iter()
            .position(|r| match r {
                crate::sarif::view::Row::Item { entry } => {
                    again.editor.sarif.as_ref().unwrap().entries[*entry].message == "in a"
                }
                _ => false,
            })
            .unwrap();
        again.editor.sarif.as_mut().unwrap().selected = a_row;
        again.handle_sarif_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            again.editor.path.as_deref(),
            Some(tmp.path().join("src/a.rs").as_path()),
            "resolved through the saved prefix: {}",
            again.status
        );
        assert_eq!(again.editor.cursor_row, 1);
    });
}

/// #365: a viewed-state read that began while a write was in flight may
/// have seen GitHub before the write landed. Its answer must not undo the
/// mark, even after the write finished and a refresh replaced the view.
#[test]
fn a_read_that_began_before_a_write_settled_does_not_undo_it() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let (gh, _log) = viewed_sync_gh(tmp.path(), "  *FileAsViewed*) echo '{}' ;;");
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.review.gh = gh.display().to_string();
        let pr = || {
            crate::pr_review::parse_pr(
                r#"{"number": 42, "url": "https://github.com/x/y/pull/42", "files": [{"path": "a.rs"}]}"#,
            )
            .unwrap()
        };
        app.open_pr_review(pr(), String::from("x/y#42"));
        app.editor.pr_review.as_mut().unwrap().github_id = Some(String::from("PR_kw42"));
        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        app.poll_pr_viewed();
        assert!(app.review.pr_viewed_write.is_some(), "in flight");
        app.open_pr_review(pr(), String::from("x/y#42"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.review.pr_viewed_fetch = Some((String::from("x/y#42"), app.review.pr_viewed_seq, rx));
        settle_viewed_writes(&mut app);
        assert!(app.review.pr_viewed_queue.is_empty() && app.review.pr_viewed_write.is_none());
        let mut states = std::collections::BTreeMap::new();
        states.insert(
            String::from("a.rs"),
            crate::pr_review::ViewedState::Unviewed,
        );
        tx.send(Ok((String::from("PR_kw42"), states))).unwrap();
        app.poll_pr_viewed();
        let view = app.editor.pr_review.as_ref().unwrap();
        assert!(view.viewed.contains("a.rs"), "the stale answer is ignored");
        assert!(
            crate::pr_review::ViewedStore::load(&App::pr_viewed_path())
                .viewed("x/y#42")
                .contains("a.rs"),
            "and does not reach the local store"
        );
        let (tx, rx) = std::sync::mpsc::channel();
        app.review.pr_viewed_fetch = Some((String::from("x/y#42"), app.review.pr_viewed_seq, rx));
        let mut states = std::collections::BTreeMap::new();
        states.insert(
            String::from("a.rs"),
            crate::pr_review::ViewedState::Unviewed,
        );
        tx.send(Ok((String::from("PR_kw42"), states))).unwrap();
        app.poll_pr_viewed();
        assert!(
            !app.editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("a.rs")
        );
    });
}

/// #1088 review fix: running Save with Encoding while an earlier save is
/// waiting on an LSP or Prettier format reply cancels the matching format
/// request and deferred save before converting, so no late reply or deadline
/// rewrites the converted file.
#[test]
fn save_with_encoding_cancels_pending_format_on_save_without_rewriting_file() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    std::fs::write(&f, "caf\u{00e9}\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    let tab_id = app.editor.tab_id;

    // Arm a deferred format-on-save with an in-flight LSP request id and a
    // Prettier job holding the exact pre-conversion text.
    app.arm_deferred_save_for(f.clone(), Some(tab_id), false);
    app.format_request_id = Some(42);
    app.format_request_seq = Some(app.editor.edit_seq);
    app.format_request_buffer = Some(tab_id);
    app.format_request_held_path = Some(f.clone());
    app.prettier_job = Some(crate::prettier::Job::spawn(
        tmp.path().join("fake-prettier"),
        f.clone(),
        app.editor.document_text(),
    ));
    app.prettier_job_buffer = Some(tab_id);

    app.save_with_encoding(encoding_rs::WINDOWS_1252);

    assert_eq!(std::fs::read(&f).unwrap(), b"caf\xe9\n");
    assert!(app.save_after_format.is_none());
    assert!(app.format_request_id.is_none());
    assert!(app.prettier_job.is_none());
    assert!(app.format_save_deadline.is_none());
    assert!(!app.drain_prettier_format());
    assert!(!app.drain_lsp_format_at(std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT * 2));
    assert_eq!(std::fs::read(&f).unwrap(), b"caf\xe9\n");
    assert_eq!(app.editor.lines[0], "caf\u{00e9}");
}

fn settle_path_completion(app: &mut App) {
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "path completion", || {
        app.poll_file_finder_paths();
        !app.file_finder
            .as_ref()
            .is_some_and(|finder| finder.path_pending())
    });
}

#[test]
fn path_completion_chords_preserve_editor_focus_and_escape_drops_early_enter() {
    use crate::widgets::file_finder::FileFinderMode;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    for (modifiers, mode) in [
        (KeyModifiers::SUPER, FileFinderMode::OpenFile),
        (
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            FileFinderMode::OpenFolder,
        ),
    ] {
        assert!(app.handle_cmd_k_chord(key(KeyCode::Char('o'), modifiers)));
        let picker = app.file_finder.as_mut().unwrap();
        assert_eq!(picker.mode, mode);
        picker.set_query("./");
        app.open_file_finder_selection();
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.poll_file_finder_paths());
        assert!(app.file_finder.is_none() && app.workspace_load.is_none());
        assert!(app.focus == Pane::Editor);
    }
}

/// #1498: Quick Open resolves absolute and relative paths outside the
/// workspace, honours `:line` hints, and drills into directories on Enter.
#[test]
fn quick_open_opens_external_file_with_line_hint_and_drills_into_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside_dir = tmp.path().join("md1");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(ws.join("a.py"), "x = 1\n").unwrap();
    let outside_file = outside_dir.join("n.md");
    std::fs::write(&outside_file, "one\ntwo\nthree\nfour\n").unwrap();

    let mut app = App::new(ws.clone()).unwrap();
    app.open_file_finder();
    let query = format!("{}:3", outside_file.display());
    for c in query.chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    settle_path_completion(&mut app);

    assert!(app.file_finder.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(outside_file.as_path()));
    assert_eq!(app.editor.cursor_row, 2, "0-based row for :3");

    // Enter on a directory drills into it rather than failing to open a dir.
    app.open_file_finder();
    for c in outside_dir.display().to_string().chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    settle_path_completion(&mut app);
    let finder = app
        .file_finder
        .as_ref()
        .expect("drilling into a directory keeps Quick Open open");
    assert!(finder.query.ends_with('/'), "query={}", finder.query);
    assert!(
        finder
            .visible_results()
            .iter()
            .any(|r| r.entry.path == outside_file)
    );
}

/// #1498: File: Open File… opens external files and File: Open Folder…
/// re-roots the workspace to an external folder.
#[test]
fn open_file_and_open_folder_commands_work_outside_workspace() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let ws = base.join("ws");
    let other = base.join("other");
    let at_dir = other.join("@scope");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&at_dir).unwrap();
    let ext_file = other.join("notes.txt");
    std::fs::write(&ext_file, "outside\n").unwrap();

    let mut app = App::new(ws.clone()).unwrap();
    app.run_command(Command::OpenFile);
    assert!(app.file_finder.is_some());
    for c in ext_file.display().to_string().chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    settle_path_completion(&mut app);
    assert!(app.file_finder.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(ext_file.as_path()));

    // File: Open Folder… re-roots the workspace; leading `@` in a directory
    // name must not hijack the picker into Go to Symbol.
    app.run_command(Command::OpenFolder);
    for c in "@scope".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert!(
        app.go_to_symbol.is_none() && app.file_finder.is_some(),
        "OpenFolder mode must not switch to Go to Symbol on @"
    );
    app.file_finder
        .as_mut()
        .unwrap()
        .set_query(&other.display().to_string());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    settle_path_completion(&mut app);
    assert!(app.file_finder.is_none());
    app.settle_workspace_load();
    assert_eq!(app.workspace_root(), other.as_path());
}

/// #1498: a folder opened through a link opens under its real name, so the
/// folders saved with it come back and Open Recent keeps that name.
#[cfg(unix)]
#[test]
fn open_folder_through_a_link_restores_the_real_folders_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let [ws, real, extra] = ["ws", "real", "extra"].map(|name| {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    });
    let alias = base.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    let mut app = App::new(ws).unwrap();
    app.workspace_folders_path = base.join("workspace_folders.json");
    crate::workspace::save_folders_for_root(
        &app.workspace_folders_path,
        &real.display().to_string(),
        vec![extra.clone()],
    )
    .unwrap();
    app.run_command(crate::widgets::command_palette::Command::OpenFolder);
    app.file_finder
        .as_mut()
        .unwrap()
        .set_query(&alias.display().to_string());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    settle_path_completion(&mut app);
    app.settle_workspace_load();

    assert_eq!(app.workspace_root(), real.as_path());
    assert!(app.roots.iter().any(|root| root == extra), "{}", app.status);
    assert_eq!(app.recent.folders.first(), Some(&real));
}

/// #1498: File: Open Recent… persists recent folders and files across
/// instances, re-roots or opens selections, and Ctrl+R respects Explorer
/// rename and Vim redo.
#[test]
fn open_recent_persists_across_launches_and_ctrl_r_respects_clashes() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg");
    let ws1 = tmp.path().join("ws1");
    let ws2 = tmp.path().join("ws2");
    std::fs::create_dir_all(&ws1).unwrap();
    std::fs::create_dir_all(&ws2).unwrap();
    let f1 = ws1.join("first.rs");
    std::fs::write(&f1, "fn first() {}\n").unwrap();

    // First instance records ws1, opens f1, switches to ws2.
    let mut app1 = App::new(ws1.clone()).unwrap();
    app1.config_dir = cfg.clone();
    // Simulate startup with the isolated persistence directory now in place.
    app1.recent = crate::recent::RecentList::default();
    app1.record_recent_folder(&ws1);
    app1.editor.open_pinned(&f1).unwrap();
    app1.sync_open_file_poll_mtime();
    app1.change_workspace_root(ws2.clone());
    app1.settle_workspace_load();
    app1.recent_saver
        .finish(std::time::Duration::from_secs(20))
        .unwrap();
    assert!(cfg.join("recent.json").is_file());

    // Second instance loads recent.json and sees ws2, ws1, and f1.
    let mut app2 = App::new(ws2.clone()).unwrap();
    app2.config_dir = cfg.clone();
    app2.focus_pane(Pane::Editor);
    // Ctrl+R in non-vim Editor opens Open Recent.
    app2.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .unwrap();
    let picker = app2
        .list_picker
        .as_ref()
        .expect("Ctrl+R opens Open Recent from Editor");
    assert_eq!(picker.purpose, ListPurpose::OpenRecent);
    let labels: Vec<String> = picker.rows.iter().map(|r| r.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l.contains("ws1")),
        "expected ws1 in {labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("first.rs")),
        "expected first.rs in {labels:?}"
    );

    // Selecting ws1 switches the workspace root back to ws1.
    let ws1_idx = picker
        .rows
        .iter()
        .position(|r| r.label.starts_with("Folder") && r.label.contains("ws1"))
        .unwrap();
    app2.list_picker.as_mut().unwrap().selected = ws1_idx;
    app2.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app2.settle_workspace_load();
    assert_eq!(app2.workspace_root(), ws1.as_path());

    // Selecting first.rs from Open Recent opens it in the editor.
    app2.run_command(Command::OpenRecent);
    let f1_idx = app2
        .list_picker
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .position(|r| r.label.starts_with("File") && r.label.contains("first.rs"))
        .unwrap();
    app2.list_picker.as_mut().unwrap().selected = f1_idx;
    app2.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app2.editor.path.as_deref(), Some(f1.as_path()));

    // Ctrl+R in Explorer still opens Rename, NOT Open Recent.
    app2.set_sidebar_view(SidebarView::Explorer);
    app2.focus_pane(Pane::Tree);
    app2.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app2.list_picker.is_none());
    assert!(app2.prompt.is_some(), "Explorer Ctrl+R must stay Rename");
    app2.prompt = None;

    // Ctrl+R in Vim Normal mode still belongs to Vim Redo, NOT Open Recent.
    app2.vim.enabled = true;
    app2.focus_pane(Pane::Editor);
    app2.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        app2.list_picker.is_none(),
        "Vim Normal mode Ctrl+R must not open Open Recent"
    );
}

/// #3309: a Save As error is shown whole however long the path is.
#[test]
fn a_save_as_error_is_shown_whole_for_a_long_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_plan_whose_folder_was_removed(tmp.path());
    let name = format!("{}.txt", "long-name-".repeat(12));
    let target = tmp.path().join(&name);
    std::fs::write(&target, "kept").unwrap();
    save_as(&mut app, target.to_str().unwrap());
    let screen = draw_screen(&mut app, 80, 30);
    assert!(screen.contains("a file already exists at"), "{screen}");
    assert!(screen.contains("-name-.txt"), "to the end: {screen}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");

    std::fs::create_dir(tmp.path().join("dir")).unwrap();
    app.prompt = None;
    save_as(&mut app, "dir");
    let error = app.prompt.as_ref().and_then(|p| p.error.clone()).unwrap();
    assert_eq!(error, "a folder already exists at dir");
}

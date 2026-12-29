use crate::idle_wait::SendToUi;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};

use crate::file_index::{has_noise_path_run, is_noise_dir, is_noise_path_under_root};
use crate::widgets::editor::EditorTabs;
use crate::widgets::file_tree::{FileTree, affected_dir_for_event};

const FS_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Fallback stat-poll interval once the OS kernel watcher (`inotify` /
/// `FSEvents`) is installed and delivering events via `SendToUi`.
const FS_WATCHED_POLL_INTERVAL: Duration = Duration::from_secs(2);

const FS_WATCH_PROTECTED_NAMES: &[&str] = &["Library", ".Trash"];

/// Max directories the macOS watch-target walk may visit before it stops and
/// leaves the remainder to the adaptive poll. Bounds the startup/rebind scan on
/// a parent-of-repos root (~/Documents measured at ~140k dirs / 7.6s) to a
/// fraction of a second, while comfortably covering any normal single repo in
/// full. See `collect_macos_watch_targets`.
///
/// macOS-only, like its one use site: on Linux the inotify backend needs no
/// such walk, and an unconditional const is a `dead_code` error there under
/// `-D warnings`.
#[cfg(target_os = "macos")]
const WATCH_WALK_DIR_BUDGET: usize = 8_192;

type FsWatcherInit = (
    notify_debouncer_full::Debouncer<
        notify::RecommendedWatcher,
        notify_debouncer_full::RecommendedCache,
    >,
    Receiver<notify_debouncer_full::DebounceEventResult>,
);

#[derive(Default)]
pub struct FsPoll {
    pub open_file_changed: bool,
    pub editorconfig_changed: bool,
    pub dirs_changed: bool,
    pub finder_relevant: bool,
    /// A dependency manifest or lockfile registered with
    /// [`FsWatch::watch_manifests`] was written, created or removed (#1074).
    pub manifest_changed: bool,
}

#[derive(Default)]
pub struct FsDrain {
    pub got_any: bool,
    pub touched_open_file: bool,
    pub dirs_changed: bool,
    pub finder_relevant: bool,
    /// Workspace FILES whose content an event mutated, for the agent lane
    /// ledger (#345). Directories and pure metadata events are excluded:
    /// the ledger asks "what content changed", and a chmod is not a change
    /// a reviewer needs to see.
    pub changed_files: BTreeSet<PathBuf>,
    /// The `changed_files` that were created, which the language servers
    /// hear about as created rather than changed (#908).
    pub created_files: BTreeSet<PathBuf>,
    /// The `changed_files` a rename put in place (#908): an atomic save
    /// renames a temporary file over the one it replaces, so these are
    /// created or changed by whether the file was there before.
    pub moved_in: BTreeSet<PathBuf>,
    /// Paths a removal or a rename took away (#908). The watcher reports a
    /// directory moved or removed as the directory alone, so the files it
    /// held are found in what the workspace had before.
    pub vanished: BTreeSet<PathBuf>,
    /// The watcher reported a RESCAN: it overflowed its queue and events
    /// were dropped, so `changed_files` is a lower bound rather than the
    /// whole story (#345). A ledger that quietly showed a short list would
    /// be telling the reviewer they had seen everything, which is the one
    /// thing it must never do.
    pub rescan_dropped_events: bool,
}

/// Background fallback stat-poller active once the kernel watcher is installed
/// (`#[cfg(not(test))]`). Runs the 2-second fallback `stat()` checks off the UI
/// thread and wakes the UI via [`crate::idle_wait::notify`] only when a stamp
/// actually changes. Git metadata and the target list have separate deadlines.
struct BgPollState {
    open_files: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    editorconfigs: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    manifests: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    dirs: BTreeMap<PathBuf, Option<SystemTime>>,
    stop: bool,
}

struct BgPoll {
    state: std::sync::Arc<(std::sync::Mutex<BgPollState>, std::sync::Condvar)>,
    dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BgPoll {
    fn spawn(
        open_files: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        editorconfigs: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        manifests: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        dirs: BTreeMap<PathBuf, Option<SystemTime>>,
    ) -> Option<Self> {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(BgPollState {
                open_files,
                editorconfigs,
                manifests,
                dirs,
                stop: false,
            }),
            std::sync::Condvar::new(),
        ));
        let dirty = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state_bg = std::sync::Arc::clone(&state);
        let dirty_bg = std::sync::Arc::clone(&dirty);
        std::thread::Builder::new()
            .name(String::from("croft-fs-fallback"))
            .spawn(move || {
                loop {
                    let (open_files, editorconfigs, manifests, dirs) = {
                        let g = state_bg.0.lock().unwrap_or_else(|e| e.into_inner());
                        if g.stop {
                            return;
                        }
                        let (guard, _) = state_bg
                            .1
                            .wait_timeout(g, FS_WATCHED_POLL_INTERVAL)
                            .unwrap_or_else(|e| e.into_inner());
                        if guard.stop {
                            return;
                        }
                        (
                            guard.open_files.clone(),
                            guard.editorconfigs.clone(),
                            guard.manifests.clone(),
                            guard.dirs.clone(),
                        )
                    };
                    if dirty_bg.load(std::sync::atomic::Ordering::Acquire) {
                        continue;
                    }
                    let open_moved = open_files
                        .iter()
                        .any(|(p, old)| FsWatch::file_stamp(p) != *old);
                    let ec_moved = !open_moved
                        && editorconfigs
                            .iter()
                            .any(|(p, old)| FsWatch::file_stamp(p) != *old);
                    let manifest_moved = !open_moved
                        && !ec_moved
                        && manifests
                            .iter()
                            .any(|(p, old)| FsWatch::file_stamp(p) != *old);
                    let dir_moved = !open_moved
                        && !ec_moved
                        && !manifest_moved
                        && dirs.iter().any(|(p, old)| FsWatch::dir_modified(p) != *old);
                    if open_moved || ec_moved || manifest_moved || dir_moved {
                        dirty_bg.store(true, std::sync::atomic::Ordering::Release);
                        crate::idle_wait::notify();
                    }
                }
            })
            .ok()?;
        Some(Self { state, dirty })
    }

    fn sync(
        &self,
        open_files: &BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        editorconfigs: &BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        manifests: &BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
        dirs: &BTreeMap<PathBuf, Option<SystemTime>>,
    ) {
        if let Ok(mut g) = self.state.0.lock() {
            g.open_files = open_files.clone();
            g.editorconfigs = editorconfigs.clone();
            g.manifests = manifests.clone();
            g.dirs = dirs.clone();
        }
    }

    fn is_dirty(&self) -> bool {
        self.dirty.load(std::sync::atomic::Ordering::Acquire)
    }

    fn clear_dirty(&self) {
        self.dirty
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for BgPoll {
    fn drop(&mut self) {
        if let Ok(mut g) = self.state.0.lock() {
            g.stop = true;
            self.state.1.notify_one();
        }
    }
}

pub struct FsWatch {
    _watcher: Option<
        notify_debouncer_full::Debouncer<
            notify::RecommendedWatcher,
            notify_debouncer_full::RecommendedCache,
        >,
    >,
    rx: Option<Receiver<notify_debouncer_full::DebounceEventResult>>,
    init_rx: Option<Receiver<FsWatcherInit>>,
    /// True for secondary workspace roots that only consume OS watcher events
    /// and never run the fallback stat poller.
    event_only: bool,
    /// Off-thread fallback stat poller active once `_watcher` is installed in
    /// non-test builds, eliminating UI-thread periodic wakeups and stat calls.
    bg_poll: Option<BgPoll>,
    poll_last_check: Instant,
    poll_interval: Duration,
    poll_dir_mtimes: BTreeMap<PathBuf, Option<SystemTime>>,
    /// Per-file stamps for EVERY open tab, not just the focused one. A file
    /// sitting directly in a boundary dir gets no watch at all (that is the
    /// iron law that keeps the FSEvents storm dead) and an in-place write does
    /// not move its parent dir's mtime, so this stat is the only thing that can
    /// see it change. Bounded by the number of open tabs, once per poll tick.
    poll_open_files: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    /// Per-path stamps for ancestor `.editorconfig` files (#992), kept separate
    /// from `poll_open_files` so ordinary file reloads never wipe pending
    /// config changes and startup defers statting them until after first frame.
    poll_editorconfigs: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    /// Stamps of the workspace root's dependency manifests and lockfiles
    /// (#1074), missing ones included so a new one is seen. They sit directly
    /// in the root, which is a boundary dir on macOS (no watch at all), and an
    /// in-place write does not move the root's mtime, so like
    /// `poll_open_files` this stat is the only thing that sees them change
    /// there. Empty until the Dependencies view registers them.
    poll_manifests: BTreeMap<PathBuf, Option<(SystemTime, u64)>>,
    /// The root this instance watches. Multi-root workspaces (#147) run
    /// one `FsWatch` per workspace root, and `drain` must attribute each
    /// event against ITS root — attributing against the shared tree's
    /// primary root silently dropped every event from a secondary root.
    watch_root: PathBuf,
    /// `watch_root` resolved through symlinks, computed once per bind.
    /// `drain_fs_events` compares every event path against the root, and
    /// resolving it inline made `canonicalize` — one `readlink` per path
    /// component, each failing `EINVAL` on a real directory — the largest
    /// single CPU consumer in the process when the root was a home dir.
    canon_watch_root: PathBuf,
}

/// Resolve `root` through symlinks, falling back to the path as given when
/// it cannot be resolved (it may not exist yet). Called once per bind, never
/// per event.
fn canon_of(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

impl FsWatch {
    pub fn spawn(root: &Path, tree: &FileTree) -> Self {
        Self::spawn_sharing(root, tree, 1)
    }

    /// [`spawn`] with the per-OS watch caps divided by `shares` — the
    /// number of workspace roots (#147). The caps exist to bound kernel
    /// watch descriptors and stream setup per PROCESS, so N concurrent
    /// instances must split one budget rather than multiply it.
    pub fn spawn_sharing(root: &Path, tree: &FileTree, shares: usize) -> Self {
        Self {
            _watcher: None,
            rx: None,
            init_rx: Some(Self::start_watcher_thread(root, shares)),
            event_only: false,
            bg_poll: None,
            poll_last_check: Instant::now(),
            poll_interval: FS_POLL_INTERVAL,
            poll_dir_mtimes: Self::snapshot_expanded_dir_mtimes(tree),
            poll_open_files: BTreeMap::new(),
            poll_editorconfigs: BTreeMap::new(),
            poll_manifests: BTreeMap::new(),
            watch_root: root.to_path_buf(),
            canon_watch_root: canon_of(root),
        }
    }

    /// A SECONDARY root's watcher (#147): events only. The PRIMARY
    /// instance owns the adaptive poll for the whole tree — its dir-mtime
    /// snapshot walks every root's expanded rows, covering secondary
    /// roots wherever their events fall past the caps — so an extra
    /// instance snapshotting the tree again would only duplicate stat
    /// work if its `poll` were ever called (#148 review).
    pub fn spawn_event_only(root: &Path, shares: usize) -> Self {
        Self {
            _watcher: None,
            rx: None,
            init_rx: Some(Self::start_watcher_thread(root, shares)),
            event_only: true,
            bg_poll: None,
            poll_last_check: Instant::now(),
            poll_interval: FS_POLL_INTERVAL,
            poll_dir_mtimes: BTreeMap::new(),
            poll_open_files: BTreeMap::new(),
            poll_editorconfigs: BTreeMap::new(),
            poll_manifests: BTreeMap::new(),
            watch_root: root.to_path_buf(),
            // Secondary roots are canonicalized by the workspace loader.
            canon_watch_root: root.to_path_buf(),
        }
    }

    /// Install the stamp taken *before* the directory listing. A change
    /// during the read must be visible to the next fallback poll (#3121).
    pub(super) fn seed_folder(
        &mut self,
        listing: &crate::widgets::file_tree::RootListing,
        primary: bool,
    ) {
        if primary {
            self.canon_watch_root = listing.canonical.clone();
            self.poll_dir_mtimes.clear();
        }
        self.poll_dir_mtimes
            .insert(listing.path.clone(), listing.modified);
    }

    /// Adopt baselines prepared with a restored Explorer. A root the user
    /// left collapsed no longer contributes a poll target.
    pub(super) fn seed_restored_folders(
        &mut self,
        tree: &FileTree,
        stamps: BTreeMap<PathBuf, Option<SystemTime>>,
    ) {
        self.poll_dir_mtimes.extend(stamps);
        self.retain_expanded_dirs(tree);
        self.sync_bg_poll_targets();
    }

    /// Restart native watches without re-statting the newly opened folder.
    /// Retain the baseline for expanded directories that stayed open.
    pub fn rebind_sharing(&mut self, root: &Path, tree: &FileTree, shares: usize) {
        offload_drop(self._watcher.take());
        self.bg_poll = None;
        self.rx = None;
        self.init_rx = Some(Self::start_watcher_thread(root, shares));
        self.retain_expanded_dirs(tree);
        self.watch_root = root.to_path_buf();
    }

    fn retain_expanded_dirs(&mut self, tree: &FileTree) {
        let current: BTreeSet<_> = Self::expanded_dirs(tree).collect();
        self.poll_dir_mtimes
            .retain(|path, _| current.contains(path.as_path()));
    }

    pub fn disable(&mut self) {
        offload_drop(self._watcher.take());
        self.bg_poll = None;
        self.rx = None;
        self.init_rx = None;
    }

    fn sync_bg_poll_targets(&self) {
        if let Some(bg) = self.bg_poll.as_ref() {
            bg.sync(
                &self.poll_open_files,
                &self.poll_editorconfigs,
                &self.poll_manifests,
                &self.poll_dir_mtimes,
            );
        }
    }

    #[cfg(test)]
    pub fn watcher_installed(&self) -> bool {
        self._watcher.is_some()
    }

    pub fn try_install_watcher(&mut self) -> bool {
        let Some(rx) = self.init_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok((w, evrx)) => {
                self._watcher = Some(w);
                self.rx = Some(evrx);
                self.init_rx = None;
                if !cfg!(test) {
                    self.poll_interval = self.poll_interval.max(FS_WATCHED_POLL_INTERVAL);
                    if !self.event_only && self.bg_poll.is_none() {
                        self.bg_poll = BgPoll::spawn(
                            self.poll_open_files.clone(),
                            self.poll_editorconfigs.clone(),
                            self.poll_manifests.clone(),
                            self.poll_dir_mtimes.clone(),
                        );
                    }
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.init_rx = None;
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
        }
    }

    pub fn sync_open_file_mtime(&mut self, open_paths: &[PathBuf]) {
        self.poll_open_files = Self::stamp_all(open_paths);
        self.sync_bg_poll_targets();
    }

    /// Baseline any newly-relevant ancestor `.editorconfig` paths and prune
    /// closed ones WITHOUT overwriting existing stamps, so ordinary file
    /// reloads never hide a pending `.editorconfig` edit (#992).
    pub fn ensure_editorconfig_baseline(&mut self, paths: &[PathBuf]) {
        let wanted: std::collections::BTreeSet<&PathBuf> = paths.iter().collect();
        self.poll_editorconfigs.retain(|p, _| wanted.contains(p));
        for p in paths {
            self.poll_editorconfigs
                .entry(p.clone())
                .or_insert_with(|| Self::file_stamp(p));
        }
        self.sync_bg_poll_targets();
    }

    /// Rebaseline all watched ancestor `.editorconfig` paths after open tabs
    /// have already refreshed their `.editorconfig` rules (#992).
    pub fn sync_editorconfig_mtimes(&mut self, paths: &[PathBuf]) {
        self.poll_editorconfigs = Self::stamp_all(paths);
        self.sync_bg_poll_targets();
    }

    #[cfg(test)]
    pub(super) fn editorconfig_baseline_is_empty(&self) -> bool {
        self.poll_editorconfigs.is_empty()
    }

    /// Rebaseline only the open paths just reloaded in-app (such as Search
    /// Replace All, #1052), leaving every other open file's poll stamp
    /// untouched so unrelated external edits are never hidden.
    pub fn sync_reloaded_file_mtimes(&mut self, reloaded: &[PathBuf]) {
        for p in reloaded {
            self.poll_open_files.insert(p.clone(), Self::file_stamp(p));
        }
        self.sync_bg_poll_targets();
    }

    /// Stamp `paths` (the workspace root's dependency manifests) as they are
    /// now, so the poll reports any later write, creation or removal of one
    /// in [`FsPoll::manifest_changed`] (#1074). Called each time the
    /// Dependencies view looks them up, so a change the lookup already read
    /// is not reported again.
    pub fn watch_manifests(&mut self, paths: &[PathBuf]) {
        self.poll_manifests = Self::stamp_all(paths);
        self.sync_bg_poll_targets();
    }

    /// Restamp the registered manifests; true when any stamp moved.
    fn poll_manifest_change(&mut self) -> bool {
        let mut changed = false;
        for (path, stamp) in &mut self.poll_manifests {
            let now = Self::file_stamp(path);
            if *stamp != now {
                *stamp = now;
                changed = true;
            }
        }
        changed
    }

    fn stamp_all(paths: &[PathBuf]) -> BTreeMap<PathBuf, Option<(SystemTime, u64)>> {
        paths
            .iter()
            .map(|p| (p.clone(), Self::file_stamp(p)))
            .collect()
    }

    /// True when `path` is noise measured against THIS instance's root.
    ///
    /// Event paths are absolute, and the root's own ancestors are not part of
    /// the workspace, so classifying one whole made every event in a
    /// workspace under `~/build/` (or inside `~/go/pkg/mod/`) read as noise:
    /// `changed_files` never filled and `finder_relevant` never went true.
    /// The watch-target walk already measures relative to the root (the
    /// `is_skippable` closure on Linux, `is_skippable_path` on macOS); this
    /// is that same rule applied to the events the walk delivers.
    ///
    /// Both roots are tried because they can disagree: a watcher installed on
    /// a symlinked root reports CANONICAL paths while `watch_root` holds the
    /// path as the user gave it.
    ///
    /// A path under NEITHER falls back to the whole-path reading. Every
    /// EVENT reaching here came from this instance's own watcher, so that
    /// fallback is unreachable for them; the poll, whose dirs can belong to
    /// another root entirely, resolves the owning root first and never asks
    /// this question with the wrong one — see [`Self::is_noise_polled_dir`].
    fn is_noise_event_path(&self, path: &Path) -> bool {
        let root = if path.starts_with(&self.watch_root) {
            &self.watch_root
        } else {
            &self.canon_watch_root
        };
        is_noise_path_under_root(path, root)
    }

    /// True when a POLLED directory is noise, measured against the workspace
    /// root that OWNS it rather than against this instance's.
    ///
    /// The primary instance's poll walks EVERY root's expanded rows (#147),
    /// so a multi-root workspace's secondary folders arrive here. Measuring
    /// one against `watch_root` answers for the wrong workspace, and the
    /// whole-path fallback behind it is worse: a secondary folder at
    /// `~/build/myapp` matched neither root, so its own `build` ancestor made
    /// every change under it read as noise and the finder index stayed stale
    /// for that folder. The owning root is the longest root row that prefixes
    /// the dir, the same resolution `FileTree::owning_root` uses; a dir under
    /// no root at all is left to the event reading.
    fn is_noise_polled_dir(&self, tree: &FileTree, dir: &Path) -> bool {
        match tree
            .root_paths()
            .filter(|r| dir.starts_with(r))
            .max_by_key(|r| r.as_os_str().len())
        {
            Some(root) => is_noise_path_under_root(dir, root),
            None => self.is_noise_event_path(dir),
        }
    }

    pub fn drain(&mut self, tree: &mut FileTree, editor: &EditorTabs) -> FsDrain {
        let mut out = FsDrain::default();
        let Some(rx) = self.rx.as_ref() else {
            return out;
        };
        let mut affected: BTreeSet<PathBuf> = BTreeSet::new();
        let mut new_dirs: Vec<PathBuf> = Vec::new();
        while let Ok(result) = rx.try_recv() {
            let events = match result {
                Ok(evs) => evs,
                Err(_) => {
                    out.got_any = true;
                    continue;
                }
            };
            for ev in events {
                if ev.event.need_rescan() {
                    out.rescan_dropped_events = true;
                }
                // Reading the tree and running git open the root and its
                // files, and inotify reports every open, so acting on one
                // here re-reads the tree and re-runs git forever (#898).
                if is_read_only_access(&ev.event.kind) {
                    continue;
                }
                out.got_any = true;
                let mutates_content = event_mutates_content(&ev.event.kind);
                let arrives = arrives_at_path(&ev.event.kind);
                let created = matches!(ev.event.kind, notify::EventKind::Create(_));
                let leaves = leaves_path(&ev.event.kind);
                for path in &ev.event.paths {
                    if leaves && !self.is_noise_event_path(path) && !path.exists() {
                        out.vanished.insert(path.clone());
                    }
                    if arrives && path.is_dir() && !self.is_noise_event_path(path) {
                        new_dirs.push(path.clone());
                    }
                    if mutates_content && editor.matches_open_path(path) {
                        out.touched_open_file = true;
                    }
                    // The ledger wants files, not the directories whose
                    // mtime moved because a file inside them changed. A
                    // REMOVED directory needs the event kind to tell it
                    // apart: `is_dir()` is already false once it is gone.
                    if mutates_content
                        && !removes_a_directory(&ev.event.kind)
                        && !self.is_noise_event_path(path)
                        && !path.is_dir()
                    {
                        out.changed_files.insert(path.clone());
                        if created {
                            out.created_files.insert(path.clone());
                        } else if arrives {
                            out.moved_in.insert(path.clone());
                        }
                    }
                    if let Some(dir) =
                        affected_dir_for_event(path, &self.watch_root, &self.canon_watch_root)
                    {
                        affected.insert(dir);
                    } else if path == &self.watch_root
                        || path.as_path() == self.canon_watch_root
                        || path.canonicalize().ok().as_deref()
                            == Some(self.canon_watch_root.as_path())
                    {
                        affected.insert(self.watch_root.clone());
                    }
                }
            }
        }
        self.watch_new_dirs(new_dirs, &mut out);
        if !affected.is_empty() {
            // Bulk-refresh affected folders in one indexed pass (#1015) so
            // touching thousands of collapsed folders never scans the tree
            // quadratically or calls `realpath()` per node. Compact-folder
            // chain deduplication (#1486) lives inside `refresh_dirs`.
            let dirs: Vec<PathBuf> = affected.iter().cloned().collect();
            tree.refresh_dirs(&dirs);
            self.poll_dir_mtimes = Self::snapshot_expanded_dir_mtimes(tree);
            self.sync_bg_poll_targets();
            out.dirs_changed = true;
            out.finder_relevant = affected.iter().any(|p| !self.is_noise_event_path(p));
        }
        out
    }

    /// Watch directories that appeared after the watcher started (a
    /// `mkdir`, a `git checkout`, `rm -rf build && mkdir build`). Linux
    /// watches one directory at a time, installed once at startup, so
    /// without this nothing inside a new directory was ever reported. Files
    /// already in it may have been written before its watch existed, so
    /// they count as changed.
    fn watch_new_dirs(&mut self, dirs: Vec<PathBuf>, out: &mut FsDrain) {
        if dirs.is_empty() || cfg!(target_os = "macos") {
            // FSEvents streams are recursive: a new directory under one is
            // already covered.
            return;
        }
        let (root, canon) = (self.watch_root.clone(), self.canon_watch_root.clone());
        let blocked = crate::file_index::macos_blocked_paths();
        let noise = |p: &Path| {
            is_noise_path_under_root(p, if p.starts_with(&root) { &root } else { &canon })
        };
        let Some(watcher) = self._watcher.as_mut() else {
            out.rescan_dropped_events = true;
            return;
        };
        // Bounded per drain: a huge tree unpacked at once falls back to the
        // poll and says the ledger may be short.
        let mut budget = 2_000usize;
        let mut seen_canon: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        seen_canon.insert(canon.clone());
        let mut stack: Vec<(PathBuf, bool)> = Vec::new();
        for dir in dirs {
            let is_link = std::fs::symlink_metadata(&dir)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_link {
                if let Some(target) = follow_linked_watch_dir(&dir, &root, &canon, &blocked)
                    && seen_canon.insert(target)
                {
                    stack.push((dir, true));
                }
            } else {
                stack.push((dir, false));
            }
        }
        while let Some((dir, via_symlink)) = stack.pop() {
            if budget == 0 {
                out.rescan_dropped_events = true;
                return;
            }
            budget -= 1;
            let _ = watcher.watch(&dir, notify::RecursiveMode::NonRecursive);
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.filter_map(Result::ok) {
                let path = entry.path();
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_dir() {
                    let name = path.file_name().unwrap_or_default();
                    if !FS_WATCH_PROTECTED_NAMES.iter().any(|n| name == *n)
                        && !noise(&path)
                        && (!via_symlink || seen_canon.insert(canon_of(&path)))
                    {
                        stack.push((path, via_symlink));
                    }
                } else if ft.is_symlink() {
                    let name = path.file_name().unwrap_or_default();
                    if FS_WATCH_PROTECTED_NAMES.iter().any(|n| name == *n) || noise(&path) {
                        continue;
                    }
                    if let Some(target) = follow_linked_watch_dir(&path, &root, &canon, &blocked)
                        && seen_canon.insert(target)
                    {
                        stack.push((path, true));
                    } else if path.is_file() {
                        out.changed_files.insert(path.clone());
                        out.created_files.insert(path);
                    }
                } else if ft.is_file() && !noise(&path) {
                    out.changed_files.insert(path.clone());
                    out.created_files.insert(path);
                }
            }
        }
    }

    /// Whether the next `poll` would do any work. `drain_fs_events` runs every
    /// frame while the poll fires at most every `FS_POLL_INTERVAL`, so the
    /// caller checks this before collecting the open-tab paths — otherwise the
    /// frame pays a Vec of PathBuf clones just to have `poll` drop it.
    pub fn poll_due(&self) -> bool {
        self.time_until_poll().is_zero()
    }

    /// Git metadata changes and changes to the target set (such as expanding
    /// a folder) need a deadline even when every monitored stamp is unchanged.
    pub fn time_until_poll(&self) -> Duration {
        if self.bg_poll.as_ref().is_some_and(BgPoll::is_dirty) {
            return Duration::ZERO;
        }
        self.poll_interval
            .saturating_sub(self.poll_last_check.elapsed())
    }

    fn same_targets(
        &self,
        tree: &FileTree,
        open_paths: &[PathBuf],
        editorconfig_paths: &[PathBuf],
    ) -> bool {
        let files: std::collections::BTreeSet<_> = open_paths.iter().collect();
        let editorconfigs: std::collections::BTreeSet<_> = editorconfig_paths.iter().collect();
        files.into_iter().eq(self.poll_open_files.keys())
            && editorconfigs.into_iter().eq(self.poll_editorconfigs.keys())
            && Self::expanded_dirs(tree)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .eq(self.poll_dir_mtimes.keys().map(PathBuf::as_path))
    }

    pub fn poll(
        &mut self,
        tree: &mut FileTree,
        open_paths: &[PathBuf],
        editorconfig_paths: &[PathBuf],
    ) -> FsPoll {
        let mut out = FsPoll::default();
        if !self.poll_due() {
            return out;
        }
        let poll_start = Instant::now();
        self.poll_last_check = poll_start;
        if let Some(bg) = self.bg_poll.as_ref() {
            if !bg.is_dirty() && self.same_targets(tree, open_paths, editorconfig_paths) {
                return out;
            }
            bg.clear_dirty();
        }
        out.open_file_changed = self.poll_open_file_change(open_paths);
        out.editorconfig_changed = self.poll_editorconfig_change(editorconfig_paths);
        out.manifest_changed = self.poll_manifest_change();
        let current = Self::snapshot_expanded_dir_mtimes(tree);
        let changed_dirs: Vec<PathBuf> = current
            .iter()
            .filter_map(|(path, stamp)| {
                if self.poll_dir_mtimes.get(path) == Some(stamp) {
                    None
                } else {
                    Some(path.clone())
                }
            })
            .collect();
        if changed_dirs.is_empty() {
            self.poll_dir_mtimes = current;
            self.sync_bg_poll_targets();
            self.poll_interval = self.back_off_for(poll_start);
            return out;
        }
        // Bulk-refresh polled dirs with the same compact-chain dedup and
        // indexed lookup (#1486, #1015).
        tree.refresh_dirs(&changed_dirs);
        self.poll_dir_mtimes = Self::snapshot_expanded_dir_mtimes(tree);
        self.sync_bg_poll_targets();
        out.dirs_changed = true;
        out.finder_relevant = changed_dirs
            .iter()
            .any(|p| !self.is_noise_polled_dir(tree, p));
        self.poll_interval = self.back_off_for(poll_start);
        out
    }

    /// True when any file backing an open tab has a different stamp than the
    /// last poll saw. A path we have no previous stamp for (a tab just opened)
    /// is only baselined — it is not a change — and a path that has gone away
    /// with its tab simply drops out.
    pub(super) fn poll_open_file_change(&mut self, open_paths: &[PathBuf]) -> bool {
        let current = Self::stamp_all(open_paths);
        let changed = current.iter().any(
            |(path, stamp)| matches!(self.poll_open_files.get(path), Some(old) if old != stamp),
        );
        self.poll_open_files = current;
        changed
    }

    /// Observe whether any previously baselined ancestor `.editorconfig`
    /// changed (including creation or deletion), baselining new paths without
    /// treating them as edits (#992).
    fn poll_editorconfig_change(&mut self, editorconfig_paths: &[PathBuf]) -> bool {
        let current = Self::stamp_all(editorconfig_paths);
        let changed = current.iter().any(
            |(path, stamp)| matches!(self.poll_editorconfigs.get(path), Some(old) if old != stamp),
        );
        self.poll_editorconfigs = current;
        changed
    }

    /// Adaptive poll interval floor: 2 seconds once the kernel watcher
    /// (`inotify` / `FSEvents`) is installed and delivering events via
    /// `SendToUi`, or 50 ms while running poll-only.
    fn back_off_for(&self, poll_start: Instant) -> Duration {
        let floor = if self._watcher.is_some() && !cfg!(test) {
            FS_WATCHED_POLL_INTERVAL
        } else {
            FS_POLL_INTERVAL
        };
        poll_start
            .elapsed()
            .saturating_mul(10)
            .clamp(floor, Duration::from_secs(10))
    }

    fn expanded_dirs(tree: &FileTree) -> impl Iterator<Item = &Path> {
        // A compact row (#1486) also stamps the folders it folds in, open or
        // not: an entry added to one of them splits the row.
        tree.nodes
            .iter()
            .filter(|n| n.is_dir && (n.expanded || n.folded > 0))
            .flat_map(|n| n.shown_paths())
    }

    fn snapshot_expanded_dir_mtimes(tree: &FileTree) -> BTreeMap<PathBuf, Option<SystemTime>> {
        Self::expanded_dirs(tree)
            .map(|p| (p.to_path_buf(), Self::dir_modified(p)))
            .collect()
    }

    fn dir_modified(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        Some((modified, meta.len()))
    }

    fn start_watcher_thread(root: &Path, shares: usize) -> Receiver<FsWatcherInit> {
        let (init_tx, init_rx) = std::sync::mpsc::channel();
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            // Until it is installed, the adaptive poll covers the tree.
            crate::startup_gate::wait();
            if let Ok(pair) = Self::spawn_watcher_sharing(&root, shares) {
                let _ = init_tx.send_to_ui(pair);
            }
        });
        init_rx
    }

    #[cfg(test)]
    pub(super) fn spawn_watcher(root: &Path) -> Result<FsWatcherInit> {
        Self::spawn_watcher_sharing(root, 1)
    }

    pub(super) fn spawn_watcher_sharing(root: &Path, shares: usize) -> Result<FsWatcherInit> {
        use notify::RecursiveMode;
        use notify_debouncer_full::new_debouncer;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut debouncer = new_debouncer(Duration::from_millis(100), None, move |result| {
            let _ = tx.send_to_ui(result);
        })
        .context("creating filesystem watcher")?;
        // The watcher backend is fundamentally different on the two
        // first-class targets, so the install strategy MUST differ too -
        // a single uniform strategy is pathological on one of them:
        //
        //  * macOS / FSEvents is per-TREE. One recursive watch covers an
        //    entire subtree in a single stream with no kernel watch limit,
        //    and every `watch()` call tears down and rebuilds that stream.
        //    Calling `watch()` once per directory therefore fires thousands
        //    of FSEventStreamCreate calls and pins a core at ~100% forever
        //    (confirmed by `sample` 2026-05: the FSEvents thread sits in
        //    FSEventStreamCreate). So on macOS we make as FEW calls as
        //    possible.
        //
        //  * Linux / inotify is per-DIRECTORY. A recursive watch installs
        //    one watch per dir in the subtree, and a real repo's
        //    node_modules/target/.git push past
        //    /proc/sys/fs/inotify/max_user_watches (often 8192 on a VPS),
        //    returning ENOSPC so NO watcher installs and the main loop
        //    falls back to a blocking stat-walk that freezes typing over
        //    SSH. Each inotify_add_watch is cheap and independent (no
        //    stream rebuild), so on Linux we add MANY non-recursive watches.
        //
        // Both branches prune the same protected + noise dirs (target/,
        // node_modules/, .git/, ~/Library Containers) which generate
        // cargo/npm/git write storms the debouncer's FileIdMap memcmp loop
        // can't keep up with, and which on macOS also trip Sonoma's App
        // Management TCC class.
        #[cfg(target_os = "macos")]
        {
            // Depth-aware pruning. We install a recursive watch only at the
            // root of each maximal noise-free subtree, and NEVER root a stream
            // at or above a noise dir (target/, node_modules/, .git/).
            //
            // Why "never above" and not "non-recursive on the boundary": on
            // macOS there is no such thing as a non-recursive FSEvents watch.
            // notify implements RecursiveMode::NonRecursive as a fully
            // recursive FSEventStream rooted at the path, then DISCARDS events
            // whose parent isn't the path — after the kernel has already
            // delivered them and the callback has paid to filter them
            // (notify 8.2.0 src/fsevent.rs: the `recursive_info`
            // `path.starts_with` loop runs for every event in the subtree).
            // So a non-recursive watch on a boundary dir like ~/Documents or
            // a repo root still streams every target/ and node_modules/ write
            // beneath it into the fsevents-loop thread, pinning a core during
            // any cargo/npm build even though zero of those events reach the
            // debouncer. The old code's boundary watches did exactly this; the
            // regression hid because the tests only asserted zero *debouncer*
            // events, never the callback CPU.
            //
            // The boundary dirs' own direct entries (a new top-level file, a
            // Cargo.toml edit) are instead covered by the adaptive-backoff
            // poll, which stats only the expanded/visible dirs — cheap, and
            // already the fallback for everything not under a watch.
            let mut targets: Vec<(PathBuf, RecursiveMode)> = Vec::new();
            // Cap the discovery walk so opening a parent-of-repos root (e.g.
            // ~/Documents, ~140k non-noise dirs → a 7.6s scan) can't turn the
            // watcher thread into a multi-second readdir burst. A typical single
            // repo is far under this, so its behaviour is unchanged; a tree that
            // exceeds it gets watches on the subtrees discovered before the cap
            // and the adaptive poll covers the rest.
            let mut budget = WATCH_WALK_DIR_BUDGET / shares.max(1);
            if collect_macos_watch_targets(root, root, &mut targets, &mut budget) {
                // Whole tree is noise-free (e.g. a small repo with no
                // node_modules): one recursive watch covers it in a single
                // stream, exactly as before.
                targets.push((root.to_path_buf(), RecursiveMode::Recursive));
            }
            // Safety net: if a pathological tree still produces a huge number
            // of streams, keep the shallowest (broadest-coverage) ones and let
            // the adaptive-backoff poll fallback cover the rest, rather than
            // spending forever in FSEventStreamCreate.
            const MAX_WATCHES: usize = 2_000;
            let max_watches = MAX_WATCHES / shares.max(1);
            if targets.len() > max_watches {
                targets.sort_by_key(|(p, _)| p.components().count());
                targets.truncate(max_watches);
            }
            // An empty target list here means `collect` returned `false`: the
            // root is a boundary that contains noise but has no noise-free
            // subtree to anchor a stream on (e.g. a repo that is only .git +
            // node_modules + loose files). The OLD code fell back to a
            // non-recursive watch on the root — which on macOS is a recursive
            // stream over exactly that noise, the storm we're killing. So in
            // that case we install NOTHING and let the adaptive poll cover the
            // root's (few, visible) entries. Watching nothing is correct, not a
            // failure: the poll is the floor for everything outside a watch.
            for (path, mode) in targets {
                let _ = debouncer.watch(&path, mode);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            // The run rule is measured relative to `root`: the workspace
            // root's own ancestors are not part of the workspace, so a
            // checkout that happens to live under e.g. `build/` or inside
            // `go/pkg/mod` must not have its whole subtree pruned.
            let is_skippable = |path: &Path| -> bool {
                let name = path.file_name().unwrap_or_default();
                FS_WATCH_PROTECTED_NAMES.iter().any(|n| name == *n)
                    || is_noise_dir(name)
                    || has_noise_path_run(path, root)
            };
            // Hard ceiling so a pathological tree can't spend forever
            // issuing inotify_add_watch syscalls on the init thread;
            // anything beyond is covered by the adaptive-backoff poll
            // fallback. Per-dir failures are tolerated (we keep going), so
            // a tree that still exceeds the limit installs with partial
            // coverage instead of nothing.
            const MAX_WATCHES: usize = 50_000;
            let max_watches = MAX_WATCHES / shares.max(1);
            // A zero share (pathologically many roots) installs NOTHING:
            // the loop below tests the cap only after a watch call, so
            // entering it would grant every instance one descriptor past
            // the shared budget (#148 review). The adaptive poll is the
            // floor, exactly as for a boundary dir.
            if max_watches == 0 {
                return Ok((debouncer, rx));
            }
            let blocked = crate::file_index::macos_blocked_paths();
            let canon_root = canon_of(root);
            let mut seen_canon: std::collections::HashSet<PathBuf> =
                std::collections::HashSet::new();
            seen_canon.insert(canon_root.clone());
            let mut stack: Vec<(PathBuf, bool)> = vec![(root.to_path_buf(), false)];
            let mut watched = 0usize;
            while let Some((dir, via_symlink)) = stack.pop() {
                if debouncer.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                    watched += 1;
                }
                if watched >= max_watches {
                    break;
                }
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in rd.filter_map(Result::ok) {
                    let path = entry.path();
                    if is_skippable(&path) {
                        continue;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_dir() {
                        // Ordinary dirs under `root` cannot form cycles, so
                        // avoid `canonicalize` syscalls unless we are already
                        // inside a followed symlinked subtree.
                        if !via_symlink || seen_canon.insert(canon_of(&path)) {
                            stack.push((path, via_symlink));
                        }
                    } else if ft.is_symlink()
                        && let Some(target) =
                            follow_linked_watch_dir(&path, root, &canon_root, &blocked)
                        && seen_canon.insert(target)
                    {
                        stack.push((path, true));
                    }
                }
            }
        }
        Ok((debouncer, rx))
    }

    #[cfg(test)]
    pub fn set_test_events(&mut self, rx: Receiver<notify_debouncer_full::DebounceEventResult>) {
        self._watcher = None;
        self.init_rx = None;
        self.rx = Some(rx);
    }

    /// The watcher's thread has not answered yet: until it does, the pass
    /// that installs it (`try_install_watcher`) is still to come.
    #[cfg(test)]
    pub fn installing(&self) -> bool {
        self.init_rx.is_some()
    }

    #[cfg(test)]
    pub fn force_poll_due(&mut self) {
        self.poll_last_check = Instant::now()
            .checked_sub(self.poll_interval)
            .unwrap_or_else(Instant::now);
    }

    #[cfg(test)]
    pub fn clear_dir_mtimes(&mut self) {
        self.poll_dir_mtimes.clear();
    }
}

/// Validate a symlinked directory before installing a Linux inotify watch on
/// it (#985). Applies the same boundary, protected-path, and noise rules as
/// `file_index`, and skips targets already inside `canon_root` (which are
/// watched directly without inotify watch-descriptor aliasing). Returns the
/// canonical target path for cycle deduplication.
fn follow_linked_watch_dir(
    path: &Path,
    root: &Path,
    canon_root: &Path,
    blocked: &[PathBuf],
) -> Option<PathBuf> {
    let target = crate::file_index::linked_target(path, canon_root, blocked)?;
    if root.starts_with(&target) || target.starts_with(canon_root) || !target.is_dir() {
        return None;
    }
    if target.components().any(|c| {
        matches!(c, std::path::Component::Normal(name)
            if FS_WATCH_PROTECTED_NAMES.iter().any(|p| name == *p))
    }) {
        return None;
    }
    if is_noise_path_under_root(&target, root) || is_noise_path_under_root(&target, canon_root) {
        return None;
    }
    Some(target)
}

#[test]
fn clean_background_poller_still_checks_git_deadlines_and_new_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut tree = FileTree::new(root.clone());
    let mut watch = FsWatch::spawn(&root, &tree);
    watch.disable();
    watch.bg_poll = BgPoll::spawn(
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
    );
    assert!(!watch.bg_poll.as_ref().unwrap().is_dirty());
    watch.poll_dir_mtimes.clear();
    watch.force_poll_due();
    assert!(watch.poll_due());
    assert!(watch.time_until_poll().is_zero());
    let open = vec![root.join("diff-right")];
    let ecs = vec![root.join(".editorconfig")];
    watch.poll(&mut tree, &open, &ecs);
    let targets = watch.bg_poll.as_ref().unwrap().state.0.lock().unwrap();
    assert!(targets.open_files.contains_key(&open[0]));
    assert!(targets.editorconfigs.contains_key(&ecs[0]));
    assert!(targets.dirs.contains_key(&root));
}

/// On Linux, a collapsed external symlinked directory is still watched so
/// creating or deleting files inside the target marks Quick Open stale (#985),
/// while symlink loops and excluded targets are skipped safely.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn linux_watcher_tracks_collapsed_linked_dirs_and_skips_cycles_and_noise() {
    use std::os::unix::fs::symlink;

    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("ws");
    let external = outer.path().join("shared_lib");
    let noise = outer.path().join("node_modules");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&external).unwrap();
    std::fs::create_dir_all(&noise).unwrap();
    symlink(&external, root.join("shared")).unwrap();
    symlink(&root, external.join("loop_ws")).unwrap();
    symlink(&external, external.join("loop_self")).unwrap();
    symlink(&noise, root.join("deps_link")).unwrap();

    let blocked = crate::file_index::macos_blocked_paths();
    let canon_root = canon_of(&root);
    assert!(follow_linked_watch_dir(&root.join("shared"), &root, &canon_root, &blocked).is_some());
    assert!(
        follow_linked_watch_dir(&root.join("deps_link"), &root, &canon_root, &blocked).is_none(),
        "symlink targeting a noise directory must not be watched"
    );

    let mut tree = FileTree::new(root.clone());
    // Keep `shared` collapsed in the Explorer tree.
    assert!(
        tree.nodes
            .iter()
            .any(|n| n.path == root.join("shared") && n.is_dir && !n.expanded)
    );
    let mut watch = FsWatch::spawn(&root, &tree);
    let deadline = Instant::now() + Duration::from_secs(5);
    while watch.installing() && Instant::now() < deadline {
        watch.try_install_watcher();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !watch.installing(),
        "watcher should install cleanly with cycles"
    );

    let editor = EditorTabs::default();
    // Create a file in the external target dir and expect a finder-relevant event.
    let created = external.join("added.py");
    std::fs::write(&created, "x = 1\n").unwrap();
    let mut saw_create = false;
    let create_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < create_deadline {
        let drain = watch.drain(&mut tree, &editor);
        if drain.finder_relevant {
            saw_create = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_create,
        "creating a file inside a collapsed linked directory must invalidate Quick Open"
    );

    // Delete that file and expect another finder-relevant event.
    std::fs::remove_file(&created).unwrap();
    let mut saw_delete = false;
    let delete_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < delete_deadline {
        let drain = watch.drain(&mut tree, &editor);
        if drain.finder_relevant {
            saw_delete = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_delete,
        "removing a file inside a collapsed linked directory must invalidate Quick Open"
    );
}

/// True for a directory croft must never watch: a protected macOS dir
/// (`Library`/`.Trash`, which trip Sonoma's App Management TCC class), a
/// build/VCS noise dir (`node_modules`/`target`/`.git`/…) whose cargo/npm/git
/// write storms the debouncer's FileIdMap loop cannot keep up with, or one of
/// the `go/pkg/mod` cache runs. The name rules read the entry's own name; the
/// run rule is measured relative to `root`, because the workspace root's own
/// ancestors are not part of the workspace.
#[cfg(target_os = "macos")]
fn is_skippable_path(path: &Path, root: &Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    FS_WATCH_PROTECTED_NAMES.iter().any(|n| name == *n)
        || is_noise_dir(name)
        || has_noise_path_run(path, root)
}

/// Walk `dir` and append the FSEvents watch targets that cover every
/// non-noise file beneath it without ever rooting a stream at or above a noise
/// subtree at any depth (descent stops at noise dirs, so their subtrees are
/// never even read). Returns `true` when `dir`'s entire subtree is noise-free,
/// deferring to the caller to install one recursive watch at the subtree's
/// highest point (a single stream); returns `false` when `dir` is a boundary
/// (it contains noise somewhere beneath it), having pushed a recursive watch
/// on each maximal noise-free child subtree. A boundary dir is deliberately
/// NOT watched itself: on macOS a non-recursive watch is still a recursive
/// FSEventStream (see `spawn_watcher`), so watching a boundary would re-stream
/// the very noise we descended past. Its direct entries fall to the poll.
#[cfg(target_os = "macos")]
pub(super) fn collect_macos_watch_targets(
    dir: &Path,
    root: &Path,
    targets: &mut Vec<(PathBuf, notify::RecursiveMode)>,
    budget: &mut usize,
) -> bool {
    use notify::RecursiveMode;
    // Bound the discovery walk. A parent-of-repos root (e.g. ~/Documents) can
    // hold 100k+ non-noise dirs; walking all of them to confirm they are
    // noise-free costs seconds on the watcher thread. When the budget is spent
    // we report the subtree as NOT clean, so no recursive stream is ever rooted
    // over a tree we didn't finish verifying (the iron law: never watch above
    // unseen noise). The adaptive poll, which already stats every expanded dir
    // each cycle, is the floor for whatever we stop short of watching.
    // ponytail: a flat dir-visit cap; a huge *single* clean repo past the cap
    // falls back to poll-only instead of one recursive watch. Raise the cap if
    // that ever matters; typical single repos are far under it.
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    let mut has_noise = false;
    let mut subdirs: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.filter_map(Result::ok) {
            if is_skippable_path(&entry.path(), root) {
                has_noise = true;
                continue;
            }
            // `file_type()` does not follow symlinks, so a symlinked dir
            // reports `is_dir() == false` and we never descend — that also
            // rules out symlink cycles (e.g. the ~/Library group-container
            // loops that flooded the basedpyright crawl).
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                subdirs.push(entry.path());
            }
        }
    }
    let child_clean: Vec<(PathBuf, bool)> = subdirs
        .into_iter()
        .map(|sd| {
            let clean = collect_macos_watch_targets(&sd, root, targets, budget);
            (sd, clean)
        })
        .collect();
    if !has_noise && child_clean.iter().all(|(_, clean)| *clean) {
        return true;
    }
    for (sd, clean) in child_clean {
        if clean {
            targets.push((sd, RecursiveMode::Recursive));
        }
    }
    false
}

impl Drop for FsWatch {
    // Dropping the whole watcher (e.g. on app teardown or a workspace swap that
    // replaces the `App`) must offload the notify `Debouncer` exactly like
    // `rebind`/`disable` do; otherwise a `_watcher` still `Some` at drop runs
    // `FsEventWatcher::stop()` inline and can busy-spin the UI thread (see
    // `offload_drop`). `take` leaves `None`, so the field's own drop is a no-op.
    fn drop(&mut self) {
        offload_drop(self._watcher.take());
    }
}

// VA 2026-06-23: Drop `value` on a detached background thread instead of
// inline. Dropping a notify FSEvents watcher runs FsEventWatcher::stop(),
// which busy-spins `while CFRunLoopIsWaiting(runloop) == 0 { thread::yield_now() }`
// (notify 8.2.0, src/fsevent.rs) until the watcher's CFRunLoop thread parks.
// When that thread is mid MustScanSubDirs rescan the spin never ends, so doing
// it on the UI thread (change_workspace_root -> rebind, or disable) freezes the
// whole app and pins a core. Offloading keeps the spin on a throwaway thread the
// UI never joins; `T: Send + 'static` lets the watcher move across the boundary.
pub(super) fn offload_drop<T: Send + 'static>(value: T) {
    std::thread::spawn(move || drop(value));
}

/// A path an event can take away: removed, or renamed from (#908).
fn leaves_path(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::ModifyKind;
    matches!(
        kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    )
}

/// The `workspace/didChangeWatchedFiles` events `drain` makes (#908).
/// `known` is the workspace's files as the Quick Open index last saw them,
/// which is before this drain: a file renamed onto one it knew is an atomic
/// save, so changed, where one moved into a new place is created; and a
/// path that vanished takes every file it knew under it, which the watcher
/// reports only as the directory. A path that is gone goes out as deleted
/// whatever it is listed as here (`LspManager::did_change_watched_files`).
pub fn watched_file_changes(
    drain: &FsDrain,
    known: &[crate::file_index::FileEntry],
) -> Vec<(PathBuf, lsp_types::FileChangeType)> {
    use lsp_types::FileChangeType;
    let existed = |p: &Path| known.iter().any(|e| e.path == p);
    let mut out = BTreeMap::new();
    for path in &drain.changed_files {
        let created =
            drain.created_files.contains(path) || (drain.moved_in.contains(path) && !existed(path));
        let typ = match created {
            true => FileChangeType::CREATED,
            false => FileChangeType::CHANGED,
        };
        out.insert(path.clone(), typ);
    }
    for gone in &drain.vanished {
        for e in known
            .iter()
            .filter(|e| e.path != *gone && e.path.starts_with(gone))
        {
            out.entry(e.path.clone()).or_insert(FileChangeType::DELETED);
        }
    }
    out.into_iter().collect()
}

/// Whether the event is the removal of a path known to have been a
/// DIRECTORY. Once it is gone `is_dir()` is false, so only the kind can
/// say — and only FSEvents and inotify say it precisely, with
/// `RemoveKind::Folder`; kqueue, the Windows watcher and the poll fallback
/// emit `RemoveKind::Any` for everything they remove.
///
/// `Any` is deliberately NOT excluded. Letting it through costs nothing —
/// a removed directory reaching the ledger resolves to `Baseline::Gone`
/// and `forget_path`, which is a no-op for a path no lane holds — while
/// excluding it would strand a removed FILE in the queue on those three
/// backends, since a deleted file generates no later write to clear it.
/// Both cases end correct this way; excluding `Any` would trade a wrong
/// row for a wrong row.
fn removes_a_directory(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::RemoveKind;
    matches!(kind, EventKind::Remove(RemoveKind::Folder))
}

/// A path that now exists where it did not: created, or renamed onto.
fn arrives_at_path(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{ModifyKind, RenameMode};
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Both))
    )
}

fn event_mutates_content(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::ModifyKind;
    !matches!(
        kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_))
    )
}

/// An open, read or close that wrote nothing. Only a close after writing
/// (`Close(Write)`) says the path may have changed; every other access
/// leaves the tree, git status and every open file exactly as they were.
fn is_read_only_access(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{AccessKind, AccessMode};
    matches!(kind, EventKind::Access(access) if *access != AccessKind::Close(AccessMode::Write))
}

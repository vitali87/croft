//! Persist Explorer expansion across launches (#1115). The worker starts
//! from actual first-level folders in the current tree, never by opening
//! arbitrary saved paths. Folded rows remember each directory they showed.

use super::*;
use crate::jobs::{Job, Start};
use crate::session_state::ExplorerState;

type FolderStamps = std::collections::BTreeMap<PathBuf, Option<std::time::SystemTime>>;

pub struct RestoredFolders {
    expanded: HashMap<PathBuf, Vec<Node>>,
    collapsed_roots: BTreeSet<PathBuf>,
    roots: Vec<PathBuf>,
    compact: bool,
    stamps: FolderStamps,
}

impl FileTree {
    pub fn capture_folders(&self) -> ExplorerState {
        let mut state = ExplorerState::default();
        for row in self
            .nodes
            .iter()
            .filter(|row| row.is_dir && row.path.to_str().is_some())
        {
            if row.depth == 0 {
                if !row.expanded {
                    state.collapsed_roots.insert(row.path.clone());
                }
            } else if row.expanded {
                state.expanded.extend(row.shown_paths().map(Path::to_owned));
            }
        }
        state
    }

    /// A user selection, collapse or expansion wins over startup state.
    pub fn can_restore_folders(&self) -> bool {
        self.selected == 0
            && self.scroll == 0
            && self.marked.is_empty()
            && self.drag_target.is_none()
            && self.scrub_tree.is_none()
            && self.nodes.iter().all(|row| match row.depth {
                0 => row.expanded,
                1 => !row.expanded && row.folded == 0,
                _ => false,
            })
    }

    pub fn prepare_folders(&self, saved: ExplorerState) -> std::io::Result<Job<RestoredFolders>> {
        let mut scratch = Self::unloaded(self.root.clone(), false);
        scratch.exclude = self.exclude.clone();
        scratch.compact_folders = self.compact_folders;
        let roots = self.root_paths().map(Path::to_owned).collect();
        let branches: Vec<Node> = self
            .nodes
            .iter()
            .filter(|row| {
                row.depth == 1
                    && (row.is_dir || row.symlink == Some(LinkState::Pending))
                    && saved.expanded.contains(&row.path)
            })
            .cloned()
            .collect();
        Job::spawn_stoppable("restore-folders", Start::AfterFirstFrame, move |stop| {
            let mut expanded = HashMap::new();
            let mut stamps = FolderStamps::new();
            // Stamp before each read, even through compact chains. This
            // avoids a second listing on the first fallback watcher poll
            // without hiding a change made during the directory read.
            let mut list = |path: &Path| {
                stamps.insert(
                    path.to_path_buf(),
                    path.metadata().and_then(|m| m.modified()).ok(),
                );
                super::listing::list_whole_directory(&scratch.root, path, &scratch.exclude)
            };
            for mut row in branches {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                // At startup a link's target type may not be known yet.
                // Only follow it on this worker and only if it is a folder.
                if row.symlink == Some(LinkState::Pending) {
                    if !row.path.is_dir() {
                        continue;
                    }
                    row.is_dir = true;
                    row.symlink = Some(LinkState::Linked);
                }
                let path = row.path.clone();
                if let Ok(branch) = scratch.restored_branch(row, &saved.expanded, &mut list) {
                    expanded.insert(path, branch);
                }
            }
            RestoredFolders {
                expanded,
                collapsed_roots: saved.collapsed_roots,
                roots,
                compact: scratch.compact_folders,
                stamps,
            }
        })
    }

    pub fn install_folders(&mut self, mut ready: RestoredFolders) -> Option<FolderStamps> {
        if self.compact_folders != ready.compact
            || !self
                .root_paths()
                .eq(ready.roots.iter().map(PathBuf::as_path))
            || !self.can_restore_folders()
        {
            return None;
        }
        // Preserve any new or removed siblings observed by the watcher
        // during the read. Only an unchanged directory receives its rows.
        let mut changed = false;
        let mut skip = false;
        let mut rows = Vec::with_capacity(self.nodes.len());
        for mut row in std::mem::take(&mut self.nodes) {
            if row.depth == 0 {
                skip = ready.collapsed_roots.contains(&row.path);
                if skip {
                    row.expanded = false;
                    row.loaded = false;
                    changed = true;
                }
                rows.push(row);
            } else if !skip {
                if let Some(branch) = ready.expanded.remove(&row.path)
                    && ((row.is_dir && branch[0].symlink == row.symlink)
                        || (row.symlink == Some(LinkState::Pending)
                            && branch[0].symlink == Some(LinkState::Linked)))
                {
                    // A later listing of a link's parent asks this cache
                    // what the link is, and closes one it does not know.
                    self.symlink_cache.extend(
                        branch
                            .iter()
                            .filter_map(|n| Some((n.path.clone(), (n.is_dir, n.symlink?)))),
                    );
                    rows.extend(branch);
                    changed = true;
                } else {
                    rows.push(row);
                }
            }
        }
        self.nodes = rows;
        changed.then_some(ready.stamps)
    }
}

//! Listing a folder's entries: reading them, Explorer order, compact folders, loading
//! and refreshing children with their expansion kept, and which folder a file system
//! event refreshes.

use super::*;

/// Metadata for one directory child read by the Explorer (#985).
pub(super) struct DirEntryInfo {
    pub(super) path: PathBuf,
    pub(super) is_dir: bool,
    pub(super) symlink: Option<LinkState>,
}

/// Read a directory with the Explorer's filter, including when a new
/// workspace is still being prepared and has no live FileTree yet. Entries
/// that cannot be read are left out.
pub(super) fn list_directory(
    root: &Path,
    dir: &Path,
    exclude: &crate::search::PathFilter,
    defer_links_for: Option<&FileTree>,
) -> std::io::Result<Vec<DirEntryInfo>> {
    let entries = std::fs::read_dir(dir)?.filter_map(Result::ok);
    Ok(shown_entries(entries, root, exclude, defer_links_for))
}

/// [`list_directory`], failing unless every entry can be read.
pub(super) fn list_whole_directory(
    root: &Path,
    dir: &Path,
    exclude: &crate::search::PathFilter,
) -> std::io::Result<Vec<DirEntryInfo>> {
    whole_listing(std::fs::read_dir(dir)?, root, exclude)
}

pub(super) fn whole_listing(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    root: &Path,
    exclude: &crate::search::PathFilter,
) -> std::io::Result<Vec<DirEntryInfo>> {
    let entries = entries.collect::<std::io::Result<Vec<_>>>()?;
    Ok(shown_entries(entries.into_iter(), root, exclude, None))
}

fn shown_entries(
    entries: impl Iterator<Item = std::fs::DirEntry>,
    root: &Path,
    exclude: &crate::search::PathFilter,
    defer_links_for: Option<&FileTree>,
) -> Vec<DirEntryInfo> {
    entries
        .filter_map(|e| {
            let path = e.path();
            if exclude.excludes(root, &path) {
                return None;
            }
            let (is_dir, symlink) = match e.file_type() {
                Ok(ft) if ft.is_symlink() => {
                    let (is_dir, state) = if let Some(tree) = defer_links_for {
                        tree.pending_symlinks.borrow_mut().insert(path.clone());
                        tree.symlink_cache
                            .get(&path)
                            .copied()
                            .unwrap_or((false, LinkState::Pending))
                    } else {
                        match std::fs::metadata(&path) {
                            Ok(meta) => (meta.is_dir(), LinkState::Linked),
                            Err(_) => (false, LinkState::Broken),
                        }
                    };
                    (is_dir, Some(state))
                }
                Ok(ft) => (ft.is_dir(), None),
                Err(_) => (path.is_dir(), None),
            };
            Some(DirEntryInfo {
                path,
                is_dir,
                symlink,
            })
        })
        .collect()
}

/// The same order and unloaded child rows for roots and expansions.
pub(super) fn child_nodes(mut entries: Vec<DirEntryInfo>, depth: usize) -> Vec<Node> {
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => explorer_name_cmp(&a.path, &b.path),
    });
    entries
        .into_iter()
        .map(|e| Node {
            path: e.path,
            depth,
            is_dir: e.is_dir,
            symlink: e.symlink,
            expanded: false,
            loaded: false,
            folded: 0,
        })
        .collect()
}

impl FileTree {
    /// The entries the Explorer lists in `dir`, unsorted, each with whether
    /// it is a folder (following symlinks so a symlinked folder expands like
    /// any directory instead of opening as a file, #985). When
    /// `defer_symlinks` is set (on startup / UI thread), symlinks are queued
    /// for off-thread target probing instead of blocking on `fs::metadata`.
    pub(super) fn read_entries(&self, dir: &Path) -> Vec<DirEntryInfo> {
        list_directory(
            &self.root,
            dir,
            &self.exclude,
            self.defer_symlinks.then_some(self),
        )
        .unwrap_or_default()
    }

    /// Whether any symlinks listed in deferred mode are waiting for an
    /// off-thread `fs::metadata` probe (#985).
    pub fn has_pending_symlinks(&self) -> bool {
        !self.pending_symlinks.borrow().is_empty()
    }

    /// Drain all queued symlink paths waiting for off-thread target probing.
    pub fn take_pending_symlinks(&self) -> Vec<PathBuf> {
        let mut pending = self.pending_symlinks.borrow_mut();
        std::mem::take(&mut *pending).into_iter().collect()
    }

    /// Resolve a single `LinkState::Pending` row on demand when the user
    /// explicitly activates or expands it before the background probe returns.
    pub(super) fn resolve_pending_symlink(&mut self, idx: usize) {
        if idx >= self.nodes.len() || self.nodes[idx].symlink != Some(LinkState::Pending) {
            return;
        }
        let path = self.nodes[idx].path.clone();
        let target_is_dir = std::fs::metadata(&path).ok().map(|m| m.is_dir());
        let _ = self.apply_symlink_targets(&[(path, target_is_dir)]);
    }

    /// Apply off-thread symlink target probe results (`Some(true)` = dir,
    /// `Some(false)` = non-dir, `None` = broken), updating rows and restoring
    /// directories-first sort order while preserving selection (#985).
    pub fn apply_symlink_targets(&mut self, resolved: &[(PathBuf, Option<bool>)]) -> bool {
        if resolved.is_empty() {
            return false;
        }
        let mut by_path: HashMap<&Path, (bool, LinkState)> = HashMap::with_capacity(resolved.len());
        for (path, target_is_dir) in resolved {
            let entry = match target_is_dir {
                Some(is_dir) => (*is_dir, LinkState::Linked),
                None => (false, LinkState::Broken),
            };
            self.symlink_cache.insert(path.clone(), entry);
            by_path.insert(path.as_path(), entry);
        }

        let mut changed = false;
        let mut collapse_indices: Vec<usize> = Vec::new();
        let mut resort_parents: BTreeSet<usize> = BTreeSet::new();

        for i in 0..self.nodes.len() {
            if self.nodes[i].symlink.is_none() {
                continue;
            }
            let Some(&(is_dir, state)) = by_path.get(self.nodes[i].path.as_path()) else {
                continue;
            };
            let was_dir = self.nodes[i].is_dir;
            if was_dir == is_dir && self.nodes[i].symlink == Some(state) {
                continue;
            }
            if was_dir && !is_dir && self.nodes[i].expanded {
                collapse_indices.push(i);
            }
            self.nodes[i].is_dir = is_dir;
            self.nodes[i].symlink = Some(state);
            if !is_dir {
                self.nodes[i].expanded = false;
                self.nodes[i].loaded = false;
            }
            changed = true;
            if was_dir != is_dir && self.nodes[i].depth > 0 {
                let parent_depth = self.nodes[i].depth - 1;
                if let Some(parent_idx) =
                    (0..i).rev().find(|&p| self.nodes[p].depth == parent_depth)
                {
                    resort_parents.insert(parent_idx);
                }
            }
        }

        // Collapse in reverse order so earlier indices stay valid.
        for idx in collapse_indices.into_iter().rev() {
            let depth = self.nodes[idx].depth;
            let mut end = idx + 1;
            while end < self.nodes.len() && self.nodes[end].depth > depth {
                end += 1;
            }
            if end > idx + 1 {
                self.nodes.drain((idx + 1)..end);
            }
            // Recompute parent set later if a collapse shifted indices.
        }

        if !resort_parents.is_empty() {
            let selected_path = self.selected_path().map(Path::to_path_buf);
            // Collect parent paths first in case collapses shifted indices,
            // then sort each parent's immediate child subtrees.
            let parent_paths: Vec<PathBuf> = self
                .nodes
                .iter()
                .filter(|n| n.is_dir && n.expanded)
                .map(|n| n.path.clone())
                .collect();
            for parent_path in parent_paths {
                let Some(parent_idx) = self
                    .nodes
                    .iter()
                    .position(|n| n.is_dir && n.expanded && n.path == parent_path)
                else {
                    continue;
                };
                self.resort_direct_children(parent_idx);
            }
            if let Some(path) = selected_path
                && let Some(pos) = self.nodes.iter().position(|n| n.path == path)
            {
                self.selected = pos;
            } else if !self.nodes.is_empty() && self.selected >= self.nodes.len() {
                self.selected = self.nodes.len() - 1;
            }
        }

        changed
    }

    /// Re-sort the direct child subtrees of the expanded folder at `parent_idx`
    /// in Explorer order (directories first, then natural name order) while
    /// keeping each expanded child's nested rows attached to it.
    fn resort_direct_children(&mut self, parent_idx: usize) {
        let parent_depth = self.nodes[parent_idx].depth;
        let child_depth = parent_depth + 1;
        let mut end = parent_idx + 1;
        while end < self.nodes.len() && self.nodes[end].depth > parent_depth {
            end += 1;
        }
        if end <= parent_idx + 2 {
            return;
        }
        let slice: Vec<Node> = self.nodes.drain((parent_idx + 1)..end).collect();
        let mut groups: Vec<Vec<Node>> = Vec::new();
        for node in slice {
            if node.depth == child_depth || groups.is_empty() {
                groups.push(vec![node]);
            } else if let Some(last) = groups.last_mut() {
                last.push(node);
            }
        }
        groups.sort_by(|a, b| match (a[0].is_dir, b[0].is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => explorer_name_cmp(&a[0].path, &b[0].path),
        });
        let flat: Vec<Node> = groups.into_iter().flatten().collect();
        self.nodes.splice((parent_idx + 1)..(parent_idx + 1), flat);
    }

    /// Re-derive `node`'s compact chain from disk (#1486) and return the
    /// entries of the folder it ends on: from its top folder, fold in each
    /// folder that is the only entry of the one above. Only a listed row
    /// folds (on expand, as VS Code resolves single-child folders), at one
    /// listing per level, what expanding each would have cost. A workspace
    /// root never folds: it heads its section. Stop on both sides of a
    /// symlink, keeping the link's name and badge visible and never folding a
    /// cycle (#985).
    /// `list` reads one folder. When it fails, `node` is left as the folder
    /// its chain starts at.
    fn fold_node(
        &self,
        node: &mut Node,
        list: &mut impl FnMut(&Path) -> std::io::Result<Vec<DirEntryInfo>>,
    ) -> std::io::Result<Vec<DirEntryInfo>> {
        if let Some(top) = node.path.ancestors().nth(node.folded) {
            node.path = top.to_path_buf();
        }
        node.folded = 0;
        let top = node.path.clone();
        let mut entries = list(&top)?;
        while self.compact_folders
            && node.depth > 0
            && node.symlink.is_none()
            && entries.len() == 1
            && entries[0].is_dir
            && entries[0].symlink.is_none()
        {
            let only = entries[0].path.clone();
            entries = match list(&only) {
                Ok(entries) => entries,
                Err(e) => {
                    node.path = top;
                    node.folded = 0;
                    return Err(e);
                }
            };
            node.path = only;
            node.folded += 1;
        }
        Ok(entries)
    }

    /// Re-derive row `idx`'s compact chain from disk (#1486) and return the
    /// entries of the folder it ends on.
    pub(super) fn fold(&mut self, idx: usize) -> Vec<DirEntryInfo> {
        // Split borrow: `fold_node` reads `self.compact_folders`/`self.exclude`/`self.root`,
        // while mutating only `self.nodes[idx]`.
        let mut node = std::mem::replace(
            &mut self.nodes[idx],
            Node {
                path: PathBuf::new(),
                depth: 0,
                is_dir: false,
                symlink: None,
                expanded: false,
                loaded: false,
                folded: 0,
            },
        );
        let entries = self
            .fold_node(&mut node, &mut |dir| Ok(self.read_entries(dir)))
            .unwrap_or_default();
        self.nodes[idx] = node;
        entries
    }

    fn sorted_folded_entries(
        &self,
        node: &mut Node,
        list: &mut impl FnMut(&Path) -> std::io::Result<Vec<DirEntryInfo>>,
    ) -> std::io::Result<Vec<DirEntryInfo>> {
        let mut entries = self.fold_node(node, list)?;
        entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => explorer_name_cmp(&a.path, &b.path),
        });
        Ok(entries)
    }

    pub(super) fn load_children(&mut self, idx: usize) {
        if self.nodes[idx].loaded {
            return;
        }
        let depth = self.nodes[idx].depth + 1;
        let new_nodes = child_nodes(self.fold(idx), depth);
        let insert_at = idx + 1;
        self.nodes.splice(insert_at..insert_at, new_nodes);
        self.nodes[idx].loaded = true;
    }

    /// Prepare a saved branch on the worker, reading each folder with `list`,
    /// including every folder inside a compact row. One that cannot be read
    /// stays closed, so that opening it reads it again.
    pub(super) fn restored_branch(
        &self,
        mut row: Node,
        expanded_paths: &BTreeSet<PathBuf>,
        list: &mut impl FnMut(&Path) -> std::io::Result<Vec<DirEntryInfo>>,
    ) -> std::io::Result<Vec<Node>> {
        let entries = self.sorted_folded_entries(&mut row, list)?;
        row.loaded = true;
        row.expanded = true;
        let depth = row.depth + 1;
        let mut out = vec![row];
        self.collect_children_preserving_expansion(
            entries,
            depth,
            expanded_paths,
            &BTreeSet::new(),
            &mut out,
            list,
        );
        Ok(out)
    }

    /// Recursively collect children into `out`, re-expanding those in
    /// `expanded_paths` and re-folding the collapsed compact rows whose top
    /// folder is in `folded_tops` (#1486), so callers can splice the entire
    /// refreshed subtree into `self.nodes` in a single O(N + K) move.
    fn collect_children_preserving_expansion(
        &self,
        entries: Vec<DirEntryInfo>,
        child_depth: usize,
        expanded_paths: &BTreeSet<PathBuf>,
        folded_tops: &BTreeSet<PathBuf>,
        out: &mut Vec<Node>,
        list: &mut impl FnMut(&Path) -> std::io::Result<Vec<DirEntryInfo>>,
    ) {
        for e in entries {
            let mut node = Node {
                path: e.path,
                depth: child_depth,
                is_dir: e.is_dir,
                symlink: e.symlink,
                expanded: false,
                loaded: false,
                folded: 0,
            };
            if node.is_dir
                && expanded_paths.contains(&node.path)
                && let Ok(sub) = self.sorted_folded_entries(&mut node, list)
            {
                node.expanded = true;
                node.loaded = true;
                out.push(node);
                self.collect_children_preserving_expansion(
                    sub,
                    child_depth + 1,
                    expanded_paths,
                    folded_tops,
                    out,
                    list,
                );
            } else {
                if folded_tops.contains(&node.path) {
                    let _ = self.fold_node(&mut node, list);
                }
                out.push(node);
            }
        }
    }

    /// Reload the children of the directory node at `idx`. Preserves the
    /// node's existing `expanded` state — an FS event arriving inside a
    /// folder the user just collapsed must not pop it back open. When the
    /// node is collapsed we just drop its stale children and mark it
    /// unloaded so reopening reloads fresh, skipping the directory walk
    /// entirely.
    pub fn refresh_children(&mut self, idx: usize) {
        self.refresh_children_inner(idx);
    }

    /// Core of [`Self::refresh_children`], returning `true` when `self.nodes`
    /// was touched and `false` when `idx` was already a collapsed, unloaded,
    /// non-compacted folder with no child rows to drop (#1015).
    fn refresh_children_inner(&mut self, idx: usize) -> bool {
        if idx >= self.nodes.len() || !self.nodes[idx].is_dir {
            return false;
        }
        let depth = self.nodes[idx].depth;
        let has_children = self
            .nodes
            .get(idx + 1)
            .is_some_and(|next| next.depth > depth);
        if !self.nodes[idx].expanded
            && !self.nodes[idx].loaded
            && self.nodes[idx].folded == 0
            && !has_children
        {
            return false;
        }
        let mut end = idx + 1;
        while end < self.nodes.len() && self.nodes[end].depth > depth {
            end += 1;
        }
        // Every folder an open compact row shows counts as open (#1486),
        // this row's own included: when its chain splits, the folders it
        // splits into open again, so the rows under it stay on screen.
        let expanded_paths: BTreeSet<PathBuf> = self.nodes[idx..end]
            .iter()
            .filter(|n| n.is_dir && n.expanded)
            .flat_map(Node::shown_paths)
            .map(Path::to_path_buf)
            .collect();
        let folded_tops: BTreeSet<PathBuf> = self.nodes[(idx + 1)..end]
            .iter()
            .filter(|n| !n.expanded && n.folded > 0)
            .filter_map(|n| n.shown_paths().last().map(Path::to_path_buf))
            .collect();
        let selected_path = self.selected_path().map(Path::to_path_buf);
        if self.nodes[idx].expanded {
            let mut entries = self.fold(idx);
            entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => explorer_name_cmp(&a.path, &b.path),
            });
            self.nodes[idx].loaded = true;
            let mut subtree = Vec::with_capacity(entries.len());
            self.collect_children_preserving_expansion(
                entries,
                depth + 1,
                &expanded_paths,
                &folded_tops,
                &mut subtree,
                &mut |dir| Ok(self.read_entries(dir)),
            );
            self.nodes.splice((idx + 1)..end, subtree);
        } else {
            self.nodes.drain((idx + 1)..end);
            self.nodes[idx].loaded = false;
            if self.nodes[idx].folded > 0 {
                // A collapsed compact row checks its chain too, so an entry
                // added to a folder it folds in splits it now.
                self.fold(idx);
            }
        }
        if let Some(path) = selected_path
            && let Some(new_idx) = self.row_of(&path)
        {
            self.selected = new_idx;
            self.prune_marks();
            if self.anchor >= self.nodes.len() {
                self.anchor = self.selected;
            }
            return true;
        }
        if self.selected >= self.nodes.len() {
            self.selected = self.nodes.len().saturating_sub(1);
        }
        if self.anchor >= self.nodes.len() {
            self.anchor = self.nodes.len().saturating_sub(1);
        }
        self.prune_marks();
        true
    }

    /// Return the lazily cached canonical path for a workspace `root` (#1015).
    /// Populated on demand (never during `FileTree::new` / `add_root`) so
    /// startup incurs zero extra filesystem syscalls before the first frame.
    fn cached_canon_root(&self, root: &Path) -> PathBuf {
        if let Some(cached) = self.canon_roots.borrow().get(root) {
            return cached.clone();
        }
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        self.canon_roots
            .borrow_mut()
            .insert(root.to_path_buf(), canon.clone());
        canon
    }

    /// Map a directory path to its row using a caller-supplied lookup function
    /// (either a linear scan over `self.nodes` or an O(1) bulk-refresh map),
    /// rewriting workspace-root prefixes between raw and cached canonical forms
    /// so symlinked roots (`/tmp` vs `/private/tmp`) resolve without calling
    /// `realpath()` on every folder node (#1015).
    fn resolve_dir_with(
        &self,
        path: &Path,
        mut find_exact: impl FnMut(&Path) -> Option<usize>,
    ) -> Option<usize> {
        if let Some(idx) = find_exact(path) {
            return Some(idx);
        }
        for root in self.root_paths() {
            let canon = self.cached_canon_root(root);
            if canon != root {
                if let Ok(rel) = path.strip_prefix(&canon) {
                    let rewritten = if rel.as_os_str().is_empty() {
                        root.to_path_buf()
                    } else {
                        root.join(rel)
                    };
                    if let Some(idx) = find_exact(&rewritten) {
                        return Some(idx);
                    }
                }
                if let Ok(rel) = path.strip_prefix(root) {
                    let rewritten = if rel.as_os_str().is_empty() {
                        canon.clone()
                    } else {
                        canon.join(rel)
                    };
                    if let Some(idx) = find_exact(&rewritten) {
                        return Some(idx);
                    }
                }
            }
        }
        // Fallback: a single `canonicalize()` of the lookup target handles
        // symlinked aliases or `..` segments inside or outside a known root
        // without restoring per-node `realpath()` calls across `self.nodes`.
        let canon_target = path.canonicalize().ok()?;
        if let Some(idx) = find_exact(&canon_target) {
            return Some(idx);
        }
        for root in self.root_paths() {
            let canon = self.cached_canon_root(root);
            if let Ok(rel) = canon_target.strip_prefix(&canon) {
                let rewritten = if rel.as_os_str().is_empty() {
                    root.to_path_buf()
                } else {
                    root.join(rel)
                };
                if let Some(idx) = find_exact(&rewritten) {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Build a path -> row-index map of every directory row (and every folded
    /// ancestor it shows) for O(1) lookup across a bulk refresh batch (#1015).
    fn build_dir_index(&self) -> HashMap<PathBuf, usize> {
        let mut map = HashMap::with_capacity(self.nodes.len());
        for (idx, node) in self.nodes.iter().enumerate() {
            if !node.is_dir {
                continue;
            }
            for shown in node.shown_paths() {
                map.entry(shown.to_path_buf()).or_insert(idx);
            }
        }
        map
    }

    /// Refresh a batch of changed directories (from FS watch events or
    /// polling) in O(N + M log M) time without per-node `realpath()` syscalls
    /// or per-folder map rebuilds (#1015). Collapses redundant refreshes
    /// within one compact-folder chain (#1486), prunes descendants covered by
    /// an expanded ancestor in the same batch, and refreshes remaining rows in
    /// descending index order so earlier indices never shift.
    pub fn refresh_dirs(&mut self, dirs: &[PathBuf]) {
        if dirs.is_empty() {
            return;
        }
        let dir_map = self.build_dir_index();
        let mut targets: BTreeSet<usize> = BTreeSet::new();
        for dir in dirs {
            if let Some(idx) = self.resolve_dir_with(dir, |p| dir_map.get(p).copied()) {
                targets.insert(idx);
            }
        }
        if targets.is_empty() {
            return;
        }
        // Prune targets nested under an expanded ancestor already in `targets`,
        // since refreshing that ancestor reloads all its expanded descendants.
        let mut pruned: Vec<usize> = Vec::with_capacity(targets.len());
        let mut skip_until = 0usize;
        for idx in targets {
            if idx < skip_until {
                continue;
            }
            pruned.push(idx);
            if self.nodes[idx].expanded {
                let depth = self.nodes[idx].depth;
                let mut end = idx + 1;
                while end < self.nodes.len() && self.nodes[end].depth > depth {
                    end += 1;
                }
                skip_until = end;
            }
        }
        for idx in pruned.into_iter().rev() {
            self.refresh_children_inner(idx);
        }
    }

    /// Index of the directory node whose path equals `path`, comparing both
    /// the raw stored path and root-rewritten canonical forms so this is
    /// robust to `/tmp` vs `/private/tmp` and similar symlink resolution
    /// differences without issuing `realpath()` on every folder node (#1015).
    ///
    /// A compact row (#1486) answers for every folder it folds in, so an
    /// entry added to `main` under `src/main/java` refreshes, and splits,
    /// that row.
    pub fn index_of_dir(&self, path: &Path) -> Option<usize> {
        self.resolve_dir_with(path, |target| {
            self.nodes.iter().position(|n| n.is_dir && n.shows(target))
        })
    }

    /// The row showing `path`: its own, or the compact row that folds it
    /// in (#1486).
    pub fn row_of(&self, path: &Path) -> Option<usize> {
        self.nodes.iter().position(|n| n.shows(path))
    }

    /// Turn compact folders (#1486) on or off, re-listing every root so
    /// open rows fold or split at once. Only listed folders fold, so with
    /// none open below the roots, as at launch, nothing is re-listed.
    pub fn set_compact_folders(&mut self, on: bool) {
        if self.compact_folders == on {
            return;
        }
        self.compact_folders = on;
        if !self
            .nodes
            .iter()
            .any(|n| n.depth > 0 && (n.expanded || n.folded > 0))
        {
            return;
        }
        // Bottom up, so re-listing one section leaves the earlier roots'
        // indices where they were.
        for idx in (0..self.nodes.len()).rev() {
            if self.nodes[idx].depth == 0 {
                self.refresh_children(idx);
            }
        }
    }
}

/// Given a filesystem event path and the tree's workspace root, return the
/// directory whose children should be refreshed.
///
/// * If `event_path` is the root or outside the root, returns `None`.
/// * Otherwise returns the parent directory of `event_path`. The watcher
///   layer is the one that decides whether the event is a create / remove /
///   rename; this helper is only concerned with which subtree to invalidate.
///
/// `canon_root` is `root` resolved through symlinks. The caller supplies it
/// because the watch root cannot change without a rebind, so it is resolved
/// once per bind rather than once per path of every event.
pub fn affected_dir_for_event(
    event_path: &Path,
    root: &Path,
    canon_root: &Path,
) -> Option<PathBuf> {
    // Fast path: zero syscalls. Taken only when the root is ALREADY its own
    // canonical form and the event path is spelled under it — the ordinary
    // case, and the one that was costing everything. When the root reaches
    // the tree through a symlink (a macOS TempDir under /var -> /private/var,
    // a symlinked checkout) the answer must be the resolved parent, so that
    // case falls through to the original path below and is unchanged.
    //
    // `canonicalize` is not a cheap accessor: glibc `realpath()` walks the
    // path a component at a time and issues a `readlink` per component, each
    // failing `EINVAL` on an ordinary directory. Resolving the root here for
    // every path of every event, every frame, is what made
    // `__x64_sys_readlink` 30% of process cycles and held ~210% CPU on a
    // home-dir workspace — `readlink("/root")` alone fired ~770 times a
    // second purely to re-learn that the root is not a symlink.
    if root == canon_root && event_path.starts_with(root) {
        if event_path == root {
            return None;
        }
        return event_path.parent().map(Path::to_path_buf);
    }
    let canon_event = event_path
        .canonicalize()
        .unwrap_or_else(|_| event_path.to_path_buf());
    if !canon_event.starts_with(canon_root) {
        if (event_path != root && event_path.starts_with(root))
            || (event_path != canon_root && event_path.starts_with(canon_root))
        {
            return event_path.parent().map(Path::to_path_buf);
        }
        return None;
    }
    if canon_event == canon_root {
        return None;
    }
    canon_event.parent().map(Path::to_path_buf)
}

/// Explorer order of two sibling paths: [`natural_cmp`] on their names,
/// then the raw `OsStr` names, so non-UTF-8 names whose lossy renderings
/// match still keep a fixed order.
pub(super) fn explorer_name_cmp(a: &Path, b: &Path) -> std::cmp::Ordering {
    let (a, b) = (
        a.file_name().unwrap_or_default(),
        b.file_name().unwrap_or_default(),
    );
    natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()).then_with(|| a.cmp(b))
}

/// Explorer order (#1365), VS Code's default: digit runs compare by their
/// value, so `chapter2` comes before `chapter10`, and text compares without
/// case, so `apple.py` comes before `Makefile`. Names equal that way fall
/// back to the shorter first (`v1` before `v01`, as VS Code does), then
/// their bytes (`A` before `a`), so the order is total and stable.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut x, mut y) = (a, b);
    loop {
        match (x.chars().next(), y.chars().next()) {
            (None, None) => return a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                fn take<'s>(s: &mut &'s str) -> &'s str {
                    let len = s.bytes().take_while(u8::is_ascii_digit).count();
                    let (run, rest) = s.split_at(len);
                    *s = rest;
                    run
                }
                let (m, n) = (take(&mut x), take(&mut y));
                // By value without parsing, so a 30-digit run can't
                // overflow: fewer significant digits is smaller.
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let by_value = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
                if by_value != Ordering::Equal {
                    return by_value;
                }
            }
            (Some(c), Some(d)) => {
                let by_text = if c.is_ascii() && d.is_ascii() {
                    c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase())
                } else {
                    c.to_lowercase().cmp(d.to_lowercase())
                };
                if by_text != Ordering::Equal {
                    return by_text;
                }
                x = &x[c.len_utf8()..];
                y = &y[d.len_utf8()..];
            }
        }
    }
}

//! The Search panel's Replace All on disk, over the files its hits came from.

use super::*;

use sha2::{Digest, Sha256};

/// The local-history snapshot, file identity, and digests of both versions.
/// Verify the snapshot and file identity too, in case the snapshot was pruned
/// or damaged or a different file replaced the path in the meantime.
#[derive(Clone, Debug)]
pub struct ReplacedFileUndo {
    pub path: PathBuf,
    snapshot: u64,
    before_hash: [u8; 32],
    after_len: u64,
    after_hash: [u8; 32],
    after_inode: Option<(u64, u64)>,
}

impl ReplacedFileUndo {
    pub fn original_bytes(&self, history_root: &Path) -> Option<Vec<u8>> {
        let path = crate::history::snapshot_file_in(history_root, &self.path, self.snapshot)?;
        let bytes = std::fs::read(path).ok()?;
        (digest(&bytes) == self.before_hash).then_some(bytes)
    }

    /// Restore `before_bytes` into `self.path` only if the locked file on disk
    /// still matches the exact post-replace inode, length, and SHA-256 digest (#983).
    pub fn restore_if_unchanged(
        &self,
        before_bytes: &[u8],
    ) -> Result<crate::prefs::GuardedRestore, std::io::Error> {
        crate::prefs::restore_file_if_matches(
            &self.path,
            self.after_len,
            self.after_inode,
            |now| digest(now) == self.after_hash,
            before_bytes,
        )
    }
}

/// On Unix, the `(dev, ino)` identity of `path` so hard links to the same
/// underlying file are tracked as one rollback subject (#983).
#[cfg(unix)]
pub(crate) fn file_inode(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// On Unix, the `(dev, ino)` identity of `path` without following a leaf
/// symlink, recorded right after Replace All writes so Undo never overwrites a
/// different successor file that happens to hold identical bytes (#983).
fn post_write_inode(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_file().then_some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Record of the most recent Search Replace All batch that rewrote at least
/// one file, for one-shot Undo Replace All (#983).
#[derive(Clone, Debug)]
pub struct LastReplaceAll {
    pub files: Vec<ReplacedFileUndo>,
}

/// Result of [`SearchPanel::replace_all_skipping_with_snapshot`].
#[derive(Debug, Default)]
pub struct ReplaceAllReport {
    /// Total occurrences replaced across all rewritten files.
    pub replaced: usize,
    /// Files actually rewritten on disk (`n > 0` replacements).
    pub rewritten: Vec<PathBuf>,
    /// Undo metadata for rewritten files (#983).
    pub undo_files: Vec<ReplacedFileUndo>,
    /// Hit files skipped because they were in `skip` (open with unsaved edits).
    pub skipped: Vec<PathBuf>,
    /// Links a search can read whose targets are outside every workspace root.
    pub outside: Vec<PathBuf>,
    /// Checkpoint creation failed, so the file stayed untouched.
    pub no_snapshot: Vec<PathBuf>,
    /// Hit files that could not be rewritten (non-UTF-8 or unwritable).
    pub failed: Vec<PathBuf>,
}

impl SearchPanel {
    /// Search lists each matching alias, but a bulk write must act on each
    /// target (and on Unix, each shared inode across hard links) at most once.
    /// Re-resolve on confirmation in case a link changed.
    fn replacement_targets(
        &self,
        skip: &HashSet<PathBuf>,
        report: &mut ReplaceAllReport,
    ) -> Vec<PathBuf> {
        let roots: Vec<_> = self
            .roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .collect();
        let dirty: std::collections::HashMap<_, _> = skip
            .iter()
            .filter_map(|path| path.canonicalize().ok().map(|target| (target, path)))
            .collect();
        #[cfg(unix)]
        let dirty_inodes: std::collections::HashMap<_, _> = skip
            .iter()
            .filter_map(|path| file_inode(path).map(|id| (id, path)))
            .collect();
        let mut paths = HashSet::new();
        let mut targets = HashSet::new();
        let mut skipped_open = HashSet::new();
        #[cfg(unix)]
        let mut seen_inodes = HashSet::new();
        let mut eligible = Vec::new();
        for hit in &self.hits {
            if !paths.insert(&hit.path) {
                continue;
            }
            let Ok(target) = hit.path.canonicalize() else {
                if skip.contains(&hit.path) {
                    if skipped_open.insert(hit.path.clone()) {
                        report.skipped.push(hit.path.clone());
                    }
                } else {
                    report.failed.push(hit.path.clone());
                }
                continue;
            };
            if !targets.insert(target.clone()) {
                continue;
            }
            #[cfg(unix)]
            let inode = file_inode(&target);
            #[cfg(unix)]
            let dirty_open = dirty
                .get(&target)
                .or_else(|| inode.and_then(|id| dirty_inodes.get(&id)));
            #[cfg(not(unix))]
            let dirty_open = dirty.get(&target);
            if let Some(open) = dirty_open {
                if skipped_open.insert((*open).clone()) {
                    report.skipped.push((*open).clone());
                }
            } else if !roots.iter().any(|root| target.starts_with(root)) {
                report.outside.push(hit.path.clone());
            } else if crate::search::path_in_vcs_store(&target) {
                report.failed.push(hit.path.clone());
            } else {
                #[cfg(unix)]
                if let Some(id) = inode
                    && !seen_inodes.insert(id)
                {
                    continue;
                }
                eligible.push(target);
            }
        }
        eligible
    }

    /// Replace matches in distinct workspace targets and return the count.
    #[cfg(test)]
    pub fn replace_all_on_disk(&self) -> usize {
        self.replace_all_skipping(&HashSet::new()).replaced
    }

    /// Exercise the same target selection and write as the application
    /// without a persistent history store in panel-only tests.
    #[cfg(test)]
    pub fn replace_all_skipping(&self, skip: &HashSet<PathBuf>) -> ReplaceAllReport {
        self.replace_all_skipping_with_snapshot(skip, |_, _| Some(0))
    }

    /// Preview the number of occurrences and distinct files without writing.
    #[cfg(test)]
    pub fn count_replacements(&self, skip: &HashSet<PathBuf>) -> (usize, usize) {
        let preview = self.preview_replacements(skip);
        (preview.replaced, preview.rewritten.len())
    }

    /// Count and name files for the confirmation modal without writing.
    pub fn preview_replacements(&self, skip: &HashSet<PathBuf>) -> ReplaceAllReport {
        let needle = as_typed(&self.query);
        let mut report = ReplaceAllReport::default();
        if needle.is_empty() {
            return report;
        }
        for path in self.replacement_targets(skip, &mut report) {
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|content| replace_in_text(&content, needle, &self.replace, self.opts))
            {
                Some((_, n)) if n > 0 => {
                    report.replaced += n;
                    report.rewritten.push(path);
                }
                Some(_) => {}
                None => report.failed.push(path),
            }
        }
        report
    }

    /// Replace All, skipping `skip` (files open with unsaved edits — a disk
    /// write under a dirty buffer forces the tab into conflict divergence).
    /// Before writing each matched file, invokes `snapshot_before_write` with
    /// `(path, original_bytes)` so the caller can persist a kept local-history
    /// snapshot (#983). Reports replaced count, files actually rewritten on
    /// disk, undo entries, skipped hit files, and files that could not be
    /// rewritten (non-UTF-8 or unwritable).
    pub fn replace_all_skipping_with_snapshot<F>(
        &self,
        skip: &HashSet<PathBuf>,
        mut snapshot_before_write: F,
    ) -> ReplaceAllReport
    where
        F: FnMut(&Path, &[u8]) -> Option<u64>,
    {
        let needle = as_typed(&self.query);
        if needle.is_empty() {
            return ReplaceAllReport::default();
        }
        let mut report = ReplaceAllReport::default();
        for path in self.replacement_targets(skip, &mut report) {
            let Ok(content) = std::fs::read_to_string(&path) else {
                report.failed.push(path);
                continue;
            };
            let Some((replacement, n)) =
                replace_in_text(&content, needle, &self.replace, self.opts)
            else {
                report.failed.push(path);
                continue;
            };
            if n == 0 {
                continue;
            }
            let Some(snapshot) = snapshot_before_write(&path, content.as_bytes()) else {
                report.no_snapshot.push(path);
                continue;
            };
            // History can take time. Check again before committing so an
            // external save or a newly redirected link wins the race.
            if !path.canonicalize().is_ok_and(|p| p == path)
                || !std::fs::read(&path).is_ok_and(|now| now == content.as_bytes())
                || crate::prefs::replace_file_contents(&path, replacement.as_bytes()).is_err()
            {
                report.failed.push(path);
                continue;
            }
            let after_inode = post_write_inode(&path);
            report.replaced += n;
            report.rewritten.push(path.clone());
            report.undo_files.push(ReplacedFileUndo {
                path,
                snapshot,
                before_hash: digest(content.as_bytes()),
                after_len: replacement.len() as u64,
                after_hash: digest(replacement.as_bytes()),
                after_inode,
            });
        }
        report
    }
}

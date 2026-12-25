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
    /// The file croft put there, so another with the same text is not taken
    /// for it.
    after_id: crate::guarded_replace::FileId,
}

impl ReplacedFileUndo {
    pub fn original_bytes(&self, history_root: &Path) -> Option<Vec<u8>> {
        // By the path as it was: a link put there since names another file.
        let path = crate::history::snapshot_file_in_resolved(
            history_root,
            &self.path,
            &self.path,
            self.snapshot,
        )?;
        let bytes = std::fs::read(path).ok()?;
        (digest(&bytes) == self.before_hash).then_some(bytes)
    }

    /// Put `before_bytes` back at `self.path` only if the file there is still
    /// the one Replace All wrote, with the same contents, when they land (#983).
    /// A version someone saved meanwhile is put back, or kept in local history
    /// if a newer one replaces it in turn.
    pub fn restore_if_unchanged(
        &self,
        before_bytes: &[u8],
        history_root: &Path,
    ) -> std::io::Result<Restore> {
        use crate::guarded_replace::Outcome;
        if !self.path.canonicalize().is_ok_and(|p| p == self.path) {
            return Ok(Restore::Changed);
        }
        // Another program in the middle of an in-place save says so with a
        // lock, if at all. Filesystems without locks have nothing to say.
        match std::fs::File::open(&self.path).map(|f| f.try_lock()) {
            Ok(Err(std::fs::TryLockError::WouldBlock)) => return Ok(Restore::Busy),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Restore::Changed),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let outcome = crate::guarded_replace::replace_if(
            &self.path,
            before_bytes,
            |id, now| {
                self.after_id == id
                    && now.len() as u64 == self.after_len
                    && digest(now) == self.after_hash
            },
            |theirs| {
                let millis = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                crate::history::record_kept_resolved_in(history_root, &self.path, theirs, millis)
                    .is_ok()
            },
        )?;
        Ok(match outcome {
            Outcome::Replaced { stranded, .. } => Restore::Restored { stranded },
            Outcome::Changed { stranded: None } => Restore::Changed,
            Outcome::Changed {
                stranded: Some(left),
            } => Restore::Stranded(left),
            Outcome::Refused(why) => Restore::Refused(why),
        })
    }
}

/// What Undo Replace All did with one file.
#[derive(Debug, PartialEq, Eq)]
pub enum Restore {
    /// Restored. When another program opened the replaced version meanwhile and
    /// may still write to it, it is in the file named here.
    Restored { stranded: Option<PathBuf> },
    /// Changed, moved or replaced since Replace All. Left alone.
    Changed,
    /// Changed while Undo was running, and one version is only in this file.
    Stranded(PathBuf),
    /// Another program holds a lock on it. Left alone without waiting.
    Busy,
    /// It can't be swapped safely, for this reason. Left alone; its old text
    /// is in its Timeline.
    Refused(&'static str),
}

/// On Unix, the `(dev, ino)` identity of `path` so hard links to the same
/// underlying file are tracked as one rollback subject (#983).
#[cfg(unix)]
pub fn file_inode(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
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
    /// Hit files left as they were because they can't be swapped safely, with
    /// the reason (other hard links, another owner).
    pub refused: Vec<(PathBuf, &'static str)>,
    /// Files holding a version someone saved during the replacement that could
    /// be neither put back nor kept in local history, or a replaced one that
    /// another program has open.
    pub stranded: Vec<PathBuf>,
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
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn replace_all_on_disk(&self) -> usize {
        self.replace_all_skipping(&HashSet::new()).replaced
    }

    /// Exercise the same target selection and write as the application
    /// without a persistent history store in panel-only tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn replace_all_skipping(&self, skip: &HashSet<PathBuf>) -> ReplaceAllReport {
        self.replace_all_skipping_with_snapshot(skip, |_, _| Some(0))
    }

    /// Preview the number of occurrences and distinct files without writing.
    #[cfg(any(test, feature = "test-hooks"))]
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
    ///
    /// Each file is swapped for its new version whole, and only while it still
    /// holds the text the replacement was made from: a save landing in between
    /// stays, and no failure leaves a file half written.
    pub fn replace_all_skipping_with_snapshot<F>(
        &self,
        skip: &HashSet<PathBuf>,
        snapshot_before_write: F,
    ) -> ReplaceAllReport
    where
        F: FnMut(&Path, &[u8]) -> Option<u64>,
    {
        let needle = as_typed(&self.query);
        if needle.is_empty() {
            return ReplaceAllReport::default();
        }
        let snapshot_before_write = std::cell::RefCell::new(snapshot_before_write);
        let snapshot = |path: &Path, bytes: &[u8]| snapshot_before_write.borrow_mut()(path, bytes);
        let mut report = ReplaceAllReport::default();
        for path in self.replacement_targets(skip, &mut report) {
            // Through no link: `path` is the target that was checked, and one
            // swapped in since could lead out of the workspace, and what is
            // read here goes into local history.
            let Some(content) = crate::guarded_replace::read(&path)
                .ok()
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
            else {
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
            let Some(kept) = snapshot(&path, content.as_bytes()) else {
                report.no_snapshot.push(path);
                continue;
            };
            use crate::guarded_replace::Outcome;
            let after_id = match crate::guarded_replace::replace_if(
                &path,
                replacement.as_bytes(),
                |_, now| now == content.as_bytes(),
                |theirs| snapshot(&path, theirs).is_some(),
            ) {
                Ok(Outcome::Replaced { id, stranded }) => {
                    report.stranded.extend(stranded);
                    id
                }
                Ok(Outcome::Refused(why)) => {
                    report.refused.push((path, why));
                    continue;
                }
                Ok(Outcome::Changed { stranded }) => {
                    report.stranded.extend(stranded);
                    report.failed.push(path);
                    continue;
                }
                Err(_) => {
                    report.failed.push(path);
                    continue;
                }
            };
            report.replaced += n;
            report.rewritten.push(path.clone());
            report.undo_files.push(ReplacedFileUndo {
                path,
                snapshot: kept,
                before_hash: digest(content.as_bytes()),
                after_len: replacement.len() as u64,
                after_hash: digest(replacement.as_bytes()),
                after_id,
            });
        }
        report
    }
}

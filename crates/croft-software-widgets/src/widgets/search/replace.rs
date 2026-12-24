//! The Search panel's Replace All on disk, over the files its hits came from.

use super::*;

/// Result of [`SearchPanel::replace_all_skipping`].
#[derive(Debug, Default)]
pub struct ReplaceAllReport {
    /// Total occurrences replaced across all rewritten files.
    pub replaced: usize,
    /// Files actually rewritten on disk (`n > 0` replacements).
    pub rewritten: Vec<PathBuf>,
    /// Hit files skipped because they were in `skip` (open with unsaved edits).
    pub skipped: Vec<PathBuf>,
    /// Links a search can read whose targets are outside every workspace root.
    pub outside: Vec<PathBuf>,
    /// Hit files that could not be rewritten (non-UTF-8 or unwritable).
    pub failed: Vec<PathBuf>,
}

impl SearchPanel {
    /// Search lists each matching alias, but a bulk write must act on each
    /// target at most once. Re-resolve on confirmation in case a link changed.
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
        let mut paths = HashSet::new();
        let mut targets = HashSet::new();
        let mut eligible = Vec::new();
        for hit in &self.hits {
            if !paths.insert(&hit.path) {
                continue;
            }
            let Ok(target) = hit.path.canonicalize() else {
                if skip.contains(&hit.path) {
                    report.skipped.push(hit.path.clone());
                } else {
                    report.failed.push(hit.path.clone());
                }
                continue;
            };
            if !targets.insert(target.clone()) {
                continue;
            }
            if let Some(open) = dirty.get(&target) {
                report.skipped.push((*open).clone());
            } else if !roots.iter().any(|root| target.starts_with(root)) {
                report.outside.push(hit.path.clone());
            } else if crate::search::path_in_vcs_store(&target) {
                report.failed.push(hit.path.clone());
            } else {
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
    /// Reports replaced count, files actually rewritten on disk, skipped hit
    /// files, and files that could not be rewritten (non-UTF-8 or unwritable).
    pub fn replace_all_skipping(&self, skip: &HashSet<PathBuf>) -> ReplaceAllReport {
        let needle = as_typed(&self.query);
        if needle.is_empty() {
            return ReplaceAllReport::default();
        }
        let mut report = ReplaceAllReport::default();
        for path in self.replacement_targets(skip, &mut report) {
            match replace_in_file(&path, needle, &self.replace, self.opts) {
                Some(n) => {
                    report.replaced += n;
                    if n > 0 {
                        report.rewritten.push(path);
                    }
                }
                None => report.failed.push(path),
            }
        }
        report
    }
}

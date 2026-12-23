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
    /// Hit files that could not be rewritten (non-UTF-8 or unwritable).
    pub failed: Vec<PathBuf>,
}

impl SearchPanel {
    /// Replace every match in every distinct file among the current hits with
    /// `self.replace`, honouring the active `SearchOpts`. Returns the total
    /// number of matches replaced across all files. The caller is responsible
    /// for re-running the query afterwards so the (now stale) hit list updates.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn replace_all_on_disk(&self) -> usize {
        let needle = as_typed(&self.query);
        if needle.is_empty() {
            return 0;
        }
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut total = 0usize;
        for hit in &self.hits {
            if !seen.insert(hit.path.clone()) {
                continue;
            }
            if let Some(n) = replace_in_file(&hit.path, needle, &self.replace, self.opts) {
                total += n;
            }
        }
        total
    }

    /// Count what Replace All WOULD do — `(occurrences, files)` — without
    /// writing anything. Feeds the confirmation modal (#123).
    pub fn count_replacements(&self, skip: &HashSet<PathBuf>) -> (usize, usize) {
        let needle = as_typed(&self.query);
        if needle.is_empty() {
            return (0, 0);
        }
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut occurrences = 0usize;
        let mut files = 0usize;
        for hit in &self.hits {
            if !seen.insert(hit.path.clone()) {
                continue;
            }
            if skip.contains(&hit.path) {
                // The confirmed action will not touch these; counting them
                // made the modal overpromise (#124 review).
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&hit.path) else {
                continue;
            };
            if let Some((_, n)) = replace_in_text(&content, needle, &self.replace, self.opts)
                && n > 0
            {
                occurrences += n;
                files += 1;
            }
        }
        (occurrences, files)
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
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for hit in &self.hits {
            if !seen.insert(hit.path.clone()) {
                continue;
            }
            if skip.contains(&hit.path) {
                report.skipped.push(hit.path.clone());
                continue;
            }
            match replace_in_file(&hit.path, needle, &self.replace, self.opts) {
                Some(n) => {
                    report.replaced += n;
                    if n > 0 {
                        report.rewritten.push(hit.path.clone());
                    }
                }
                None => report.failed.push(hit.path.clone()),
            }
        }
        report
    }
}

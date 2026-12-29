//! The results list: the worker's hits added in order, the counts in the header, the
//! query's error, moving the selection and scrolling, and the mode toggles.

use super::*;

impl SearchToggle {
    /// Apply a mode to the options owned by this particular search surface.
    pub fn flip(self, opts: &mut SearchOpts) -> bool {
        let flag = match self {
            Self::CaseSensitive => &mut opts.case_sensitive,
            Self::WholeWord => &mut opts.whole_word,
            Self::UseRegex => &mut opts.use_regex,
            Self::PreserveCase => &mut opts.preserve_case,
        };
        *flag = !*flag;
        *flag
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::CaseSensitive => "Match Case",
            Self::WholeWord => "Match Whole Word",
            Self::UseRegex => "Use Regular Expression",
            Self::PreserveCase => "Preserve Case",
        }
    }
}

/// Whether a hit is in `files`, or under one that is a folder. Hits come file
/// by file, so the last answer is kept.
fn is_in(files: &HashSet<PathBuf>) -> impl FnMut(&SearchHit) -> bool {
    let mut last: Option<(PathBuf, bool)> = None;
    move |hit| match &last {
        Some((path, is)) if *path == hit.path => *is,
        _ => {
            let is = hit.path.ancestors().any(|p| files.contains(p));
            last = Some((hit.path.clone(), is));
            is
        }
    }
}

impl SearchPanel {
    /// Clear the search like VS Code's "Clear Search Results": empty the query
    /// (and the replace text typed against it) and drop every hit, resetting
    /// selection and scroll. The include/exclude glob filters are intentionally
    /// preserved — they are scoping settings, not search results.
    pub fn clear_all(&mut self) {
        self.query.clear();
        self.replace.clear();
        self.carets[SearchField::Query.index()] = None;
        self.carets[SearchField::Replace.index()] = None;
        self.hits.clear();
        self.hits_revision = self.hits_revision.wrapping_add(1);
        self.selected = 0;
        self.scroll = 0;
        self.selection = None;
        self.field_selection = None;
    }

    /// Where a hit belongs in the list (#1340): by workspace root, in the
    /// order the workspace lists them, then by the path under that root,
    /// then by line. The walker is parallel, so files arrive in whatever
    /// order its threads finish them.
    pub(super) fn hit_order<'a>(&self, hit: &'a SearchHit) -> (usize, &'a Path, usize) {
        let roots = if self.roots.is_empty() {
            std::slice::from_ref(&self.root)
        } else {
            self.roots.as_slice()
        };
        // The deepest root that holds it, as the row label picks.
        let owner = roots
            .iter()
            .enumerate()
            .filter(|(_, r)| hit.path.starts_with(r))
            .max_by_key(|(_, r)| r.components().count());
        match owner {
            Some((i, r)) => (
                i,
                hit.path.strip_prefix(r).unwrap_or(&hit.path),
                hit.line_no,
            ),
            None => (usize::MAX, hit.path.as_path(), hit.line_no),
        }
    }

    /// Take in streamed hits, each landing in its final place
    /// ([`Self::hit_order`]) so the list reads the same however the walk
    /// went. The selection stays on its hit.
    ///
    /// This runs on the UI thread for every drain while a scan streams
    /// (#2007), so its cost must not grow with the hits already listed: each
    /// arriving file finds its place by binary search, and the listed hits
    /// are only moved, never compared one by one. Comparing every listed hit
    /// on each drain made a broad query's results crawl in, the UI busier
    /// with each file that arrived.
    ///
    /// While the user is aiming at a row ([`Self::aiming`]) the hits wait at
    /// the end of the list instead, so nothing they could click moves.
    pub fn add_hits(&mut self, batch: Vec<SearchHit>) {
        if batch.is_empty() {
            return;
        }
        if !self.aiming() {
            self.settle_hits();
            self.merge_hits(batch);
        } else {
            let len = self.hits.len();
            self.unsorted_from = Some(self.unsorted_from.map_or(len, |n| n.min(len)));
            self.hits.extend(batch);
            self.hits_revision = self.hits_revision.wrapping_add(1);
        }
    }

    /// Whether the rows must hold still (#3282): the pointer came onto the
    /// results during this run, or an arrow key chose one while it scans.
    pub fn aiming(&self) -> bool {
        self.pointed || (self.picked && self.progress == SearchProgress::Running)
    }

    /// A new run starts with an empty list and nothing aimed at: a pointer
    /// that only rests over the panel while the query is typed holds nothing.
    pub fn begin_run(&mut self) {
        self.run += 1;
        self.progress = SearchProgress::Running;
        self.hits.clear();
        self.selected = 0;
        self.scroll = 0;
        self.unsorted_from = None;
        self.pointed = false;
        self.picked = false;
    }

    /// The pointer moved to `(col, row)`, or `None` when the panel is not
    /// what is shown there.
    pub fn pointer_moved(&mut self, at: Option<(u16, u16)>) {
        let inner = self.last_inner;
        let top = inner.y.saturating_add(self.results_start_offset);
        self.pointed = at.is_some_and(|(col, row)| {
            (inner.x..inner.right()).contains(&col) && (top..inner.bottom()).contains(&row)
        });
        self.pointed_at = self.pointed.then(std::time::Instant::now);
    }

    /// Until when the pointer, which moved over the results, may be on its way
    /// to a click. One left there while its hit is edited is not.
    pub fn pointed_until(&self) -> Option<std::time::Instant> {
        self.pointed_at
            .map(|at| at + std::time::Duration::from_secs(1))
    }

    /// Put the hits that waited for the user to finish aiming in their
    /// places. The selection stays on its hit, and a scrolled list on its
    /// top row. True when there were any.
    pub fn settle_hits(&mut self) -> bool {
        let Some(from) = self.unsorted_from.take() else {
            return false;
        };
        let waiting = self.hits.split_off(from.min(self.hits.len()));
        if waiting.is_empty() {
            return false;
        }
        let viewport = self.results_viewport_height();
        let in_view = (self.scroll..self.scroll + viewport).contains(&self.selected);
        // One that waited is found again by where it is; the merge follows
        // the ones that were already sorted.
        // A multi-line search can list several matches of one line.
        let column = |h: &SearchHit| h.multiline.as_ref().map(|m| m.column);
        let find = |i: usize| {
            i.checked_sub(from)
                .and_then(|i| waiting.get(i))
                .map(|h| (h.path.clone(), h.line_no, column(h)))
        };
        let (selected, top) = (find(self.selected), find(self.scroll));
        self.merge_hits(waiting);
        let place = |(path, line, col): (PathBuf, usize, Option<usize>)| {
            self.hits
                .iter()
                .position(|h| h.path == path && h.line_no == line && column(h) == col)
        };
        let (selected, top) = (selected.and_then(place), top.and_then(place));
        self.selected = selected.unwrap_or(self.selected);
        self.scroll = top.unwrap_or(self.scroll);
        if in_view {
            self.ensure_selected_visible();
        }
        true
    }

    /// How many multi-line hits, which a run lists only so many of, are not in
    /// `files` or under those that are folders.
    pub fn multiline_hits_outside(&self, files: &HashSet<PathBuf>) -> usize {
        let mut in_files = is_in(files);
        let multiline = self.hits.iter().filter(|h| h.multiline.is_some());
        multiline.filter(|h| !in_files(h)).count()
    }

    /// Put `found` in the place of the hits listed in `files`, and in what is
    /// under those that are folders (#3305). The selection stays on its hit
    /// and a scrolled list on its top row, or on the next one left. True when
    /// the list changed.
    pub fn replace_file_hits(
        &mut self,
        files: &HashSet<PathBuf>,
        mut found: Vec<SearchHit>,
    ) -> bool {
        self.settle_hits();
        let mut in_files = is_in(files);
        let (mut kept, mut old) = (Vec::with_capacity(self.hits.len()), Vec::new());
        let (mut selected, mut top) = (0, 0);
        for (i, hit) in std::mem::take(&mut self.hits).into_iter().enumerate() {
            if in_files(&hit) {
                old.push((i, hit));
                continue;
            }
            selected += usize::from(i < self.selected);
            top += usize::from(i < self.scroll);
            kept.push(hit);
        }
        found.sort_by_cached_key(|h| {
            let (root, rel, line) = self.hit_order(h);
            (root, rel.to_path_buf(), line)
        });
        if old.iter().map(|(_, hit)| hit).eq(&found) {
            for (i, hit) in old {
                kept.insert(i, hit);
            }
            self.hits = kept;
            return false;
        }
        // The nearest hit of the same text in the file: an edit above it moves
        // its line.
        let place = |i: usize| {
            let (_, was) = old.iter().find(|(at, _)| *at == i)?;
            let same = |h: &&SearchHit| h.path == was.path && h.line_text == was.line_text;
            let by = |h: &&SearchHit| h.line_no.abs_diff(was.line_no);
            let hit = found.iter().filter(same).min_by_key(by)?;
            Some((hit.path.clone(), hit.line_no))
        };
        let places = (place(self.selected), place(self.scroll));
        self.hits = kept;
        self.hits_revision = self.hits_revision.wrapping_add(1);
        let scrolled = self.scroll > 0;
        (self.selected, self.scroll) = (selected, top);
        self.merge_hits(found);
        let now = |place: Option<(PathBuf, usize)>| {
            let (path, line) = place?;
            let at = |h: &SearchHit| h.path == path && h.line_no == line;
            self.hits.iter().position(at)
        };
        let (selected, top) = (now(places.0), now(places.1));
        let last = self.hits.len().saturating_sub(1);
        self.selected = selected.unwrap_or(self.selected).min(last);
        let furthest = self
            .hits
            .len()
            .saturating_sub(self.results_viewport_height());
        self.scroll = match scrolled {
            true => top.unwrap_or(self.scroll).min(furthest),
            false => 0,
        };
        true
    }

    /// Merge `batch` into the sorted list.
    fn merge_hits(&mut self, mut batch: Vec<SearchHit>) {
        if batch.is_empty() {
            return;
        }
        batch.sort_by_cached_key(|h| {
            let (root, rel, line) = self.hit_order(h);
            (root, rel.to_path_buf(), line)
        });
        let old = std::mem::take(&mut self.hits);
        let selected = (self.selected < old.len()).then_some(self.selected);
        // The top row of a scrolled list stays put too (#3282); an unscrolled
        // one stays at its start.
        let top = (self.scroll > 0 && self.scroll < old.len()).then_some(self.scroll);
        let mut merged = Vec::with_capacity(old.len() + batch.len());
        let mut rest = old.into_iter();
        // How many of the listed hits are already in `merged`.
        let mut moved = 0usize;
        let mut prev_path: Option<PathBuf> = None;
        for hit in batch {
            let pending = rest.as_slice();
            // The batch is sorted, so every pending hit sorts after the
            // previous arrival. When that was this same file, a pending hit
            // of another file is past this whole file: only one of this file
            // can still go first, and the search is skipped without it.
            let same_file = prev_path.as_deref() == Some(hit.path.as_path());
            let n = if same_file && pending.first().is_none_or(|o| o.path != hit.path) {
                0
            } else {
                // A listed hit stays ahead of an equal one arriving.
                let key = self.hit_order(&hit);
                pending.partition_point(|o| self.hit_order(o) <= key)
            };
            if let Some(s) = selected
                && (moved..moved + n).contains(&s)
            {
                self.selected = merged.len() + (s - moved);
            }
            if let Some(s) = top
                && (moved..moved + n).contains(&s)
            {
                self.scroll = merged.len() + (s - moved);
            }
            merged.extend(rest.by_ref().take(n));
            moved += n;
            if !same_file {
                prev_path = Some(hit.path.clone());
            }
            merged.push(hit);
        }
        if let Some(s) = selected
            && s >= moved
        {
            self.selected = merged.len() + (s - moved);
        }
        if let Some(s) = top
            && s >= moved
        {
            self.scroll = merged.len() + (s - moved);
        }
        merged.extend(rest);
        self.hits = merged;
        self.hits_revision = self.hits_revision.wrapping_add(1);
    }

    /// `query_error` for the current query and toggles, compiled once per
    /// change rather than on every frame.
    pub fn query_error(&mut self) -> Option<String> {
        let fresh = matches!(&self.query_error_memo,
            Some((q, o, _)) if *q == self.query && *o == self.opts);
        if !fresh {
            let error = query_error(&self.query, self.opts);
            self.query_error_memo = Some((self.query.clone(), self.opts, error));
        }
        self.query_error_memo
            .as_ref()
            .and_then(|(_, _, e)| e.clone())
    }

    /// Run the current query, store the results, and reset selection.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn run_query(&mut self) {
        self.hits.clear();
        self.hits_revision = self.hits_revision.wrapping_add(1);
        self.add_hits(search_workspace(&self.root, &self.query, self.opts));
        self.progress = SearchProgress::Finished;
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn move_up(&mut self) {
        self.picked = true;
        if self.selected > 0 {
            self.selected -= 1;
        }
        self.ensure_selected_visible();
    }

    pub fn move_down(&mut self) {
        self.picked = true;
        if self.selected + 1 < self.hits.len() {
            self.selected += 1;
        }
        self.ensure_selected_visible();
    }

    /// Pull `scroll` so the current `selected` row sits inside the viewport.
    /// Only invoked from keyboard-driven moves; wheel scroll and scrollbar
    /// drag must NOT call this - the user's wheel position is sacrosanct
    /// and selection trails wherever they put it.
    pub(super) fn ensure_selected_visible(&mut self) {
        let viewport = self.results_viewport_height();
        if viewport == 0 {
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + viewport {
            self.scroll = self.selected + 1 - viewport;
        }
    }

    pub fn scroll_up(&mut self, rows: usize) {
        self.scroll = self.scroll.saturating_sub(rows);
    }

    pub fn scroll_down(&mut self, rows: usize) {
        let viewport = self.results_viewport_height();
        let max_scroll = self.hits.len().saturating_sub(viewport);
        self.scroll = self.scroll.saturating_add(rows).min(max_scroll);
    }

    /// Map a track-y from a scrollbar click/drag back into a scroll offset.
    pub fn scroll_to_bar_y(&mut self, y: u16) -> bool {
        let viewport = self.results_viewport_height();
        let Some(metrics) = crate::widgets::scrollbar::vertical_metrics(
            self.last_scrollbar,
            self.hits.len(),
            viewport,
            self.scroll,
        ) else {
            return false;
        };
        let new_scroll = crate::widgets::scrollbar::scroll_for_y(metrics, y);
        let max_scroll = self.hits.len().saturating_sub(viewport);
        self.scroll = new_scroll.min(max_scroll);
        true
    }

    pub(super) fn results_viewport_height(&self) -> usize {
        // Results start at `results_start_offset` rows below `inner.y`. That
        // offset is recomputed each render and grows when the Replace row or
        // the include/exclude detail rows are expanded.
        let inner = self.last_inner;
        if inner.height == 0 {
            return 0;
        }
        let results_top = self.results_start_offset;
        if inner.height <= results_top {
            return 0;
        }
        (inner.height - results_top) as usize
    }

    pub fn selected_hit(&self) -> Option<&SearchHit> {
        self.hits.get(self.selected)
    }

    /// Flip one of the mode toggles (`Aa` / `ab` / `.*`, and the replace
    /// row's `AB`), from a click or `Alt+C` / `Alt+W` / `Alt+R` / `Alt+P`
    /// (#860, #1612). Returns the new state.
    pub fn toggle_opt(&mut self, toggle: SearchToggle) -> bool {
        toggle.flip(&mut self.opts)
    }

    /// `(results, files)` for the header: every occurrence counts, two on
    /// one line being two results, as in VS Code and the Replace All
    /// confirmation (#860).
    pub fn result_counts(&self) -> (usize, usize) {
        let hits_len = self.hits.len();
        if hits_len == 0 {
            return (0, 0);
        }
        let hits_ptr = self.hits.as_ptr() as usize;
        let first_matches = self.hits[0].matches;
        let last_matches = self.hits[hits_len - 1].matches;
        let first_path = self.hits[0].path.as_path();
        let last_path = self.hits[hits_len - 1].path.as_path();
        if let Some(c) = self.counts_cache.borrow().as_ref()
            && c.revision == self.hits_revision
            && c.hits_len == hits_len
            && c.hits_ptr == hits_ptr
            && c.first_matches == first_matches
            && c.last_matches == last_matches
            && c.first_path.as_deref() == Some(first_path)
            && c.last_path.as_deref() == Some(last_path)
        {
            return c.counts;
        }
        let results = self.hits.iter().map(|h| h.matches).sum();
        // Drawn on every render, so a path is hashed once per run of hits
        // rather than once per hit: a file's hits arrive together, and one
        // whose hits come in more than one run still counts once.
        let files = self
            .hits
            .first()
            .into_iter()
            .chain(
                self.hits
                    .windows(2)
                    .filter(|w| w[0].path != w[1].path)
                    .map(|w| &w[1]),
            )
            .map(|h| &h.path)
            .collect::<HashSet<_>>()
            .len();
        let counts = (results, files);
        *self.counts_cache.borrow_mut() = Some(ResultCountsCache {
            revision: self.hits_revision,
            hits_len,
            hits_ptr,
            first_matches,
            last_matches,
            first_path: Some(first_path.to_path_buf()),
            last_path: Some(last_path.to_path_buf()),
            counts,
        });
        counts
    }
}

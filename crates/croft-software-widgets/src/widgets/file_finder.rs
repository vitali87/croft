mod paths;
pub use paths::{PathAction, PathLoader, path_loader};

use crate::file_index::FileEntry;
use crate::widgets::picker_colours;
use crate::widgets::picker_query;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_RESULTS: usize = 40;
/// The most bytes one `:line` check reads to count the lines of the files a
/// query matches (#2127). A file past it is left in the list, as an
/// unknown, rather than read on.
const LINE_COUNT_BUDGET: u64 = 32 * 1024 * 1024;
/// The most matches one `:line` check looks at, in rank order (#2127). A
/// common name can match thousands of files; the ranking keeps this many,
/// so a file that has the line is found past the first page of matches.
const LINE_CHECK_MAX_FILES: usize = 2_000;
/// How long a keystroke waits for its `:line` check before drawing the
/// matches unchecked (#2127). A local disk answers well inside it, so the
/// list does not flicker; a stalled network mount cannot hold the keystroke
/// past it, and its answer is applied when it comes.
const LINE_CHECK_WAIT: std::time::Duration = std::time::Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    Subsequence = 1,
    PathSubstring = 2,
    FilenameSubstring = 3,
    FilenamePrefix = 4,
    ExactFilename = 5,
}

#[derive(Clone, Debug)]
pub struct ScoredResult {
    pub entry: FileEntry,
}

/// Where in the picked file to land, parsed off the end of the query
/// (#472): `name:236`, `name:236:7` or `name:236-239`. Lines and columns
/// are one-based as typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineHint {
    pub line: usize,
    pub end: Option<usize>,
    pub col: Option<usize>,
}

/// Which picker `FileFinder` is serving (#1498).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileFinderMode {
    /// Quick Open (`Cmd/Ctrl+P`): fuzzy-searches workspace files, and resolves
    /// explicit filesystem paths (`/`, `~/`, `./`, `../`).
    #[default]
    QuickOpen,
    /// `File: Open File…`: filesystem path picker for files (drills into
    /// directories on Enter or Tab).
    OpenFile,
    /// `File: Open Folder…`: filesystem path picker for directories only (Tab
    /// drills in, Enter opens the selected folder as workspace root).
    OpenFolder,
}

#[derive(Default)]
pub struct FileFinder {
    pub query: String,
    pub cursor: usize,
    pub entries: Arc<Vec<FileEntry>>,
    pub results: Vec<ScoredResult>,
    pub selected: usize,
    pub scroll: usize,
    pub last_rect: Rect,
    pub last_inner_height: u16,
    /// Which picker mode is active (`QuickOpen`, `OpenFile`, `OpenFolder`).
    pub mode: FileFinderMode,
    /// Base directory for resolving relative paths (`./`, `../`, or bare names
    /// in `OpenFile`/`OpenFolder` modes).
    base_dir: Option<PathBuf>,
    pending_path: Option<paths::Pending>,
    path_hint: Option<LineHint>,
    /// Where the terminal's caret goes in the query, set by a `surfaces`
    /// theme's render (which draws no caret of its own); `None` on a boxed
    /// theme, whose caret is a painted block.
    pub last_caret: Option<(u16, u16)>,
    /// Said above the list when no match has the line a `:line` query names
    /// (#2127), so the list shows every match, longest first.
    pub notice: Option<String>,
    /// Lines counted in files a `:line` query listed, kept while the file's
    /// size and time are unchanged so each keystroke reads a file once.
    line_counts: HashMap<PathBuf, LineCount>,
    /// Lines in the text files open in the editor, which a pick opens as
    /// they are, unsaved edits and all: a `:line` query counts these rather
    /// than what is saved (#2127). Set by the app when the finder opens.
    open_lines: HashMap<PathBuf, usize>,
    /// The `:line` check counting off the UI thread, if one is running.
    line_check: Option<LineCheck>,
    /// The files the last `:line` query ranked for its check, so an open
    /// buffer's change reruns the check only when it is one of them.
    line_candidates: Vec<PathBuf>,
    /// Bumped by every check started, so an older query's answer is never
    /// applied to a newer one.
    line_check_generation: u64,
    /// The thread the checks run on, started by the first one.
    line_worker: Option<LineWorker>,
    /// Small stack of recent single-term `(needle, matching_indices)` entries
    /// (up to 8) for incremental prefix narrowing on both forward typing and
    /// Backspace without rescanning the whole file index.
    prefix_cache: Vec<(String, Vec<u32>)>,
}

/// A `:line` check running on its own thread (#2127): the matches it is
/// checking, best first. Its answer comes back on the worker's channel.
struct LineCheck {
    generation: u64,
    needed: usize,
    candidates: Vec<ScoredResult>,
    /// More files matched than the ranking kept.
    more_matched: bool,
}

/// What a `:line` check found.
struct LineCheckDone {
    generation: u64,
    /// The lines of each candidate checked, in rank order, counted no
    /// further than the line asked for; `None` for one it could not tell.
    /// Shorter than the candidates when the check stopped early: a page of
    /// them reached the line, or a newer query replaced it.
    lines: Vec<Option<usize>>,
    /// Counts read from disk, for the cache.
    counted: Vec<(PathBuf, LineCount)>,
}

/// One candidate as a `:line` check gets it: its lines when it is open in
/// the editor, else what the cache holds for it.
struct LineJob {
    path: PathBuf,
    open: Option<usize>,
    cached: Option<LineCount>,
}

/// One query's `:line` check, as the worker takes it.
struct LineBatch {
    generation: u64,
    jobs: Vec<LineJob>,
    needed: usize,
}

/// What the finder and its worker thread share: the one query waiting to be
/// checked, and whether the finder has gone.
#[derive(Default)]
struct WorkerSlot {
    next: Option<LineBatch>,
    closed: bool,
}

/// The one thread a Quick Open counts lines on (#2127). It holds at most one
/// query waiting, and a newer query replaces it: a file on a stalled network
/// mount blocks this thread alone, and keystrokes typed meanwhile leave one
/// query to check when it is free, not a thread each. A check a newer query
/// replaced stops at the next file, as does one whose finder has gone, so
/// the thread ends once the file it is reading is done. Every check answers
/// on one channel, kept for the finder's life, so even a check cut short
/// fills the cache, and the next one starts from what it read.
struct LineWorker {
    shared: Arc<(Mutex<WorkerSlot>, std::sync::Condvar)>,
    answers: std::sync::mpsc::Receiver<LineCheckDone>,
}

impl LineWorker {
    /// Start the thread, or `None` when the system will not give one: the
    /// matches are then listed unchecked rather than the app stopping.
    fn start() -> Option<Self> {
        let shared = Arc::new((Mutex::new(WorkerSlot::default()), std::sync::Condvar::new()));
        let theirs = Arc::clone(&shared);
        let (tx, answers) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name(String::from("quick-open-lines"))
            .spawn(move || run_line_worker(&theirs, &tx))
            .ok()?;
        Some(Self { shared, answers })
    }

    /// Queue `batch`, in place of any query still waiting.
    fn submit(&self, batch: LineBatch) {
        let (slot, wake) = &*self.shared;
        slot.lock().unwrap_or_else(|e| e.into_inner()).next = Some(batch);
        wake.notify_one();
    }
}

impl Drop for LineWorker {
    fn drop(&mut self) {
        let (slot, wake) = &*self.shared;
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.closed = true;
        slot.next = None;
        wake.notify_one();
    }
}

/// The worker thread: check each query handed over, newest first, until the
/// finder goes. A check stops early once a newer query waits or the finder
/// has gone, and answers with what it counted so far.
fn run_line_worker(
    shared: &(Mutex<WorkerSlot>, std::sync::Condvar),
    answers: &std::sync::mpsc::Sender<LineCheckDone>,
) {
    let (slot, wake) = shared;
    let replaced = || {
        let slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.closed || slot.next.is_some()
    };
    loop {
        let batch = {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if slot.closed {
                    return;
                }
                if let Some(batch) = slot.next.take() {
                    break batch;
                }
                slot = wake.wait(slot).unwrap_or_else(|e| e.into_inner());
            }
        };
        let (lines, counted) = check_lines(batch.jobs, batch.needed, &replaced);
        let sent = answers.send(LineCheckDone {
            generation: batch.generation,
            lines,
            counted,
        });
        if sent.is_err() {
            return;
        }
    }
}

/// What counting a file's lines found (#2127).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineCount {
    /// The lines found, counting no further than the line asked for.
    lines: usize,
    /// The whole file was read: `lines` is all it has.
    complete: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileFinder {
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn new(entries: Arc<Vec<FileEntry>>) -> Self {
        Self::build(entries, FileFinderMode::QuickOpen, None)
    }

    /// Quick Open anchored at `base_dir` so relative path queries (`./`, `../`)
    /// resolve against the active workspace root (#1498).
    pub fn with_base_dir(entries: Arc<Vec<FileEntry>>, base_dir: PathBuf) -> Self {
        Self::build(entries, FileFinderMode::QuickOpen, Some(base_dir))
    }

    /// Filesystem path picker for **File: Open File…** or **File: Open Folder…**
    /// (#1498), seeded from `base_dir`.
    pub fn for_path_mode(mode: FileFinderMode, base_dir: PathBuf) -> Self {
        Self::build(Arc::new(Vec::new()), mode, Some(base_dir))
    }

    fn build(
        entries: Arc<Vec<FileEntry>>,
        mode: FileFinderMode,
        base_dir: Option<PathBuf>,
    ) -> Self {
        let mut me = Self {
            query: String::new(),
            cursor: 0,
            entries,
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            last_rect: Rect::default(),
            last_inner_height: 0,
            mode,
            base_dir,
            pending_path: None,
            path_hint: None,
            last_caret: None,
            notice: None,
            line_counts: HashMap::new(),
            open_lines: HashMap::new(),
            line_check: None,
            line_candidates: Vec::new(),
            line_check_generation: 0,
            line_worker: None,
            prefix_cache: Vec::new(),
        };
        me.refresh_results();
        me
    }

    /// Whether the current query is being resolved directly against the
    /// filesystem (explicit `/`, `~/`, `./`, `../` in Quick Open, or any query
    /// in `OpenFile` / `OpenFolder` mode).
    pub fn is_path_mode(&self) -> bool {
        if self.mode != FileFinderMode::QuickOpen {
            return true;
        }
        let (file_part, _) = split_line_hint(&self.query);
        paths::is_fs_path_query(file_part)
    }

    /// The lines of each text buffer a pick would open (#2127), for a
    /// `:line` query to count instead of the saved file. The app hands these
    /// over on every tick while Quick Open is up, since a buffer can change
    /// behind it: a reload from disk, an agent's or a collab peer's edit.
    /// Only a change to a file the `:line` query ranked reruns the check:
    /// an edit to any other (an agent writing elsewhere) changes nothing it
    /// lists, so a stream of them cannot keep restarting it. The row picked
    /// stays picked if it is still listed. True when the list changed.
    pub fn set_open_lines(&mut self, open: HashMap<PathBuf, usize>) -> bool {
        if open == self.open_lines {
            return false;
        }
        let before = std::mem::replace(&mut self.open_lines, open);
        self.line_counts
            .retain(|path, _| !self.open_lines.contains_key(path));
        let changed = |path: &PathBuf| before.get(path) != self.open_lines.get(path);
        if self.line_hint().is_none() || !self.line_candidates.iter().any(changed) {
            return false;
        }
        self.rerun_keeping_the_pick();
        true
    }

    /// Rerun the query, unchanged, against what changed behind it: the file
    /// index or an open buffer's lines (#2127). The row picked stays picked
    /// while its file is listed. A `:line` check is not waited for. While it
    /// runs, the list on screen stays, rather than the unchecked best
    /// matches, which need not hold the row picked: Enter meanwhile opens
    /// that row, and the answer keeps it picked if it is still listed. An
    /// empty list, as before the first index lands, has no row to keep, so
    /// the unchecked matches are drawn at once.
    fn rerun_keeping_the_pick(&mut self) {
        let chosen = self.selected_entry().map(|e| e.path.clone());
        let shown = (
            std::mem::take(&mut self.results),
            self.selected,
            self.scroll,
            self.notice.take(),
        );
        self.refresh_results_waiting(std::time::Duration::ZERO);
        if self.line_check.is_some() && chosen.is_some() {
            (self.results, self.selected, self.scroll, self.notice) = shown;
            return;
        }
        // A row whose file is no longer listed keeps its place, inside the
        // list.
        self.selected = chosen
            .and_then(|p| self.results.iter().position(|r| r.entry.path == p))
            .unwrap_or_else(|| shown.1.min(self.results.len().saturating_sub(1)));
        self.scroll = self.scroll.min(self.selected);
    }

    /// Apply the `:line` checks' answers that have come. True when the list
    /// changed, so the frame is redrawn.
    pub fn poll_line_check(&mut self) -> bool {
        let mut changed = false;
        while let Some(worker) = self.line_worker.as_ref() {
            match worker.answers.try_recv() {
                Ok(done) => changed |= self.apply_line_check(done),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // The thread is gone: the matches stay listed unchecked,
                // and the next `:line` query starts another.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.line_worker = None;
                    self.line_check = None;
                    break;
                }
            }
        }
        changed
    }

    /// Apply answers as they come, for up to `wait`, until the running
    /// check's own lands.
    fn await_line_check(&mut self, wait: std::time::Duration) {
        let deadline = std::time::Instant::now() + wait;
        while self.line_check.is_some() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Some(done) = self
                .line_worker
                .as_ref()
                .and_then(|w| w.answers.recv_timeout(left).ok())
            else {
                return;
            };
            self.apply_line_check(done);
        }
    }

    /// Wait for the running `:line` check's answer and apply it, for a test
    /// that asserts what the check decides.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn finish_line_check(&mut self) {
        while self.line_check.is_some() {
            let Some(done) = self
                .line_worker
                .as_ref()
                .and_then(|w| w.answers.recv().ok())
            else {
                return;
            };
            self.apply_line_check(done);
        }
    }

    pub fn set_query(&mut self, q: &str) {
        if q == self.query {
            return;
        }
        self.query = q.to_string();
        self.cursor = self.query.chars().count();
        self.refresh_results();
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn replace_entries(&mut self, entries: Arc<Vec<FileEntry>>) {
        if Arc::ptr_eq(&self.entries, &entries) {
            return;
        }
        self.entries = entries;
        self.prefix_cache.clear();
        if !self.is_path_mode() {
            self.rerun_keeping_the_pick();
        }
    }

    pub fn push_char(&mut self, c: char) {
        picker_query::insert(&mut self.query, &mut self.cursor, c);
        self.refresh_results();
        self.selected = 0;
        self.scroll = 0;
    }

    /// Insert a pasted string at the caret and refresh results once.
    pub fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        for c in text.chars() {
            picker_query::insert(&mut self.query, &mut self.cursor, c);
        }
        self.refresh_results();
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn pop_char(&mut self) {
        if !picker_query::backspace(&mut self.query, &mut self.cursor) {
            return;
        }
        self.refresh_results();
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn delete_char(&mut self) {
        if !picker_query::delete(&mut self.query, self.cursor) {
            return;
        }
        self.refresh_results();
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn move_cursor_left(&mut self) {
        picker_query::left(&mut self.cursor);
    }

    pub fn move_cursor_right(&mut self) {
        picker_query::right(&self.query, &mut self.cursor);
    }

    pub fn move_cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_cursor_end(&mut self) {
        picker_query::end(&self.query, &mut self.cursor);
    }

    pub fn select_next(&mut self) {
        if self.results.is_empty() {
            return;
        }
        if self.selected + 1 < self.results.len() {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    /// The line suffix typed after the file part of the query, if any.
    /// Folders never take a `:line` hint.
    pub fn line_hint(&self) -> Option<LineHint> {
        if self.is_path_mode() {
            return self.path_hint;
        }
        split_line_hint(&self.query).1
    }

    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.results.get(self.selected).map(|r| &r.entry)
    }

    /// The result index at screen row `y`, if `y` lands on a visible row.
    /// The list body starts three rows below `last_rect.y` (top border, the
    /// query prompt, then the separator) and runs `last_inner_height` rows,
    /// so this stays in lock-step with [`render_file_finder`]. Used to map
    /// a mouse click to a result row.
    pub fn row_index_at(&self, y: u16) -> Option<usize> {
        let list_top = self.last_rect.y.saturating_add(3);
        if y < list_top || y - list_top >= self.last_inner_height {
            return None;
        }
        let idx = self.scroll + (y - list_top) as usize;
        (idx < self.results.len()).then_some(idx)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn visible_results(&self) -> &[ScoredResult] {
        &self.results
    }

    fn refresh_results(&mut self) {
        self.refresh_results_waiting(LINE_CHECK_WAIT);
    }

    /// [`Self::refresh_results`], waiting `wait` for a `:line` check's
    /// answer; none leaves it for [`Self::poll_line_check`].
    fn refresh_results_waiting(&mut self, wait: std::time::Duration) {
        // Only the file part takes part in matching: `alpha:236-239` names
        // alpha.rs and a place in it, and a needle carrying the suffix would
        // match nothing at all (#472). Folder picking never strips `:line`.
        self.notice = None;
        self.line_check = None;
        self.line_candidates.clear();
        self.pending_path = None;
        self.path_hint = None;
        if self.is_path_mode() {
            self.results.clear();
            self.pending_path = Some(paths::Pending::new(self));
            return;
        }
        let (file_part, hint) = split_line_hint(&self.query);
        let mut needle: String = file_part.trim().to_lowercase();
        // A hint with no file (`:236`) names a line in nothing: listing every
        // file and opening the first at that line would be a surprise, so it
        // matches nothing, as it did before hints existed. The cut, not a
        // finished hint, is the test: `:236-` and a bare `:` have no file
        // part either, and listing every file for them would flip the list
        // from empty to everything between two keystrokes. Decided before
        // the exact-name pass below, which these queries can never need.
        let cut = file_part.len() != self.query.trim_end().len();
        if needle.is_empty() && (hint.is_some() || cut) {
            self.results = Vec::new();
            return;
        }
        // A trailing `:` (or a half-typed hint) is also how a real file name
        // can end on Linux. When a file is named exactly what was typed, the
        // query is that name and is matched literally; otherwise the file
        // part goes on matching while the user types the rest of the hint.
        // The exact-name check is a second pass over the corpus, taken only
        // on the keystrokes where the query was cut (`alpha:`, `alpha:23-`);
        // it short-circuits on a hit and costs one traversal on a miss.
        if hint.is_none() {
            let raw = self.query.trim().to_lowercase();
            if raw != needle && entries_have_filename(&self.entries, &raw) {
                needle = raw;
            }
        }
        if needle.is_empty() {
            let mut scored: Vec<ScoredResult> = Vec::with_capacity(MAX_RESULTS);
            for entry in self.entries.iter().take(MAX_RESULTS) {
                scored.push(ScoredResult {
                    entry: entry.clone(),
                });
            }
            scored.sort_by(|a, b| a.entry.rel.cmp(&b.entry.rel));
            self.results = scored;
            return;
        }
        let entries: &[FileEntry] = &self.entries;
        // A `:line` query ranks more than a page of matches, so the check
        // can find the files that have the line further down (#2127).
        let keep = if hint.is_some() {
            LINE_CHECK_MAX_FILES
        } else {
            MAX_RESULTS
        };
        let prepared = PreparedNeedle::new(&needle);
        // Incremental prefix narrowing: search our small prefix stack (up to 8
        // recent single-term queries) for the longest cached prefix of `needle`.
        // Forward typing narrows incrementally, and Backspace hits the earlier
        // prefix entry without rescanning the full corpus.
        let narrow_idx = if !prepared.has_ws {
            self.prefix_cache
                .iter()
                .enumerate()
                .filter(|(_, (cached, indices))| {
                    !cached.is_empty() && needle.starts_with(cached.as_str()) && !indices.is_empty()
                })
                .max_by_key(|(_, (cached, _))| cached.len())
                .map(|(i, _)| i)
        } else {
            None
        };
        let (merged, matched, next_cache): (BinaryHeap<RankedSlot>, usize, Option<Vec<u32>>) =
            if let Some(ci) = narrow_idx {
                let source = &self.prefix_cache[ci].1;
                let exact_reuse = self.prefix_cache[ci].0 == needle;
                let mut heap = BinaryHeap::<RankedSlot>::with_capacity(keep.min(MAX_RESULTS) + 1);
                let mut kept_indices = if exact_reuse {
                    Vec::new()
                } else {
                    Vec::with_capacity(source.len() / 2 + 1)
                };
                let mut matched = 0usize;
                for &raw_idx in source {
                    let idx = raw_idx as usize;
                    let Some(entry) = entries.get(idx) else {
                        continue;
                    };
                    if (entry.char_mask & prepared.mask) != prepared.mask {
                        continue;
                    }
                    let Some((tier, score)) =
                        prepared.score(&entry.rel_lower, entry.filename_start_lower)
                    else {
                        continue;
                    };
                    if !exact_reuse {
                        kept_indices.push(raw_idx);
                    }
                    push_topk(
                        &mut heap,
                        RankedSlot {
                            tier,
                            rel_len: entry.rel.len() as u32,
                            score,
                            idx,
                        },
                        keep,
                    );
                    matched += 1;
                }
                let cache_out = if exact_reuse {
                    None
                } else {
                    Some(kept_indices)
                };
                (heap, matched, cache_out)
            } else {
                // Score in parallel across available cores with per-thread top-K
                // bounded heaps, then merge. Small workspaces stay inline to avoid
                // synchronization overhead; huge trees fan out across a persistent
                // worker pool without spawning OS threads per keystroke.
                let record_cache = !prepared.has_ws && entries.len() <= u32::MAX as usize;
                let available = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1);
                let threads = scoring_worker_count(entries.len(), available);
                if threads <= 1 {
                    let (h, m, idx) = score_entry_chunk(0, entries, &prepared, keep, record_cache);
                    (h, m, record_cache.then_some(idx))
                } else {
                    score_entries_parallel(
                        Arc::clone(&self.entries),
                        &needle,
                        keep,
                        record_cache,
                        threads,
                    )
                }
            };
        if let Some(cache) = next_cache {
            const PREFIX_CACHE_MAX: usize = 8;
            // Drop stale branches that are no longer prefixes of `needle` once
            // the stack grows, keeping the prefix chain for instant Backspace.
            self.prefix_cache
                .retain(|(k, _)| k != &needle && needle.starts_with(k.as_str()));
            if self.prefix_cache.len() >= PREFIX_CACHE_MAX {
                self.prefix_cache.remove(0);
            }
            self.prefix_cache.push((needle, cache));
        } else if prepared.has_ws {
            self.prefix_cache.clear();
        }
        // Our Ord orders BEST as LEAST (so the max-heap root is the
        // worst-of-top-K, evictable in O(log K)). into_sorted_vec
        // therefore returns ascending = best-first already.
        let top: Vec<RankedSlot> = merged.into_sorted_vec();
        let ranked: Vec<ScoredResult> = top
            .into_iter()
            .map(|slot| ScoredResult {
                entry: entries[slot.idx].clone(),
            })
            .collect();
        match hint {
            Some(hint) => {
                let more_matched = matched > ranked.len();
                self.start_line_check(ranked, hint.end.unwrap_or(hint.line), more_matched, wait);
            }
            None => self.results = ranked,
        }
    }

    /// With a `:line` hint, list only the matches long enough to have that
    /// line, or the last line of a `:line-line` range (#2127): `a.ts:318`
    /// names the one `a.ts` that has a line 318, not every `a.ts`. When no
    /// match has it, every match stays, longest first, and [`Self::notice`]
    /// says so, since the line is likely mistyped.
    ///
    /// The counting reads files, so it runs on its own thread: a file on a
    /// stalled network mount must not freeze the UI. The keystroke waits
    /// [`LINE_CHECK_WAIT`] for the answer and otherwise draws the matches
    /// unchecked until [`Self::poll_line_check`] applies it. Matches are
    /// read in rank order, each only as far as the line asked for, until a
    /// page of them is known to have the line; each count is kept between
    /// keystrokes. A file that can't be read or counted the editor's way
    /// stays listed, as an unknown.
    fn start_line_check(
        &mut self,
        candidates: Vec<ScoredResult>,
        needed: usize,
        more_matched: bool,
        wait: std::time::Duration,
    ) {
        self.results = candidates.iter().take(MAX_RESULTS).cloned().collect();
        if candidates.is_empty() {
            return;
        }
        self.line_check_generation += 1;
        let generation = self.line_check_generation;
        self.line_candidates = candidates.iter().map(|r| r.entry.path.clone()).collect();
        let jobs: Vec<LineJob> = candidates
            .iter()
            .map(|r| LineJob {
                path: r.entry.path.clone(),
                open: self.open_lines.get(&r.entry.path).copied(),
                cached: self.line_counts.get(&r.entry.path).copied(),
            })
            .collect();
        if self.line_worker.is_none() {
            self.line_worker = LineWorker::start();
        }
        let Some(worker) = self.line_worker.as_ref() else {
            return;
        };
        worker.submit(LineBatch {
            generation,
            jobs,
            needed,
        });
        self.line_check = Some(LineCheck {
            generation,
            needed,
            candidates,
            more_matched,
        });
        // No wait means no look: the answer is applied when it is polled,
        // never here, however soon it comes.
        if !wait.is_zero() {
            self.await_line_check(wait);
        }
    }

    /// Filter the matches by what a `:line` check found. An answer to an
    /// older query only fills the cache. True when the list changed.
    fn apply_line_check(&mut self, done: LineCheckDone) -> bool {
        for (path, count) in done.counted {
            self.line_counts.insert(path, count);
        }
        let Some(check) = self.line_check.take_if(|c| c.generation == done.generation) else {
            return false;
        };
        let kept: Vec<ScoredResult> = check
            .candidates
            .iter()
            .enumerate()
            .filter(|(i, _)| match done.lines.get(*i) {
                Some(lines) => lines.is_none_or(|n| n >= check.needed),
                // Past where the check stopped: not looked at, so unknown.
                None => true,
            })
            .map(|(_, r)| r.clone())
            .take(MAX_RESULTS)
            .collect();
        // An answer that comes after the keystroke can find a row already
        // picked from the list on screen: it stays picked if it is still
        // listed, so Enter opens the file chosen, not the first one.
        let chosen = self
            .results
            .get(self.selected)
            .map(|r| r.entry.path.clone());
        let keep_choice = |list: &[ScoredResult]| {
            chosen
                .as_ref()
                .and_then(|p| list.iter().position(|r| &r.entry.path == p))
        };
        if !kept.is_empty() {
            self.notice = None;
            self.selected = keep_choice(&kept).unwrap_or(0);
            self.scroll = self.scroll.min(self.selected);
            self.results = kept;
            return true;
        }
        // Every match was counted whole and is short of the line. A stable
        // sort keeps the match order among files of one length.
        let mut ranked: Vec<(ScoredResult, usize)> = check
            .candidates
            .into_iter()
            .zip(done.lines)
            .map(|(r, lines)| (r, lines.unwrap_or(0)))
            .collect();
        ranked.sort_by_key(|(_, lines)| std::cmp::Reverse(*lines));
        let needed = check.needed;
        self.notice = Some(if check.more_matched {
            format!(
                "none of the first {} matches has line {needed} \u{b7} longest first",
                LINE_CHECK_MAX_FILES
            )
        } else {
            format!("no match has line {needed} \u{b7} longest first")
        });
        self.results = ranked
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(r, _)| r)
            .collect();
        self.selected = keep_choice(&self.results).unwrap_or(0);
        self.scroll = self.scroll.min(self.selected);
        true
    }
}

/// Count, in rank order, the lines of the matches a `:line` query names,
/// until a page of them is known to reach `needed` or can't be told (#2127),
/// or `replaced` says a newer query waits or the finder has gone. Off the UI
/// thread: every read here may wait on the filesystem. Returns each checked
/// candidate's lines (`None` when unknown) and the counts read from disk,
/// for the cache.
fn check_lines(
    jobs: Vec<LineJob>,
    needed: usize,
    replaced: &dyn Fn() -> bool,
) -> (Vec<Option<usize>>, Vec<(PathBuf, LineCount)>) {
    let mut budget = LINE_COUNT_BUDGET;
    let mut lines = Vec::with_capacity(MAX_RESULTS);
    let mut counted = Vec::new();
    let mut read_buf = Vec::new();
    let mut kept = 0;
    for job in jobs {
        if kept == MAX_RESULTS || replaced() {
            break;
        }
        let found = match job.open {
            Some(n) => Some(n),
            None => disk_line_count(&job.path, job.cached, needed, &mut budget, &mut read_buf).map(
                |(c, fresh)| {
                    if fresh {
                        counted.push((job.path.clone(), c));
                    }
                    c.lines
                },
            ),
        };
        if found.is_none_or(|n| n >= needed) {
            kept += 1;
        }
        lines.push(found);
    }
    (lines, counted)
}

/// The lines of the saved file at `path`, counted no further than `needed`,
/// from `cached` while the file's size and time are unchanged; and whether
/// the count is new. `None` for anything but a regular file (a FIFO would
/// wait for a writer, a device could stream forever) and for a file
/// [`count_lines`] can't count.
fn disk_line_count(
    path: &Path,
    cached: Option<LineCount>,
    needed: usize,
    budget: &mut u64,
    read_buf: &mut Vec<u8>,
) -> Option<(LineCount, bool)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let (len, modified) = (meta.len(), meta.modified().ok());
    if let Some(c) = cached
        && c.len == len
        && c.modified == modified
        && (c.complete || c.lines >= needed)
    {
        return Some((c, false));
    }
    if read_buf.is_empty() {
        read_buf.resize(64 * 1024, 0);
    }
    let (lines, complete) = count_lines_with_buf(path, needed, budget, read_buf)?;
    Some((
        LineCount {
            lines,
            complete,
            len,
            modified,
        },
        true,
    ))
}

/// The lines in the file at `path` as the editor splits them (#2127): `\n`,
/// `\r\n` and a lone `\r` each end one, a last line with no ending counts,
/// and an empty file has one. Read no further than line `cap`: `(cap, false)`
/// as soon as that line has begun, `(n, true)` with the whole count when the
/// file has fewer. `None` when the file can't be read, holds a NUL byte, or
/// `budget` (bytes, shared by one check's reads) runs out first. A NUL is
/// UTF-16 text, which the editor decodes before it splits lines and whose
/// bytes hold `\n` that are not line ends, or a binary the editor shows as
/// hex; every other encoding the editor reads ends lines with these bytes.
#[cfg(test)]
fn count_lines(path: &Path, cap: usize, budget: &mut u64) -> Option<(usize, bool)> {
    let mut buf = vec![0u8; 64 * 1024];
    count_lines_with_buf(path, cap, budget, &mut buf)
}

fn count_lines_with_buf(
    path: &Path,
    cap: usize,
    budget: &mut u64,
    buf: &mut [u8],
) -> Option<(usize, bool)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    // Line ends seen; whether a line has begun since the last; whether the
    // last byte was a `\r`, which a `\n` right after only completes.
    let (mut ended, mut begun, mut after_cr) = (0usize, false, false);
    loop {
        if ended + usize::from(begun) >= cap {
            return Some((cap, false));
        }
        if *budget == 0 {
            return None;
        }
        let n = file.read(buf).ok()?;
        if n == 0 {
            break;
        }
        *budget = budget.saturating_sub(n as u64);
        let chunk = &buf[..n];
        if memchr::memchr(0, chunk).is_some() {
            return None;
        }
        let mut pos = 0;
        for at in memchr::memchr2_iter(b'\n', b'\r', chunk) {
            if at > pos {
                begun = true;
                after_cr = false;
            }
            if chunk[at] == b'\n' && after_cr {
                after_cr = false;
            } else {
                ended += 1;
                begun = false;
                after_cr = chunk[at] == b'\r';
            }
            pos = at + 1;
            if ended >= cap {
                return Some((cap, false));
            }
        }
        if pos < n {
            begun = true;
            after_cr = false;
        }
    }
    Some(((ended + usize::from(begun)).max(1), true))
}

/// One ranked match candidate. Ordering is "worse comes first" so a
/// `BinaryHeap` (max-heap) keeps the WORST of the top-K at the root,
/// letting us evict it in O(log K) when a better candidate arrives.
#[derive(Clone, Copy, Debug)]
struct RankedSlot {
    tier: MatchTier,
    rel_len: u32,
    score: i32,
    idx: usize,
}

impl PartialEq for RankedSlot {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for RankedSlot {}

impl PartialOrd for RankedSlot {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedSlot {
    /// Mirrors the old sort_by in refresh_results, but inverted so
    /// the BinaryHeap (max-heap) root is the WORST candidate in the
    /// current top-K. Tie-break order, BEST -> WORST:
    ///   1. Higher MatchTier (ExactFilename > Subsequence)
    ///   2. Shorter rel.len (workspace-root storage.py beats deep)
    ///   3. Higher fuzzy score
    ///   4. Lexicographic rel ascending (handled at idx tiebreak)
    fn cmp(&self, other: &Self) -> Ordering {
        // Worse-first: invert each comparison vs "best".
        other
            .tier
            .cmp(&self.tier)
            .then_with(|| self.rel_len.cmp(&other.rel_len))
            .then_with(|| other.score.cmp(&self.score))
            .then_with(|| self.idx.cmp(&other.idx))
    }
}

fn push_topk(heap: &mut BinaryHeap<RankedSlot>, slot: RankedSlot, k: usize) {
    if heap.len() < k {
        heap.push(slot);
        return;
    }
    // heap.peek() is the worst-of-top-K under our Ord. If incoming is
    // strictly better (= less under cmp), evict + insert.
    if let Some(worst) = heap.peek()
        && slot.cmp(worst) == Ordering::Less
    {
        heap.pop();
        heap.push(slot);
    }
}

/// Split a trailing line hint off a quick-open query (#472): the file part
/// and, when the query ends in `:line`, `:line:col` or `:line-line`, the
/// parsed hint. The first `:` whose remainder parses as a hint is the cut,
/// so a name that itself contains a colon keeps it. A `:` followed by a hint
/// still being typed (`alpha:`, `alpha:236-`) is cut with no hint, so the
/// file part keeps matching between keystrokes; `refresh_results` restores
/// the literal query when a file is named exactly that. Any other unparsed
/// suffix (`foo:bar`) stays part of the file name.
fn split_line_hint(query: &str) -> (&str, Option<LineHint>) {
    let q = query.trim_end();
    for (i, _) in q.match_indices(':') {
        let rest = &q[i + 1..];
        if let Some(hint) = parse_line_hint(rest) {
            return (&q[..i], Some(hint));
        }
        // A hint still being typed (`alpha:`, `alpha:236-`): keep matching
        // on the file part so the list does not empty between keystrokes,
        // with no hint until it parses.
        if is_partial_line_hint(rest) {
            return (&q[..i], None);
        }
    }
    (q, None)
}

/// Digits, at most one `-` or `:` separator, digits: every prefix of a hint
/// a user types on the way to a complete one, the empty string included.
fn is_partial_line_hint(s: &str) -> bool {
    let mut seen_sep = false;
    for b in s.bytes() {
        match b {
            b'0'..=b'9' => {}
            b'-' | b':' if !seen_sep => seen_sep = true,
            _ => return false,
        }
    }
    true
}

fn parse_line_hint(s: &str) -> Option<LineHint> {
    // One-based as typed; a `0` is not a line anyone can land on.
    // A number too large for usize saturates rather than vanishing: the open
    // path clamps out-of-range lines to the file, and a hint that silently
    // disappeared would open the file at the top with no signal.
    let num = |t: &str| {
        (!t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
            .then(|| t.parse::<usize>().unwrap_or(usize::MAX))
            .filter(|n| *n > 0)
    };
    if let Some((a, b)) = s.split_once('-') {
        // `239-236` is the same range as `236-239`; the caller clamps the
        // selection from `line` to `end`, so the pair is ordered here.
        let (a, b) = (num(a)?, num(b)?);
        return Some(LineHint {
            line: a.min(b),
            end: Some(a.max(b)),
            col: None,
        });
    }
    if let Some((a, b)) = s.split_once(':') {
        if b.is_empty() || !b.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // A zero column is common 0-based tool output: the line is kept and
        // the column dropped, as the terminal's path:line:col parser does,
        // rather than the whole hint vanishing.
        return Some(LineHint {
            line: num(a)?,
            end: None,
            col: num(b),
        });
    }
    Some(LineHint {
        line: num(s)?,
        end: None,
        col: None,
    })
}

/// Worker count for parallel fuzzy scoring: stay inline on small indexes,
/// give each thread at least `MIN_ENTRIES_PER_WORKER` entries, and cap at 8
/// threads (matching [`entries_have_filename`]) so high-core machines do not
/// spawn dozens of OS threads per keystroke.
fn scoring_worker_count(entries_len: usize, available: usize) -> usize {
    const MIN_ENTRIES_PER_WORKER: usize = 4096;
    const MAX_SCORING_THREADS: usize = 8;
    if available <= 1 || entries_len < MIN_ENTRIES_PER_WORKER * 2 {
        return 1;
    }
    (entries_len / MIN_ENTRIES_PER_WORKER)
        .min(available)
        .min(MAX_SCORING_THREADS)
}

fn score_entry_chunk(
    base: usize,
    chunk: &[FileEntry],
    prepared: &PreparedNeedle<'_>,
    keep: usize,
    record_cache: bool,
) -> (BinaryHeap<RankedSlot>, usize, Vec<u32>) {
    let mut heap = BinaryHeap::<RankedSlot>::with_capacity(MAX_RESULTS + 1);
    let mut matched = 0usize;
    let mut indices = Vec::new();
    let mask = prepared.mask;
    for (off, entry) in chunk.iter().enumerate() {
        if (entry.char_mask & mask) != mask {
            continue;
        }
        let Some((tier, score)) = prepared.score(&entry.rel_lower, entry.filename_start_lower)
        else {
            continue;
        };
        let idx = base + off;
        if record_cache {
            indices.push(idx as u32);
        }
        push_topk(
            &mut heap,
            RankedSlot {
                tier,
                rel_len: entry.rel.len() as u32,
                score,
                idx,
            },
            keep,
        );
        matched += 1;
    }
    (heap, matched, indices)
}

struct ChunkPartial {
    chunk_idx: usize,
    heap: BinaryHeap<RankedSlot>,
    matched: usize,
    indices: Vec<u32>,
}

struct ScoreTask {
    entries: Arc<Vec<FileEntry>>,
    needle: String,
    keep: usize,
    record_cache: bool,
    chunks: usize,
    chunk_size: usize,
    next_chunk: std::sync::atomic::AtomicUsize,
    remaining: std::sync::atomic::AtomicUsize,
    partials: std::sync::Mutex<Vec<ChunkPartial>>,
    finished: std::sync::Condvar,
}

impl ScoreTask {
    fn drain_work(&self) {
        let prepared = PreparedNeedle::new(&self.needle);
        loop {
            let ci = self
                .next_chunk
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if ci >= self.chunks {
                return;
            }
            let base = ci * self.chunk_size;
            let end = (base + self.chunk_size).min(self.entries.len());
            if base >= end {
                if self
                    .remaining
                    .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                    == 1
                {
                    let _guard = self.partials.lock().unwrap_or_else(|e| e.into_inner());
                    self.finished.notify_one();
                }
                continue;
            }
            let (heap, matched, indices) = score_entry_chunk(
                base,
                &self.entries[base..end],
                &prepared,
                self.keep,
                self.record_cache,
            );
            let mut guard = self.partials.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(ChunkPartial {
                chunk_idx: ci,
                heap,
                matched,
                indices,
            });
            if self
                .remaining
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                == 1
            {
                self.finished.notify_one();
            }
        }
    }
}

struct ScorePoolState {
    generation: u64,
    task: Option<Arc<ScoreTask>>,
}

/// Persistent worker pool for large-index Quick Open scoring, initialized
/// lazily on the first query over >= 8,192 files so keystrokes never pay
/// OS thread spawn/teardown overhead.
struct ScorePool {
    dispatch_lock: std::sync::Mutex<()>,
    state: std::sync::Mutex<ScorePoolState>,
    wake: std::sync::Condvar,
}

impl ScorePool {
    fn global() -> &'static Arc<Self> {
        static POOL: std::sync::OnceLock<Arc<ScorePool>> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            let pool = Arc::new(ScorePool {
                dispatch_lock: std::sync::Mutex::new(()),
                state: std::sync::Mutex::new(ScorePoolState {
                    generation: 0,
                    task: None,
                }),
                wake: std::sync::Condvar::new(),
            });
            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
                .saturating_sub(1);
            for i in 0..workers {
                let p = Arc::clone(&pool);
                let _ = std::thread::Builder::new()
                    .name(format!("croft-finder-{i}"))
                    .spawn(move || {
                        let mut seen = 0u64;
                        loop {
                            let task = {
                                let mut guard = p.state.lock().unwrap_or_else(|e| e.into_inner());
                                while guard.generation == seen {
                                    guard = p.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                                }
                                seen = guard.generation;
                                guard.task.clone()
                            };
                            if let Some(task) = task {
                                task.drain_work();
                            }
                        }
                    });
            }
            pool
        })
    }
}

fn score_entries_parallel(
    entries: Arc<Vec<FileEntry>>,
    needle: &str,
    keep: usize,
    record_cache: bool,
    threads: usize,
) -> (BinaryHeap<RankedSlot>, usize, Option<Vec<u32>>) {
    let chunk_size = entries.len().div_ceil(threads);
    let chunks = entries.len().div_ceil(chunk_size);
    let task = Arc::new(ScoreTask {
        entries,
        needle: needle.to_string(),
        keep,
        record_cache,
        chunks,
        chunk_size,
        next_chunk: std::sync::atomic::AtomicUsize::new(0),
        remaining: std::sync::atomic::AtomicUsize::new(chunks),
        partials: std::sync::Mutex::new(Vec::with_capacity(chunks)),
        finished: std::sync::Condvar::new(),
    });
    let pool = ScorePool::global();
    let _dispatch = pool.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
    {
        let mut guard = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.task = Some(Arc::clone(&task));
        guard.generation = guard.generation.wrapping_add(1);
        pool.wake.notify_all();
    }
    // Calling thread participates in work-stealing so progress is guaranteed
    // even if fewer pool workers were spawned.
    task.drain_work();
    let mut partials = {
        let mut guard = task.partials.lock().unwrap_or_else(|e| e.into_inner());
        while task.remaining.load(std::sync::atomic::Ordering::Acquire) > 0 {
            guard = task.finished.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        std::mem::take(&mut *guard)
    };
    {
        let mut guard = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.task = None;
    }
    // Keep cached indices in ascending corpus order for deterministic narrowing.
    partials.sort_unstable_by_key(|p| p.chunk_idx);
    let mut total_heap = BinaryHeap::<RankedSlot>::with_capacity(MAX_RESULTS + 1);
    let mut total_matched = 0usize;
    let mut all_indices = if record_cache {
        Vec::with_capacity(partials.iter().map(|p| p.indices.len()).sum())
    } else {
        Vec::new()
    };
    for mut part in partials {
        for slot in part.heap {
            push_topk(&mut total_heap, slot, keep);
        }
        total_matched += part.matched;
        if record_cache {
            all_indices.append(&mut part.indices);
        }
    }
    (
        total_heap,
        total_matched,
        record_cache.then_some(all_indices),
    )
}

/// Whether some entry's file name is exactly `name` (already lower-cased).
fn entries_have_filename(entries: &[FileEntry], name: &str) -> bool {
    let name_mask = crate::file_index::ascii_char_mask(name);
    let name_len = name.len();
    let matches_entry = |e: &FileEntry| {
        (e.char_mask & name_mask) == name_mask
            && e.rel_lower.len() - e.filename_start_lower == name_len
            && &e.rel_lower[e.filename_start_lower..] == name
    };
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    if entries.len() < 32_768 || threads <= 1 {
        return entries.iter().any(matches_entry);
    }
    let found = std::sync::atomic::AtomicBool::new(false);
    let chunk_size = entries.len().div_ceil(threads);
    let scan_chunk = |chunk: &[FileEntry]| {
        for e in chunk {
            if found.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            if matches_entry(e) {
                found.store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        }
    };
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for chunk in entries.chunks(chunk_size) {
            match std::thread::Builder::new().spawn_scoped(s, move || scan_chunk(chunk)) {
                Ok(handle) => handles.push(handle),
                Err(_) => scan_chunk(chunk),
            }
        }
        for handle in handles {
            let _ = handle.join();
        }
    });
    found.load(std::sync::atomic::Ordering::Relaxed)
}

fn score_single_term(
    term: &str,
    hay_lower: &str,
    filename_start: usize,
) -> Option<(MatchTier, i32)> {
    let filename = &hay_lower[filename_start..];
    if filename == term {
        return Some((MatchTier::ExactFilename, 10_000));
    }
    if filename.starts_with(term) {
        return Some((MatchTier::FilenamePrefix, 5_000));
    }
    if filename.contains(term) {
        return Some((MatchTier::FilenameSubstring, 2_500));
    }
    if filename_start > 0 {
        let dir_end = (filename_start + term.len().saturating_sub(1)).min(hay_lower.len());
        if hay_lower.as_bytes()[..dir_end]
            .windows(term.len())
            .any(|w| w == term.as_bytes())
        {
            return Some((MatchTier::PathSubstring, 1_000));
        }
    }
    fuzzy_score_single(term, hay_lower, filename_start).map(|s| (MatchTier::Subsequence, s))
}

/// Pre-parsed query reused across every entry of a Quick Open scan so we do
/// not re-scan for whitespace, re-split terms, or rebuild substring finders
/// on every file in the corpus.
struct PreparedNeedle<'a> {
    needle: &'a str,
    mask: u64,
    has_ws: bool,
    terms: Vec<&'a str>,
    finder: memchr::memmem::Finder<'a>,
}

impl<'a> PreparedNeedle<'a> {
    fn new(needle: &'a str) -> Self {
        let has_ws = needle.chars().any(char::is_whitespace);
        let terms = if has_ws {
            needle.split_whitespace().collect()
        } else {
            Vec::new()
        };
        let mask = crate::file_index::ascii_char_mask(needle);
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        Self {
            needle,
            mask,
            has_ws,
            terms,
            finder,
        }
    }

    fn score(&self, hay_lower: &str, filename_start: usize) -> Option<(MatchTier, i32)> {
        if self.needle.is_empty() {
            return Some((MatchTier::Subsequence, 0));
        }
        let filename = &hay_lower[filename_start..];
        if filename == self.needle {
            return Some((MatchTier::ExactFilename, 10_000));
        }
        if filename.starts_with(self.needle) {
            return Some((MatchTier::FilenamePrefix, 5_000));
        }
        if self.finder.find(filename.as_bytes()).is_some() {
            return Some((MatchTier::FilenameSubstring, 2_500));
        }
        // Only search up through the last possible match starting before
        // `filename_start`; anything starting at or past `filename_start` was
        // already checked against `filename` above.
        if filename_start > 0 {
            let prefix_end =
                (filename_start + self.needle.len().saturating_sub(1)).min(hay_lower.len());
            if self
                .finder
                .find(&hay_lower.as_bytes()[..prefix_end])
                .is_some()
            {
                return Some((MatchTier::PathSubstring, 1_000));
            }
        }
        if !self.has_ws {
            return fuzzy_score_single(self.needle, hay_lower, filename_start)
                .map(|s| (MatchTier::Subsequence, s));
        }
        let mut total_score: i64 = 0;
        let mut count: i64 = 0;
        for &term in &self.terms {
            let (_tier, score) = score_single_term(term, hay_lower, filename_start)?;
            total_score += i64::from(score);
            count += 1;
        }
        if count == 0 {
            return Some((MatchTier::Subsequence, 0));
        }
        Some((
            MatchTier::Subsequence,
            (total_score / count).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        ))
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn score_entry(
    needle: &str,
    hay_lower: &str,
    filename_start: usize,
) -> Option<(MatchTier, i32)> {
    if needle.is_empty() {
        return Some((MatchTier::Subsequence, 0));
    }
    if !needle.chars().any(char::is_whitespace) {
        return score_single_term(needle, hay_lower, filename_start);
    }
    // Preserve literal-space match priority for files whose names contain spaces.
    let filename = &hay_lower[filename_start..];
    if filename == needle {
        return Some((MatchTier::ExactFilename, 10_000));
    }
    if filename.starts_with(needle) {
        return Some((MatchTier::FilenamePrefix, 5_000));
    }
    if filename.contains(needle) {
        return Some((MatchTier::FilenameSubstring, 2_500));
    }
    if hay_lower.contains(needle) {
        return Some((MatchTier::PathSubstring, 1_000));
    }
    // Space-separated terms (#979): every term must match independently in any
    // order. Keep split-term matches in `MatchTier::Subsequence` so literal
    // whole-query matches (ExactFilename / FilenamePrefix / FilenameSubstring /
    // PathSubstring) ALWAYS outrank split-term matches even when one split term
    // equals a file's basename (`my notes.md` beats `my/notes`), while ordering
    // split-term matches among themselves by their combined per-term score.
    let mut total_score: i64 = 0;
    let mut count: i64 = 0;
    for term in needle.split_whitespace() {
        let (_tier, score) = score_single_term(term, hay_lower, filename_start)?;
        total_score += i64::from(score);
        count += 1;
    }
    if count == 0 {
        return Some((MatchTier::Subsequence, 0));
    }
    Some((
        MatchTier::Subsequence,
        (total_score / count).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    ))
}

/// Raw subsequence score for one whitespace-free term, before subtracting the
/// haystack-length penalty.
fn fuzzy_score_raw(needle: &str, hay_lower: &str, filename_start: usize) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    // Fast ASCII byte path: avoids UTF-8 decoding on 99%+ of workspace paths
    // and uses SIMD `memchr` to jump straight to each required byte.
    if needle.is_ascii() && hay_lower.is_ascii() {
        let nb = needle.as_bytes();
        let hb = hay_lower.as_bytes();
        if nb.len() > hb.len() {
            return None;
        }
        let mut pos = memchr::memchr(nb[0], hb)?;
        let mut score: i32 = 0;
        let mut consecutive: i32 = 0;
        let mut prev_match: Option<usize> = None;
        for (ni, &want) in nb.iter().enumerate() {
            let i = if ni == 0 {
                pos
            } else {
                let rel = memchr::memchr(want, &hb[pos..])?;
                pos + rel
            };
            let mut bonus: i32 = 1;
            if i >= filename_start {
                bonus += 4;
            }
            let at_word_boundary = i == 0
                || i == filename_start
                || matches!(hb[i - 1], b'/' | b'_' | b'-' | b'.' | b' ');
            if at_word_boundary {
                bonus += 5;
            }
            if prev_match == Some(i.wrapping_sub(1)) && i > 0 {
                consecutive += 1;
                bonus += consecutive * 5;
            } else {
                if let Some(p) = prev_match {
                    let gap = i.saturating_sub(p + 1) as i32;
                    bonus -= gap.min(20);
                }
                consecutive = 0;
            }
            score = score.saturating_add(bonus);
            prev_match = Some(i);
            pos = i + 1;
        }
        return Some(score);
    }
    // Chars, not bytes: comparing UTF-8 bytes let the pieces of two
    // different characters combine into a match (`é` found inside `ã©`),
    // which translated command titles and non-ASCII names hit. Offsets stay
    // byte offsets, which is what `filename_start` counts.
    let mut needle_chars = needle.chars().peekable();
    let mut score: i32 = 0;
    let mut consecutive: i32 = 0;
    let mut prev_match: Option<usize> = None;
    let mut prev: Option<(usize, char)> = None;
    for (i, c) in hay_lower.char_indices() {
        let Some(&want) = needle_chars.peek() else {
            break;
        };
        if c == want {
            let mut bonus: i32 = 1;
            if i >= filename_start {
                bonus += 4;
            }
            let at_word_boundary = i == 0
                || i == filename_start
                || matches!(prev, Some((_, '/' | '_' | '-' | '.' | ' ')));
            if at_word_boundary {
                bonus += 5;
            }
            if prev_match.is_some() && prev_match == prev.map(|(p, _)| p) {
                consecutive += 1;
                bonus += consecutive * 5;
            } else {
                if let Some(p) = prev_match {
                    let gap = i.saturating_sub(p + 1) as i32;
                    bonus -= gap.min(20);
                }
                consecutive = 0;
            }
            score = score.saturating_add(bonus);
            prev_match = Some(i);
            needle_chars.next();
        }
        prev = Some((i, c));
    }
    if needle_chars.peek().is_none() {
        Some(score)
    } else {
        None
    }
}

fn fuzzy_score_single(needle: &str, hay_lower: &str, filename_start: usize) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    fuzzy_score_raw(needle, hay_lower, filename_start)
        .map(|score| score.saturating_sub(hay_lower.len() as i32 / 4))
}

/// How well `needle` fuzzy-matches `hay_lower` (higher is better), or
/// `None`. Several space-separated words (#979) match each on its own, in
/// any order (`wrap toggle` finds `View: Toggle Word Wrap`), but a match of
/// the query as typed, spaces and order kept, scores what it scored before:
/// the better of the two counts, so `toggle terminal` still puts
/// `View: Toggle Terminal` above `Terminal: Toggle Timestamps`.
pub fn fuzzy_score(needle: &str, hay_lower: &str, filename_start: usize) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let as_typed = fuzzy_score_single(needle, hay_lower, filename_start);
    if !needle.chars().any(char::is_whitespace) {
        return as_typed;
    }
    // Every word must match; one missing rejects the row (a match as typed
    // implies each word matches, so it is never lost here).
    let mut total: i32 = 0;
    for term in needle.split_whitespace() {
        total = total.saturating_add(fuzzy_score_raw(term, hay_lower, filename_start)?);
    }
    as_typed.max(Some(total.saturating_sub(hay_lower.len() as i32 / 4)))
}

/// Draw Go to File over `area`. `center` is Quick Input Position: Center;
/// `backdrop` lets a `surfaces` theme dim what is behind the card (the App
/// withholds it where inline images would not dim with the text).
pub fn render_file_finder(
    finder: &mut FileFinder,
    area: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    center: bool,
    backdrop: bool,
) {
    if let Some(t) = crate::theme::tones(theme) {
        render_finder_card(finder, area, buf, theme, t, center, backdrop);
        return;
    }
    finder.last_caret = None;
    let width = area.width.saturating_mul(7) / 10;
    let width = width.clamp(40, 100).min(area.width);
    let height = area.height.saturating_mul(6) / 10;
    let height = height.max(10).min(area.height);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    // Quick Input Position: Top anchors in the upper third (VS Code's
    // default); Center pins it to the vertical middle.
    let y = if center {
        area.y + (area.height.saturating_sub(height)) / 2
    } else {
        area.y + (area.height.saturating_sub(height)) / 4
    };
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    finder.last_rect = rect;

    Widget::render(Clear, rect, buf);
    let title_text = match finder.mode {
        FileFinderMode::QuickOpen => " Go to File — Esc to close, ↑/↓ to navigate, Enter to open ",
        FileFinderMode::OpenFile => " Open File — Esc to close, Tab to complete, Enter to open ",
        FileFinderMode::OpenFolder => {
            " Open Folder — Esc to close, Tab to drill in, Enter to open "
        }
    };
    let title = Span::styled(
        title_text,
        Style::default()
            .fg(theme.ui(Color::Rgb(0xff, 0xff, 0xff)))
            .add_modifier(Modifier::BOLD),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.ui(picker_colours::BORDER)))
        .title(title.clone())
        .style(Style::default().bg(theme.ui(picker_colours::BODY)));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    Widget::render(block, rect, buf);
    // Black theme: gradient border over the solid one, then re-stamp the title.
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        buf.set_span(rect.x + 1, rect.y, &title, title.width() as u16);
    }
    let sel_bg = if theme.gradient() {
        let (r, g, b) = crate::gradient::POPUP_SEL_BG;
        Color::Rgb(r, g, b)
    } else {
        theme.ui(picker_colours::SELECTION)
    };

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let query_style = Style::default()
        .fg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::BOLD);
    let caret_style = Style::default()
        .fg(theme.ui(picker_colours::BODY))
        .bg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::SLOW_BLINK);
    let cursor = finder.cursor.min(finder.query.chars().count());
    let before: String = finder.query.chars().take(cursor).collect();
    let at: String = finder.query.chars().skip(cursor).take(1).collect();
    let after: String = finder.query.chars().skip(cursor + 1).collect();
    let caret_glyph = if at.is_empty() { String::from(" ") } else { at };
    let prompt_line = Line::from(vec![
        Span::styled("> ", Style::default().fg(theme.ui(picker_colours::PROMPT))),
        Span::styled(before, query_style),
        Span::styled(caret_glyph, caret_style),
        Span::styled(after, query_style),
    ]);
    let prompt_rect = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    Widget::render(Paragraph::new(prompt_line), prompt_rect, buf);

    let separator_rect = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: 1,
    };
    let rule = Style::default().fg(theme.ui(Color::Rgb(0x3b, 0x42, 0x52)));
    let sep_line = match finder.notice.as_deref() {
        // No match has the line asked for (#2127): said on the rule, above
        // the list it explains.
        Some(notice) => {
            let label = format!("\u{2500} {notice} ");
            let fill = (separator_rect.width as usize).saturating_sub(label.chars().count());
            Line::from(vec![
                Span::styled(
                    label,
                    Style::default().fg(theme.ui(Color::Rgb(0xeb, 0xcb, 0x8b))),
                ),
                Span::styled("\u{2500}".repeat(fill), rule),
            ])
        }
        None => Line::from(Span::styled(
            "\u{2500}".repeat(separator_rect.width as usize),
            rule,
        )),
    };
    Widget::render(Paragraph::new(sep_line), separator_rect, buf);

    let list_rect = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: inner.height.saturating_sub(2),
    };
    finder.last_inner_height = list_rect.height;
    if list_rect.height == 0 {
        return;
    }

    let visible = list_rect.height as usize;
    let total = finder.results.len();
    if finder.selected >= finder.scroll + visible {
        finder.scroll = finder.selected + 1 - visible;
    }
    if finder.selected < finder.scroll {
        finder.scroll = finder.selected;
    }
    let end = (finder.scroll + visible).min(total);

    if total == 0 {
        let empty = if finder.pending_path.is_some() {
            Line::from("  Loading paths…")
        } else if finder.is_path_mode() {
            Line::from("  No matching paths")
        } else if finder.query.trim().is_empty() {
            Line::from(Span::styled(
                "  (no files indexed)",
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        } else {
            Line::from(Span::styled(
                format!("  No matches for '{}'", finder.query),
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        };
        Widget::render(Paragraph::new(empty), list_rect, buf);
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(end - finder.scroll);
    for (offset, result) in finder.results[finder.scroll..end].iter().enumerate() {
        let row_idx = finder.scroll + offset;
        let is_selected = row_idx == finder.selected;
        let row_style = if is_selected {
            Style::default().bg(sel_bg).fg(theme.ui(Color::White))
        } else {
            Style::default().fg(theme.ui(picker_colours::TEXT))
        };
        let dir_style = if is_selected {
            Style::default()
                .bg(sel_bg)
                .fg(theme.ui(picker_colours::DETAIL_BRIGHT))
        } else {
            Style::default().fg(theme.ui(picker_colours::DETAIL))
        };
        let (dir_part, file_part) = split_dir_file(&result.entry.rel, result.entry.filename_start);
        let prefix = if is_selected { "> " } else { "  " };
        let spans: Vec<Span<'static>> = vec![
            Span::styled(prefix.to_string(), row_style),
            Span::styled(
                file_part.to_string(),
                row_style.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if dir_part.is_empty() {
                    String::new()
                } else {
                    format!("  {dir_part}")
                },
                dir_style,
            ),
        ];
        lines.push(Line::from(spans));
    }
    Widget::render(Paragraph::new(lines), list_rect, buf);
}

/// Go to File as a `surfaces` theme draws it: the shared quick-input card
/// ([`crate::widgets::quick_input`]) with no title on its edge, a `›`
/// prompt, and rows that read like the Explorer's: the file-type icon, the
/// file name in body ink, its folder muted after it, and the query's
/// matched characters in the accent.
fn render_finder_card(
    finder: &mut FileFinder,
    area: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    t: crate::theme::Tones,
    center: bool,
    backdrop: bool,
) {
    use crate::widgets::quick_input::{self as qi, Card, Input, Row};
    let width = (area.width.saturating_mul(7) / 10).clamp(40, 100);
    let max_h = (area.height.saturating_mul(6) / 10).max(10);
    let total = finder.results.len();
    let card = Card::layout(area, width, max_h, total, center);
    finder.last_rect = card.rect;
    finder.last_inner_height = card.list.height;
    if backdrop {
        crate::widgets::surface::dim_backdrop(buf, card.rect, theme);
    }
    let (file_query, _) = if finder.mode == FileFinderMode::OpenFolder {
        (finder.query.as_str(), None)
    } else {
        split_line_hint(&finder.query)
    };
    let file_query = file_query.trim();
    let path_mode = finder.is_path_mode();
    let count = if let Some(notice) = &finder.notice {
        // No match has the line asked for (#2127): the count's place says so.
        notice.clone()
    } else if finder.mode == FileFinderMode::OpenFolder {
        qi::count_label(
            total,
            !finder.query.trim().is_empty(),
            total >= MAX_RESULTS,
            "folder",
            "folders",
        )
    } else if path_mode {
        qi::count_label(
            total,
            !finder.query.trim().is_empty(),
            total >= MAX_RESULTS,
            "item",
            "items",
        )
    } else if finder.query.trim().is_empty() {
        qi::count_label(finder.entries.len(), false, false, "file", "files")
    } else {
        qi::count_label(total, true, total >= MAX_RESULTS, "file", "files")
    };
    let (placeholder, verb) = match finder.mode {
        FileFinderMode::QuickOpen => ("Search files by name \u{2014} append :line to jump", "open"),
        FileFinderMode::OpenFile => (
            "Path to file (/, ~/, ./ or relative) \u{2014} Tab completes",
            "open",
        ),
        FileFinderMode::OpenFolder => (
            "Path to folder (/, ~/, ./ or relative) \u{2014} Tab drills in",
            "open folder",
        ),
    };
    finder.last_caret = qi::paint_card(
        buf,
        &card,
        theme,
        t,
        &Input {
            glyph: "\u{203a}",
            query: &finder.query,
            cursor: finder.cursor,
            placeholder,
            count: &count,
            verb,
            keep: None,
        },
    );
    let visible = card.list.height as usize;
    if visible == 0 {
        return;
    }
    if total == 0 {
        let empty = match finder.mode {
            _ if finder.pending_path.is_some() => "Loading paths…",
            FileFinderMode::OpenFolder => "No matching folders",
            FileFinderMode::OpenFile => "No matching paths",
            FileFinderMode::QuickOpen if path_mode => "No matching paths",
            FileFinderMode::QuickOpen if finder.entries.is_empty() => "No files indexed",
            FileFinderMode::QuickOpen => "No matching files",
        };
        qi::paint_empty(buf, &card, t, empty);
        return;
    }
    if finder.selected >= finder.scroll + visible {
        finder.scroll = finder.selected + 1 - visible;
    }
    if finder.selected < finder.scroll {
        finder.scroll = finder.selected;
    }
    let end = (finder.scroll + visible).min(total);
    let hit = qi::hit_style(t);
    for (offset, result) in finder.results[finder.scroll..end].iter().enumerate() {
        let selected = finder.scroll + offset == finder.selected;
        let entry = &result.entry;
        let (dir_part, file_part) = split_dir_file(&entry.rel, entry.filename_start);
        let offsets = finder_match_offsets(&entry.rel, entry.filename_start, file_query);
        let icon = if file_part.ends_with('/') {
            crate::icons::FOLDER_CLOSED
        } else {
            let suffix = Path::new(file_part)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            crate::icons::for_path(file_part, &suffix)
        };
        let glyph = Span::styled(
            icon.glyph.to_string(),
            Style::default().fg(theme.icon_fg(icon.color)),
        );
        let mut label = qi::highlighted(
            file_part,
            entry.filename_start,
            &offsets,
            Style::default().fg(t.text()),
            hit,
        );
        if !dir_part.is_empty() {
            let dir_style = Style::default().fg(t.muted());
            label.push(Span::styled("  ", dir_style));
            label.extend(qi::highlighted(dir_part, 0, &offsets, dir_style, hit));
        }
        qi::paint_row(
            buf,
            &card,
            offset as u16,
            t,
            Row {
                selected,
                glyph: Some(glyph),
                label,
                trail: Vec::new(),
            },
        );
    }
    qi::paint_scroll_cue(buf, &card, t, total, finder.scroll);
}

/// The byte offsets in `rel` to light for `query`, in the order the finder
/// ranks: a run inside the file name first (the name tiers), then a run
/// anywhere in the path, then the fuzzy subsequence over the path.
fn finder_match_offsets(rel: &str, filename_start: usize, query: &str) -> Vec<usize> {
    use crate::widgets::quick_input::{match_offsets, run_offsets};
    if query.is_empty() {
        return Vec::new();
    }
    match run_offsets(&rel[filename_start..], query) {
        Some(run) => run.into_iter().map(|b| b + filename_start).collect(),
        None => match_offsets(rel, query),
    }
}

fn split_dir_file(rel: &str, filename_start: usize) -> (&str, &str) {
    if filename_start == 0 {
        ("", rel)
    } else {
        let dir = &rel[..filename_start.saturating_sub(1)];
        let file = &rel[filename_start..];
        (dir, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_index::{build_file_index, build_multi_file_index};

    fn entry(rel: &str) -> FileEntry {
        let rel_lower = rel.to_lowercase();
        let filename_start = rel.rfind('/').map(|i| i + 1).unwrap_or(0);
        let filename_start_lower = rel_lower.rfind('/').map(|i| i + 1).unwrap_or(0);
        let char_mask = crate::file_index::ascii_char_mask(&rel_lower);
        FileEntry {
            path: PathBuf::from(rel),
            rel: rel.to_string(),
            rel_lower,
            filename_start,
            filename_start_lower,
            char_mask,
        }
    }

    /// `n` numbered lines written to `rel` under `root`, and its entry.
    fn file_with_lines(root: &Path, rel: &str, n: usize) -> FileEntry {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = (1..=n).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, text).unwrap();
        FileEntry { path, ..entry(rel) }
    }

    /// Type `q` and wait for the `:line` check it starts, if any.
    fn query(finder: &mut FileFinder, q: &str) {
        finder.set_query(q);
        finder.finish_line_check();
    }

    fn listed(finder: &FileFinder) -> Vec<&str> {
        finder
            .visible_results()
            .iter()
            .map(|r| r.entry.rel.as_str())
            .collect()
    }

    fn loch_finder(names: &[&str], query_str: &str) -> (FileFinder, Buffer) {
        let entries: Vec<FileEntry> = names.iter().copied().map(entry).collect();
        let mut f = FileFinder::new(Arc::new(entries));
        f.set_query(query_str);
        let area = Rect::new(0, 0, 120, 40);
        let mut buf = Buffer::empty(area);
        render_file_finder(
            &mut f,
            area,
            &mut buf,
            crate::theme::Theme::from_id("loch"),
            false,
            false,
        );
        (f, buf)
    }

    fn row_text(buf: &Buffer, rect: Rect, y: u16) -> String {
        (rect.x..rect.right())
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    /// Croft Loch card rendering: titleless card, explorer-styled rows with icon
    /// colours, selection bar, matched-character emphasis, caret placement,
    /// empty-query placeholder/count, and empty-result message.
    #[test]
    fn croft_loch_finder_rows_read_like_the_explorer() {
        let theme = crate::theme::Theme::from_id("loch");
        let t = crate::theme::tones(theme).unwrap();
        let (f, buf) = loch_finder(&["src/app/main.rs", "README.md"], "main");
        let rect = f.last_rect;
        let top = row_text(&buf, rect, rect.y);
        assert!(!top.contains("Go to File"), "{top:?}");
        let y = rect.y + 3;
        let row = row_text(&buf, rect, y);
        let icon = crate::icons::for_path("main.rs", ".rs");
        assert!(
            row.starts_with(&format!("\u{258e} {} main.rs  src/app", icon.glyph)),
            "{row:?}"
        );
        assert_eq!(buf[(rect.x, y)].fg, t.accent(), "the selection bar");
        let name = rect.x + 4;
        assert_eq!(buf[(name, y)].fg, t.strong(), "`main` matched");
        assert_eq!(
            buf[(rect.x + 2, y)].fg,
            theme.ui(icon.color),
            "the icon keeps its colour"
        );
        assert!(buf[(name, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(name + 4, y)].fg, t.text(), "the rest of the name");
        assert!(!buf[(name + 4, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(name + 9, y)].fg, t.muted(), "the folder");
        let input = row_text(&buf, rect, rect.y + 1);
        assert!(input.contains("\u{203a} main"), "{input:?}");
        assert!(input.contains("1 match"), "{input:?}");
        assert_eq!(f.last_caret, Some((rect.x + 8, rect.y + 1)));

        // Empty query shows placeholder + total index size.
        let (f, buf) = loch_finder(&["a.rs", "b.rs", "c.rs"], "");
        let input = row_text(&buf, f.last_rect, f.last_rect.y + 1);
        assert!(input.contains("Search files by name"), "{input:?}");
        assert!(input.contains("3 files"), "{input:?}");

        // Non-matching query shows the empty state.
        let (f, buf) = loch_finder(&["a.rs"], "zzz");
        let body: String = (f.last_rect.y..f.last_rect.bottom())
            .map(|y| row_text(&buf, f.last_rect, y))
            .collect();
        assert!(body.contains("No matching files"), "{body:?}");
    }

    /// Fuzzy scoring and highlight offset matching: subsequence/out-of-order,
    /// UTF-8 char-not-byte matching, case-folded haystacks, filename vs
    /// directory and consecutive-run bonuses, and name-first highlight offsets.
    #[test]
    fn fuzzy_score_and_match_offsets_handle_unicode_and_bonuses() {
        for (label, needle, hay, expected) in [
            ("subsequence match", "ab", "alpha/beta.rs", true),
            ("out of order", "zx", "abc/def.rs", false),
            ("mixed case lowered", "beta", "sub/betafile.rs", true),
            ("utf8 bytes do not cross chars", "é", "ã©", false),
            ("utf8 char match", "é", "café", true),
            ("empty needle", "", "alpha.rs", true),
        ] {
            let start = hay.rfind('/').map_or(0, |i| i + 1);
            assert_eq!(
                fuzzy_score(needle, hay, start).is_some(),
                expected,
                "{label}"
            );
        }

        let dir_match = fuzzy_score("be", "beta_dir/zoom.rs", 9);
        let file_match = fuzzy_score("be", "zoom/beta.rs", 5);
        assert!(
            file_match > dir_match,
            "filename match must beat directory match ({file_match:?} vs {dir_match:?})"
        );
        let consec = fuzzy_score("alp", "alpha.rs", 0).unwrap();
        let split = fuzzy_score("alp", "a_l_p_xx.rs", 0).unwrap();
        assert!(
            consec > split,
            "consecutive chars must beat split chars ({consec} vs {split})"
        );

        let offset_cases: &[(&str, &str, usize, &str, &[usize])] = &[
            (
                "name before path",
                "src/main/main.rs",
                9,
                "main",
                &[9, 10, 11, 12],
            ),
            ("path run", "src/app/x.rs", 8, "app", &[4, 5, 6]),
            ("fuzzy path", "src/foo/bar.rs", 8, "fbr", &[4, 8, 10]),
            ("empty query", "a.rs", 0, "", &[]),
        ];
        for &(label, rel, start, q, want) in offset_cases {
            assert_eq!(finder_match_offsets(rel, start, q), want, "{label}");
        }
    }

    /// Result ranking: empty query sorts alphabetically, queries filter to
    /// matches, `/` matches full relative path, tiers rank exact > prefix >
    /// filename substring > path substring > subsequence, and shorter paths
    /// win within a tier.
    #[test]
    fn ranking_orders_match_tiers_paths_and_empty_query() {
        let mut finder = FileFinder::new(Arc::new(vec![
            entry("zeta.rs"),
            entry("alpha.rs"),
            entry("mid/beta.rs"),
        ]));
        assert_eq!(
            listed(&finder),
            ["alpha.rs", "mid/beta.rs", "zeta.rs"],
            "empty query lists alphabetically"
        );
        finder.set_query("be");
        assert_eq!(listed(&finder), ["mid/beta.rs"], "filters to matches");

        // Query containing '/' matches the relative path.
        let mut path_finder = FileFinder::new(Arc::new(vec![
            entry("md2pdf/core.py"),
            entry("other/core.py"),
            entry("core.py"),
        ]));
        path_finder.set_query("md2pdf/core.py");
        assert_eq!(
            listed(&path_finder).first().copied(),
            Some("md2pdf/core.py")
        );

        // Exact filename beats filename-substring and scattered subsequence.
        let mut exact_finder = FileFinder::new(Arc::new(vec![
            entry("packages/anterior-dev-py/tests/test_citations_storage.py"),
            entry("app/oncohealth/tasks/main/tests/test_configure_agent_v1.py"),
            entry("packages/anterior-dev-py/src/anterior/dev/citations/storage.py"),
        ]));
        exact_finder.set_query("storage.py");
        assert_eq!(
            listed(&exact_finder).first().copied(),
            Some("packages/anterior-dev-py/src/anterior/dev/citations/storage.py"),
            "exact filename match must beat substring and subsequence matches"
        );

        // Tier hierarchy: filename prefix > filename substring > path substring.
        let mut tier_finder = FileFinder::new(Arc::new(vec![
            entry("zzz_other/random_storage_thing.py"),
            entry("dir_with_storage_in_name/other.py"),
            entry("a/test_storage.py"),
            entry("b/storage_helper.py"),
        ]));
        tier_finder.set_query("storage");
        assert_eq!(
            listed(&tier_finder),
            [
                "b/storage_helper.py",
                "a/test_storage.py",
                "zzz_other/random_storage_thing.py",
                "dir_with_storage_in_name/other.py",
            ],
            "tier ordering"
        );

        // Same-tier tiebreak: shorter relative path wins.
        let mut tie_finder = FileFinder::new(Arc::new(vec![
            entry("a/very/deeply/nested/dir/structure/storage.py"),
            entry("storage.py"),
            entry("b/c/storage.py"),
        ]));
        tie_finder.set_query("storage.py");
        assert_eq!(
            listed(&tie_finder),
            [
                "storage.py",
                "b/c/storage.py",
                "a/very/deeply/nested/dir/structure/storage.py",
            ],
            "shorter relative path wins within exact tier"
        );
    }

    /// Query cursor editing, selection clamping/reset, and mouse row hit-testing
    /// (`row_index_at`) against popup geometry and scroll offset.
    #[test]
    fn query_editing_selection_and_row_hit_testing() {
        let mut f = FileFinder::new(Arc::new(vec![
            entry("alpha.rs"),
            entry("beta.rs"),
            entry("gamma.rs"),
        ]));

        // Cursor editing mid-string and bounds.
        for c in "abc".chars() {
            f.push_char(c);
        }
        assert_eq!((f.query.as_str(), f.cursor), ("abc", 3));
        f.move_cursor_left();
        f.move_cursor_left();
        assert_eq!(f.cursor, 1);
        f.push_char('X');
        assert_eq!((f.query.as_str(), f.cursor), ("aXbc", 2));
        f.pop_char();
        assert_eq!((f.query.as_str(), f.cursor), ("abc", 1));
        f.delete_char();
        assert_eq!((f.query.as_str(), f.cursor), ("ac", 1));
        f.move_cursor_home();
        assert_eq!(f.cursor, 0);
        f.move_cursor_end();
        f.move_cursor_right();
        assert_eq!(f.cursor, 2, "cursor clamps at end");

        // Selection bounds and reset when query shrinks results.
        f.set_query("");
        f.select_prev();
        assert_eq!(f.selected_index(), 0, "select_prev caps at 0");
        for _ in 0..5 {
            f.select_next();
        }
        assert_eq!(f.selected_index(), 2, "select_next caps at last result");
        f.set_query("alp");
        assert_eq!(f.selected_index(), 0, "selection resets on query change");

        // Click hit-testing: list starts 3 rows below popup top and honours scroll.
        f.set_query("");
        f.last_rect = Rect::new(10, 5, 60, 10);
        f.last_inner_height = 6;
        assert_eq!(f.row_index_at(7), None, "separator is not a row");
        assert_eq!(f.row_index_at(8), Some(0), "first list row");
        assert_eq!(f.row_index_at(10), Some(2), "last result row");
        assert_eq!(f.row_index_at(11), None, "empty row past results");
        assert_eq!(f.row_index_at(14), None, "bottom border is not a row");
        f.scroll = 2;
        assert_eq!(f.row_index_at(8), Some(2), "scroll offsets hit-test");
    }

    /// #472: `:line`, `:line:col`, and `:line-line` suffixes split off the file
    /// query, partial hints keep matching, bare hints match nothing, and an
    /// exact filename ending in `:` still wins.
    #[test]
    fn line_suffix_parsing_splits_hints_and_respects_literal_colon_filenames() {
        let mut finder =
            FileFinder::new(Arc::new(vec![entry("src/alpha.rs"), entry("src/beta.rs")]));
        for (q, expected) in [
            (
                "alpha:236-239",
                Some(LineHint {
                    line: 236,
                    end: Some(239),
                    col: None,
                }),
            ),
            (
                "alpha:239-236",
                Some(LineHint {
                    line: 236,
                    end: Some(239),
                    col: None,
                }),
            ),
            (
                "alpha:236",
                Some(LineHint {
                    line: 236,
                    end: None,
                    col: None,
                }),
            ),
            (
                "alpha:236:7",
                Some(LineHint {
                    line: 236,
                    end: None,
                    col: Some(7),
                }),
            ),
            (
                "alpha:236:0",
                Some(LineHint {
                    line: 236,
                    end: None,
                    col: None,
                }),
            ),
            (
                "alpha:99999999999999999999",
                Some(LineHint {
                    line: usize::MAX,
                    end: None,
                    col: None,
                }),
            ),
            ("alpha:0", None),
            ("alpha", None),
            ("alpha:", None),
            ("alpha:236-", None),
            ("alpha:236:", None),
        ] {
            finder.set_query(q);
            assert_eq!(finder.line_hint(), expected, "hint for {q:?}");
            assert_eq!(listed(&finder), ["src/alpha.rs"], "file match for {q:?}");
        }

        for bare in [":236", ":", "::", ":236-", ":0"] {
            finder.set_query(bare);
            assert!(
                finder.visible_results().is_empty(),
                "{bare:?} alone matches nothing"
            );
        }

        // Literal filename ending in `:` ranks first over `alpha`.
        let mut colon_finder =
            FileFinder::new(Arc::new(vec![entry("src/alpha"), entry("src/alpha:")]));
        colon_finder.set_query("alpha:");
        assert_eq!(
            listed(&colon_finder).first().copied(),
            Some("src/alpha:"),
            "exact colon filename ranks first"
        );
        assert_eq!(colon_finder.line_hint(), None);
    }

    /// #148: Turkish `İ` lowercases to more bytes than uppercase, so multi-root
    /// entries must track `filename_start` and `filename_start_lower` separately.
    #[test]
    fn multi_root_index_survives_root_names_whose_lowercase_changes_byte_length() {
        let a = tempfile::tempdir().unwrap();
        let root_i = a.path().join("İİ");
        let root_b = a.path().join("beta");
        std::fs::create_dir(&root_i).unwrap();
        std::fs::create_dir(&root_b).unwrap();
        std::fs::write(root_i.join("main.rs"), "x\n").unwrap();
        std::fs::write(root_b.join("main.rs"), "y\n").unwrap();
        let idx = build_multi_file_index(&[root_i, root_b]);
        let turkish = idx
            .iter()
            .find(|e| e.rel.starts_with("İİ/"))
            .expect("the entry keeps its root label");
        assert_eq!(&turkish.rel[turkish.filename_start..], "main.rs");
        assert_eq!(
            &turkish.rel_lower[turkish.filename_start_lower..],
            "main.rs",
            "the scoring string slices at its own offset"
        );
        assert_eq!(
            score_entry("main.rs", &turkish.rel_lower, turkish.filename_start_lower)
                .map(|(t, _)| t),
            Some(MatchTier::ExactFilename),
            "filename-tier scoring works through the unicode root label"
        );
    }

    /// #2127: `count_lines` matches editor line splitting (LF, CRLF, lone CR,
    /// mixed, empty, no trailing newline), stops as soon as `cap` has begun,
    /// returns `None` on NUL/UTF-16, missing files, or zero budget.
    #[test]
    fn count_lines_ends_lines_where_the_editor_does() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| -> PathBuf {
            let p = tmp.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let mut budget = LINE_COUNT_BUDGET;
        type LineCountCase<'a> = (&'a str, &'a [u8], usize, Option<(usize, bool)>);
        let cases: &[LineCountCase<'_>] = &[
            ("empty", b"", 5, Some((1, true))),
            ("lf", b"a\nb\n", 5, Some((2, true))),
            ("no_trail", b"a\nb", 5, Some((2, true))),
            ("capped", b"1\n2\n3\n4\n", 3, Some((3, false))),
            ("cr", b"a\rb\rc\r", 9, Some((3, true))),
            ("crlf", b"a\r\nb\r\nc", 9, Some((3, true))),
            ("mixed", b"a\rb\nc\r\n\r\nd", 9, Some((5, true))),
            ("blank", b"\n\n", 9, Some((2, true))),
            ("begun", b"x\ny", 2, Some((2, false))),
            ("utf16", b"\xff\xfea\x00\n\x00b\x00", 9, None),
        ];
        for &(name, bytes, cap, want) in cases {
            assert_eq!(
                count_lines(&file(name, bytes), cap, &mut budget),
                want,
                "{name}"
            );
        }
        assert_eq!(count_lines(&tmp.path().join("gone"), 3, &mut budget), None);
        let mut spent = 0;
        assert_eq!(
            count_lines(&file("budget0", b"a\n"), 5, &mut spent),
            None,
            "no budget left"
        );
        let long = file("long", &vec![b'x'; 300 * 1024]);
        let mut small = 64 * 1024;
        assert_eq!(
            count_lines(&long, 1, &mut small),
            Some((1, false)),
            "line 1 has begun: no need to read to its end"
        );
    }

    /// #2127: `:line` / `:line-line` / `:line:col` filters to files long enough
    /// for the line, falls back to longest-first with a notice when none reach
    /// it, clears the notice once a match qualifies, and invalidates its cache
    /// when a file grows on disk.
    #[test]
    fn a_line_hint_lists_only_files_that_have_the_line() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = vec![
            file_with_lines(tmp.path(), "web/a.ts", 50),
            file_with_lines(tmp.path(), "api/a.ts", 400),
            file_with_lines(tmp.path(), "cli/a.ts", 90),
        ];
        let web_path = entries[0].path.clone();
        let mut finder = FileFinder::new(Arc::new(entries));

        query(&mut finder, "a.ts");
        assert_eq!(listed(&finder).len(), 3, "no hint: every a.ts");
        query(&mut finder, "a.ts:318");
        assert_eq!(listed(&finder), ["api/a.ts"]);
        assert_eq!(finder.notice, None);
        query(&mut finder, "a.ts:90");
        assert_eq!(listed(&finder).len(), 2, "the last line counts");
        assert!(!listed(&finder).contains(&"web/a.ts"));
        query(&mut finder, "a.ts:40-120");
        assert_eq!(listed(&finder), ["api/a.ts"], "a range needs its last line");
        query(&mut finder, "a.ts:7:3");
        assert_eq!(listed(&finder).len(), 3, "every one has line 7");

        // Shortfall: no match reaches 5000 -> longest first + notice.
        query(&mut finder, "a.ts:5000");
        assert_eq!(listed(&finder), ["api/a.ts", "cli/a.ts", "web/a.ts"]);
        assert_eq!(
            finder.notice.as_deref(),
            Some("no match has line 5000 \u{b7} longest first")
        );
        query(&mut finder, "a.ts:318");
        assert_eq!(finder.notice, None, "notice clears once a match qualifies");

        // Growing a file on disk invalidates the cached line count.
        let grown: String = (1..=600).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&web_path, grown).unwrap();
        query(&mut finder, "a.ts:550");
        assert_eq!(listed(&finder), ["web/a.ts"]);
        assert_eq!(finder.notice, None, "grown file is recounted");
    }

    /// #2127: `set_open_lines` overrides disk line counts for open buffers,
    /// ignores edits to unranked files or unchanged maps, preserves the picked
    /// row across rechecks, and reverts to disk when a tab closes.
    #[test]
    fn open_lines_recheck_ignores_unranked_files_and_keeps_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = vec![
            file_with_lines(tmp.path(), "web/a.ts", 50),
            file_with_lines(tmp.path(), "api/a.ts", 400),
            file_with_lines(tmp.path(), "lib/a.ts", 400),
            file_with_lines(tmp.path(), "notes.md", 5),
        ];
        let (web, notes) = (entries[0].path.clone(), entries[3].path.clone());
        let mut finder = FileFinder::new(Arc::new(entries));
        assert!(
            !finder.set_open_lines(HashMap::from([(notes.clone(), 5)])),
            "no :line query, nothing to recheck"
        );

        query(&mut finder, "a.ts:318");
        let mut two = listed(&finder);
        two.sort_unstable();
        assert_eq!(two, ["api/a.ts", "lib/a.ts"]);
        let picked = finder.visible_results()[1].entry.rel.clone();
        finder.select_next();

        // Edits to an unranked file do not restart the check.
        let checks = finder.line_check_generation;
        for n in 6..15 {
            assert!(!finder.set_open_lines(HashMap::from([(notes.clone(), n)])));
        }
        assert_eq!(finder.line_check_generation, checks, "no check restarted");

        // Growing a ranked open buffer includes it and keeps the picked row.
        assert!(finder.set_open_lines(HashMap::from([(notes.clone(), 20), (web.clone(), 400)])));
        assert_eq!(finder.line_check_generation, checks + 1);
        finder.finish_line_check();
        assert_eq!(listed(&finder).len(), 3, "the grown buffer has the line");
        assert_eq!(
            finder.selected_entry().map(|e| e.rel.as_str()),
            Some(picked.as_str()),
            "the row picked stays picked"
        );

        // Identical map reruns nothing.
        let gen_after = finder.line_check_generation;
        assert!(
            !finder.set_open_lines(HashMap::from([(notes.clone(), 20), (web, 400)])),
            "same counts rerun nothing"
        );
        assert_eq!(finder.line_check_generation, gen_after);

        // Closing the ranked buffer reverts to its short saved file.
        assert!(
            finder.set_open_lines(HashMap::from([(notes, 21)])),
            "closing a ranked tab reruns"
        );
        finder.finish_line_check();
        assert!(!listed(&finder).contains(&"web/a.ts"));
    }

    /// #2127: `:line` checks reach past the first page of matches, in-flight
    /// rechecks from `set_open_lines` or `replace_entries` keep the drawn list
    /// and picked row until the answer lands (including empty->populated first
    /// index and late `apply_line_check`).
    #[test]
    fn recheck_and_index_refresh_keep_selection_in_flight() {
        let tmp = tempfile::tempdir().unwrap();
        // Forty-one short `x.ts` rank above the deeper long ones, by length.
        let mut entries: Vec<FileEntry> = (0..MAX_RESULTS + 1)
            .map(|i| file_with_lines(tmp.path(), &format!("s{i:02}/x.ts"), 2))
            .collect();
        entries.push(file_with_lines(tmp.path(), "long/a/x.ts", 10));
        entries.push(file_with_lines(tmp.path(), "long/b/x.ts", 10));
        let a = entries[MAX_RESULTS + 1].path.clone();
        let b = entries[MAX_RESULTS + 2].path.clone();

        let mut finder = FileFinder::new(Arc::new(entries.clone()));
        query(&mut finder, "x.ts");
        assert!(
            !listed(&finder).contains(&"long/a/x.ts"),
            "deep long file ranks past the first page without a hint"
        );
        query(&mut finder, "x.ts:5");
        assert_eq!(
            listed(&finder),
            ["long/a/x.ts", "long/b/x.ts"],
            ":line finds matches ranked past MAX_RESULTS"
        );
        finder.select_next();

        // Open-buffer recheck keeps list + pick while in flight, even across back-to-back updates.
        assert!(finder.set_open_lines(HashMap::from([(a.clone(), 20)])));
        assert!(finder.line_check.is_some(), "recheck running");
        assert_eq!(listed(&finder), ["long/a/x.ts", "long/b/x.ts"]);
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&b));
        assert!(finder.set_open_lines(HashMap::from([(a.clone(), 21)])));
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&b));
        finder.finish_line_check();
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&b));

        // Moving selection while a recheck runs keeps the newly picked row.
        assert!(finder.set_open_lines(HashMap::from([(a.clone(), 30)])));
        assert!(finder.line_check.is_some());
        finder.select_prev();
        finder.finish_line_check();
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&a));

        // Index refresh with `:line` keeps list + pick in flight, then lists new file.
        finder.select_next();
        entries.push(file_with_lines(tmp.path(), "long/c/x.ts", 10));
        finder.replace_entries(Arc::new(entries));
        assert!(finder.line_check.is_some());
        assert_eq!(listed(&finder), ["long/a/x.ts", "long/b/x.ts"]);
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&b));
        finder.finish_line_check();
        assert_eq!(
            listed(&finder),
            ["long/a/x.ts", "long/b/x.ts", "long/c/x.ts"]
        );
        assert_eq!(finder.selected_entry().map(|e| &e.path), Some(&b));

        // Opened before the first index landed: empty list shows unchecked matches immediately.
        let mut empty_finder = FileFinder::new(Arc::new(Vec::new()));
        query(&mut empty_finder, "x.ts:5");
        assert!(listed(&empty_finder).is_empty());
        empty_finder.replace_entries(Arc::new(vec![
            file_with_lines(tmp.path(), "short/x.ts", 2),
            file_with_lines(tmp.path(), "long/a/x.ts", 10),
        ]));
        assert!(empty_finder.line_check.is_some());
        assert_eq!(listed(&empty_finder), ["short/x.ts", "long/a/x.ts"]);
        empty_finder.finish_line_check();
        assert_eq!(listed(&empty_finder), ["long/a/x.ts"]);

        // Late `apply_line_check` preserves a row picked from unchecked matches.
        let mut late = FileFinder::new(Arc::new(vec![
            file_with_lines(tmp.path(), "a/x.ts", 10),
            file_with_lines(tmp.path(), "b/x.ts", 2),
            file_with_lines(tmp.path(), "c/x.ts", 10),
        ]));
        query(&mut late, "x.ts");
        let short = |r: &ScoredResult| r.entry.rel.starts_with("b/");
        let candidates = late.results.clone();
        late.line_check_generation += 1;
        let generation = late.line_check_generation;
        late.line_check = Some(LineCheck {
            generation,
            needed: 5,
            candidates: candidates.clone(),
            more_matched: false,
        });
        late.selected = candidates.iter().rposition(|r| !short(r)).unwrap();
        let chosen = late.selected_entry().unwrap().path.clone();
        late.apply_line_check(LineCheckDone {
            generation,
            lines: candidates
                .iter()
                .map(|r| Some(if short(r) { 2 } else { 10 }))
                .collect(),
            counted: Vec::new(),
        });
        assert_eq!(listed(&late).len(), 2);
        assert_eq!(late.selected_entry().map(|e| &e.path), Some(&chosen));
        assert_eq!(late.selected_index(), 1);
    }

    /// Non-hint `replace_entries` re-ranks against the new index, tracks the
    /// picked file when better-ranked files arrive, and clamps when shrunk.
    #[test]
    fn replace_entries_re_ranks_and_tracks_or_clamps_selection() {
        let mut finder = FileFinder::new(Arc::new(vec![entry("alpha.rs"), entry("beta.rs")]));
        finder.set_query("resolver.ts");
        assert!(finder.visible_results().is_empty());
        finder.replace_entries(Arc::new(vec![
            entry("alpha.rs"),
            entry("beta.rs"),
            entry("packages/ant-ts-lib-noggin/src/entities/files/resolver.ts"),
        ]));
        assert_eq!(
            listed(&finder).first().copied(),
            Some("packages/ant-ts-lib-noggin/src/entities/files/resolver.ts")
        );

        // Picked file stays selected when a higher-ranked file is added.
        let mut tracked = FileFinder::new(Arc::new(vec![entry("a/x.ts"), entry("b/x.ts")]));
        query(&mut tracked, "x.ts");
        tracked.select_next();
        assert_eq!(
            tracked.selected_entry().map(|e| e.rel.as_str()),
            Some("b/x.ts")
        );
        tracked.replace_entries(Arc::new(vec![
            entry("x.ts"),
            entry("a/x.ts"),
            entry("b/x.ts"),
        ]));
        assert_eq!(listed(&tracked), ["x.ts", "a/x.ts", "b/x.ts"]);
        assert_eq!(
            tracked.selected_entry().map(|e| e.rel.as_str()),
            Some("b/x.ts"),
            "picked file stays selected across index refresh"
        );

        // Selection clamps when the picked file disappears and the list shrinks.
        tracked.set_query("");
        tracked.select_next();
        tracked.select_next();
        assert_eq!(tracked.selected_index(), 2);
        tracked.replace_entries(Arc::new(vec![entry("alpha.rs")]));
        assert_eq!(
            tracked.selected_index(),
            0,
            "selection clamps to remaining rows"
        );
    }

    /// #2127 review: every keystroke of a `:line` query checks on the one
    /// worker thread the finder started, not on a thread of its own, so a
    /// stalled read cannot pile threads up; and the thread ends when the
    /// finder goes.
    #[test]
    fn line_checks_share_one_worker_that_ends_with_the_finder() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = vec![
            file_with_lines(tmp.path(), "web/a.ts", 50),
            file_with_lines(tmp.path(), "api/a.ts", 400),
        ];
        let mut finder = FileFinder::new(Arc::new(entries));
        for line in 1..=30 {
            query(&mut finder, &format!("a.ts:{line}"));
        }
        let worker = finder
            .line_worker
            .as_ref()
            .expect("the first check starts it");
        assert_eq!(
            Arc::strong_count(&worker.shared),
            2,
            "the finder and one thread hold the worker, after 30 queries"
        );
        let gone = Arc::downgrade(&worker.shared);
        drop(finder);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while gone.strong_count() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker thread must end with the finder"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// #2127 review: a replaced check stops early rather than reading on, and
    /// stale-generation answers (via the worker or directly) only fill the
    /// cache without altering the active list.
    #[test]
    fn a_replaced_check_stops_early_and_still_fills_the_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let jobs = |n: usize| -> Vec<LineJob> {
            (0..n)
                .map(|i| LineJob {
                    path: file_with_lines(tmp.path(), &format!("d{i}/a.ts"), 2).path,
                    open: None,
                    cached: None,
                })
                .collect()
        };
        let (lines, counted) = check_lines(jobs(5), 10, &|| false);
        assert_eq!((lines.len(), counted.len()), (5, 5), "all short: all read");
        let asked = std::cell::Cell::new(0);
        let replaced = || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        };
        let (lines, counted) = check_lines(jobs(5), 10, &replaced);
        assert_eq!(
            (lines.len(), counted.len()),
            (2, 2),
            "replaced after two files, it reads no third"
        );

        let short = file_with_lines(tmp.path(), "web/a.ts", 2);
        let path = short.path.clone();
        let mut finder = FileFinder::new(Arc::new(vec![short]));
        query(&mut finder, "a.ts:5");
        let before = listed(&finder).len();
        finder.line_counts.clear();
        finder
            .line_worker
            .as_ref()
            .expect("the query started it")
            .submit(LineBatch {
                generation: 0,
                jobs: vec![LineJob {
                    path: path.clone(),
                    open: None,
                    cached: None,
                }],
                needed: 5,
            });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !finder.line_counts.contains_key(&path) {
            assert!(!finder.poll_line_check(), "an older answer changes no list");
            assert!(
                std::time::Instant::now() < deadline,
                "the older answer fills the cache"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(listed(&finder).len(), before);
        assert!(!finder.poll_line_check(), "nothing else running");
    }

    /// #2127 review: a FIFO is never opened, since opening one waits for a
    /// writer; it stays listed as a file the check can't tell.
    #[cfg(unix)]
    #[test]
    fn a_line_hint_never_opens_a_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("pipe/a.ts");
        std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !made.is_ok_and(|s| s.success()) {
            return;
        }
        let entries = vec![
            FileEntry {
                path: fifo,
                ..entry("pipe/a.ts")
            },
            file_with_lines(tmp.path(), "web/a.ts", 3),
        ];
        let mut finder = FileFinder::new(Arc::new(entries));
        query(&mut finder, "a.ts:5");
        assert_eq!(listed(&finder), ["pipe/a.ts"]);
    }

    /// Parallel scoring worker scaling (capped at 8) and deterministic ranking
    /// over a large index.
    #[test]
    fn parallel_scoring_scales_workers_and_ranks_deterministically() {
        for (entries_len, available, expected) in [
            (0, 64, 1),
            (5000, 64, 1),
            (8192, 64, 2),
            (16_384, 64, 4),
            (100_000, 64, 8),
            (100_000, 4, 4),
            (100_000, 1, 1),
        ] {
            assert_eq!(
                scoring_worker_count(entries_len, available),
                expected,
                "entries={entries_len}, available={available}"
            );
        }

        let mut entries: Vec<FileEntry> = (0..10_000)
            .map(|i| entry(&format!("dir_{:02}/file_{i:05}.rs", i % 50)))
            .collect();
        entries.push(entry("dir_42/needle.rs"));
        entries.push(entry("a/needle.rs"));
        entries.push(entry("dir_10/sub_needle_extra.rs"));

        let mut finder = FileFinder::new(Arc::new(entries));
        finder.set_query("needle.rs");
        assert_eq!(listed(&finder).first().copied(), Some("a/needle.rs"));
        assert_eq!(listed(&finder).get(1).copied(), Some("dir_42/needle.rs"));
    }

    /// Manual diagnostic: walks the real `$HOME`, then types
    /// "lsp.log" one char at a time, printing per-keystroke latency.
    /// Marked #[ignore] so it never runs in CI/regular `cargo test`.
    /// Invoke as:
    ///   cargo test --release --bin croft -- --ignored --nocapture bench_cmd_p_real_home
    #[test]
    #[ignore]
    fn bench_cmd_p_real_home() {
        let home = std::env::var("HOME").expect("$HOME");
        let root = std::path::PathBuf::from(home);
        let t0 = std::time::Instant::now();
        let entries = build_file_index(&root);
        let walk_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("walk: indexed {} files in {:.0} ms", entries.len(), walk_ms);
        let arc = std::sync::Arc::new(entries);
        let mut finder = FileFinder::new(arc.clone());
        for c in "lsp.log".chars() {
            let t = std::time::Instant::now();
            finder.push_char(c);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "type '{}' -> query={:?} results={} latency={:.2} ms",
                c,
                finder.query,
                finder.visible_results().len(),
                ms
            );
        }
    }

    /// #979: whitespace separates independent search terms in Go to File (and
    /// in `fuzzy_score` for Command Palette / Symbol Picker), matching in any
    /// order while keeping `:line` hints and literal-space filenames working.
    #[test]
    fn space_separated_terms_match_paths_and_commands_in_any_order() {
        let entries = Arc::new(vec![
            entry("test_orders.py"),
            entry(".vscode/launch.json"),
            entry("src/widgets/editor.rs"),
            entry("my notes.md"),
            entry("my_notes.md"),
            entry("my/notes"),
            entry("docs/test config.json.example"),
            entry("test/a/config.json"),
        ]);
        let mut finder = FileFinder::new(entries);

        for (query, expected) in [
            ("test orders", "test_orders.py"),
            ("orders test", "test_orders.py"),
            ("vscode launch", ".vscode/launch.json"),
            ("launch vscode", ".vscode/launch.json"),
            ("widgets editor", "src/widgets/editor.rs"),
            ("vscode launch:12", ".vscode/launch.json"),
            ("my notes", "my notes.md"),
            ("test config.json", "docs/test config.json.example"),
        ] {
            finder.query = String::from(query);
            finder.refresh_results();
            let top = finder.selected_entry().map(|e| e.rel.as_str());
            assert_eq!(top, Some(expected), "query {query:?}");
        }

        finder.query = String::from("vscode launch:12");
        assert_eq!(
            finder.line_hint(),
            Some(LineHint {
                line: 12,
                end: None,
                col: None
            })
        );

        finder.query = String::from("test nonexistent");
        finder.refresh_results();
        assert!(finder.visible_results().is_empty());

        assert!(fuzzy_score("wrap toggle", "view: toggle word wrap", 0).is_some());
        assert!(fuzzy_score("wrap banana", "view: toggle word wrap", 0).is_none());
    }

    fn finish_paths(finder: &mut FileFinder) {
        let mut loader = path_loader();
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "path completion",
            || {
                finder.poll_paths(&mut loader);
                !finder.path_pending()
            },
        );
    }

    #[test]
    fn quick_open_resolves_absolute_relative_and_directory_paths_with_line_hint() {
        let tmp = tempfile::tempdir().unwrap();
        // Relative traversal resolves symlinks, including a symlinked TMPDIR.
        let base = tmp.path().canonicalize().unwrap();
        let ws = base.join("ws");
        let ext = base.join("ext");
        let sub = ext.join("nested");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let outside = ext.join("note.md");
        let sibling = ext.join("notes_extra.md");
        let hidden = ext.join(".secret");
        std::fs::write(&outside, "l1\nl2\nl3\n").unwrap();
        std::fs::write(&sibling, "hi\n").unwrap();
        std::fs::write(&hidden, "shh\n").unwrap();

        let mut finder = FileFinder::with_base_dir(Arc::new(Vec::new()), ws.clone());

        // Exact external file path resolves and surfaces first.
        finder.set_query(&outside.display().to_string());
        finish_paths(&mut finder);
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(outside.as_path())
        );

        // A background index refresh must not discard explicit path results.
        finder.replace_entries(Arc::new(vec![entry("in-workspace.rs")]));
        let selected = finder.selected_entry().unwrap();
        assert_eq!(selected.path, outside);
        assert_eq!(
            selected.char_mask,
            crate::file_index::ascii_char_mask(&selected.rel_lower)
        );

        // Prefix completion lists both matching files.
        finder.set_query(&format!("{}/note", ext.display()));
        finish_paths(&mut finder);
        let paths: Vec<PathBuf> = finder
            .visible_results()
            .iter()
            .map(|r| r.entry.path.clone())
            .collect();
        assert!(paths.contains(&outside), "missing {outside:?} in {paths:?}");
        assert!(paths.contains(&sibling), "missing {sibling:?} in {paths:?}");
        assert!(!paths.contains(&hidden), "dotfile hidden until '.' typed");

        // Typing a leading dot reveals dotfiles.
        finder.set_query(&format!("{}/.", ext.display()));
        finish_paths(&mut finder);
        assert!(
            finder
                .visible_results()
                .iter()
                .any(|r| r.entry.path == hidden)
        );

        // `:line` hint is preserved alongside external file resolution.
        finder.set_query(&format!("{}:3", outside.display()));
        finish_paths(&mut finder);
        finder.finish_line_check();
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(outside.as_path())
        );
        assert_eq!(
            finder.line_hint(),
            Some(LineHint {
                line: 3,
                end: None,
                col: None
            })
        );

        finder.set_query("../");
        finish_paths(&mut finder);
        assert!(
            finder
                .visible_results()
                .iter()
                .any(|row| row.entry.path == ext)
        );

        // Relative `../ext/note.md` resolves against base_dir.
        finder.set_query("../ext/note.md");
        finish_paths(&mut finder);
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(outside.as_path())
        );

        // Tab completion on a directory appends `/` and lists its contents.
        finder.set_query(&format!("{}/nes", ext.display()));
        finish_paths(&mut finder);
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(sub.as_path())
        );
        assert!(finder.complete_selected());
        finish_paths(&mut finder);
        assert!(finder.query.ends_with('/'), "query={}", finder.query);
    }

    #[test]
    fn open_folder_mode_lists_only_directories_and_includes_current_dir_when_browsing() {
        let tmp = tempfile::tempdir().unwrap();
        let sub_a = tmp.path().join("alpha");
        let sub_b = tmp.path().join("beta");
        let file = tmp.path().join("alpha.txt");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();
        std::fs::write(&file, "hi").unwrap();

        let mut finder =
            FileFinder::for_path_mode(FileFinderMode::OpenFolder, tmp.path().to_path_buf());
        finish_paths(&mut finder);
        // Initial empty query browses base_dir: row 0 is base_dir itself, no files listed.
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(tmp.path())
        );
        assert!(
            finder
                .visible_results()
                .iter()
                .all(|r| r.entry.path.is_dir())
        );
        assert!(
            finder
                .visible_results()
                .iter()
                .any(|r| r.entry.path == sub_a)
        );
        assert!(
            finder
                .visible_results()
                .iter()
                .any(|r| r.entry.path == sub_b)
        );

        // Typing a prefix narrows to matching directories only (skipping alpha.txt).
        finder.set_query("alp");
        finish_paths(&mut finder);
        assert_eq!(finder.visible_results().len(), 1);
        assert_eq!(
            finder.selected_entry().map(|e| e.path.as_path()),
            Some(sub_a.as_path())
        );
    }

    /// Typing forward through the persistent `ScorePool` and backspacing
    /// through the 8-entry `prefix_cache` produces the exact same top results
    /// as fresh full-corpus scans.
    #[test]
    fn prefix_cache_and_parallel_pool_match_fresh_scan() {
        let mut raw = Vec::with_capacity(10_000);
        for i in 0..10_000 {
            raw.push(entry(&format!(
                "pkg_{:02}/sub_{:02}/mod_{i:04}.rs",
                i % 20,
                (i / 20) % 25
            )));
        }
        raw.push(entry("src/widgets/editor_finder.rs"));
        let entries = Arc::new(raw);
        let mut incremental = FileFinder::new(Arc::clone(&entries));
        let steps = [
            "e", "ed", "edi", "edit", "editor", "edit", "edi", "ed", "mod_0042",
        ];
        for q in steps {
            incremental.set_query(q);
            let mut fresh = FileFinder::new(Arc::clone(&entries));
            fresh.set_query(q);
            assert_eq!(
                listed(&incremental),
                listed(&fresh),
                "incremental/backspace query {q:?} must match fresh scan"
            );
        }
    }
}

//! The search itself: walking the workspace in parallel, honouring .gitignore and leaving
//! out binaries and version-control stores, streaming each file's hits, and searching an
//! unsaved buffer's text the same way.

use super::*;

pub(super) const MAX_LINE_LEN: usize = 200;

pub(super) struct HitSink<'a> {
    path: PathBuf,
    matcher: &'a SearchMatcher,
    batch: &'a mut Vec<SearchHit>,
    cancel: Option<Arc<AtomicBool>>,
    budget: Option<&'a HitBudget>,
}

impl<'a> Sink for HitSink<'a> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        mat: &SinkMatch<'_>,
    ) -> Result<bool, std::io::Error> {
        if let Some(c) = self.cancel.as_ref()
            && c.load(Ordering::Relaxed)
        {
            return Ok(false);
        }
        let line_no = mat.line_number().unwrap_or(0) as usize;
        let line_str = std::str::from_utf8(mat.bytes()).unwrap_or("");
        let stripped = line_str.trim_end_matches(['\r', '\n']);
        // The indent is trimmed only up to where the first match starts: a
        // match that begins in it (a query starting with whitespace) would
        // otherwise lose its highlight in the preview.
        let indent = stripped.len() - stripped.trim_start().len();
        let (first_start, count, had_error) = match_first_and_count(stripped, self.matcher);
        if had_error && let Some(b) = self.budget {
            b.mark_truncated();
        }
        let start = if indent == 0 {
            0
        } else {
            first_start.map_or(indent, |s| s.min(indent))
        };
        let trimmed = stripped.get(start..).unwrap_or(stripped.trim_start());
        let cut = if trimmed.chars().count() > MAX_LINE_LEN {
            // Cut plainly, no trailing ellipsis marker (no ellipsis anywhere).
            trimmed.chars().take(MAX_LINE_LEN).collect()
        } else {
            trimmed.to_string()
        };
        self.batch.push(SearchHit {
            path: self.path.clone(),
            line_no,
            line_text: cut,
            multiline: None,
            // A listed line is at least one result, even one whose bytes
            // are not UTF-8 and so cannot be counted.
            matches: count.max(1),
        });
        Ok(true)
    }
}

/// Find the byte start of the first match and the total number of matches on
/// `line` in one pass, avoiding double-matching every hit line while sharing
/// the UTF-8 advancement and adjacent-empty-match rules of `replace_in_line`.
/// Also reports whether the matcher aborted with an error (e.g. backtrack limit).
fn match_first_and_count(line: &str, matcher: &SearchMatcher) -> (Option<usize>, usize, bool) {
    let mut first = None;
    let mut count = 0;
    let mut had_error = false;
    for span in try_match_spans(line, matcher) {
        match span {
            Ok(m) => {
                if first.is_none() {
                    first = Some(m.start());
                }
                count += 1;
            }
            Err(()) => {
                had_error = true;
                break;
            }
        }
    }
    (first, count, had_error)
}

// An explicit multi-line query needs the entire UTF-8 file. Bound each
// worker to the same maximum size as a normal editable document.
const MULTILINE_LIMIT: usize = 50 * 1024 * 1024;

/// Maximum multi-line hits retained per search run (#1005). Broad dotall
/// queries such as `(?s).` over a large file could otherwise allocate tens of
/// millions of hits before the UI ever renders.
pub(super) const MAX_MULTILINE_HITS: usize = 50_000;

/// Shared hit budget across dirty buffers and parallel walker threads.
pub(super) struct HitBudget {
    remaining: AtomicUsize,
    truncated: AtomicBool,
}

impl HitBudget {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(limit),
            truncated: AtomicBool::new(false),
        }
    }

    /// Reserve one hit slot; returns `false` and marks truncated when full.
    pub(super) fn take(&self) -> bool {
        let mut cur = self.remaining.load(Ordering::Relaxed);
        loop {
            if cur == 0 {
                self.truncated.store(true, Ordering::Relaxed);
                return false;
            }
            match self.remaining.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(next) => cur = next,
            }
        }
    }

    /// Record that the scan stopped early (for example, a matcher backtrack error)
    /// so callers treat results as incomplete instead of `Done`.
    pub(super) fn mark_truncated(&self) {
        self.truncated.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_truncated(&self) -> bool {
        self.truncated.load(Ordering::Relaxed)
    }
}

pub(super) fn multiline_text_allowed(content: &str) -> bool {
    content.len() <= MULTILINE_LIMIT && !content.as_bytes().contains(&0)
}

fn read_multiline(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MULTILINE_LIMIT as u64 {
        return None;
    }
    let mut text = String::new();
    file.take(MULTILINE_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// Match against full text so even assertions outside the matched lines
/// see exactly what Replace All will see. Advance coordinates incrementally
/// instead of recounting all preceding lines for each match.
pub(super) fn collect_multiline(
    path: &Path,
    content: &str,
    matcher: &SearchMatcher,
    cancel: Option<&AtomicBool>,
    budget: Option<&HitBudget>,
    out: &mut Vec<SearchHit>,
) {
    if !multiline_text_allowed(content) {
        return;
    }
    let (mut line_no, mut column, mut scanned, mut line_start) = (1, 0, 0, 0);
    for span in try_match_spans(content, matcher) {
        let Ok(m) = span else {
            if let Some(b) = budget {
                b.mark_truncated();
            }
            break;
        };
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if budget.is_some_and(|b| !b.take()) {
            break;
        }
        let (start, end) = (m.start(), m.end());
        for (i, c) in content[scanned..start].char_indices() {
            if c == '\n' {
                line_no += 1;
                line_start = scanned + i + 1;
                column = 0;
            } else {
                column += 1;
            }
        }
        scanned = start;
        // Keep a bounded amount of context even on minified lines.
        let prefix = &content[line_start..start];
        let from = prefix
            .char_indices()
            .rev()
            .nth(MAX_LINE_LEN / 2 - 1)
            .map_or(0, |(i, _)| i);
        let lead = prefix[from..].trim_start();
        let matched = &content[start..end];
        let mut line_text = lead.to_owned();
        line_text.extend(matched.chars().take(MAX_LINE_LEN - lead.chars().count()));
        let preview = lead.len()..line_text.len();
        let clipped = preview.len() != matched.len();
        let end_line = line_no + matched.matches('\n').count();
        out.push(SearchHit {
            path: path.to_path_buf(),
            line_no,
            line_text,
            multiline: Some(Box::new(MultilineSpan {
                column,
                end_line,
                preview,
                clipped,
            })),
            matches: 1,
        });
    }
}

/// The query as the user typed it (#1175, #1005): spaces, tabs, and deliberate
/// line breaks inserted via Ctrl+Enter are all part of what's searched, while
/// ordinary pastes sanitize control characters at the input boundary.
pub fn as_typed(query: &str) -> &str {
    query
}

/// Stream every match for `query` under `root` into `on_batch`, one batch
/// per file. Honours `.gitignore` and skips binaries via NUL detection.
/// Walks in parallel using `WalkBuilder::build_parallel` and uses
/// `grep-searcher` + `grep-regex` (the same engine that powers ripgrep).
/// Set `cancel` to abort an in-flight scan.
#[cfg(any(test, feature = "test-hooks"))]
pub fn search_workspace_streaming<F>(
    root: &Path,
    query: &str,
    opts: SearchOpts,
    cancel: &Arc<AtomicBool>,
    on_batch: F,
) where
    F: FnMut(Vec<SearchHit>) + Send + Clone,
{
    search_workspace_streaming_skipping(root, query, opts, cancel, &HashSet::new(), on_batch);
}

/// Like `search_workspace_streaming` but skips any walked file whose
/// canonical path is in `skip`. Used for dirty-aware search: files open in
/// unsaved editors are searched from their in-memory buffer instead, so the
/// stale on-disk copy must not also contribute (duplicate / outdated) hits.
#[cfg(any(test, feature = "test-hooks"))]
pub fn search_workspace_streaming_skipping<F>(
    root: &Path,
    query: &str,
    opts: SearchOpts,
    cancel: &Arc<AtomicBool>,
    skip: &HashSet<PathBuf>,
    on_batch: F,
) where
    F: FnMut(Vec<SearchHit>) + Send + Clone,
{
    search_workspace_streaming_filtered(
        root,
        query,
        opts,
        cancel,
        skip,
        &PathFilter::default(),
        on_batch,
    );
}

/// Like `search_workspace_streaming_skipping` but also honours a `PathFilter`
/// (VS Code's "files to include" / "files to exclude" glob inputs). A file is
/// searched only when `filter.allows(root, path)` returns true. Returns `true`
/// if results hit the multi-line match limit and were truncated.
pub fn search_workspace_streaming_filtered<F>(
    root: &Path,
    query: &str,
    opts: SearchOpts,
    cancel: &Arc<AtomicBool>,
    skip: &HashSet<PathBuf>,
    filter: &PathFilter,
    on_batch: F,
) -> bool
where
    F: FnMut(Vec<SearchHit>) + Send + Clone,
{
    let budget = Arc::new(HitBudget::new(MAX_MULTILINE_HITS));
    search_workspace_streaming_bounded(root, query, opts, cancel, skip, filter, &budget, on_batch);
    budget.is_truncated()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn search_workspace_streaming_bounded<F>(
    root: &Path,
    query: &str,
    opts: SearchOpts,
    cancel: &Arc<AtomicBool>,
    skip: &HashSet<PathBuf>,
    filter: &PathFilter,
    budget: &Arc<HitBudget>,
    on_batch: F,
) where
    F: FnMut(Vec<SearchHit>) + Send + Clone,
{
    let q = as_typed(query);
    if q.is_empty() {
        return;
    }
    let Some(matcher) = build_matcher(q, opts) else {
        return;
    };
    let multiline = is_multiline_query(q, opts);
    // Dotfiles are searched (#1648): `.env`, `.github/workflows` and lint
    // configs are among the files most searched, and Quick Open already
    // lists them. `hidden(true)` skipped every dot-entry, whole `.github`
    // tree included. A repository's own store stays out, as VS Code's
    // default `files.exclude` keeps it out.
    let blocked = crate::file_index::macos_blocked_paths();
    let link_root = root.to_path_buf();
    let link_budget = crate::file_index::LinkedDirBudget::new();
    let kept = filter.clone();
    let own_stores = crate::paths::own_stores();
    let walker = WalkBuilder::new(root)
        .git_ignore(true)
        // Keep the alias in results and let `ignore` break cycles (#985).
        .follow_links(true)
        .hidden(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            if is_vcs_store(entry.file_name())
                || own_stores.iter().any(|s| s == entry.path())
                || !kept.walks(entry.path())
            {
                return false;
            }
            if !entry.path_is_symlink() {
                return true;
            }
            crate::file_index::linked_target(entry.path(), &link_root, &blocked)
                .is_some_and(|target| !path_in_vcs_store(&target) && link_budget.admit(&target))
        })
        .build_parallel();
    let root = root.to_path_buf();
    let skip_names: Arc<HashSet<std::ffi::OsString>> = Arc::new(
        skip.iter()
            .filter_map(|p| p.file_name().map(std::ffi::OsStr::to_os_string))
            .collect(),
    );
    walker.run(|| {
        let matcher = matcher.clone();
        let cancel = cancel.clone();
        let budget = budget.clone();
        let skip = skip.clone();
        let skip_names = skip_names.clone();
        let filter = filter.clone();
        let root = root.clone();
        let mut on_batch = on_batch.clone();
        // Reuse one 64 KiB searcher buffer per worker thread instead of
        // allocating a fresh Searcher for every walked file.
        let mut searcher = build_searcher();
        Box::new(move |entry| {
            if cancel.load(Ordering::Relaxed) || budget.is_truncated() {
                return WalkState::Quit;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(_) => return WalkState::Continue,
            };
            if !entry
                .file_type()
                .is_some_and(|t| t.is_file() || (t.is_symlink() && entry.path().is_file()))
            {
                return WalkState::Continue;
            }
            let path = entry.path();
            // Apply the include/exclude glob filter before any IO on the file.
            if !filter.is_empty() && !filter.allows(&root, path) {
                return WalkState::Continue;
            }
            // Dirty files are searched from their in-memory buffer elsewhere;
            // skip the stale disk copy. Only pay the canonicalize syscall when
            // a file shares a basename with a dirty buffer or is itself a link.
            if !skip.is_empty()
                && (skip.contains(path)
                    || ((entry.path_is_symlink()
                        || path.file_name().is_some_and(|n| skip_names.contains(n)))
                        && path.canonicalize().is_ok_and(|canon| skip.contains(&canon))))
            {
                return WalkState::Continue;
            }
            let mut batch: Vec<SearchHit> = Vec::new();
            if multiline {
                if let Some(text) = read_multiline(path) {
                    collect_multiline(
                        path,
                        &text,
                        &matcher,
                        Some(&cancel),
                        Some(&budget),
                        &mut batch,
                    );
                }
            } else {
                let mut sink = HitSink {
                    path: path.to_path_buf(),
                    matcher: &matcher,
                    batch: &mut batch,
                    cancel: Some(cancel.clone()),
                    budget: Some(&budget),
                };
                let _ = searcher.search_path(&matcher, path, &mut sink);
            }
            if !batch.is_empty() {
                on_batch(batch);
            }
            if budget.is_truncated() {
                WalkState::Quit
            } else {
                WalkState::Continue
            }
        })
    });
}

/// A version-control store (`.git`, `.hg`, `.svn`, `.bzr`, `CVS`): never
/// searched, as VS Code's default `files.exclude` keeps it out. `.git` can be
/// a worktree's gitlink file as well as a directory.
pub(super) fn is_vcs_store(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(".git" | ".hg" | ".svn" | ".bzr" | "CVS")
    )
}

/// True when any component of `path` is a VCS store directory (`.git`, `.hg`,
/// `.svn`, `.bzr`, `CVS`), shared by search and Replace All target checks.
pub fn path_in_vcs_store(path: &Path) -> bool {
    path.components().any(|p| is_vcs_store(p.as_os_str()))
}

/// Aggregating wrapper around `search_workspace_streaming`. Returns every
/// match - no arbitrary cap. Honours `.gitignore`. Order is non-deterministic
/// because the walker is parallel; callers that need ordering must sort.
#[cfg(any(test, feature = "test-hooks"))]
pub fn search_workspace(root: &Path, query: &str, opts: SearchOpts) -> Vec<SearchHit> {
    let cancel = Arc::new(AtomicBool::new(false));
    let collected: Arc<std::sync::Mutex<Vec<SearchHit>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let collected_for_cb = collected.clone();
    search_workspace_streaming(root, query, opts, &cancel, move |batch| {
        if let Ok(mut g) = collected_for_cb.lock() {
            g.extend(batch);
        }
    });
    Arc::try_unwrap(collected)
        .map(|m| m.into_inner().unwrap_or_default())
        .unwrap_or_default()
}

/// Cheap "could this line match at all?" pre-filter for bulk scans.
///
/// [`split_for_highlight`] copies the whole line (twice, when the search is
/// case-insensitive) before it can answer, which is nothing on a screenful
/// and everything when sweeping megabytes of log. This answers the same
/// question without allocating, and is deliberately CONSERVATIVE: it may say
/// `true` for a line that turns out not to match, and must never say `false`
/// for one that does, so a caller can only use it to skip work.
///
/// `whole_word` is ignored on purpose: it only ever narrows the match set, so
/// plain containment stays a superset. Regex and non-ASCII fall straight
/// through to the exact path rather than reimplementing their semantics here.
pub fn line_may_match(line: &str, needle: &str, opts: SearchOpts) -> bool {
    if needle.is_empty() || opts.use_regex {
        return true;
    }
    if !line.is_ascii() || !needle.is_ascii() {
        return true;
    }
    if opts.case_sensitive {
        return line.contains(needle);
    }
    let (hay, pat) = (line.as_bytes(), needle.as_bytes());
    if pat.len() > hay.len() {
        return false;
    }
    let first_lo = pat[0].to_ascii_lowercase();
    let first_hi = pat[0].to_ascii_uppercase();
    let limit = hay.len() - pat.len() + 1;
    let mut pos = 0usize;
    while pos < limit {
        let rel = if first_lo == first_hi {
            memchr::memchr(first_lo, &hay[pos..limit])
        } else {
            memchr::memchr2(first_lo, first_hi, &hay[pos..limit])
        };
        let Some(rel) = rel else {
            return false;
        };
        let abs = pos + rel;
        if hay[abs..abs + pat.len()].eq_ignore_ascii_case(pat) {
            return true;
        }
        pos = abs + 1;
    }
    false
}

/// Per-text search helper. Wraps `grep-searcher` so the matching logic is
/// identical to the file-walking engine (same regex, line numbers, trimming).
/// Honours the three `SearchOpts` toggles. Used both by tests and by the
/// dirty-aware worker to search unsaved in-memory buffers. Regex compilation
/// failure for invalid patterns is silent: returns no matches.
#[cfg(any(test, feature = "test-hooks"))]
pub fn collect_matches_in_text(
    path: &Path,
    content: &str,
    query: &str,
    opts: SearchOpts,
    out: &mut Vec<SearchHit>,
) {
    let budget = HitBudget::new(MAX_MULTILINE_HITS);
    collect_matches_in_text_bounded(path, content, query, opts, Some(&budget), out);
}

pub(super) fn collect_matches_in_text_bounded(
    path: &Path,
    content: &str,
    query: &str,
    opts: SearchOpts,
    budget: Option<&HitBudget>,
    out: &mut Vec<SearchHit>,
) {
    let q = as_typed(query);
    if q.is_empty() {
        return;
    }
    let Some(matcher) = build_matcher(q, opts) else {
        return;
    };
    if is_multiline_query(q, opts) {
        collect_multiline(path, content, &matcher, None, budget, out);
        return;
    }
    let mut sink = HitSink {
        path: path.to_path_buf(),
        matcher: &matcher,
        batch: out,
        cancel: None,
        budget,
    };
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .build();
    let _ = searcher.search_slice(&matcher, content.as_bytes(), &mut sink);
}

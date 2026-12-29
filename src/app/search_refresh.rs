//! Keeping the Search side bar's list true once its run has ended (#3305): the
//! files that change after it, in an open tab or on disk, are searched again on
//! their own, and their hits take the old ones' places.

use super::*;
use crate::search::{FileSearch, PathFilter, SearchHit};
use crate::widgets::search::SearchProgress;
use std::collections::HashSet;
use std::hash::{Hash as _, Hasher as _};
use std::time::{Duration, Instant};

/// How long the files must have been left alone, so typing is not chased.
const QUIET: Duration = Duration::from_millis(300);
/// How long a file that never is waits at most.
const AT_MOST: Duration = Duration::from_secs(1);
/// More changed files than this while the panel is hidden, and coming back
/// to it runs the whole search again.
const MOST_HIDDEN: usize = 5_000;

type Edited = HashSet<(PathBuf, u64)>;
/// What a search of some files found, whether it left some out, and how long it
/// took.
type Found = (Vec<SearchHit>, bool, Duration);

#[derive(Default)]
pub(super) struct SearchRefresh {
    /// The unsaved tabs as last looked at, each with its edit count, and a
    /// hash of them that says at no cost that nothing moved.
    edited: Edited,
    edited_hash: u64,
    /// The files that changed since they were searched, and when the first
    /// and the last of them did.
    stale: HashSet<PathBuf>,
    since: Option<(Instant, Instant)>,
    /// The search of some, for the run whose hits they are.
    job: Option<(crate::jobs::Job<Found>, u64, HashSet<PathBuf>)>,
    /// No other starts before this, so big files written without end are not
    /// read without end.
    rest_until: Option<Instant>,
}

impl SearchRefresh {
    fn changed(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        self.stale.extend(files);
        let now = Instant::now();
        self.since = Some((self.since.map_or(now, |(first, _)| first), now));
    }
}

impl App {
    fn edited_files(&self) -> impl Iterator<Item = (&PathBuf, u64)> {
        self.unsaved_file_tabs()
            .map(|(path, tab)| (path, tab.edit_seq))
    }

    fn edited_hash(&self) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        self.edited_files().for_each(|tab| tab.hash(&mut hasher));
        hasher.finish()
    }

    /// A run starts, which reads every file as it is now.
    pub(super) fn restart_search_refresh(&mut self) {
        self.search_refresh = SearchRefresh {
            edited: self.edited_files().map(|(p, n)| (p.clone(), n)).collect(),
            edited_hash: self.edited_hash(),
            ..SearchRefresh::default()
        };
    }

    /// `files` changed on disk.
    pub(super) fn search_files_changed<'a>(&mut self, files: impl Iterator<Item = &'a PathBuf>) {
        if crate::search::as_typed(&self.search.query).is_empty() {
            return;
        }
        let mut files = files.peekable();
        if files.peek().is_some() {
            self.search_refresh.changed(files.cloned());
        }
    }

    /// Search the files that changed since the run again, and take in what
    /// was found. True when the list changed.
    pub(super) fn poll_search_refresh(&mut self) -> bool {
        if crate::search::as_typed(&self.search.query).is_empty() {
            return false;
        }
        let hash = self.edited_hash();
        if hash != self.search_refresh.edited_hash {
            let edited: Edited = self.edited_files().map(|(p, n)| (p.clone(), n)).collect();
            let was = std::mem::replace(&mut self.search_refresh.edited, edited);
            self.search_refresh.edited_hash = hash;
            let now = &self.search_refresh.edited;
            // An edit, and an undo, a save or a close back to what is on disk.
            let moved: Vec<PathBuf> = was
                .symmetric_difference(now)
                .map(|(p, _)| p.clone())
                .collect();
            // Only the order moved when the focus went to another split.
            if !moved.is_empty() {
                self.search_refresh.changed(moved);
            }
        }
        if !self.search_shown() {
            if self.search_refresh.stale.len() > MOST_HIDDEN {
                self.search_refresh.stale.clear();
                self.search.progress = SearchProgress::Cancelled;
            }
            return false;
        }
        // The rows hold still while the user is about to click one.
        let now = Instant::now();
        if self.search.pointed_until().is_some_and(|until| now < until) {
            return false;
        }
        let changed = self.land_search_refresh();
        if self.next_search_refresh().is_some_and(|at| at <= now) {
            self.start_search_refresh();
        }
        changed
    }

    fn search_shown(&self) -> bool {
        self.show_tree && self.sidebar_view == SidebarView::Search
    }

    /// When the changed files are searched again, if any wait for it.
    pub(super) fn next_search_refresh(&self) -> Option<Instant> {
        let refresh = &self.search_refresh;
        // A run that is still going, or was cut short, is no whole answer to
        // keep up.
        let ended = matches!(
            self.search.progress,
            SearchProgress::Finished | SearchProgress::Truncated
        );
        if !ended || !self.search_shown() || refresh.job.is_some() {
            return None;
        }
        let (first, last) = refresh.since?;
        let due = (last + QUIET).min(first + AT_MOST);
        Some(due)
            .max(refresh.rest_until)
            .max(self.search.pointed_until())
    }

    fn land_search_refresh(&mut self) -> bool {
        let Some((job, ..)) = self.search_refresh.job.as_ref() else {
            return false;
        };
        let found = match job.poll() {
            crate::jobs::Poll::Pending => return false,
            crate::jobs::Poll::Done(found) => Some(found),
            crate::jobs::Poll::Died => None,
        };
        let refresh = &mut self.search_refresh;
        // Not the time it waited for the panel to be shown again.
        let took = found.as_ref().map_or(QUIET, |(.., took)| *took);
        refresh.rest_until = Instant::now().checked_add(took * 5);
        let job = refresh.job.take();
        match (found, job) {
            (Some((found, cut, _)), Some((_, run, files))) if run == self.search.run => {
                if cut {
                    self.search.progress = SearchProgress::Truncated;
                }
                self.search.replace_file_hits(&files, found) || cut
            }
            _ => false,
        }
    }

    fn start_search_refresh(&mut self) {
        let refresh = &mut self.search_refresh;
        refresh.since = None;
        let files = std::mem::take(&mut refresh.stale);
        let buffers = self
            .unsaved_file_tabs()
            .map(|(path, tab)| {
                // A folder stands for all in it, as when the hits are replaced.
                let searched = path.ancestors().any(|p| files.contains(p));
                let text = searched.then(|| tab.lines.join("\n"));
                (path.clone(), text)
            })
            .collect();
        let search = FileSearch {
            roots: self.roots.iter().map(Path::to_path_buf).collect(),
            query: self.search.query.clone(),
            opts: self.search.opts,
            filter: PathFilter::new(&self.search.include, &self.search.effective_exclude()),
            buffers,
            files: files.clone(),
            kept: self.search.multiline_hits_outside(&files),
        };
        let search = move || {
            let started = Instant::now();
            let (hits, cut) = search.hits();
            (hits, cut, started.elapsed())
        };
        let job = crate::jobs::Job::spawn("search-refresh", crate::jobs::Start::Now, search);
        // With no thread for it, the next change tries again.
        if let Ok(job) = job {
            self.search_refresh.job = Some((job, self.search.run, files));
        }
    }
}

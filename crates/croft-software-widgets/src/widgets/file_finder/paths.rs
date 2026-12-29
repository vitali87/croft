//! Path completion for Quick Open, Open File and Open Folder (#1498).
//! A worker shared across picker instances bounds even blocked reads.
//! Changing the query discards both the old rows and an early Enter or Tab.

use super::*;
use crate::jobs::{Latest, Poll};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

#[derive(Clone, Copy)]
pub enum PathAction {
    Complete,
    Open,
}

pub(super) struct Pending {
    query: Option<Query>,
    action: Option<PathAction>,
}

impl Pending {
    pub(super) fn new(finder: &FileFinder) -> Self {
        Self {
            query: Some(Query {
                text: finder.query.clone(),
                base: finder.base_dir.clone(),
                mode: finder.mode,
            }),
            action: None,
        }
    }
}

pub struct Query {
    text: String,
    base: Option<PathBuf>,
    mode: FileFinderMode,
}

pub type PathLoader = Latest<Query, (Vec<ScoredResult>, Option<LineHint>)>;

pub fn path_loader() -> PathLoader {
    Latest::new("open-paths", Query::complete)
}

impl FileFinder {
    pub fn defer_path_action(&mut self, action: PathAction) -> bool {
        if let Some(pending) = self.pending_path.as_mut() {
            pending.action = Some(action);
            true
        } else {
            false
        }
    }

    /// Submit once per frame, so a paste or burst of keystrokes lists only
    /// the last directory. Return whether the display changed and whether
    /// Enter was pressed while this exact query was outstanding.
    pub fn poll_paths(&mut self, loader: &mut PathLoader) -> (bool, bool) {
        let Some(pending) = self.pending_path.as_mut() else {
            loader.forget();
            return (false, false);
        };
        if let Some(query) = pending.query.take()
            && let Err(error) = loader.ask(query)
        {
            self.pending_path = None;
            self.notice = Some(format!("Path lookup failed: {error}"));
            return (true, false);
        }
        match loader.poll() {
            Poll::Pending => (false, false),
            Poll::Died => {
                self.pending_path = None;
                self.notice = Some(String::from("Path lookup stopped"));
                (true, false)
            }
            Poll::Done((results, hint)) => {
                self.results = results;
                self.path_hint = hint;
                self.selected = 0;
                self.scroll = 0;
                let action = pending.action;
                self.pending_path = None;
                if matches!(action, Some(PathAction::Complete)) {
                    self.complete_selected();
                }
                (true, matches!(action, Some(PathAction::Open)))
            }
        }
    }

    pub fn selected_directory(&self) -> bool {
        self.is_path_mode()
            && self
                .selected_entry()
                .is_some_and(|entry| entry.rel.ends_with('/'))
    }

    /// Directory display paths already end in a slash. Reuse that worker
    /// result even if the mount becomes unreachable after painting it.
    pub fn complete_selected(&mut self) -> bool {
        if !self.is_path_mode() {
            return false;
        }
        if self.defer_path_action(PathAction::Complete) {
            return true;
        }
        let Some(entry) = self.selected_entry() else {
            return false;
        };
        let mut text = entry.rel.clone();
        // A file keeps the line the query asked for; a folder has none.
        if self.path_hint.is_some() && !text.ends_with('/') {
            let query = self.query.trim();
            text.push_str(&query[split_line_hint(query).0.len()..]);
        }
        self.set_query(&text);
        true
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn path_pending(&self) -> bool {
        self.pending_path.is_some()
    }
}

/// Whether `query` looks like an explicit filesystem path (`/`, `~/`, `~`,
/// `.`, `..`, `./`, `../`) that Quick Open resolves directly on disk (#1498).
pub(super) fn is_fs_path_query(query: &str) -> bool {
    let s = query.trim();
    s.starts_with('/')
        || s == "~"
        || s.starts_with("~/")
        || s == "."
        || s == ".."
        || s.starts_with("./")
        || s.starts_with("../")
}

fn home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home);
    path.is_absolute().then_some(path)
}

fn expand(raw: &str, base: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    let path = if raw == "~" {
        home_dir()?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir()?.join(rest.trim_start_matches('/'))
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        base?.join(raw)
    };
    // Resolve parents through the filesystem so link/../ follows the
    // actual directory. Other paths keep their original symlink spelling.
    if path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        if path.components().next_back() == Some(std::path::Component::ParentDir) {
            return path.canonicalize().ok();
        }
        let parent = path.parent()?.canonicalize().ok()?;
        Some(parent.join(path.file_name()?))
    } else {
        Some(path.components().collect())
    }
}

fn fs_entry(path: PathBuf, is_dir: bool, tilde_style: bool) -> ScoredResult {
    let mut rel = if tilde_style {
        crate::recent::display_path(&path)
    } else {
        path.display().to_string()
    };
    if is_dir && !rel.ends_with('/') {
        rel.push('/');
    }
    let rel_lower = rel.to_lowercase();
    let calc_start = |s: &str| {
        let trimmed = s.strip_suffix('/').unwrap_or(s);
        trimmed.rfind('/').filter(|&i| i > 0).map_or(0, |i| i + 1)
    };
    let filename_start = calc_start(&rel);
    let filename_start_lower = calc_start(&rel_lower);
    ScoredResult {
        entry: FileEntry {
            path,
            rel,
            char_mask: crate::file_index::ascii_char_mask(&rel_lower),
            rel_lower,
            filename_start,
            filename_start_lower,
        },
    }
}

impl Query {
    fn complete(self, stop: &AtomicBool) -> (Vec<ScoredResult>, Option<LineHint>) {
        let text = self.text.trim();
        let (raw, hint) = if self.mode == FileFinderMode::OpenFolder {
            (text, None)
        } else {
            split_line_hint(text)
        };
        let tilde = text == "~" || text.starts_with("~/");
        // A literal file such as report:2026 wins over the line suffix.
        if raw != text
            && let Some(literal) = expand(text, self.base.as_deref())
            && literal.is_file()
        {
            return (vec![fs_entry(literal, false, tilde)], None);
        }
        let browsing = raw.is_empty()
            || raw.ends_with('/')
            || matches!(raw, "~" | "." | "..")
            || raw.ends_with("/..");
        let dot = raw.ends_with("/.");
        let Some(path) = expand(raw, self.base.as_deref()) else {
            return (Vec::new(), None);
        };
        let (dir, stem) = if browsing {
            (path.clone(), String::new())
        } else if dot {
            (path.clone(), String::from("."))
        } else {
            (
                path.parent().unwrap_or(&path).to_path_buf(),
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
            )
        };
        let folders = self.mode == FileFinderMode::OpenFolder;
        // Bound the ranked set even for very large directories.
        let mut best = std::collections::BTreeMap::new();
        // An exact path can be opened even without permission to list its parent.
        if (!browsing || folders)
            && !dot
            && let Ok(meta) = path.metadata()
            && (meta.is_dir() || (!folders && meta.is_file()))
        {
            best.insert((0, String::new(), path.clone()), meta.is_dir());
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if stop.load(AtomicOrdering::Relaxed) {
                    return (Vec::new(), None);
                }
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with('.') && !stem.starts_with('.') {
                    continue;
                }
                let candidate = entry.path();
                if candidate == path && !best.is_empty() {
                    continue;
                }
                let starts = name.starts_with(&stem);
                if !starts && !name.contains(&stem) {
                    continue;
                }
                let kind = match entry.file_type() {
                    Ok(kind) if !kind.is_symlink() => kind,
                    _ => match candidate.metadata() {
                        Ok(meta) => meta.file_type(),
                        Err(_) => continue,
                    },
                };
                if !kind.is_dir() && (folders || !kind.is_file()) {
                    continue;
                }
                let tier = if !starts || (stem.is_empty() && !kind.is_dir()) {
                    2
                } else {
                    1
                };
                best.insert((tier, name, candidate), kind.is_dir());
                if best.len() > MAX_RESULTS {
                    best.pop_last();
                }
            }
        }
        (
            best.into_iter()
                .map(|((_, _, path), is_dir)| fs_entry(path, is_dir, tilde))
                .collect(),
            hint,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn path_completion_drops_a_stale_enter_and_runs_only_the_newest_tab() {
        let (started, running) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let mut loader = Latest::new("slow-path", move |query: Query, _| {
            if query.text == "/slow" {
                started.send(std::thread::current().id()).unwrap();
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(15));
            }
            let name = format!("{}-result", query.text);
            (vec![fs_entry(PathBuf::from(name), false, false)], None)
        });
        let mut picker = FileFinder::for_path_mode(FileFinderMode::OpenFile, PathBuf::from("/"));
        picker.set_query("/slow");
        assert_eq!(picker.poll_paths(&mut loader), (false, false));
        assert_ne!(
            running.recv_timeout(Duration::from_secs(10)).unwrap(),
            std::thread::current().id()
        );
        assert!(picker.defer_path_action(PathAction::Open));
        picker.set_query("/fast");
        assert!(picker.complete_selected());
        assert!(picker.selected_entry().is_none());
        crate::test_budget::await_spawned(Duration::from_secs(5), "faster path", || {
            let (changed, open) = picker.poll_paths(&mut loader);
            assert!(!open);
            changed
        });
        assert_eq!(picker.query, "/fast-result");
        release.send(()).unwrap();
        picker.set_query("final");
        crate::test_budget::await_spawned(Duration::from_secs(5), "final query", || {
            assert!(!picker.poll_paths(&mut loader).1);
            !picker.path_pending()
        });
        assert_eq!(picker.selected_entry().unwrap().rel, "final-result");
    }

    /// Tab completes a file's name and keeps the line it was asked to open at.
    #[test]
    fn completing_a_file_keeps_its_line_suffix() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("main.rs"), "").unwrap();
        std::fs::create_dir(root.path().join("docs")).unwrap();
        let mut loader = path_loader();
        let mut complete = |text: &str| {
            let mut picker =
                FileFinder::for_path_mode(FileFinderMode::OpenFile, root.path().to_path_buf());
            picker.set_query(text);
            assert!(picker.complete_selected());
            crate::test_budget::await_spawned(Duration::from_secs(5), "completion", || {
                picker.poll_paths(&mut loader);
                !picker.path_pending()
            });
            (picker.query.clone(), picker.line_hint())
        };
        let (query, hint) = complete("./mai:42:5");
        assert!(query.ends_with("/main.rs:42:5"), "{query}");
        assert_eq!(hint.unwrap().col, Some(5));
        assert!(complete("./mai").0.ends_with("/main.rs"));
        assert!(complete("./doc:42").0.ends_with("/docs/"));
    }

    #[test]
    fn path_completion_prefers_a_literal_colon_and_caps_large_directories() {
        let root = tempfile::tempdir().unwrap();
        for name in ["notes", "notes:52"] {
            std::fs::write(root.path().join(name), "hello").unwrap();
        }
        for n in 0..MAX_RESULTS + 10 {
            std::fs::write(root.path().join(format!("page-{n:03}")), "").unwrap();
        }
        let query = |text: &str| {
            Query {
                text: text.to_owned(),
                mode: FileFinderMode::QuickOpen,
                base: Some(root.path().to_path_buf()),
            }
            .complete(&AtomicBool::new(false))
        };
        let (rows, hint) = query("./notes:52");
        assert_eq!(hint, None);
        assert!(rows[0].entry.path.ends_with("notes:52"));
        let (rows, hint) = query("./notes:5:2");
        assert_eq!(hint.unwrap().col, Some(2));
        assert!(rows[0].entry.path.ends_with("notes"));
        let (rows, _) = query("./page-");
        assert_eq!(rows.len(), MAX_RESULTS);
        assert!(rows[0].entry.path.ends_with("page-000"));
    }
}

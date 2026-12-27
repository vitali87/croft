use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

mod merge;

/// One pending cell edit in an xlsx workbook: `(sheet_name, row, col, value)`.
pub type SheetCellEdit = (String, usize, usize, String);

/// Formula definition captured from an overwritten `<f>` element so undoing
/// across a confirmed formula overwrite restores the original formula cell
/// rather than a cached number or plain inline string.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedFormula {
    /// Preserved `<f>` attributes (`t="array"`, `ref="..."`, `ca="1"`, etc.),
    /// with shared-formula `t="shared"`, `si`, and shared `ref` stripped once
    /// expanded into a standalone formula.
    pub attrs: Vec<(String, String)>,
    /// Formula text without leading `=` (empty for `<f t="dataTable" .../>`).
    pub text: String,
}

/// Restored xlsx formula queued for save alongside a [`SheetCellEdit`] in hot
/// exit or update relaunch backups: `(sheet name, row, col, saved_formula)`.
pub type SheetFormulaEdit = (String, usize, usize, SavedFormula);

impl SavedFormula {
    pub fn byte_len(&self) -> usize {
        self.text.len()
            + self
                .attrs
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
    }
}

/// One open editor tab, captured so a re-exec into a freshly-installed
/// croft binary can reopen the file at the same cursor + scroll position.
/// `unsaved_text` is `Some` only when the buffer is dirty, so an in-place
/// update never silently drops uncommitted edits. `path` is `None` for an
/// untitled buffer, which is carried only when it has unsaved text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenTabState {
    pub path: Option<PathBuf>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll: usize,
    pub scroll_col: usize,
    pub dirty: bool,
    pub unsaved_text: Option<String>,
    /// An xlsx grid's unsaved cells (#1593): (worksheet name, body row,
    /// column, value), applied over the workbook as it opens. A CSV/TSV grid keeps
    /// its edits as `unsaved_text` instead, the text its save would write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheet_cells: Vec<SheetCellEdit>,
    /// Restored xlsx formulas queued for save alongside `sheet_cells`, so hot
    /// exit and update relaunch keep formula definitions across restarts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheet_formulas: Vec<SheetFormulaEdit>,
    /// Cell offsets include the worksheet origin (row zero is Excel row 2
    /// since row 1 is the header). Old saves were relative to the value range.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workbook_coordinates: bool,
}

/// The portions of the Explorer that differ from a fresh tree (#1115).
/// Only displayed directories can be reopened. New roots start expanded.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExplorerState {
    pub expanded: std::collections::BTreeSet<PathBuf>,
    pub collapsed_roots: std::collections::BTreeSet<PathBuf>,
}

impl ExplorerState {
    pub fn is_empty(&self) -> bool {
        self.expanded.is_empty() && self.collapsed_roots.is_empty()
    }
}

/// One saved line breakpoint, with its optional condition, hit-count
/// expression, logpoint message, and the text its line held when saved so
/// external edits can re-anchor it to the right line (#1049).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedBreakpoint {
    pub line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_text: Option<String>,
}

/// The slice of running-croft state worth carrying across a self-re-exec.
///
/// Terminal panes are deliberately ABSENT, and that is not an oversight: the
/// per-workspace terminal store (`save_terminal_session` /
/// `restore_terminal_session`) already records pane cwds AND names, is written
/// before the re-exec, and is replayed at startup ahead of this handoff.
/// Duplicating panes here would append a second copy on top of the ones that
/// store already restored (#249 review).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub workspace_root: PathBuf,
    pub tabs: Vec<OpenTabState>,
    pub active_tab: usize,
    pub sidebar_view: String,
    pub sidebar_width: u16,
    pub terminal_height: Option<u16>,
    pub focus_editor: bool,
    #[serde(default, skip_serializing_if = "ExplorerState::is_empty")]
    pub explorer: ExplorerState,
    /// Every file's bookmarks (1-based lines), the closed files' included,
    /// so a file's marks come back when it is opened again.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub bookmarks: std::collections::HashMap<PathBuf, std::collections::BTreeSet<usize>>,
    /// What each bookmarked line read when the session was saved, by file
    /// and line, so marks on a file changed since come back on their text
    /// (see [`SessionState::relocate_marks_on_disk`]).
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub bookmark_text:
        std::collections::HashMap<PathBuf, std::collections::BTreeMap<usize, String>>,
    /// Every file's line breakpoints (plain, conditional, hit-count, logpoint)
    /// and their anchor line text, persisted per workspace and carried across
    /// self-update re-exec (#1049).
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub breakpoints: std::collections::HashMap<PathBuf, Vec<SavedBreakpoint>>,
    /// Function breakpoints (`Debug: Add Function Breakpoint`), persisted per
    /// workspace and across self-update re-exec (#1049).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub function_breakpoints: Vec<String>,
    /// User-entered expressions only. Values and change highlights belong to a stop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch_expressions: Vec<String>,
    /// Exception breakpoints can be set before the first F5 (#975).
    #[serde(
        default,
        skip_serializing_if = "crate::exception_prefs::ExceptionPrefs::is_empty"
    )]
    pub exception_prefs: crate::exception_prefs::ExceptionPrefs,
    /// In a relaunch handoff: the workspace's own session file already has
    /// these marks, so losing the handoff would not lose them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marks_saved: bool,
    /// In one too: the relaunch came before the saved marks were read, so
    /// these are only the ones set since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marks_unread: bool,
}

impl SessionState {
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string(self).context("serializing session state")?;
        write_private_atomically(path, json.as_bytes())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let json =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&json).context("parsing session state")
    }

    /// Re-anchor marks using each file at most once. A bookmark may keep
    /// its number when the text vanished. A breakpoint could run a condition
    /// or log expression on unrelated code, so drop an unmatched one.
    /// The startup worker calls this before handing the session to the UI.
    pub fn relocate_marks_on_disk(&mut self) {
        let paths: std::collections::BTreeSet<_> = self
            .bookmark_text
            .keys()
            .chain(self.breakpoints.keys())
            .cloned()
            .collect();
        for path in paths {
            // Use the same bounded regular-file reader and encoding
            // defaults as the editor, including UTF-16 and EditorConfig.
            let Some(decoded) = crate::file_encoding::read_text_for_listing(&path) else {
                self.breakpoints.remove(&path);
                continue;
            };
            let lines: Vec<_> = decoded.lines().collect();
            if let Some(text) = self.bookmark_text.get_mut(&path)
                && let Some(set) = self.bookmarks.get_mut(&path)
            {
                (*set, *text) = relocate_marks(set, text, &lines);
            }
            if let Some(bps) = self.breakpoints.get_mut(&path) {
                *bps = relocate_breakpoints(bps, &lines);
            }
        }
        self.breakpoints.retain(|_, bps| !bps.is_empty());
    }

    /// Whether this session was saved for the workspace at `root`.
    pub fn is_of(&self, root: &Path) -> bool {
        crate::hot_exit::canonical(&self.workspace_root) == crate::hot_exit::canonical(root)
    }

    /// What a clean exit keeps for the next launch: the files open, where
    /// their carets were, the layout and the bookmarks, but no unsaved text.
    /// That is hot exit's to keep (#862): a copy here would come back over
    /// a later save, or a later discard, after a crash.
    pub fn without_unsaved_text(mut self) -> Self {
        let active = self.tabs.get(self.active_tab).and_then(|t| t.path.clone());
        // A tab with no file has nothing to reopen, and a path that is not
        // UTF-8 cannot be written as JSON: one would fail the whole save.
        self.tabs
            .retain(|t| t.path.as_deref().and_then(Path::to_str).is_some());
        for tab in &mut self.tabs {
            tab.dirty = false;
            tab.unsaved_text = None;
            tab.sheet_cells.clear();
            tab.sheet_formulas.clear();
        }
        self.active_tab = active
            .and_then(|p| self.tabs.iter().position(|t| t.path.as_ref() == Some(&p)))
            .unwrap_or(0);
        self
    }
}

/// Prefer the same line, then the nearest matching text. Limit the search
/// to the actual file, even when a saved number is invalid or very large.
fn relocate_line(mark: usize, want: Option<&str>, lines: &[&str]) -> Option<usize> {
    let Some(want) = want.map(str::trim_end).filter(|t| !t.is_empty()) else {
        return Some(mark);
    };
    if mark
        .checked_sub(1)
        .and_then(|i| lines.get(i))
        .is_some_and(|l| l.trim_end() == want)
    {
        return Some(mark);
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| (line.trim_end() == want).then_some(i + 1))
        .min_by_key(|line| line.abs_diff(mark))
}

/// `marks` (1-based lines) moved onto `lines` by the text each read when
/// it was set (`text`): kept where its line still reads the same, else on
/// the nearest line that does, else on its number. A blank line is no
/// anchor, since any blank line would match it. Each mark's text goes along.
fn relocate_marks(
    marks: &std::collections::BTreeSet<usize>,
    text: &std::collections::BTreeMap<usize, String>,
    lines: &[&str],
) -> (
    std::collections::BTreeSet<usize>,
    std::collections::BTreeMap<usize, String>,
) {
    let mut moved = (
        std::collections::BTreeSet::new(),
        std::collections::BTreeMap::new(),
    );
    for &mark in marks {
        let own = text.get(&mark);
        let line = relocate_line(mark, own.map(String::as_str), lines).unwrap_or(mark);
        moved.0.insert(line);
        moved.1.extend(own.map(|own| (line, own.clone())));
    }
    moved
}

/// Move saved breakpoints onto `lines` by their anchor `line_text`, carrying
/// each breakpoint's condition, hit count, and log message along (#1049).
/// Drops entries past the file's new end and deduplicates collisions by line.
pub fn relocate_breakpoints(bps: &[SavedBreakpoint], lines: &[&str]) -> Vec<SavedBreakpoint> {
    let mut out = std::collections::BTreeMap::new();
    for bp in bps {
        let Some(line) = relocate_line(bp.line, bp.line_text.as_deref(), lines) else {
            continue;
        };
        if (1..=lines.len()).contains(&line) {
            // Colliding marks must never combine expressions from two different lines.
            if line == bp.line || !out.contains_key(&line) {
                out.insert(line, SavedBreakpoint { line, ..bp.clone() });
            }
        }
    }
    out.into_values().collect()
}

/// Write `bytes` to `path` owner-only and written aside, then renamed over:
/// the files that go through here (the relaunch handoff, the hot-exit
/// backup) carry unsaved text, and a crash mid-write must not leave half.
/// Creates `path`'s directory as needed.
pub fn write_private_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, true, 0o600)
}

/// Publish a complete private file only if nothing else won the name.
pub fn create_private_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, false, 0o600)
}

/// Publish a verified executable with owner-only access, without ever
/// replacing an existing file or following a destination symlink.
pub fn create_executable_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, false, 0o700)
}

/// Whether a file could not be locked because its file system has no locks,
/// which waiting would not change.
fn has_no_locks(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported
}

/// Hold the session file at `path` for a read and a write over it, so two
/// crofts take turns. Fails on one that does not let go: a write past it could
/// lose that one's marks. A file system without locks has no turns (`None`).
pub fn hold_for_update(path: &Path) -> Result<Option<std::fs::File>> {
    let lock_path = path.with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("another croft is writing {}", path.display())
            }
            Err(std::fs::TryLockError::Error(e)) if has_no_locks(&e) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", lock_path.display()));
            }
        }
    }
}

fn publish_private(path: &Path, bytes: &[u8], replace: bool, mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!(
        "json.{}.{:?}.tmp",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(mode);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if replace {
            std::fs::rename(&tmp, path)
        } else {
            // A hard link to our sibling temporary cannot replace the
            // destination. No cross-device link to the legacy file is needed.
            std::fs::hard_link(&tmp, path)?;
            let _ = std::fs::remove_file(&tmp);
            Ok(())
        }
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("writing {}", path.display()))
    })
}

/// Where the session saved at a clean exit is kept for the workspace at
/// `root`: one file per workspace under `dir`, named like its hot-exit
/// folder (a digest of the canonical root), so a launch from any directory
/// finds its own and two workspaces never share one.
pub fn saved_path(dir: &Path, root: &Path) -> PathBuf {
    crate::hot_exit::workspace_dir(dir, root).with_extension("json")
}

/// Per-pid scratch path for the session handoff file. Pid-scoping keeps
/// two concurrent croft sessions on the same remote from clobbering each
/// other's restore file.
pub fn handoff_path() -> PathBuf {
    let base = dirs_cache_croft();
    base.join(format!("session-{}.json", std::process::id()))
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Where `dirs_cache_croft` points for the current test thread only.
    pub static CACHE_DIR_FOR_THIS_TEST_THREAD: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Points `dirs_cache_croft` at a dir on this test thread until dropped.
#[cfg(any(test, feature = "test-hooks"))]
pub struct CacheDirForThisTestThread;

#[cfg(any(test, feature = "test-hooks"))]
impl CacheDirForThisTestThread {
    pub fn set(dir: &Path) -> Self {
        CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| *d.borrow_mut() = Some(dir.to_path_buf()));
        Self
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for CacheDirForThisTestThread {
    fn drop(&mut self) {
        CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| *d.borrow_mut() = None);
    }
}

pub fn dirs_cache_croft() -> PathBuf {
    // A test that redirects croft's cache must not reach the real one. The
    // redirect is per thread so tests running alongside keep their own.
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(dir) = CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| d.borrow().clone()) {
        return dir;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache").join("croft")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(lines: &[usize]) -> std::collections::BTreeSet<usize> {
        lines.iter().copied().collect()
    }

    fn text(pairs: &[(usize, &str)]) -> std::collections::BTreeMap<usize, String> {
        pairs.iter().map(|&(l, t)| (l, t.to_string())).collect()
    }

    #[test]
    fn only_a_file_system_without_locks_is_written_without_one() {
        use std::io::{Error, ErrorKind};
        assert!(has_no_locks(&Error::from(ErrorKind::Unsupported)));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::Interrupted,
            ErrorKind::Other,
        ] {
            assert!(!has_no_locks(&Error::from(kind)), "{kind}");
        }
    }

    #[test]
    fn a_mark_whose_line_reads_the_same_stays() {
        let lines = ["a", "b", "c"];
        assert_eq!(
            relocate_marks(&marks(&[2]), &text(&[(2, "b")]), &lines).0,
            marks(&[2])
        );
    }

    #[test]
    fn a_mark_moves_to_the_nearest_line_that_reads_what_its_did() {
        // "b" moved down two lines, and another "b" sits further away.
        let lines = ["x", "y", "a", "b", "c", "d", "e", "b"];
        assert_eq!(
            relocate_marks(&marks(&[2]), &text(&[(2, "b")]), &lines).0,
            marks(&[4])
        );
        // Moved up, past the end of the file it now has.
        let lines = ["b"];
        assert_eq!(
            relocate_marks(&marks(&[3]), &text(&[(3, "b")]), &lines).0,
            marks(&[1])
        );
    }

    #[test]
    fn a_mark_with_no_line_reading_its_text_or_a_blank_one_keeps_its_number() {
        let lines = ["a", "", "c"];
        assert_eq!(
            relocate_marks(&marks(&[2]), &text(&[(2, "gone")]), &lines).0,
            marks(&[2])
        );
        let lines = ["", "a", ""];
        assert_eq!(
            relocate_marks(&marks(&[2]), &text(&[(2, "  ")]), &lines).0,
            marks(&[2]),
            "a blank line is no anchor"
        );
        assert_eq!(
            relocate_marks(&marks(&[2]), &text(&[]), &lines).0,
            marks(&[2]),
            "a mark saved without its text"
        );
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("croft-session-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let state = SessionState {
            workspace_root: PathBuf::from("/work/repo"),
            tabs: vec![
                OpenTabState {
                    path: Some(PathBuf::from("/work/repo/src/main.rs")),
                    cursor_row: 12,
                    cursor_col: 4,
                    scroll: 3,
                    scroll_col: 0,
                    dirty: false,
                    unsaved_text: None,
                    sheet_cells: Vec::new(),
                    sheet_formulas: Vec::new(),
                    workbook_coordinates: false,
                },
                OpenTabState {
                    path: Some(PathBuf::from("/work/repo/README.md")),
                    cursor_row: 0,
                    cursor_col: 0,
                    scroll: 0,
                    scroll_col: 0,
                    dirty: true,
                    unsaved_text: Some(String::from("edited\nbody")),
                    sheet_cells: Vec::new(),
                    sheet_formulas: Vec::new(),
                    workbook_coordinates: false,
                },
            ],
            active_tab: 1,
            sidebar_view: String::from("Explorer"),
            sidebar_width: 32,
            terminal_height: Some(14),
            focus_editor: true,
            explorer: ExplorerState::default(),
            bookmarks: Default::default(),
            bookmark_text: Default::default(),
            breakpoints: Default::default(),
            function_breakpoints: Vec::new(),
            watch_expressions: Vec::new(),
            exception_prefs: Default::default(),
            marks_saved: false,
            marks_unread: false,
        };
        state.save(&path).expect("save");
        let loaded = SessionState::load(&path).expect("load");
        assert_eq!(state, loaded);
        // It carries unsaved text: owner-only.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_path_is_pid_scoped_under_cache_croft() {
        let p = handoff_path();
        assert!(p.to_string_lossy().contains(".cache/croft"));
        assert!(
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("session-")
        );
    }

    /// #249: the handoff must NOT carry terminal panes. The per-workspace
    /// store already restores them (with names) and runs first at startup, so
    /// panes here would be appended on top of those — 2 panes becoming 3.
    /// Serialising the struct and asserting the key is absent pins that.
    #[test]
    fn the_handoff_does_not_carry_terminal_panes() {
        let state = SessionState {
            workspace_root: PathBuf::from("/work/repo"),
            tabs: Vec::new(),
            active_tab: 0,
            sidebar_view: String::from("Explorer"),
            sidebar_width: 32,
            terminal_height: None,
            focus_editor: true,
            explorer: ExplorerState::default(),
            bookmarks: Default::default(),
            bookmark_text: Default::default(),
            breakpoints: Default::default(),
            function_breakpoints: Vec::new(),
            watch_expressions: Vec::new(),
            exception_prefs: Default::default(),
            marks_saved: false,
            marks_unread: false,
        };
        let json = serde_json::to_string(&state).expect("serialize");
        assert!(
            !json.contains("terminals"),
            "panes belong to the per-workspace store, not the handoff: {json}"
        );
    }
}

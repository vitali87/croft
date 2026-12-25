//! Session-local Explorer history. Each step describes the next operation
//! to perform and produces its inverse only after the disk change succeeds.

use super::*;
use crate::widgets::file_tree::{self, TrashReceipt};
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::time::SystemTime;

const LIMIT: usize = 50;

/// A file at the same path may have been replaced by a different file.
/// Compare links themselves so a dangling symlink still blocks a restore.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Stamp {
    #[cfg(unix)]
    identity: (u64, u64),
    /// Tells a folder from another one now at its path, where no inode does.
    #[cfg(not(unix))]
    created: Option<SystemTime>,
    kind: fs::FileType,
    len: u64,
    modified: Option<SystemTime>,
    contents: Option<u64>,
}

impl Stamp {
    /// Whether `self` is the item `other` was, whatever was written to it.
    fn same_item(&self, other: &Self) -> bool {
        #[cfg(unix)]
        let same = self.identity == other.identity;
        #[cfg(not(unix))]
        let same = self.created == other.created;
        same && self.kind == other.kind
    }

    fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok(Self {
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
            kind: meta.file_type(),
            // Creating and then undoing a child changes its parent's
            // timestamps. A directory's contents are checked separately.
            len: if meta.is_dir() { 0 } else { meta.len() },
            modified: if meta.is_dir() {
                None
            } else {
                meta.modified().ok()
            },
            contents: None,
        })
    }

    /// A write to a descendant leaves its parent's timestamp alone.
    /// Before undo can trash a directory, compare all entries, including
    /// hidden/ignored files. Never follow links or retain a second tree.
    /// Entries go by their path within it, so a rename leaves this the same.
    fn for_trash(path: &Path) -> io::Result<Self> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut stamp = Self::read(path)?;
        if stamp.kind.is_dir() {
            let mut hash = DefaultHasher::new();
            for child in ignore::WalkBuilder::new(path)
                .standard_filters(false)
                .sort_by_file_path(Path::cmp)
                .build()
                .skip(1)
            {
                let child = child.map_err(io::Error::other)?;
                child
                    .path()
                    .strip_prefix(path)
                    .map_err(io::Error::other)?
                    .hash(&mut hash);
                Self::read(child.path())?.hash(&mut hash);
            }
            stamp.contents = Some(hash.finish());
        }
        Ok(stamp)
    }

    /// [`Self::for_trash`] of a folder croft just moved to `path`, given what
    /// it was before. Only a copy to another filesystem changes it.
    fn landed(path: &Path, before: Option<&Self>, tree: Option<&Self>) -> Option<Self> {
        tree?;
        if Self::read(path).ok().as_ref() == before {
            return tree.cloned();
        }
        Self::for_trash(path).ok()
    }
}

/// Metadata captured from a source path *before* a forward move so that if a
/// later cross-device undo recreates the item with a fresh inode/mtime, Croft
/// can prove no external edit occurred before refreshing matching older stamps.
pub(super) struct PendingMoveStamp {
    pub(super) old: PathBuf,
    prior_stamp: Option<Stamp>,
    prior_trash_stamp: Option<Stamp>,
}

impl PendingMoveStamp {
    pub(super) fn capture(old: PathBuf) -> Self {
        let prior_stamp = Stamp::read(&old).ok();
        let prior_trash_stamp = prior_stamp
            .as_ref()
            .filter(|s| s.kind.is_dir())
            .and_then(|_| Stamp::for_trash(&old).ok());
        Self {
            old,
            prior_stamp,
            prior_trash_stamp,
        }
    }

    pub(super) fn into_moved(self, new: PathBuf) -> RecordedMove {
        RecordedMove {
            landed: Stamp::landed(
                &new,
                self.prior_stamp.as_ref(),
                self.prior_trash_stamp.as_ref(),
            ),
            old: self.old,
            new,
            prior_stamp: self.prior_stamp,
            prior_trash_stamp: self.prior_trash_stamp,
        }
    }
}

/// The items a move waiting for the language servers is for.
#[derive(Default)]
pub(super) struct MoveSources(Vec<(PathBuf, Option<Stamp>)>);

impl MoveSources {
    pub(super) fn capture(paths: impl Iterator<Item = PathBuf>) -> Self {
        Self(
            paths
                .map(|path| {
                    let stamp = Stamp::read(&path).ok();
                    (path, stamp)
                })
                .collect(),
        )
    }

    /// The first path that has come to hold another item.
    pub(super) fn replaced(&self) -> Option<&Path> {
        self.0
            .iter()
            .find(|(path, was)| {
                let now = Stamp::read(path).ok();
                now.is_some_and(|now| was.as_ref().is_none_or(|was| !now.same_item(was)))
            })
            .map(|(path, _)| path.as_path())
    }
}

pub(super) struct RecordedMove {
    pub(super) old: PathBuf,
    pub(super) new: PathBuf,
    prior_stamp: Option<Stamp>,
    prior_trash_stamp: Option<Stamp>,
    landed: Option<Stamp>,
}

/// One version of a file whose references follow a move, as the user sees it:
/// the buffer when a tab holds the file, otherwise the file on disk.
#[derive(Clone)]
pub(super) struct RefVersion {
    /// What is, or a save would put, on disk. `None` when the buffer's
    /// encoding can't hold its text.
    bytes: Option<Vec<u8>>,
    /// The buffer's text, line endings included. `None` when read from disk.
    text: Option<String>,
}

impl RefVersion {
    fn matches(&self, other: &Self) -> bool {
        match (&self.bytes, &other.bytes) {
            (Some(a), Some(b)) => a == b,
            _ => self.text.is_some() && self.text == other.text,
        }
    }
}

/// An LSP import/reference edit applied alongside an Explorer rename or move,
/// stored as a bidirectional transition so Undo and Redo keep references valid.
/// A file already holding `target` counts as done, so a transition that could
/// not be made is kept like the others and simply has nothing to reverse.
pub(super) struct RefEdit {
    path: PathBuf,
    current: RefVersion,
    target: RefVersion,
}

impl RefEdit {
    /// The way back from `after` to `before`, if they differ.
    pub(super) fn reverting(path: PathBuf, before: RefVersion, after: RefVersion) -> Option<Self> {
        (!before.matches(&after)).then_some(Self {
            path,
            current: after,
            target: before,
        })
    }

    fn flipped(self) -> Self {
        Self {
            path: self.path,
            current: self.target,
            target: self.current,
        }
    }
}

struct Entry {
    path: PathBuf,
    stamp: Option<Stamp>,
}

impl Entry {
    fn new(path: PathBuf) -> Self {
        Self {
            stamp: Stamp::read(&path).ok(),
            path,
        }
    }

    fn created(path: PathBuf) -> Self {
        Self {
            stamp: Stamp::for_trash(&path).ok(),
            path,
        }
    }

    fn refresh(&mut self) {
        self.stamp = if self.stamp.as_ref().is_some_and(|s| s.contents.is_some()) {
            Stamp::for_trash(&self.path).ok()
        } else {
            Stamp::read(&self.path).ok()
        };
    }

    fn check(&self) -> io::Result<()> {
        let current = if self.stamp.as_ref().is_some_and(|s| s.contents.is_some()) {
            Stamp::for_trash(&self.path)
        } else {
            Stamp::read(&self.path)
        };
        match current {
            Ok(current) if self.stamp.as_ref() == Some(&current) => Ok(()),
            Ok(_) => Err(io::Error::other(format!(
                "{} changed since the operation",
                self.path.display()
            ))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::other(format!(
                "{} no longer exists",
                self.path.display()
            ))),
            Err(e) => Err(e),
        }
    }
}

/// Retain the resolved parent so swapping a folder for a symlink cannot
/// redirect a later undo or redo to a different directory.
struct Destination {
    path: PathBuf,
    parent: Option<PathBuf>,
}

impl Destination {
    fn new(path: PathBuf) -> Self {
        let parent = path.parent().and_then(|p| p.canonicalize().ok());
        Self { path, parent }
    }

    fn check(&self, from: Option<&Path>) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?;
        if self.parent.as_ref() != Some(&dir.canonicalize()?) {
            return Err(io::Error::other(format!(
                "{} changed since the operation",
                dir.display()
            )));
        }
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(_)
                if from.is_some_and(|src| {
                    src.parent() == Some(dir)
                        && self
                            .path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|name| file_tree::is_case_only_respelling(dir, src, name))
                }) =>
            {
                Ok(())
            }
            Ok(_) => Err(io::Error::other(format!(
                "{} already exists",
                self.path.display()
            ))),
        }
    }
}

enum Step {
    Move {
        from: Box<Entry>,
        to: Destination,
        prior_stamp: Option<Stamp>,
        prior_trash_stamp: Option<Stamp>,
        /// A folder's contents as the recorded move left them.
        landed: Option<Stamp>,
    },
    Trash(Entry),
    Restore(TrashReceipt, Destination),
}

impl Step {
    fn check(&self) -> io::Result<()> {
        match self {
            Self::Move { from, to, .. } => {
                from.check()?;
                to.check(Some(&from.path))
            }
            Self::Trash(entry) => entry.check(),
            Self::Restore(_, to) => to.check(None),
        }
    }
}

struct Operation {
    label: &'static str,
    steps: Vec<Step>,
    ref_edits: Vec<RefEdit>,
    /// Shared by the two halves of an operation that failed partway, one on
    /// each stack. The references name the items of both, so only the whole
    /// can change them again.
    split: Option<u64>,
}

impl Operation {
    fn check(&self) -> io::Result<()> {
        self.steps.iter().try_for_each(Step::check)?;
        TrashReceipt::check_all(self.steps.iter().filter_map(|s| match s {
            Step::Restore(receipt, _) => Some(receipt),
            _ => None,
        }))
    }

    fn refresh_move_stamps(&mut self) {
        for step in &mut self.steps {
            if let Step::Move { from, landed, .. } = step {
                from.refresh();
                if landed.is_some() {
                    *landed = Stamp::for_trash(&from.path).ok();
                }
            }
        }
    }

    /// Where each moved item goes from and to.
    fn renames(&self) -> Vec<crate::lsp::manager::FileRenameOp> {
        self.steps
            .iter()
            .filter_map(|step| match step {
                Step::Move { from, to, .. } => Some(crate::lsp::manager::FileRenameOp {
                    old: from.path.clone(),
                    new: to.path.clone(),
                    is_dir: from.path.is_dir(),
                }),
                _ => None,
            })
            .collect()
    }

    fn title(&self) -> String {
        if self.steps.len() > 1 {
            format!("{} ({} items)", self.label, self.steps.len())
        } else {
            self.label.into()
        }
    }

    fn confirmation(&self) -> Option<String> {
        let size = self.steps.len();
        if self.label == "Delete" {
            return Some(if size == 1 {
                String::from("Restore deleted item from Trash?")
            } else {
                format!("Restore {size} items from Trash?")
            });
        }
        (size > 1).then(|| format!("Undo {} of {size} items?", self.label.to_lowercase()))
    }
}

#[derive(Default)]
pub(super) struct ExplorerUndoStack {
    undo: VecDeque<Operation>,
    redo: VecDeque<Operation>,
    revision: u64,
}

impl ExplorerUndoStack {
    pub(super) fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Everything recorded as it should be found, in both histories.
    fn entries_mut(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.undo
            .iter_mut()
            .chain(&mut self.redo)
            .flat_map(|op| &mut op.steps)
            .filter_map(|step| match step {
                Step::Move { from, .. } => Some(&mut **from),
                Step::Trash(entry) => Some(entry),
                Step::Restore(..) => None,
            })
    }

    /// The entries that hold `path` and are still as recorded, by position.
    /// After croft writes `path` itself, [`Self::refresh`] them: any other had
    /// been changed by someone else, and stays refused.
    fn unchanged_around(&mut self, path: &Path) -> Vec<usize> {
        self.entries_mut()
            .enumerate()
            .filter(|(_, entry)| path.starts_with(&entry.path) && entry.check().is_ok())
            .map(|(i, _)| i)
            .collect()
    }

    fn refresh(&mut self, known: &[usize]) {
        for (i, entry) in self.entries_mut().enumerate() {
            if known.contains(&i) {
                entry.refresh();
            }
        }
    }

    fn push(&mut self, label: &'static str, steps: Vec<Step>) {
        if steps.is_empty() {
            return;
        }
        self.record_inverse(
            Direction::Forward,
            Operation {
                label,
                steps,
                ref_edits: Vec::new(),
                split: None,
            },
            true,
        );
    }

    /// Record `op`, joined to the half of it that was made before, `whole`
    /// when nothing of it is left on the other stack. False when its other
    /// half is gone, and with it the way to make it again.
    fn record_inverse(&mut self, direction: Direction, mut op: Operation, whole: bool) -> bool {
        self.revision = self.revision.wrapping_add(1);
        if direction == Direction::Forward {
            self.redo.clear();
        }
        // An OS that withholds a receipt must not strand all previous
        // operations behind an undo that can never succeed.
        op.steps
            .retain(|s| !matches!(s, Step::Restore(TrashReceipt::Unavailable, _)));
        if op.steps.is_empty() {
            return true;
        }
        let stack = match direction {
            Direction::Undo => &mut self.redo,
            Direction::Redo | Direction::Forward => &mut self.undo,
        };
        if op.split.is_some() {
            if let Some(mut half) = stack.pop_back_if(|half| half.split == op.split) {
                half.steps.append(&mut op.steps);
                half.ref_edits.append(&mut op.ref_edits);
                op = half;
            } else if !op.ref_edits.is_empty() {
                return false;
            }
            if whole {
                op.split = None;
            }
        }
        stack.push_back(op);
        if stack.len() > LIMIT {
            stack.pop_front();
        }
        true
    }

    pub(super) fn record_moves(&mut self, label: &'static str, moves: Vec<RecordedMove>) {
        self.push(
            label,
            moves
                .into_iter()
                .map(|m| Step::Move {
                    from: Box::new(Entry::new(m.new)),
                    to: Destination::new(m.old),
                    prior_stamp: m.prior_stamp,
                    prior_trash_stamp: m.prior_trash_stamp,
                    landed: m.landed,
                })
                .collect(),
        );
    }

    /// Moves on record, to tell whether [`Self::landed_renames`] has news.
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    /// Put into `planned` where the move recorded since `revision` really
    /// placed each item. True when one of them is elsewhere: its name can be
    /// taken while the language servers work out their edits.
    pub(super) fn landed_renames(
        &self,
        revision: u64,
        planned: &mut [crate::lsp::manager::FileRenameOp],
    ) -> bool {
        let Some(op) = self.undo.back().filter(|_| self.revision != revision) else {
            return false;
        };
        let mut elsewhere = false;
        for step in &op.steps {
            if let Step::Move { from, to, .. } = step
                && let Some(plan) = planned
                    .iter_mut()
                    .find(|plan| plan.old == to.path && plan.new != from.path)
            {
                plan.new = from.path.clone();
                elsewhere = true;
            }
        }
        elsewhere
    }

    /// Attach LSP reference updates produced by `finish_file_move` to the move
    /// just recorded, and refresh the move's file stamps so edits inside moved
    /// files do not invalidate an immediate Undo (#984).
    pub(super) fn attach_move_ref_edits(&mut self, ref_edits: Vec<RefEdit>) {
        if ref_edits.is_empty() {
            return;
        }
        if let Some(op) = self.undo.back_mut() {
            op.refresh_move_stamps();
            op.ref_edits = ref_edits;
        }
    }

    /// When a verified cross-device undo/redo copies an entry back to `dest`,
    /// walk remaining operations newest-to-oldest and update stamps along that
    /// item's history chain *only* where they still match the pre-move
    /// `prior_stamp` captured before Croft moved it. Genuine external edits
    /// made before the move therefore remain detected.
    fn reconcile_cross_device_move(
        &mut self,
        direction: Direction,
        dest: &Path,
        prior_stamp: Option<&Stamp>,
        prior_trash_stamp: Option<&Stamp>,
        new_stamp: Option<&Stamp>,
        new_trash_stamp: Option<&Stamp>,
    ) {
        let stack = match direction {
            Direction::Undo => &mut self.undo,
            Direction::Redo => &mut self.redo,
            Direction::Forward => return,
        };
        let mut tracked_path = dest.to_path_buf();
        for op in stack.iter_mut().rev() {
            for step in &mut op.steps {
                match step {
                    Step::Move {
                        from,
                        to,
                        prior_stamp: step_prior,
                        prior_trash_stamp: step_prior_trash,
                        ..
                    } if from.path == tracked_path
                        && prior_stamp.is_some()
                        && from.stamp.as_ref() == prior_stamp =>
                    {
                        from.stamp = new_stamp.cloned();
                        if step_prior.as_ref() == prior_stamp {
                            *step_prior = new_stamp.cloned();
                        }
                        if prior_trash_stamp.is_some()
                            && step_prior_trash.as_ref() == prior_trash_stamp
                        {
                            *step_prior_trash = new_trash_stamp.cloned();
                        }
                        tracked_path = to.path.clone();
                    }
                    Step::Trash(entry) if entry.path == tracked_path => {
                        let is_dir_trash =
                            entry.stamp.as_ref().is_some_and(|s| s.contents.is_some());
                        if is_dir_trash {
                            if prior_trash_stamp.is_some()
                                && entry.stamp.as_ref() == prior_trash_stamp
                            {
                                entry.stamp = new_trash_stamp.cloned();
                            }
                        } else if prior_stamp.is_some() && entry.stamp.as_ref() == prior_stamp {
                            entry.stamp = new_stamp.cloned();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn record_created(&mut self, label: &'static str, paths: &[PathBuf]) {
        self.push(
            label,
            paths
                .iter()
                .cloned()
                .map(|p| Step::Trash(Entry::created(p)))
                .collect(),
        );
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(super) fn undo_label(&self) -> Option<String> {
        self.undo.back().map(Operation::title)
    }

    pub(super) fn redo_label(&self) -> Option<String> {
        self.redo.back().map(Operation::title)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Forward,
    Undo,
    Redo,
}

impl App {
    /// Forget the Explorer history, along with a move still waiting for the
    /// language servers: landing later, it would add a step from the folders
    /// being left to the fresh history.
    pub(super) fn reset_explorer_history(&mut self) {
        self.explorer_undo.clear();
        self.pending_file_move = None;
    }

    /// `path` as the user sees it now.
    pub(super) fn ref_version(&self, path: &Path) -> io::Result<RefVersion> {
        if let Some(group) = self.buffer_group(path)
            && let Some(idx) = group.find_buffer_tab(path)
        {
            let ed = &group.editors[idx];
            if !ed.has_non_text_view() {
                return Ok(RefVersion {
                    bytes: ed.bytes_for_disk(),
                    text: Some(ed.content_for_disk()),
                });
            }
        }
        Ok(RefVersion {
            bytes: Some(fs::read(path)?),
            text: None,
        })
    }

    /// Whether the tab holding `path` has unsaved changes, if one does.
    fn ref_buffer_dirty(&self, path: &Path) -> Option<bool> {
        let group = self.buffer_group(path)?;
        Some(group.editors[group.find_buffer_tab(path)?].dirty)
    }

    /// Whether `edit` still has to be made: false when its file holds the
    /// target already, an error when it holds something else altogether.
    fn ref_edit_pending(&self, edit: &RefEdit) -> io::Result<bool> {
        let changed = |place: &str| {
            io::Error::other(format!(
                "{} changed{place} since the operation",
                edit.path.display()
            ))
        };
        let now = self.ref_version(&edit.path)?;
        let pending = if now.matches(&edit.current) {
            true
        } else if now.matches(&edit.target) {
            false
        } else {
            return Err(changed(""));
        };
        if self.ref_buffer_dirty(&edit.path) == Some(false) {
            let expected = if pending { &edit.current } else { &edit.target };
            if Some(fs::read(&edit.path)?) != expected.bytes {
                return Err(changed(" on disk"));
            }
        }
        Ok(pending)
    }

    fn check_ref_edits(&self, op: &Operation) -> io::Result<()> {
        // A guest's edit is judged by where the file will be when it is made.
        let renames = op.renames();
        for edit in &op.ref_edits {
            if !self.ref_edit_pending(edit)? || self.ref_buffer_dirty(&edit.path) == Some(true) {
                continue;
            }
            let path = explorer::moved_path_for_undo(&edit.path, &renames);
            if self.is_collab_guest() && collab_file_key(&self.tree.root, &path).is_some() {
                return Err(io::Error::other(format!(
                    "only the session owner can write {}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// Make every edit that still has to be made, carrying on past one that
    /// fails, and return them all turned around for the opposite operation,
    /// with the first failure.
    fn apply_ref_edits(&mut self, ref_edits: Vec<RefEdit>) -> (Vec<RefEdit>, Option<io::Error>) {
        let mut flipped = Vec::with_capacity(ref_edits.len());
        let mut failure = None;
        let mut changed_files = BTreeSet::new();
        for edit in ref_edits {
            match self.apply_ref_edit(&edit) {
                Ok(true) => {
                    changed_files.insert(edit.path.clone());
                }
                Ok(false) => {}
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
            flipped.push(edit.flipped());
        }
        if !changed_files.is_empty() {
            let paths = changed_files.iter().map(PathBuf::as_path).collect();
            let mut reloaded = Vec::new();
            for group in self.editor_layout.all_groups_mut(&mut self.editor) {
                reloaded.extend(group.reload_paths_after_internal_write(&paths, &|_| false));
            }
            self.fs_watch.sync_reloaded_file_mtimes(&reloaded);
            self.forward_disk_changes_to_lsp(&fs_watch::FsDrain {
                changed_files,
                ..Default::default()
            });
        }
        self.sync_symbol_views();
        (flipped, failure)
    }

    /// Make one edit, in the buffer when it has unsaved changes and on disk
    /// otherwise. True when the file on disk was written.
    fn apply_ref_edit(&mut self, edit: &RefEdit) -> io::Result<bool> {
        if !self.ref_edit_pending(edit)? {
            return Ok(false);
        }
        let unencodable = || {
            io::Error::other(format!(
                "the encoding of {} can't hold its earlier text",
                edit.path.display()
            ))
        };
        if self.ref_buffer_dirty(&edit.path) != Some(true) {
            let bytes = edit.target.bytes.as_ref().ok_or_else(unencodable)?;
            let known = self.explorer_undo.unchanged_around(&edit.path);
            crate::prefs::replace_file_contents(&edit.path, bytes).map_err(|e| e.error)?;
            self.explorer_undo.refresh(&known);
            return Ok(true);
        }
        let ed = self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .find_map(|group| {
                let idx = group.find_buffer_tab(&edit.path)?;
                Some(&mut group.editors[idx])
            })
            .ok_or_else(|| {
                io::Error::other(format!(
                    "{} disappeared during reference update",
                    edit.path.display()
                ))
            })?;
        let text = match (&edit.target.text, &edit.target.bytes) {
            (Some(text), _) => text.clone(),
            (None, Some(bytes)) => ed.decode_own_encoding(bytes).ok_or_else(unencodable)?,
            (None, None) => return Err(unencodable()),
        };
        let normalized = text.replace("\r\n", "\n");
        let had_newline = ed.sends_final_newline();
        let end = if had_newline {
            (ed.lines.len(), 0)
        } else {
            let row = ed.lines.len().saturating_sub(1);
            (row, ed.lines[row].chars().count())
        };
        let (new_text, add_final_newline) =
            if !had_newline && normalized.ends_with('\n') && normalized.len() > 1 {
                (normalized[..normalized.len() - 1].to_string(), true)
            } else {
                (normalized, false)
            };
        ed.apply_span_edits(&[crate::widgets::editor::TextSpanEdit {
            start: (0, 0),
            end,
            new_text,
            utf16: false,
        }]);
        if add_final_newline {
            ed.set_final_newline(true);
        }
        Ok(false)
    }

    pub(super) fn undo_explorer_op(&mut self) {
        let Some(op) = self.explorer_undo.undo.back() else {
            self.status = String::from("Nothing to undo");
            return;
        };
        if let Some(title) = op.confirmation() {
            use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
            self.open_input_prompt(InputPrompt::confirm(
                InputPurpose::ExplorerUndoConfirm {
                    revision: self.explorer_undo.revision,
                },
                title,
                "Enter or Y to confirm · Esc or N to cancel",
            ));
            return;
        }
        self.confirm_explorer_undo(self.explorer_undo.revision);
    }

    pub(super) fn confirm_explorer_undo(&mut self, revision: u64) {
        if revision != self.explorer_undo.revision {
            self.status = String::from("Explorer history changed. Try Undo again.");
            return;
        }
        if let Some(op) = self.explorer_undo.undo.pop_back() {
            self.apply_explorer_operation(op, Direction::Undo);
        }
    }

    pub(super) fn redo_explorer_op(&mut self) {
        if let Some(op) = self.explorer_undo.redo.pop_back() {
            self.apply_explorer_operation(op, Direction::Redo);
        } else {
            self.status = String::from("Nothing to redo");
        }
    }

    pub(super) fn trash_explorer_entries(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        // Select All marks a folder's rows along with it: they go in it, and
        // come back in it.
        let steps = paths
            .iter()
            .filter(|path| {
                path.ancestors()
                    .skip(1)
                    .all(|dir| !paths.iter().any(|p| p == dir))
            })
            .cloned()
            .map(|path| Step::Trash(Entry::new(path)))
            .collect();
        self.apply_explorer_operation(
            Operation {
                label: "Delete",
                steps,
                ref_edits: Vec::new(),
                split: None,
            },
            Direction::Forward,
        );
    }

    fn trash_explorer_batch(&self, paths: &[PathBuf]) -> Vec<io::Result<TrashReceipt>> {
        #[cfg(test)]
        if let Some(dir) = &self.explorer_trash_dir {
            return paths
                .iter()
                .map(|p| {
                    fs::create_dir_all(dir)?;
                    let out = file_tree::unique_destination_in(dir, p);
                    let _ = file_tree::move_exact(p, &out)?;
                    Ok(TrashReceipt::at(out, None))
                })
                .collect();
        }
        if let [path] = paths {
            vec![file_tree::move_to_trash(path)]
        } else {
            file_tree::move_to_trash_bulk(paths)
        }
    }

    /// Revalidate the entire group after confirmation, before touching a
    /// single file. Keep successful inverses and unfinished steps on their
    /// respective stacks if the OS fails partway through a batch.
    fn apply_explorer_operation(&mut self, op: Operation, direction: Direction) {
        let verb = match direction {
            Direction::Forward => "Delete",
            Direction::Undo => "Undo",
            Direction::Redo => "Redo",
        };
        if let Err(e) = op.check().and_then(|()| self.check_ref_edits(&op)) {
            self.status = format!("{verb} failed: {e}");
            match direction {
                Direction::Undo => self.explorer_undo.undo.push_back(op),
                Direction::Redo => self.explorer_undo.redo.push_back(op),
                Direction::Forward => {}
            }
            return;
        }
        let Operation {
            label,
            steps,
            ref_edits,
            split,
        } = op;
        let paths: Vec<_> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Trash(entry) => Some(entry.path.clone()),
                _ => None,
            })
            .collect();
        let mut trashed = if paths.is_empty() {
            Vec::new()
        } else {
            self.trash_explorer_batch(&paths)
        }
        .into_iter();
        let mut affected = BTreeSet::new();
        let mut select = Vec::new();
        let mut renames = Vec::new();
        let mut kept = 0;
        let mut inverse = Vec::new();
        let mut remaining = Vec::new();
        let mut failure = None;
        let mut unavailable = false;
        for step in steps {
            let outcome = match &step {
                Step::Move {
                    from,
                    to,
                    prior_stamp,
                    prior_trash_stamp,
                    landed,
                } => {
                    let next_prior = from.stamp.clone();
                    let next_prior_trash = next_prior
                        .as_ref()
                        .filter(|s| s.kind.is_dir())
                        .and_then(|_| Stamp::for_trash(&from.path).ok());
                    file_tree::move_exact(&from.path, &to.path).map(|kind| {
                        if kind == file_tree::MoveKind::Copied {
                            let new_stamp = Stamp::read(&to.path).ok();
                            let new_trash_stamp = new_stamp
                                .as_ref()
                                .filter(|s| s.kind.is_dir())
                                .and_then(|_| Stamp::for_trash(&to.path).ok());
                            self.explorer_undo.reconcile_cross_device_move(
                                direction,
                                &to.path,
                                prior_stamp.as_ref(),
                                // Work added since the move was never the older
                                // operation's to trash: leave that refused.
                                prior_trash_stamp
                                    .as_ref()
                                    .filter(|_| *landed == next_prior_trash),
                                new_stamp.as_ref(),
                                new_trash_stamp.as_ref(),
                            );
                        }
                        self.rename_open_path_everywhere(&from.path, &to.path);
                        self.rename_review_boxes_path(&from.path, &to.path);
                        crate::history::move_path(&self.history_root, &from.path, &to.path);
                        renames.push(crate::lsp::manager::FileRenameOp {
                            old: from.path.clone(),
                            new: to.path.clone(),
                            is_dir: to.path.is_dir(),
                        });
                        affected.extend(from.path.parent().map(Path::to_owned));
                        affected.extend(to.path.parent().map(Path::to_owned));
                        select.push(to.path.clone());
                        Step::Move {
                            from: Box::new(Entry::new(to.path.clone())),
                            to: Destination::new(from.path.clone()),
                            landed: Stamp::landed(
                                &to.path,
                                next_prior.as_ref(),
                                next_prior_trash.as_ref(),
                            ),
                            prior_stamp: next_prior,
                            prior_trash_stamp: next_prior_trash,
                        }
                    })
                }
                Step::Trash(entry) => {
                    trashed
                        .next()
                        .expect("one result per deletion")
                        .map(|receipt| {
                            unavailable |= matches!(receipt, TrashReceipt::Unavailable);
                            for group in self.editor_layout.all_groups_mut(&mut self.editor) {
                                kept += group.close_clean_tabs_under(&entry.path);
                            }
                            affected.extend(entry.path.parent().map(Path::to_owned));
                            Step::Restore(receipt, Destination::new(entry.path.clone()))
                        })
                }
                Step::Restore(receipt, to) => to
                    .check(None)
                    .and_then(|()| receipt.restore(&to.path))
                    .map(|()| {
                        affected.extend(to.path.parent().map(Path::to_owned));
                        select.push(to.path.clone());
                        Step::Trash(Entry::created(to.path.clone()))
                    }),
            };
            match outcome {
                Ok(reverse) => inverse.push(reverse),
                Err(e) => {
                    failure.get_or_insert(e);
                    remaining.push(step);
                }
            }
        }
        // A move carries the files its references are in along with it.
        let mut ref_edits = ref_edits;
        for edit in &mut ref_edits {
            edit.path = explorer::moved_path_for_undo(&edit.path, &renames);
        }
        let mut inverse_ref_edits = Vec::new();
        let mut unfinished_ref_edits = Vec::new();
        let mut ref_edit_note = None;
        if failure.is_some() {
            // The references name every item of the group, and some are still
            // where they were: they change when the rest of it has moved.
            unfinished_ref_edits = ref_edits;
        } else if !ref_edits.is_empty() {
            let (flipped, error) = self.apply_ref_edits(ref_edits);
            inverse_ref_edits = flipped;
            ref_edit_note = error.map(|e| format!("could not update references: {e}"));
        }
        if !renames.is_empty()
            && let Some(lsp) = self.lsp.manager.as_mut()
        {
            lsp.did_rename_files(renames);
        }
        let count = inverse.len();
        let whole = remaining.is_empty();
        let split = split.or_else(|| {
            (count > 0 && !unfinished_ref_edits.is_empty()).then(|| self.explorer_undo.revision())
        });
        let mut final_note = "";
        if !whole {
            let rest = Operation {
                label,
                steps: remaining,
                ref_edits: unfinished_ref_edits,
                split,
            };
            match direction {
                Direction::Undo => self.explorer_undo.undo.push_back(rest),
                Direction::Redo => self.explorer_undo.redo.push_back(rest),
                Direction::Forward => {}
            }
        }
        if count > 0 {
            let mut inverse_op = Operation {
                label,
                steps: inverse,
                ref_edits: inverse_ref_edits,
                split,
            };
            if !inverse_op.ref_edits.is_empty() {
                inverse_op.refresh_move_stamps();
            }
            if !self
                .explorer_undo
                .record_inverse(direction, inverse_op, whole)
            {
                final_note = "; it can't be redone, as part of it was undone earlier";
            }
            self.sync_open_file_poll_mtime();
            self.tree
                .refresh_dirs(&affected.into_iter().collect::<Vec<_>>());
            self.tree.clear_marks();
            if let Some(first) = select.first() {
                self.tree.reveal_path(first);
            }
            if select.len() > 1 {
                self.tree.marked.extend(select);
            }
            self.refresh_git_status_debounced();
            self.kick_file_finder_index_rebuild();
        }
        self.status = if let Some(err) = failure {
            format!("{verb} failed after {count} items: {err}")
        } else if direction == Direction::Forward {
            if count == 1 {
                format!("Moved {} to Trash", paths[0].display())
            } else {
                format!("Moved {count} items to Trash")
            }
        } else if let Some(note) = ref_edit_note {
            format!("{verb} {label} complete; {note}")
        } else {
            format!("{verb} {label} complete")
        };
        self.status.push_str(final_note);
        if kept != 0 {
            self.status.push_str(&format!(
                "; {kept} tab{} with unsaved changes kept open",
                if kept == 1 { "" } else { "s" }
            ));
        }
        if unavailable {
            self.status
                .push_str(" · Trash did not provide a restore location");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #984: one reference that can't be changed doesn't stop the others, and
    /// every one of them is kept for the way back, where the file that never
    /// changed already holds its target.
    #[test]
    fn a_failed_reference_edit_keeps_the_others_reversible() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut app = App::new(root.clone()).unwrap();
        let on_disk = |text: &str| RefVersion {
            bytes: Some(text.into()),
            text: None,
        };
        let edit = |name: &str| {
            RefEdit::reverting(root.join(name), on_disk("old"), on_disk("new")).unwrap()
        };
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        for name in ["a", "b", "c"] {
            fs::write(root.join(name), "new").unwrap();
        }
        fs::write(root.join("b"), "someone else's").unwrap();

        let (flipped, error) = app.apply_ref_edits(vec![edit("a"), edit("b"), edit("c")]);
        assert!(error.unwrap().to_string().contains("changed"));
        assert_eq!(
            [read("a"), read("b"), read("c")],
            ["old", "someone else's", "old"]
        );

        // Put right by hand, `b` still needs nothing on the way back, and is
        // changed with the others on the next undo.
        fs::write(root.join("b"), "new").unwrap();
        let op = Operation {
            label: "Move",
            steps: Vec::new(),
            ref_edits: flipped,
            split: None,
        };
        app.check_ref_edits(&op).unwrap();
        let flipped = op.ref_edits;
        let (back, error) = app.apply_ref_edits(flipped);
        assert!(error.is_none());
        assert_eq!([read("a"), read("b"), read("c")], ["new", "new", "new"]);
        let (_, error) = app.apply_ref_edits(back);
        assert!(error.is_none());
        assert_eq!([read("a"), read("b"), read("c")], ["old", "old", "old"]);
    }
}

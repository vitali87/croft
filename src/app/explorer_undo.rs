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
#[derive(PartialEq, Eq, Hash)]
struct Stamp {
    #[cfg(unix)]
    identity: (u64, u64),
    kind: fs::FileType,
    len: u64,
    modified: Option<SystemTime>,
    contents: Option<u64>,
}

impl Stamp {
    fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok(Self {
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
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
                child.path().hash(&mut hash);
                Self::read(child.path())?.hash(&mut hash);
            }
            stamp.contents = Some(hash.finish());
        }
        Ok(stamp)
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
    Move(Entry, Destination),
    Trash(Entry),
    Restore(TrashReceipt, Destination),
}

impl Step {
    fn check(&self) -> io::Result<()> {
        match self {
            Self::Move(from, to) => {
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
}

impl Operation {
    fn check(&self) -> io::Result<()> {
        self.steps.iter().try_for_each(Step::check)?;
        TrashReceipt::check_all(self.steps.iter().filter_map(|s| match s {
            Step::Restore(receipt, _) => Some(receipt),
            _ => None,
        }))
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

    fn push(&mut self, label: &'static str, steps: Vec<Step>) {
        if steps.is_empty() {
            return;
        }
        self.record_inverse(Direction::Forward, Operation { label, steps });
    }

    fn record_inverse(&mut self, direction: Direction, mut op: Operation) {
        self.revision = self.revision.wrapping_add(1);
        if direction == Direction::Forward {
            self.redo.clear();
        }
        // An OS that withholds a receipt must not strand all previous
        // operations behind an undo that can never succeed.
        op.steps
            .retain(|s| !matches!(s, Step::Restore(TrashReceipt::Unavailable, _)));
        if op.steps.is_empty() {
            return;
        }
        let stack = match direction {
            Direction::Undo => &mut self.redo,
            Direction::Redo | Direction::Forward => &mut self.undo,
        };
        stack.push_back(op);
        if stack.len() > LIMIT {
            stack.pop_front();
        }
    }

    pub(super) fn record_moves(&mut self, label: &'static str, paths: Vec<(PathBuf, PathBuf)>) {
        self.push(
            label,
            paths
                .into_iter()
                .map(|(old, new)| Step::Move(Entry::new(new), Destination::new(old)))
                .collect(),
        );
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
        let steps = paths
            .into_iter()
            .map(|path| Step::Trash(Entry::new(path)))
            .collect();
        self.apply_explorer_operation(
            Operation {
                label: "Delete",
                steps,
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
                    file_tree::move_exact(p, &out)?;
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
        if let Err(e) = op.check() {
            self.status = format!("{verb} failed: {e}");
            match direction {
                Direction::Undo => self.explorer_undo.undo.push_back(op),
                Direction::Redo => self.explorer_undo.redo.push_back(op),
                Direction::Forward => {}
            }
            return;
        }
        let Operation { label, steps } = op;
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
                Step::Move(from, to) => file_tree::move_exact(&from.path, &to.path).map(|()| {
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
                    Step::Move(
                        Entry::new(to.path.clone()),
                        Destination::new(from.path.clone()),
                    )
                }),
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
                Step::Restore(receipt, to) => receipt.restore(&to.path).map(|()| {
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
        if !renames.is_empty()
            && let Some(lsp) = self.lsp.manager.as_mut()
        {
            lsp.did_rename_files(renames);
        }
        let count = inverse.len();
        let history = &mut self.explorer_undo;
        if !remaining.is_empty() {
            let rest = Operation {
                label,
                steps: remaining,
            };
            match direction {
                Direction::Undo => history.undo.push_back(rest),
                Direction::Redo => history.redo.push_back(rest),
                Direction::Forward => {}
            }
        }
        if count > 0 {
            history.record_inverse(
                direction,
                Operation {
                    label,
                    steps: inverse,
                },
            );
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
        } else {
            format!("{verb} {label} complete")
        };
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

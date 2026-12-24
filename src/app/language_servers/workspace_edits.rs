//! Applying a server's workspace edit: open buffers in any split edited in memory as one
//! undo step, closed files written on disk, refusing an edit to a buffer typed into
//! since the request, and tracking multi-file edits for workspace-wide undo/redo (#990).

use super::*;

use crate::widgets::editor::{TextSpanEdit, read_regular_text_bytes};
use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
use std::sync::atomic::{AtomicU64, Ordering};

/// Keep the latest operation even if it alone exceeds the byte budget.
const MAX_WORKSPACE_UNDO_BATCHES: usize = 20;
const MAX_WORKSPACE_UNDO_BYTES: usize = 16 * 1024 * 1024;
static NEXT_BATCH: AtomicU64 = AtomicU64::new(1);

#[derive(PartialEq, Eq)]
enum Location {
    Disk,
    Buffer,
    /// A legacy encoding cannot represent one version. The fallback UTF-8
    /// comparison bytes are only for checking native undo, never for writes.
    BufferOnly,
}

/// A single transition. Undo and redo use the same preflight and commit
/// path, swapping the two versions only after the whole operation succeeds.
pub(super) struct Change {
    path: PathBuf,
    current: Vec<u8>,
    target: Vec<u8>,
    location: Location,
}

/// Build a recorded disk-backed transition after `before` was replaced with
/// `after` on disk (used when `Plan::commit` writes closed code-action files).
pub(super) fn disk_change(path: PathBuf, before: Vec<u8>, after: Vec<u8>) -> Change {
    Change {
        path,
        current: after,
        target: before,
        location: Location::Disk,
    }
}

impl Change {
    fn flip(&mut self) {
        std::mem::swap(&mut self.current, &mut self.target);
    }

    fn matches_disk(&self, expected: &[u8]) -> bool {
        self.path.canonicalize().is_ok_and(|p| p == self.path)
            && read_regular_text_bytes(&self.path).is_ok_and(|now| now == expected)
    }

    fn matches_editor(&self, ed: &Editor, redo: bool) -> bool {
        !ed.has_non_text_view()
            && ed
                .bytes_for_disk()
                .unwrap_or_else(|| ed.content_for_disk().into_bytes())
                == self.current
            && if self.location == Location::Disk {
                !ed.dirty
            } else {
                ed.workspace_step_matches(redo, &self.target)
            }
    }
}

/// A multi-file change or the remaining part after choosing "this file".
/// The ID keeps a pending picker from applying to a newer refactoring.
pub(in crate::app) struct WorkspaceEditBatch {
    id: u64,
    entries: Vec<Change>,
}

fn remember(stack: &mut Vec<WorkspaceEditBatch>, entries: Vec<Change>) {
    if entries.is_empty() {
        return;
    }
    stack.push(WorkspaceEditBatch {
        id: NEXT_BATCH.fetch_add(1, Ordering::Relaxed),
        entries,
    });
    let mut bytes = 0usize;
    let mut keep = 0;
    for batch in stack.iter().rev().take(MAX_WORKSPACE_UNDO_BATCHES) {
        for e in &batch.entries {
            bytes = bytes
                .saturating_add(e.current.len())
                .saturating_add(e.target.len());
        }
        if keep > 0 && bytes > MAX_WORKSPACE_UNDO_BYTES {
            break;
        }
        keep += 1;
    }
    stack.drain(..stack.len() - keep);
}

struct WriteChangesError {
    cause: String,
    unrecovered: Vec<PathBuf>,
}

impl WriteChangesError {
    fn clean(cause: impl Into<String>) -> Self {
        Self {
            cause: cause.into(),
            unrecovered: Vec::new(),
        }
    }

    fn into_anyhow(self) -> anyhow::Error {
        if self.unrecovered.is_empty() {
            anyhow::anyhow!("{}", self.cause)
        } else {
            let paths: Vec<_> = self
                .unrecovered
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            anyhow::anyhow!("{}, could not restore {}", self.cause, paths.join(", "))
        }
    }
}

/// Whether croft is making an edit for the first time or moving through its
/// history.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Apply,
    History,
}

/// Keep `bytes` as a version of `path` in local history.
fn keep_version(history_root: &Path, path: &Path, bytes: &[u8]) -> bool {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    crate::history::record_kept_in(history_root, path, bytes, millis).is_ok()
}

/// Say where the version `path` held before is, when another program opened it
/// just as it was replaced and may still write to it.
fn note_stranded(path: &Path, left: &Path) {
    crate::output::push(
        crate::output::CHANNEL_MESSAGES,
        crate::output::OutputLevel::Warn,
        &format!(
            "Another program has the old version of {} open. It is in {}",
            path.display(),
            left.display()
        ),
    );
}

/// Turn `path` from `from` into `to`, unless something else is there by the
/// time the new contents land.
fn swap_contents(
    path: &Path,
    from: &[u8],
    to: &[u8],
    history_root: &Path,
) -> std::io::Result<crate::guarded_replace::Outcome> {
    if !path.canonicalize().is_ok_and(|p| p == path) {
        return Ok(crate::guarded_replace::Outcome::Changed { stranded: None });
    }
    crate::guarded_replace::replace_if(
        path,
        to,
        |_, now| now == from,
        |theirs| keep_version(history_root, path, theirs),
    )
}

/// Validate the full write set before touching any file, then swap in each
/// replacement, which puts a save landing in between back where it was. When
/// one file can't be written, the earlier ones are swapped back the same way,
/// and any that can't be is reported.
///
/// A file that can't be swapped (it has other hard links, say) is refused, so
/// the whole edit is. One made for the first time can still be made with the
/// file open in a tab, where it changes the buffer.
fn write_changes(
    files: &[&Change],
    history_root: &Path,
    direction: Direction,
) -> std::result::Result<(), WriteChangesError> {
    use crate::guarded_replace::Outcome;
    for file in files {
        if !file.matches_disk(&file.current) {
            return Err(WriteChangesError::clean(format!(
                "{} changed on disk",
                file.path.display()
            )));
        }
    }
    for (i, file) in files.iter().enumerate() {
        let mut unrecovered = Vec::new();
        let mut cause = match swap_contents(&file.path, &file.current, &file.target, history_root) {
            Ok(Outcome::Replaced { stranded, .. }) => {
                if let Some(left) = stranded {
                    note_stranded(&file.path, &left);
                }
                continue;
            }
            Ok(Outcome::Refused(why)) if direction == Direction::Apply => {
                format!("can't be replaced safely, {why}. Open it in a tab and try again")
            }
            Ok(Outcome::Refused(why)) => format!("can't be replaced safely, {why}"),
            Ok(Outcome::Changed { stranded: None }) => {
                String::from("file changed during workspace edit")
            }
            Ok(Outcome::Changed {
                stranded: Some(left),
            }) => {
                unrecovered.push(file.path.clone());
                format!(
                    "file changed during workspace edit, and another version of it is in {}",
                    left.display()
                )
            }
            Err(e) => e.to_string(),
        };
        for prev in files[..i].iter().rev() {
            match swap_contents(&prev.path, &prev.target, &prev.current, history_root) {
                Ok(Outcome::Replaced { stranded, .. }) => {
                    if let Some(left) = stranded {
                        note_stranded(&prev.path, &left);
                    }
                }
                Ok(Outcome::Changed {
                    stranded: Some(left),
                }) => {
                    cause.push_str(&format!(
                        ", and another version of {} is in {}",
                        prev.path.display(),
                        left.display()
                    ));
                    unrecovered.push(prev.path.clone());
                }
                _ => unrecovered.push(prev.path.clone()),
            }
        }
        return Err(WriteChangesError {
            cause: format!("{}: {cause}", file.path.display()),
            unrecovered,
        });
    }
    Ok(())
}

impl App {
    /// The first file of a workspace edit whose open buffer changed after
    /// `baseline` was taken, named for the status bar (#1151).
    pub(in crate::app) fn stale_edit_target(
        &self,
        baseline: &[(PathBuf, u64)],
        files: &[(PathBuf, Vec<crate::widgets::editor::TextSpanEdit>)],
    ) -> Option<String> {
        files
            .iter()
            .filter(|(_, edits)| !edits.is_empty())
            .find(|(path, _)| {
                self.buffer_group(path)
                    .is_some_and(|group| group.edited_since(baseline, path))
            })
            .map(|(path, _)| self.status_path(path))
    }

    /// Every open tab's file and `edit_seq`, in every split group: the
    /// baseline a workspace edit is checked against when it lands (#1151).
    pub(in crate::app) fn edit_seqs_in_every_group(&self) -> Vec<(PathBuf, u64)> {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.edit_seqs())
            .collect()
    }

    /// The editor group whose tab holds `path`'s text, the active group
    /// first: the one [`Self::apply_edits_to_open_buffer`] edits. A split
    /// may show only a diff of the file while another holds the file
    /// itself (#1113).
    pub(in crate::app) fn buffer_group(&self, path: &Path) -> Option<&EditorTabs> {
        self.editor_layout
            .all_groups(&self.editor)
            .find(|group| group.find_buffer_tab(path).is_some())
    }

    /// Apply workspace `edits` to the tab holding `path`'s text in any
    /// split group, the active group first. Closed targets have already
    /// been validated and written by the time the buffer edits begin.
    fn apply_edits_to_open_buffer(
        &mut self,
        path: &Path,
        edits: &[TextSpanEdit],
    ) -> Option<(usize, Change)> {
        self.editor_layout
            .all_groups_mut(&mut self.editor)
            .find_map(|group| {
                let idx = group.find_buffer_tab(path)?;
                let ed = &mut group.editors[idx];
                let mut location = Location::Buffer;
                let mut capture = |ed: &Editor| {
                    ed.bytes_for_disk().unwrap_or_else(|| {
                        location = Location::BufferOnly;
                        ed.content_for_disk().into_bytes()
                    })
                };
                let target = capture(ed);
                let count = ed.apply_span_edits(edits);
                let current = capture(ed);
                Some((
                    count,
                    Change {
                        path: path.to_owned(),
                        current,
                        target,
                        location,
                    },
                ))
            })
    }

    /// Apply an LSP rename `WorkspaceEdit` (already normalised to per-file
    /// char-indexed spans). Open tabs, in any split group, are edited
    /// in-memory as one undo step and left dirty; closed files are rewritten
    /// on disk (the fs watcher refreshes the tree) and the servers are told
    /// at once (#908), so the next Go to Definition sees the new name.
    /// Multi-file edits are recorded so Ctrl+Z can revert every affected file
    /// together (#990). Returns (files touched, occurrences replaced).
    pub(in crate::app) fn apply_rename_edits(
        &mut self,
        files: &[(PathBuf, Vec<crate::widgets::editor::TextSpanEdit>)],
    ) -> Result<(usize, usize)> {
        self.apply_plan_edits(files, Vec::new(), true)
    }

    /// [`Self::apply_rename_edits`] for the references that follow a file the
    /// Explorer moved. Not recorded: undoing them alone would point them at a
    /// path the file is no longer at, and the move is the Explorer's to undo.
    pub(in crate::app) fn apply_move_edits(
        &mut self,
        files: &[(PathBuf, Vec<crate::widgets::editor::TextSpanEdit>)],
    ) -> Result<(usize, usize)> {
        self.apply_plan_edits(files, Vec::new(), false)
    }

    /// Drop the refactorings with a file in `folder`, just removed from the
    /// workspace, so undoing one later can't write there.
    pub(in crate::app) fn forget_refactorings_under(&mut self, folder: &Path) {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let folder = real(folder);
        let roots: Vec<_> = self.roots.iter().map(real).collect();
        let gone = |path: &Path| {
            path.starts_with(&folder) && !roots.iter().any(|root| path.starts_with(root))
        };
        for stack in [
            &mut self.workspace_undo_stack,
            &mut self.workspace_redo_stack,
        ] {
            stack.retain(|batch| !batch.entries.iter().any(|e| gone(&e.path)));
        }
    }

    /// Apply workspace text edits together with any closed-file disk
    /// replacements already committed by `Plan::commit` (#990). When
    /// `record_batch` is true and at least two distinct files changed across
    /// both buffers and disk, record them as one workspace undo group.
    pub(super) fn apply_plan_edits(
        &mut self,
        files: &[(PathBuf, Vec<crate::widgets::editor::TextSpanEdit>)],
        extra_disk: Vec<Change>,
        record_batch: bool,
    ) -> Result<(usize, usize)> {
        self.sync_symbol_views();
        // A single open document with no companion disk changes already owns
        // the entire undo step natively.
        if extra_disk.is_empty()
            && let [(path, edits)] = files
            && !edits.is_empty()
            && let Some(group) = self.buffer_group(path)
            && !group.editors[group.find_buffer_tab(path).unwrap()].has_non_text_view()
        {
            let applied = self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .find_map(|group| group.apply_rename_to_open_tab(path, edits))
                .context("workspace edit target disappeared")?;
            self.sync_symbol_views();
            if applied > 0 {
                self.workspace_redo_stack.clear();
            }
            return Ok((1, applied));
        }
        let mut open = Vec::new();
        let mut disk = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut count = 0usize;
        for (path, edits) in files {
            if edits.is_empty() {
                continue;
            }
            let path = path.canonicalize().unwrap_or_else(|_| path.clone());
            anyhow::ensure!(
                seen.insert(path.clone()),
                "duplicate workspace edit for {}",
                path.display()
            );
            if let Some(group) = self.buffer_group(&path) {
                let ed = &group.editors[group.find_buffer_tab(&path).unwrap()];
                anyhow::ensure!(
                    !ed.has_non_text_view(),
                    "cannot edit {} in its current view",
                    path.display()
                );
                open.push((path, edits));
                continue;
            }
            if self.is_collab_guest() && collab_file_key(&self.tree.root, &path).is_some() {
                // A guest's open edits flow to the owner as ops. Closed
                // files would be direct writes to the shared disk.
                continue;
            }
            let content = String::from_utf8(read_regular_text_bytes(&path)?)?;
            let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
            count += crate::text_edit::apply_span_edits_to_lines(&mut lines, edits);
            disk.push(Change {
                path,
                current: content.into_bytes(),
                target: lines.join("\n").into_bytes(),
                location: Location::Disk,
            });
        }
        let file_count = disk.len() + open.len() + extra_disk.len();
        disk.retain(|e| e.current != e.target);
        write_changes(
            &disk.iter().collect::<Vec<_>>(),
            &self.history_root,
            Direction::Apply,
        )
        .map_err(WriteChangesError::into_anyhow)?;
        for entry in &mut disk {
            entry.flip();
        }
        let mut entries = disk;
        for (path, edits) in open {
            let (applied, entry) = self
                .apply_edits_to_open_buffer(&path, edits)
                .context("workspace edit target disappeared")?;
            count += applied;
            if entry.current != entry.target {
                entries.push(entry);
            }
        }
        self.finish_workspace_edit(&entries, false);
        entries.extend(extra_disk);
        if !entries.is_empty() {
            self.workspace_redo_stack.clear();
        }
        if record_batch && entries.len() >= 2 {
            remember(&mut self.workspace_undo_stack, entries);
        }
        Ok((file_count, count))
    }

    /// Notify the server immediately about closed-file edits, and keep
    /// every view of an edited text document on the same undo step.
    fn finish_workspace_edit(&mut self, entries: &[Change], from_history: bool) {
        let changed_files: std::collections::BTreeSet<_> = entries
            .iter()
            .filter(|e| e.location == Location::Disk)
            .map(|e| e.path.clone())
            .collect();
        if !changed_files.is_empty() {
            let paths = changed_files.iter().map(PathBuf::as_path).collect();
            let mut reloaded = Vec::new();
            for group in self.editor_layout.all_groups_mut(&mut self.editor) {
                let done = if from_history {
                    group.reload_paths_after_workspace_history(&paths)
                } else {
                    group.reload_paths_after_internal_write(&paths, &|_| false)
                };
                reloaded.extend(done);
            }
            self.fs_watch.sync_reloaded_file_mtimes(&reloaded);
            self.forward_disk_changes_to_lsp(&fs_watch::FsDrain {
                changed_files,
                ..Default::default()
            });
        }
        self.sync_symbol_views();
    }

    pub(in crate::app) fn undo_active_editor(&mut self) {
        self.request_workspace_history(false, false);
    }

    pub(in crate::app) fn redo_active_editor(&mut self) {
        self.request_workspace_history(true, false);
    }

    pub(in crate::app) fn undo_last_refactoring(&mut self) {
        self.request_workspace_history(false, true);
    }

    fn history_for(&self, redo: bool) -> &[WorkspaceEditBatch] {
        if redo {
            &self.workspace_redo_stack
        } else {
            &self.workspace_undo_stack
        }
    }

    /// Only intercept ordinary undo when the *next* step belongs to the
    /// group. Later typing is undone normally, even in another split.
    fn request_workspace_history(&mut self, redo: bool, latest: bool) {
        let verb = if redo { "Redo" } else { "Undo" };
        let stack = self.history_for(redo);
        let active = if stack.is_empty() {
            None
        } else {
            self.editor
                .path
                .as_ref()
                .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
        };
        let batch = if latest {
            stack.last()
        } else {
            stack
                .iter()
                .rev()
                .find(|batch| {
                    batch
                        .entries
                        .iter()
                        .any(|e| Some(&e.path) == active.as_ref())
                })
                .filter(|batch| {
                    batch.entries.iter().any(|e| {
                        Some(&e.path) == active.as_ref() && e.matches_editor(&self.editor, redo)
                    })
                })
        };
        let Some(batch) = batch else {
            if latest {
                self.status = "No workspace edit to undo".into();
                return;
            }
            let moved = if redo {
                self.editor.redo()
            } else {
                self.editor.undo()
            };
            self.status = if moved {
                verb.to_string()
            } else {
                format!("Nothing to {}", verb.to_lowercase())
            };
            return;
        };
        let count = batch.entries.len();
        let id = batch.id;
        if count == 1 && !latest {
            self.run_workspace_history(redo, id, true);
            return;
        }
        let mut rows = vec![ListRow {
            id: "all".into(),
            label: format!("{verb} in all {count} files"),
        }];
        if !latest && count > 1 {
            rows.push(ListRow {
                id: "one".into(),
                label: format!("{verb} in this file only"),
            });
        }
        let purpose = if redo {
            ListPurpose::WorkspaceRedo(id)
        } else {
            ListPurpose::WorkspaceUndo(id)
        };
        let picker = ListPicker::new(
            purpose,
            format!("{verb} refactoring across {count} files?"),
            rows,
        );
        self.open_list_picker(picker, "No workspace edits");
    }

    /// Check every affected tab and disk file before moving any history.
    /// A refusal leaves the group in place so the user can resolve it and
    /// retry. Only a deliberate single-file choice splits a group.
    pub(in crate::app) fn run_workspace_history(&mut self, redo: bool, id: u64, all: bool) {
        let verb = if redo { "Redo" } else { "Undo" };
        let stack = if redo {
            &mut self.workspace_redo_stack
        } else {
            &mut self.workspace_undo_stack
        };
        let Some(index) = stack.iter().position(|b| b.id == id) else {
            self.status = format!("{verb} cancelled, the refactoring changed");
            return;
        };
        let mut batch = stack.remove(index);
        let active = self
            .editor
            .path
            .as_ref()
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));
        let (mut chosen, remaining): (Vec<_>, Vec<_>) = batch
            .entries
            .into_iter()
            .partition(|e| all || Some(&e.path) == active.as_ref());
        batch.entries = remaining;
        let result = self.move_workspace_changes(&mut chosen, redo);
        match result {
            Err(err) => {
                batch.entries.append(&mut chosen);
                let unrecovered_names: Vec<_> = err
                    .unrecovered
                    .iter()
                    .map(|p| self.status_path(p))
                    .collect();
                self.status = if unrecovered_names.is_empty() {
                    format!("{verb} cancelled, {}", err.cause)
                } else {
                    format!(
                        "{verb} failed, could not restore {} ({})",
                        unrecovered_names.join(", "),
                        err.cause
                    )
                };
            }
            Ok(()) => {
                let count = chosen.len();
                let dest = if redo {
                    &mut self.workspace_undo_stack
                } else {
                    &mut self.workspace_redo_stack
                };
                remember(dest, chosen);
                if self.vim.enabled && self.vim.mode() == crate::vim::VimMode::Normal {
                    // Deferred confirmation restores the snapshot's selection;
                    // clear it and clamp the caret so Normal mode matches native
                    // Vim undo/redo.
                    self.editor.clear_selection();
                    self.vim_clamp_normal_col();
                }
                self.status = if all {
                    format!("{verb} refactoring in {count} file(s)")
                } else {
                    format!(
                        "{verb} in this file only, {} other file(s) unchanged",
                        batch.entries.len()
                    )
                };
            }
        }
        if !batch.entries.is_empty() {
            let source = if redo {
                &mut self.workspace_redo_stack
            } else {
                &mut self.workspace_undo_stack
            };
            source.insert(index, batch);
        }
    }

    fn move_workspace_changes(
        &mut self,
        changes: &mut [Change],
        redo: bool,
    ) -> std::result::Result<(), WriteChangesError> {
        if changes.is_empty() {
            return Err(WriteChangesError::clean("active file changed"));
        }
        self.sync_symbol_views();
        let mut disk = Vec::new();
        for change in changes.iter() {
            let mut open = false;
            for group in self.editor_layout.all_groups(&self.editor) {
                if let Some(i) = group.find_buffer_tab(&change.path) {
                    open = true;
                    if !change.matches_editor(&group.editors[i], redo) {
                        return Err(WriteChangesError::clean(format!(
                            "{} has other edits",
                            self.status_path(&change.path)
                        )));
                    }
                }
            }
            if change.location == Location::Disk || !open {
                if change.location == Location::BufferOnly {
                    return Err(WriteChangesError::clean(format!(
                        "reopen {} to restore the unencodable text",
                        self.status_path(&change.path)
                    )));
                }
                if self.is_collab_guest()
                    && collab_file_key(&self.tree.root, &change.path).is_some()
                {
                    return Err(WriteChangesError::clean(format!(
                        "only the session owner can write {}",
                        self.status_path(&change.path)
                    )));
                }
                disk.push(change);
            }
        }
        write_changes(&disk, &self.history_root, Direction::History)?;
        for change in changes.iter_mut() {
            if change.location != Location::Disk {
                if let Some(tab) = self
                    .editor_layout
                    .all_groups_mut(&mut self.editor)
                    .find_map(|g| g.find_buffer_tab(&change.path).map(|i| &mut g.editors[i]))
                {
                    let moved = if redo { tab.redo() } else { tab.undo() };
                    debug_assert!(moved);
                } else {
                    change.location = Location::Disk;
                }
            }
            change.flip();
        }
        self.finish_workspace_edit(changes, true);
        Ok(())
    }
}

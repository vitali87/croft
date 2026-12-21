//! Server-initiated edits and code actions (#1001). Validate the whole
//! workspace edit before changing anything, including resources that an
//! earlier operation in the same edit creates. A command runs last.

use super::*;
use crate::lsp::manager::{CodeActionCommand, WorkspaceEditOp};
use crate::widgets::editor::{TextSpanEdit, read_regular_text_bytes};
use anyhow::{bail, ensure};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::sync::Arc;
use tokio::sync::oneshot;

pub(in crate::app) enum EditOrigin {
    Request(oneshot::Sender<Result<(), String>>),
    Action {
        path: Option<PathBuf>,
        command: Option<CodeActionCommand>,
    },
}

/// The same FIFO as showMessageRequest keeps two prompts from displacing
/// each other. Dismissing an edit drops its reply and the client reports false.
pub(in crate::app) enum LspAnswer {
    Message(oneshot::Sender<Option<lsp_types::MessageActionItem>>),
    Edit(Box<PendingEdit>),
}

pub(in crate::app) struct PendingEdit {
    server: String,
    title: String,
    origin: EditOrigin,
    plan: Plan,
}

#[derive(Clone, PartialEq)]
struct Contents {
    bytes: Arc<Vec<u8>>,
    /// Preserve the source's Unix permissions across a move or rollback.
    /// A new file inherits the normal umask.
    #[cfg(unix)]
    mode: Option<u32>,
}

type Image = Option<Contents>;

#[derive(Default)]
struct Plan {
    /// Before and after images also provide a guarded rollback on I/O failure.
    disk: BTreeMap<PathBuf, (Image, Image)>,
    buffers: Vec<(PathBuf, Vec<TextSpanEdit>)>,
    baseline: Vec<(PathBuf, u64)>,
    confirm: Vec<String>,
    moved: Vec<(PathBuf, PathBuf)>,
    occurrences: usize,
}

/// Resolve the deepest existing ancestor. Reject dangling links, directory
/// operations, and targets outside all session roots, including through a
/// symlink. Re-run this at commit, since a confirmation can sit in a picker.
fn checked_path(roots: &[PathBuf], path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "invalid workspace path: {}",
        path.display()
    );
    let mut current = path;
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(current) {
            Ok(meta) => {
                if missing.is_empty() {
                    ensure!(
                        meta.is_file(),
                        "expected a regular file: {}",
                        path.display()
                    );
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        ensure!(
                            meta.nlink() == 1,
                            "refusing a hard-linked file: {}",
                            path.display()
                        );
                    }
                } else {
                    ensure!(current.is_dir(), "invalid parent: {}", current.display());
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(current.file_name().context("missing file name")?);
                current = current.parent().context("missing parent")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut resolved = current.canonicalize()?;
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    ensure!(
        roots.iter().any(|root| resolved
            .strip_prefix(root)
            .is_ok_and(|rel| !rel.as_os_str().is_empty()
                && !rel.iter().any(|part| part.eq_ignore_ascii_case(".git")))),
        "refused edit outside workspace or inside .git: {}",
        path.display()
    );
    Ok(resolved)
}

fn image(path: &Path) -> Result<Image> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file() && !meta.permissions().readonly(),
                "not a writable file: {}",
                path.display()
            );
            Ok(Some(Contents {
                bytes: Arc::new(read_regular_text_bytes(path)?),
                #[cfg(unix)]
                mode: {
                    use std::os::unix::fs::PermissionsExt;
                    Some(meta.permissions().mode() & 0o777)
                },
            }))
        }
    }
}

fn write_image(path: &Path, from: &Image, to: &Image) -> Result<()> {
    ensure!(
        image(path)?.as_ref().map(|c| &c.bytes) == from.as_ref().map(|c| &c.bytes),
        "{} changed on disk",
        path.display()
    );
    match (from, to) {
        (None, Some(content)) => {
            fs::create_dir_all(path.parent().context("missing parent")?)?;
            let mut opts = fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            if let Some(mode) = content.mode {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(mode);
            }
            let mut file = opts.open(path)?;
            let write = (|| -> std::io::Result<()> {
                file.write_all(&content.bytes)?;
                #[cfg(unix)]
                if let Some(mode) = content.mode {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(mode))?;
                }
                Ok(())
            })();
            if let Err(e) = write {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(e.into());
            }
        }
        (Some(_), Some(content)) => {
            crate::prefs::replace_file_contents(path, &content.bytes).map_err(|e| e.error)?
        }
        (Some(_), None) => fs::remove_file(path)?,
        (None, None) => {}
    }
    Ok(())
}

/// Reject malformed positions before the normal span editor can clamp or
/// skip one and leave the rest of a refactoring applied.
fn validate(lines: &[String], trailing_newline_row: bool, edits: &[TextSpanEdit]) -> Result<()> {
    let mut ranges = Vec::with_capacity(edits.len());
    for e in edits {
        ensure!(e.start <= e.end, "backwards edit range");
        for (row, col) in [e.start, e.end] {
            let line = match lines.get(row) {
                Some(line) => line.as_str(),
                None if trailing_newline_row && row == lines.len() => "",
                None => bail!("edit line out of range"),
            };
            let mut offset = 0;
            for c in line.chars() {
                if offset >= col {
                    break;
                }
                offset += if e.utf16 { c.len_utf16() } else { 1 };
            }
            ensure!(
                offset == col,
                "edit column out of range or inside a character"
            );
        }
        ranges.push((e.start, e.end));
    }
    ranges.sort_unstable();
    ensure!(
        !ranges.windows(2).any(|w| w[0].1 > w[1].0),
        "overlapping edits"
    );
    Ok(())
}

impl Plan {
    /// The staged contents after all operations seen so far. File operations
    /// on an open document need the Explorer's save/close flow.
    fn stage(&mut self, app: &App, path: &Path) -> Result<&mut Image> {
        ensure!(
            app.buffer_group(path).is_none(),
            "close {} before changing it on disk",
            app.status_path(path)
        );
        ensure!(
            !app.is_collab_guest(),
            "only the session owner can change files on disk"
        );
        let entry = match self.disk.entry(path.to_path_buf()) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let before = image(path)?;
                e.insert((before.clone(), before))
            }
        };
        Ok(&mut entry.1)
    }

    fn prepare(app: &App, ops: Vec<WorkspaceEditOp>, action: bool) -> Result<Self> {
        if ops.is_empty() {
            return Ok(Self::default());
        }
        let roots = app.edit_roots();
        let mut plan = Self {
            baseline: app.edit_seqs_in_every_group(),
            ..Self::default()
        };
        for op in ops {
            match op {
                WorkspaceEditOp::TextEdits {
                    path,
                    version,
                    edits,
                } => {
                    if edits.is_empty() {
                        continue;
                    }
                    let path = checked_path(&roots, &path)?;
                    plan.occurrences += edits.len();
                    if let Some(group) = app.buffer_group(&path) {
                        let ed = &group.editors[group.find_buffer_tab(&path).unwrap()];
                        let path = ed.path.clone().context("missing document path")?;
                        ensure!(!ed.has_non_text_view(), "cannot edit a preview");
                        if action && group.edited_since(&app.code_action_baseline, &path) {
                            bail!(
                                "{} changed while the server was working; try it again",
                                app.status_path(&path)
                            );
                        }
                        ensure!(
                            app.lsp
                                .last_seen
                                .get(&path)
                                .is_none_or(|seq| *seq == ed.edit_seq),
                            "{} has unreported changes",
                            app.status_path(&path)
                        );
                        if let Some(v) = version {
                            ensure!(
                                app.lsp.manager.as_ref().is_some_and(|lsp| {
                                    lsp.document_version_matches(&path, v, ed.edit_seq)
                                }),
                                "{} has a different version",
                                app.status_path(&path)
                            );
                        } else if let Some(lsp) = app.lsp.manager.as_ref() {
                            ensure!(
                                !lsp.has_pending_doc_sync(&path, ed.edit_seq),
                                "{} has unreported changes",
                                app.status_path(&path)
                            );
                        }
                        ensure!(
                            !plan.buffers.iter().any(|(p, _)| p == &path),
                            "multiple changes for one open document"
                        );
                        validate(&ed.lines, ed.sends_final_newline(), &edits)?;
                        plan.buffers.push((path, edits));
                    } else {
                        let target = plan.stage(app, &path)?;
                        let content = target.as_mut().context("file to edit does not exist")?;
                        let bytes = &content.bytes;
                        ensure!(
                            version.is_none() || (version == Some(0) && bytes.is_empty()),
                            "cannot verify a version for a closed document"
                        );
                        let text = std::str::from_utf8(bytes)?;
                        ensure!(!text.contains('\0'), "binary file in text edit");
                        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
                        validate(&lines, false, &edits)?;
                        crate::text_edit::apply_span_edits_to_lines(&mut lines, &edits);
                        content.bytes = Arc::new(lines.join("\n").into_bytes());
                    }
                }
                WorkspaceEditOp::CreateFile {
                    path,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let path = checked_path(&roots, &path)?;
                    // vtsls prefixes a refactor with ignoreIfExists creates
                    // for every target, including the active, dirty document.
                    // An existing file here needs no disk write at all.
                    if ignore_if_exists
                        && !overwrite
                        && !plan.disk.contains_key(&path)
                        && path.try_exists()?
                    {
                        continue;
                    }
                    let exists = plan.stage(app, &path)?.is_some();
                    if exists && !overwrite {
                        if ignore_if_exists {
                            continue;
                        }
                        bail!("{} already exists", app.status_path(&path));
                    }
                    if exists {
                        plan.confirm
                            .push(format!("overwrite {}", app.status_path(&path)));
                    }
                    let staged = plan.stage(app, &path)?;
                    let empty = Contents {
                        bytes: Arc::new(Vec::new()),
                        #[cfg(unix)]
                        mode: staged.as_ref().and_then(|c| c.mode),
                    };
                    *staged = Some(empty);
                }
                WorkspaceEditOp::RenameFile {
                    old_path,
                    new_path,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let old = checked_path(&roots, &old_path)?;
                    let new = checked_path(&roots, &new_path)?;
                    if old == new {
                        continue;
                    }
                    let source = plan
                        .stage(app, &old)?
                        .clone()
                        .context("file to rename does not exist")?;
                    let exists = plan.stage(app, &new)?.is_some();
                    if exists && !overwrite {
                        if ignore_if_exists {
                            continue;
                        }
                        bail!("{} already exists", app.status_path(&new));
                    }
                    plan.confirm.push(format!(
                        "rename {} to {}{}",
                        app.status_path(&old),
                        app.status_path(&new),
                        if exists { " (overwrite)" } else { "" }
                    ));
                    *plan.stage(app, &old)? = None;
                    *plan.stage(app, &new)? = Some(source);
                    plan.moved.push((old, new));
                }
                WorkspaceEditOp::DeleteFile {
                    path,
                    ignore_if_not_exists,
                    ..
                } => {
                    let path = checked_path(&roots, &path)?;
                    if plan.stage(app, &path)?.take().is_none() {
                        if ignore_if_not_exists {
                            continue;
                        }
                        bail!("{} does not exist", app.status_path(&path));
                    }
                    plan.confirm
                        .push(format!("delete {}", app.status_path(&path)));
                }
            }
        }
        plan.disk.retain(|_, (a, b)| a != b);
        Ok(plan)
    }

    fn commit(&self, app: &mut App) -> Result<()> {
        if self.buffers.is_empty() && self.disk.is_empty() {
            return Ok(());
        }
        let roots = app.edit_roots();
        for (path, _) in &self.buffers {
            checked_path(&roots, path)?;
            ensure!(
                app.buffer_group(path)
                    .is_some_and(|group| !group.edited_since(&self.baseline, path)),
                "{} changed while waiting",
                app.status_path(path)
            );
        }
        for (path, (before, _)) in &self.disk {
            ensure!(
                !app.is_collab_guest()
                    && checked_path(&roots, path)? == *path
                    && app.buffer_group(path).is_none()
                    && &image(path)? == before,
                "file changed while waiting: {}",
                app.status_path(path)
            );
        }
        // Publish all new contents before removing any sources. Roll back
        // earlier writes only while they still contain the bytes we put there.
        let mut writes: Vec<_> = self.disk.iter().collect();
        writes.sort_by_key(|(_, (_, after))| after.is_none());
        let mut drain = fs_watch::FsDrain::default();
        for (i, (path, (before, after))) in writes.iter().copied().enumerate() {
            let result = (|| -> Result<()> {
                ensure!(checked_path(&roots, path)? == *path, "redirected file");
                write_image(path, before, after)
            })();
            if let Err(e) = result {
                let mut rollback = Vec::new();
                for (p, (old, new)) in writes[..i].iter().copied().rev() {
                    if checked_path(&roots, p).ok().as_ref() != Some(p)
                        || write_image(p, new, old).is_err()
                    {
                        rollback.push(app.status_path(p));
                    }
                }
                if !rollback.is_empty() {
                    bail!("{e}, could not restore {}", rollback.join(", "));
                }
                return Err(e);
            }
            if after.is_none() {
                drain.vanished.insert(path.clone());
            } else if before.is_none() {
                drain.created_files.insert(path.clone());
            } else {
                drain.changed_files.insert(path.clone());
            }
        }
        if !self.buffers.is_empty() {
            app.apply_rename_edits(&self.buffers)?;
        }
        for (old, new) in &self.moved {
            crate::history::move_path(&app.history_root, old, new);
        }
        if !self.disk.is_empty() {
            app.forward_disk_changes_to_lsp(&drain);
            let parents: BTreeSet<_> = self.disk.keys().filter_map(|p| p.parent()).collect();
            for parent in parents {
                if let Some(idx) = app
                    .tree
                    .nodes
                    .iter()
                    .position(|n| n.is_dir && n.path == parent)
                {
                    app.tree.refresh_children(idx);
                }
            }
            app.refresh_git_status_debounced();
        }
        Ok(())
    }
}

impl App {
    fn edit_roots(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter_map(|r| r.canonicalize().ok())
            .collect()
    }

    pub(in crate::app) fn submit_server_edit(
        &mut self,
        server: String,
        label: Option<String>,
        ops: Result<Vec<WorkspaceEditOp>, String>,
        origin: EditOrigin,
    ) {
        let title = label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| server.clone());
        let plan = ops
            .map_err(anyhow::Error::msg)
            .and_then(|ops| Plan::prepare(self, ops, matches!(origin, EditOrigin::Action { .. })));
        let plan = match plan {
            Ok(p) => p,
            Err(e) => {
                self.server_edit_failed(origin, &server, e);
                return;
            }
        };
        let edit = PendingEdit {
            server,
            title,
            origin,
            plan,
        };
        if edit.plan.confirm.is_empty() {
            self.commit_server_edit(edit);
        } else {
            let actions = ["Cancel", "Apply file changes"]
                .into_iter()
                .map(|label| lsp_types::MessageActionItem {
                    title: label.to_owned(),
                    properties: Default::default(),
                })
                .collect();
            self.lsp.questions.push_back(LspQuestion {
                server: edit.server.clone(),
                text: format!("{}?", edit.plan.confirm.join(", ")),
                actions,
                reply: LspAnswer::Edit(Box::new(edit)),
            });
            self.ask_next_lsp_question();
        }
    }

    fn server_edit_failed(&mut self, origin: EditOrigin, server: &str, error: anyhow::Error) {
        self.status = match origin {
            EditOrigin::Request(reply) => {
                let _ = reply.send(Err(error.to_string()));
                format!("{server}: edit refused: {error}")
            }
            EditOrigin::Action { .. } => format!("Quick fix cancelled: {error}"),
        };
    }

    pub(in crate::app) fn commit_server_edit(&mut self, edit: PendingEdit) {
        let PendingEdit {
            server,
            title,
            origin,
            plan,
        } = edit;
        if let EditOrigin::Request(reply) = &origin
            && reply.is_closed()
        {
            return;
        }
        if let Err(error) = plan.commit(self) {
            self.server_edit_failed(origin, &server, error);
            return;
        }
        let files = plan.buffers.len() + plan.disk.len();
        self.status = match origin {
            EditOrigin::Request(reply) => {
                let _ = reply.send(Ok(()));
                format!("{title}: updated {files} file(s)")
            }
            EditOrigin::Action { path, command } => {
                let mut ran = false;
                if let (Some(path), Some(cmd), Some(lsp)) =
                    (path, command, self.lsp.manager.as_mut())
                {
                    lsp.execute_command(path, Some(server), cmd.command, cmd.arguments);
                    ran = true;
                }
                if files > 0 {
                    format!(
                        "{title}: changed {} edit(s) across {files} file(s)",
                        plan.occurrences
                    )
                } else if ran {
                    format!("Ran {title}")
                } else {
                    format!("Quick fix had no effect: {title}")
                }
            }
        };
    }
}

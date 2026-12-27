//! The `PATH` and `--open-file` arguments: the workspace root and the file to open, a
//! `file:line[:col]` location, a `.code-workspace` file's folders, and a file not written
//! yet.

use super::*;

/// The primary root, optional initial editor and explicitly opened file.
/// An explicit one-folder workspace differs from an ordinary directory.
type WorkspaceLaunch = (
    PathBuf,
    Option<PathBuf>,
    Option<crate::workspace::WorkspaceFile>,
);

/// Split the `PATH` argument into the workspace root and the file to open in
/// the editor. Handing croft a *file* opens it, rooted at the current
/// directory when that contains it (`croft src/main.rs`, #943) and at its
/// parent otherwise, so `croft pitch_deck.tex` works and the macOS launcher
/// can pass a double-clicked document straight through. An explicit
/// `--open-file` always wins.
#[cfg(test)]
pub(super) fn resolve_workspace(
    path: &Path,
    open_file: Option<PathBuf>,
) -> Result<WorkspaceLaunch> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    resolve_workspace_from(path, open_file, &cwd)
}

/// Split `file:line[:col]` for an explicit `--open-file` against `cwd` when
/// absolute or against the already-resolved workspace `root` when relative.
fn split_open_file_location(
    file: PathBuf,
    root: &Path,
    cwd: &Path,
) -> (PathBuf, Option<(usize, usize)>) {
    let split = if !file.as_os_str().as_encoded_bytes().contains(&b':') {
        None
    } else if file.is_absolute() {
        crate::view_ipc::split_location(cwd, &file)
    } else {
        crate::view_ipc::split_location(root, &file)
    };
    match split {
        Some((file, at)) => (file, Some(at)),
        None => (file, None),
    }
}

/// Resolved launch target returned by [`resolve_launch_workspace`].
pub(super) struct LaunchWorkspace {
    pub root: PathBuf,
    pub open_file: Option<PathBuf>,
    pub workspace: Option<crate::workspace::WorkspaceFile>,
    pub open_at: Option<(usize, usize)>,
}

/// Resolve the workspace root, initial file, extra workspace folders, and any
/// `file:line[:col]` caret position in a single pass (#1606, #1035), reusing
/// the resolved root for relative `--open-file` locations instead of repeating
/// workspace `canonicalize()` before the first frame.
pub(super) fn resolve_launch_workspace(
    path: &Path,
    open_file: Option<PathBuf>,
    cwd: &Path,
) -> Result<LaunchWorkspace> {
    let (path, path_at) = match crate::view_ipc::split_location(cwd, path) {
        Some((file, at)) => (file, Some(at)),
        None => (path.to_path_buf(), None),
    };
    let (root, path_file, workspace) = resolve_workspace_from(&path, None, cwd)?;
    let Some(file) = open_file else {
        return Ok(LaunchWorkspace {
            root,
            open_file: path_file,
            workspace,
            open_at: path_at,
        });
    };
    let (file, open_at) = split_open_file_location(file, &root, cwd);
    Ok(LaunchWorkspace {
        open_file: Some(resolve_open_file(file, &root)),
        root,
        workspace,
        open_at,
    })
}

/// `croft file:line[:col]` and `--open-file file:line[:col]` (#1606): the
/// `PATH` and `--open-file` arguments with a location suffix taken off, and
/// the 0-based (line, column) for the caret in the file that opens. An
/// explicit `--open-file` wins, its location with it. Look for a relative
/// file only in the workspace, including when deciding if a colon is literal.
#[cfg(test)]
pub(super) fn split_launch_location(
    path: &Path,
    open_file: Option<PathBuf>,
    cwd: &Path,
) -> (PathBuf, Option<PathBuf>, Option<(usize, usize)>) {
    let (path, path_at) = match crate::view_ipc::split_location(cwd, path) {
        Some((file, at)) => (file, Some(at)),
        None => (path.to_path_buf(), None),
    };
    let Some(file) = open_file else {
        return (path, None, path_at);
    };
    let split = if !file.as_os_str().as_encoded_bytes().contains(&b':') {
        None
    } else if file.is_absolute() {
        crate::view_ipc::split_location(cwd, &file)
    } else {
        launch_root(&path, cwd).and_then(|root| crate::view_ipc::split_location(&root, &file))
    };
    match split {
        Some((file, at)) => (path, Some(file), Some(at)),
        None => (path, Some(file), None),
    }
}

/// The folder a relative `--open-file` is looked for under once `path` is
/// resolved as [`resolve_workspace_from`] does: the directory itself, a
/// `.code-workspace` file's primary folder, or the workspace root resolved
/// for a file argument. `None` when there is none to search.
#[cfg(test)]
pub(super) fn launch_root(path: &Path, cwd: &Path) -> Option<PathBuf> {
    resolve_workspace_from(path, None, cwd)
        .ok()
        .map(|(root, _, _)| root)
}

/// True when `dir` is too broad to adopt automatically as a workspace root
/// when opening a file: the filesystem root, the user's home directory, or
/// the system temporary directory. Read from the paths and the environment
/// alone, with no filesystem call: it runs before the first frame.
fn is_broad_dir(dir: &Path) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    dir.parent().is_none()
        || home.is_some_and(|home| dir == Path::new(&home))
        || dir == std::env::temp_dir()
        || (cfg!(unix) && dir == Path::new("/tmp"))
}

/// Choose the workspace root for a file whose parent is `parent`
/// when croft was launched from `cwd` (#943): `cwd` when it contains the
/// file and is not a broad directory like `/` or `$HOME`, as Vim, Neovim and
/// Helix root `vim src/main.rs`; otherwise `parent`, as for a stray document
/// opened from elsewhere. Decided from the two paths alone, with no
/// filesystem probe, because the launch waits for it before the first frame.
fn file_workspace_root(parent: &Path, cwd: &Path) -> PathBuf {
    if parent.starts_with(cwd) && !is_broad_dir(cwd) {
        cwd.to_path_buf()
    } else {
        parent.to_path_buf()
    }
}

/// Resolve `--open-file` under the workspace, even when a same-named file
/// exists in the launching shell's directory (#1035). Keep the absolute
/// path for new files and canonicalize existing ones for the LSP (#1193).
pub(super) fn resolve_open_file(open_file: PathBuf, root: &Path) -> PathBuf {
    let path = root.join(open_file);
    path.canonicalize().unwrap_or(path)
}

/// The canonical folder and file name of `path` when `err` (its
/// canonicalize failure) says only its last component is missing: a file
/// not written yet. `None` for a path written as a folder (`new/`), one with
/// no name (`..`), or one whose folder is missing too.
pub(super) fn new_file_in_existing_dir(
    path: &Path,
    err: &std::io::Error,
) -> Option<(PathBuf, std::ffi::OsString)> {
    if err.kind() != std::io::ErrorKind::NotFound
        || path.as_os_str().as_encoded_bytes().ends_with(b"/")
    {
        return None;
    }
    let name = match path.components().next_back()? {
        std::path::Component::Normal(name) => name.to_os_string(),
        _ => return None,
    };
    let parent = path.parent()?.canonicalize().ok()?;
    parent.is_dir().then_some((parent, name))
}

/// [`resolve_workspace`] with the directory croft was launched from.
pub(super) fn resolve_workspace_from(
    path: &Path,
    open_file: Option<PathBuf>,
    cwd: &Path,
) -> Result<WorkspaceLaunch> {
    let joined = cwd.join(path);
    let path = match joined.canonicalize() {
        Ok(p) => p,
        Err(e) => {
            // A file not written yet, in a folder that exists: root at the
            // folder and open the file as a new buffer, as `code new.md` and
            // `vim new.md` do (#1157). A missing folder is still an error.
            if let Some((parent, name)) = new_file_in_existing_dir(&joined, &e) {
                let root = file_workspace_root(&parent, cwd);
                let open_file = open_file.map(|f| resolve_open_file(f, &root));
                return Ok((root, open_file.or(Some(parent.join(name))), None));
            }
            return Err(e).with_context(|| format!("resolving workspace path {}", path.display()));
        }
    };
    if path.is_dir() {
        let open_file = open_file.map(|f| resolve_open_file(f, &path));
        return Ok((path, open_file, None));
    }
    // A VS Code-compatible workspace file (#163): the first folder is the
    // primary root, the rest join as workspace folders — the file defines
    // the set exactly, so the automatic per-primary store is not merged.
    if crate::workspace::is_workspace_file(&path) {
        let workspace = crate::workspace::read_workspace_file(&path)
            .map_err(|e| anyhow::anyhow!("workspace file: {e}"))?;
        let primary = workspace.folders[0].clone();
        let open_file = open_file.map(|f| resolve_open_file(f, &primary));
        return Ok((primary, open_file, Some(workspace)));
    }
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?
        .to_path_buf();
    let root = file_workspace_root(&parent, cwd);
    let open_file = open_file.map(|f| resolve_open_file(f, &root));
    Ok((root, open_file.or(Some(path)), None))
}

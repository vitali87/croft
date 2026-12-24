//! New File, New Folder and Rename: where a new entry goes, checking the name typed,
//! creating it, and renaming, a respelling that only changes case included.

use super::*;

/// Decide where a "New File" / "New Folder" should be created relative to the
/// node the user right-clicked on.
///
/// * Right-click on a directory → create *inside* that directory.
/// * Right-click on a file       → create as a *sibling* (in the file's parent).
/// * Right-click on empty space  → create in the workspace root.
pub fn create_target_dir_for(node: Option<&Node>, root: &Path) -> PathBuf {
    let Some(node) = node else {
        return root.to_path_buf();
    };
    if node.is_dir {
        node.path.clone()
    } else {
        node.path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf())
    }
}

/// Validate one component typed into New File, New Folder or Rename.
/// Returns Ok(()) if it can become a single child entry safely.
pub(super) fn validate_new_name(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("name cannot be empty");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("name cannot be '.' or '..'");
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err("name cannot contain slashes");
    }
    if trimmed.as_bytes().get(1) == Some(&b':') && trimmed.as_bytes()[0].is_ascii_alphabetic() {
        return Err("use a relative path without a drive prefix");
    }
    if trimmed.contains('\0') {
        return Err("name cannot contain NUL");
    }
    Ok(())
}

fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}

/// Resolve the existing part before creating anything. A dangling symlink
/// counts as an entry and must fail canonicalization, not be skipped as a
/// missing directory. The root itself may have been opened through a link.
fn existing_parent(root: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    for ancestor in dir.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let resolved = ancestor.canonicalize()?;
        if !resolved.starts_with(root) {
            return Err(invalid("path leaves the workspace folder"));
        }
        if !resolved.is_dir() {
            return Err(invalid("a parent of this path is not a folder"));
        }
        return Ok(resolved);
    }
    Err(invalid("parent folder not found"))
}

/// Both prompts accept relative paths. Only Rename can step up, and only
/// as far as the folder owning the source in a multi-root workspace.
fn target_in(
    root: &Path,
    parent: &Path,
    name: &str,
    source: Option<&Path>,
) -> std::io::Result<PathBuf> {
    let mut target = parent.to_owned();
    let mut parts = name.trim().split('/').peekable();
    while let Some(part) = parts.next() {
        if part == ".." && source.is_some() && parts.peek().is_some() {
            if target == root || !target.pop() || !target.starts_with(root) {
                return Err(invalid("path leaves the workspace folder"));
            }
        } else {
            validate_new_name(part).map_err(invalid)?;
            target.push(part);
        }
    }
    let root = root.canonicalize()?;
    let dest = target
        .parent()
        .ok_or_else(|| invalid("missing parent folder"))?;
    let nearest = existing_parent(&root, dest)?;
    if let Some(old) = source {
        if parent != dest {
            existing_parent(&root, parent)?;
        }
        if std::fs::symlink_metadata(old)?.is_dir() && nearest.starts_with(old.canonicalize()?) {
            return Err(invalid("cannot move a folder into itself"));
        }
    }
    Ok(target)
}

/// Only the commit step creates missing parents. The leaf is still
/// created exclusively, so an existing file or folder is never replaced.
fn create_target(root: &Path, parent: &Path, name: &str) -> std::io::Result<PathBuf> {
    let target = target_in(root, parent, name, None)?;
    let dest = target.parent().expect("validated relative path");
    std::fs::create_dir_all(dest)?;
    Ok(target)
}

/// Create an empty file `name` inside `parent`. Errors if it already exists.
pub fn create_file_in(root: &Path, parent: &Path, name: &str) -> std::io::Result<PathBuf> {
    let target = create_target(root, parent, name)?;
    if target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    Ok(target)
}

/// Atomically move `from` to `to` without replacing an existing entry (#969).
/// Used for ordinary renames and nested moves so a concurrent writer creating
/// `to` after [`rename_target`] cannot be overwritten.
pub(super) fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let from_c = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| invalid("path cannot contain NUL"))?;
        let to_c = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| invalid("path cannot contain NUL"))?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from_c.as_ptr(),
                libc::AT_FDCWD,
                to_c.as_ptr(),
                libc::RENAME_NOREPLACE as libc::c_uint,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let unsupported = matches!(
            err.raw_os_error(),
            Some(libc::ENOSYS | libc::EINVAL | libc::ENOTSUP)
        );
        if !unsupported {
            return Err(if err.kind() == std::io::ErrorKind::AlreadyExists {
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} already exists", to.display()),
                )
            } else {
                err
            });
        }
    }
    if !std::fs::symlink_metadata(from)?.is_dir() {
        std::fs::hard_link(from, to)?;
        if let Err(err) = std::fs::remove_file(from) {
            let _ = std::fs::remove_file(to);
            return Err(err);
        }
        return Ok(());
    }
    match std::fs::symlink_metadata(to) {
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::rename(from, to),
        Err(e) => Err(e),
    }
}

/// Rename the entry at `old_path` to a relative path within `root`. Validates
/// `new_name` via `validate_new_name`, refuses to overwrite an existing
/// entry, and returns the new absolute path on success. A no-op rename
/// (same name) returns Ok with the original path unchanged so the user
/// can hit Enter on the prompt without typing.
pub fn rename_in(root: &Path, old_path: &Path, new_name: &str) -> std::io::Result<PathBuf> {
    let target = rename_target(root, old_path, new_name)?;
    if target != old_path {
        let parent = old_path
            .parent()
            .ok_or_else(|| invalid("missing source folder"))?;
        let leaf = new_name.trim().rsplit('/').next().unwrap_or_default();
        let case_only =
            target.parent() == Some(parent) && is_case_only_respelling(parent, old_path, leaf);
        std::fs::create_dir_all(target.parent().expect("validated relative path"))?;
        if case_only {
            std::fs::rename(old_path, &target)?;
        } else {
            rename_noreplace(old_path, &target)?;
        }
    }
    Ok(target)
}

/// Whether renaming `old_path` to `new_name` in `parent` only respells the
/// same entry on a case-insensitive volume (macOS by default), where
/// `README.md` "exists" while `readme.md` is renamed to it. True only when
/// the directory does not list `new_name` as an entry of its own (so a
/// separate file, or a hard link to the same file, is still a clash) and
/// the name resolves to the entry being renamed.
pub(super) fn is_case_only_respelling(parent: &Path, old_path: &Path, new_name: &str) -> bool {
    let listed = std::fs::read_dir(parent).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name() == std::ffi::OsStr::new(new_name))
    });
    if listed {
        return false;
    }
    let target = parent.join(new_name);
    match (
        std::fs::symlink_metadata(&target),
        std::fs::symlink_metadata(old_path),
    ) {
        #[cfg(unix)]
        (Ok(a), Ok(b)) => {
            use std::os::unix::fs::MetadataExt;
            a.dev() == b.dev() && a.ino() == b.ino()
        }
        // No inode to compare: a name the directory does not list that
        // still resolves can only be the same entry respelled.
        #[cfg(not(unix))]
        (Ok(_), Ok(_)) => true,
        _ => false,
    }
}

/// Where [`rename_in`] would put `old_path`, with the same validation and
/// without modifying the disk, so a caller can ask language servers about
/// the rename before it happens (#610).
pub fn rename_target(root: &Path, old_path: &Path, new_name: &str) -> std::io::Result<PathBuf> {
    let parent = old_path
        .parent()
        .ok_or_else(|| invalid("missing source folder"))?;
    let target = target_in(root, parent, new_name, Some(old_path))?;
    let leaf = new_name.trim().rsplit('/').next().unwrap_or_default();
    let exists = match std::fs::symlink_metadata(&target) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if target != old_path
        && exists
        && !(target.parent() == Some(parent) && is_case_only_respelling(parent, old_path, leaf))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    Ok(target)
}

/// Create directory `name` inside `parent`. Errors if it already exists.
pub fn create_folder_in(root: &Path, parent: &Path, name: &str) -> std::io::Result<PathBuf> {
    let target = create_target(root, parent, name)?;
    if target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    std::fs::create_dir(&target)?;
    Ok(target)
}

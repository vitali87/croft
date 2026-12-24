//! Pasting and dropping: a destination name that collides with nothing, refusing a
//! folder into itself, and moving or copying across file systems.

use super::*;

/// Suggest a non-colliding destination path for `source` placed inside
/// `dest_dir`. If a sibling with the source's basename already exists,
/// appends ` copy`, ` copy 2`, … until a free name is found, mirroring how
/// macOS Finder de-duplicates pasted names. Returns the resolved path; the
/// caller still has to perform the actual move/copy syscall.
pub fn unique_destination_in(dest_dir: &Path, source: &Path) -> PathBuf {
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = source.extension().map(|s| s.to_string_lossy().into_owned());
    let original_name = source
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut candidate = dest_dir.join(&original_name);
    if !candidate.exists() {
        return candidate;
    }
    for n in 1.. {
        let suffix = if n == 1 {
            String::from(" copy")
        } else {
            format!(" copy {n}")
        };
        let name = match &ext {
            Some(e) if !stem.is_empty() => format!("{stem}{suffix}.{e}"),
            Some(e) => format!("{suffix}.{e}"),
            None => format!("{stem}{suffix}"),
        };
        candidate = dest_dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    candidate
}

/// Reject paste/drop operations that would move a directory into itself or
/// a descendant of itself (which would either error or, worse, produce an
/// infinite-recursion copy on filesystems that follow symlinks).
pub fn is_descendant_or_same(target: &Path, source: &Path) -> bool {
    let canon_target = target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf());
    let canon_source = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf());
    canon_target == canon_source || canon_target.starts_with(&canon_source)
}

/// Whether `source` already sits directly in `dir`, so moving it there moves
/// nothing (#1174). A source that no longer exists (deleted or renamed since
/// it was cut) is not in place: it takes the ordinary path, which reports it
/// missing. A dangling symlink still exists, as the link itself.
pub fn is_directly_in(dir: &Path, source: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    source.symlink_metadata().is_ok()
        && source
            .parent()
            .is_some_and(|parent| canon(parent) == canon(dir))
}

/// Move `source` to a fresh path inside `dest_dir`. Falls back to
/// copy-then-remove when the source and destination live on different
/// filesystems and `std::fs::rename` returns `EXDEV`. Returns the final
/// destination path on success.
pub fn move_into(dest_dir: &Path, source: &Path) -> std::io::Result<PathBuf> {
    if is_descendant_or_same(dest_dir, source) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot move {} into itself", source.display()),
        ));
    }
    // Already there: a fresh name would rename it to "<name> copy" (#1174).
    if is_directly_in(dest_dir, source) {
        return Ok(source.to_path_buf());
    }
    let dest = unique_destination_in(dest_dir, source);
    if std::fs::rename(source, &dest).is_ok() {
        return Ok(dest);
    }
    copy_recursive(source, &dest)?;
    remove_recursive(source)?;
    Ok(dest)
}

/// Whether [`move_exact`] moved the entry in place on one filesystem or fell
/// back to a cross-device copy-and-remove (which assigns a fresh inode/mtime).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveKind {
    Renamed,
    Copied,
}

#[cfg(test)]
thread_local! {
    /// Force [`move_exact`] down its cross-device staged-copy path in tests (#984).
    pub(crate) static FORCE_CROSS_DEVICE_MOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Runs once between the copy of a cross-device move and the removal of
    /// its source, given the source.
    pub(crate) static AFTER_CROSS_DEVICE_COPY: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
}

/// Undo and redo must return to the recorded name. Only cross-device
/// moves can fall back to a copy, and only to an unoccupied destination.
pub(crate) fn move_exact(source: &Path, dest: &Path) -> std::io::Result<MoveKind> {
    // Case-only renames on insensitive volumes refer to the same item.
    if std::fs::symlink_metadata(dest).is_ok() {
        if let Some(dir) = dest.parent()
            && source.parent() == Some(dir)
            && dest
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| is_case_only_respelling(dir, source, name))
        {
            std::fs::rename(source, dest)?;
            return Ok(MoveKind::Renamed);
        }
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    #[cfg(test)]
    if FORCE_CROSS_DEVICE_MOVE.get() {
        return move_exact_cross_device(source, dest).map(|()| MoveKind::Copied);
    }
    match new_and_rename::rename_noreplace(source, dest) {
        Ok(()) => Ok(MoveKind::Renamed),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            move_exact_cross_device(source, dest).map(|()| MoveKind::Copied)
        }
        Err(e) => Err(e),
    }
}

/// Reserve a unique hidden sibling path beside `path` for staged cross-device
/// publication or source removal.
fn unique_stage_path(path: &Path, tag: &str) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".croft-{tag}-{pid}-{seq}"));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate temporary staging path",
    ))
}

/// Stage a cross-device move into a unique sibling beside `dest`, park `source`
/// aside beside `source`, publish `dest` atomically with `rename_noreplace` so
/// a concurrently created `dest` can never be overwritten, and clean up every
/// temporary path on failure so retries never collide with leftover files.
///
/// The parked source is deleted only while it still matches the copy and no
/// program has any of it open for writing. One saved to during the copy goes
/// back to its place and the move fails.
pub(crate) fn move_exact_cross_device(source: &Path, dest: &Path) -> std::io::Result<()> {
    let source_meta = std::fs::symlink_metadata(source)?;
    let source_is_dir = source_meta.file_type().is_dir();
    let dest_stage = unique_stage_path(dest, "move-dst")?;
    if let Err(err) = copy_recursive_exclusive(source, &dest_stage) {
        let _ = remove_recursive(&dest_stage);
        return Err(err);
    }
    #[cfg(test)]
    if let Some(hook) = AFTER_CROSS_DEVICE_COPY.take() {
        hook(source);
    }
    // Move `source` aside before publishing `dest` so a read-only source parent
    // fails cleanly before `dest` ever appears.
    let src_stage = match unique_stage_path(source, "move-src") {
        Ok(p) => p,
        Err(err) => {
            let _ = remove_recursive(&dest_stage);
            return Err(err);
        }
    };
    if let Err(err) = new_and_rename::rename_noreplace(source, &src_stage) {
        let _ = remove_recursive(&dest_stage);
        return Err(err);
    }
    // Nothing can open the parked source by its old path any more, so once
    // it matches the copy with no writer left, it stays that way.
    let published = match settled_copy(&src_stage, &dest_stage) {
        Ok(true) => new_and_rename::rename_noreplace(&dest_stage, dest),
        Ok(false) => Err(std::io::Error::other(format!(
            "{} is being changed by another program",
            source.display()
        ))),
        Err(err) => Err(err),
    };
    if let Err(err) = published {
        let _ = remove_recursive(&dest_stage);
        if new_and_rename::rename_noreplace(&src_stage, source).is_err() {
            return Err(std::io::Error::other(format!(
                "{err}; the original is in {}",
                src_stage.display()
            )));
        }
        return Err(err);
    }
    // Single-entry `remove_file` is atomic: if removing the parked non-directory
    // source fails, `src_stage` is still intact, so roll back `dest` and restore
    // `source` cleanly for retries. For directories, `dest` is already complete
    // and `source` has been vacated; leave the completed move in place rather
    // than stranding retries behind an occupied `dest` or deleting the intact copy.
    if let Err(err) = remove_recursive(&src_stage)
        && !source_is_dir
    {
        let _ = remove_recursive(dest);
        let _ = new_and_rename::rename_noreplace(&src_stage, source);
        return Err(err);
    }
    Ok(())
}

/// Whether `copy` holds exactly what `original` does, with no program left
/// that could still write to `original`.
fn settled_copy(original: &Path, copy: &Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let kind = std::fs::symlink_metadata(original)?.file_type();
    if kind != std::fs::symlink_metadata(copy)?.file_type() {
        return Ok(false);
    }
    if kind.is_dir() {
        let names = |dir: &Path| -> std::io::Result<BTreeSet<_>> {
            std::fs::read_dir(dir)?
                .map(|entry| Ok(entry?.file_name()))
                .collect()
        };
        let inside = names(original)?;
        if inside != names(copy)? {
            return Ok(false);
        }
        for name in inside {
            if !settled_copy(&original.join(&name), &copy.join(&name))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if kind.is_symlink() {
        return Ok(std::fs::read_link(original)? == std::fs::read_link(copy)?);
    }
    let mut a = std::fs::File::open(original)?;
    // Asked before reading: with no writer left, what is read is final.
    if open_for_writing(&a) {
        return Ok(false);
    }
    let b = std::fs::File::open(copy)?;
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut b = std::io::BufReader::new(b);
    let (mut from_a, mut from_b) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
    loop {
        let n = a.read(&mut from_a)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut from_b[..n])?;
        if from_a[..n] != from_b[..n] {
            return Ok(false);
        }
    }
}

/// Whether any program has `file` open for writing. Linux grants a read lease
/// only when none has. False where that can't be asked.
fn open_for_writing(file: &std::fs::File) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd as _;
        let fd = file.as_raw_fd();
        // A program opening the file during the lease has the kernel signal
        // croft: by default with SIGIO, which would end it. SIGURG is ignored.
        const F_SETSIG: libc::c_int = 10;
        if unsafe { libc::fcntl(fd, F_SETSIG, libc::SIGURG) } != 0 {
            return false;
        }
        if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) } == 0 {
            unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_UNLCK) };
            return false;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = file;
        false
    }
}

/// Recursively copy `source` to `dest`. `dest` must not already exist.
pub fn copy_into(dest_dir: &Path, source: &Path) -> std::io::Result<PathBuf> {
    if is_descendant_or_same(dest_dir, source) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot copy {} into itself", source.display()),
        ));
    }
    let dest = unique_destination_in(dest_dir, source);
    copy_recursive(source, &dest)?;
    Ok(dest)
}

pub(super) fn copy_recursive(source: &Path, dest: &Path) -> std::io::Result<()> {
    copy_recursive_exclusive(source, dest)
}

/// Recursively copy `source` to `dest`, creating every regular file with
/// `create_new(true)` so an existing destination can never be truncated.
fn copy_recursive_exclusive(source: &Path, dest: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(source)?;
    let ft = meta.file_type();
    if ft.is_dir() {
        std::fs::create_dir(dest)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let from = entry.path();
            let to = dest.join(entry.file_name());
            copy_recursive_exclusive(&from, &to)?;
        }
        Ok(())
    } else if ft.is_symlink() {
        let link_target = std::fs::read_link(source)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&link_target, dest)?;
        }
        #[cfg(not(unix))]
        {
            let _ = link_target;
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "symlink copy not supported on this platform",
            ));
        }
        Ok(())
    } else if !ft.is_file() {
        // Opening a named pipe waits for its other end, and reading one can
        // go on forever.
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "{} is not a regular file and can't be copied",
                source.display()
            ),
        ))
    } else {
        let mut reader = std::fs::File::open(source)?;
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)?;
        if let Err(err) = std::io::copy(&mut reader, &mut writer) {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            return Err(err);
        }
        let _ = std::fs::set_permissions(dest, meta.permissions());
        Ok(())
    }
}

pub(super) fn remove_recursive(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

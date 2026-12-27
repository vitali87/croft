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
pub enum MoveKind {
    Renamed,
    Copied,
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Force [`move_exact`] down its cross-device staged-copy path in tests (#984).
    pub static FORCE_CROSS_DEVICE_MOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Act as a system that can't say who has a file open.
    pub static WRITERS_UNKNOWN: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Act as a system whose Trash copies files from another filesystem.
    pub static TRASH_COPIES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Make the next move to the Trash fail, after running this on what was
    /// to go there.
    pub static TRASH_FAILS: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
    /// Make the next deletion of a parked source fail, after running this on it.
    pub static RETIRE_FAILS: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
    /// Runs once between the copy of a cross-device move and the removal of
    /// its source, given the source.
    pub static AFTER_CROSS_DEVICE_COPY: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
}

/// Undo and redo must return to the recorded name. Only cross-device
/// moves can fall back to a copy, and only to an unoccupied destination.
pub fn move_exact(source: &Path, dest: &Path) -> std::io::Result<MoveKind> {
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
    #[cfg(any(test, feature = "test-hooks"))]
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

/// Reserve a unique hidden sibling path beside `path` for staging what is
/// published there.
fn unique_stage_path(path: &Path) -> std::io::Result<PathBuf> {
    let pid = std::process::id();
    unique_sibling(path, |seq| format!(".croft-move-dst-{pid}-{seq}").into())
}

/// Reserve a unique sibling path to park the source `path` at. It carries the
/// source's name in plain sight: were croft to end before it is retired, this
/// is where the user finds the original.
fn unique_parked_path(path: &Path) -> std::io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    unique_sibling(path, |seq| {
        let mut parked = name.to_owned();
        parked.push(format!(".croft-moving-{seq}"));
        parked
    })
}

fn unique_sibling(
    path: &Path,
    name: impl Fn(u64) -> std::ffi::OsString,
) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(name(seq));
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
/// back to its place and the move fails. Where the system can't say who has a
/// file open (macOS, some network filesystems), and for a folder, which no
/// system says who is working in, the source goes to the Trash instead, so a
/// save made through a handle opened earlier is still there; on
/// Android, whose Trash may be on yet another filesystem, the move fails.
pub fn move_exact_cross_device(source: &Path, dest: &Path) -> std::io::Result<()> {
    let dest_stage = unique_stage_path(dest)?;
    if let Err(err) = copy_recursive_exclusive(source, &dest_stage) {
        let _ = remove_recursive(&dest_stage);
        return Err(err);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(hook) = AFTER_CROSS_DEVICE_COPY.take() {
        hook(source);
    }
    // Move `source` aside before publishing `dest` so a read-only source parent
    // fails cleanly before `dest` ever appears.
    let src_stage = match unique_parked_path(source) {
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
    let mut source_files = SourceFiles::default();
    let published = match settled_copy(&src_stage, &dest_stage, &mut source_files) {
        Ok(true) if source_files.maybe_open && !trash_keeps_open_files() => {
            Err(std::io::Error::other(format!(
                "croft can't tell whether another program has {} open; copy it, then delete the original",
                source.display()
            )))
        }
        Ok(true) => new_and_rename::rename_noreplace(&dest_stage, dest),
        Ok(false) => Err(std::io::Error::other(format!(
            "{} is being changed by another program",
            source.display()
        ))),
        Err(err) => Err(err),
    };
    if let Err(err) = published {
        let _ = remove_recursive(&dest_stage);
        return Err(unpark(&src_stage, source, err));
    }
    if source_files.maybe_open {
        // Under its own name again, so that is what the Trash shows.
        let trashed = new_and_rename::rename_noreplace(&src_stage, source)
            .map_err(|e| std::io::Error::other(format!("{e}; {}", src_stage.display())))
            .and_then(|()| trash_source(source));
        return match trashed {
            Err(err) if std::fs::symlink_metadata(source).is_ok() => Err(withdraw_copy(dest, err)),
            other => other,
        };
    }
    remove_parked(&src_stage).map_err(|err| unpark(&src_stage, source, withdraw_copy(dest, err)))
}

/// Take back the copy published at `dest`, as its original could not be retired
/// with `err`. By now others can have changed or replaced what is there, and
/// could again after any check, so it is never deleted: it goes to the Trash,
/// or stays where Trash would lose what a program still writes.
fn withdraw_copy(dest: &Path, err: std::io::Error) -> std::io::Error {
    if trash_keeps_open_files() && trash_source(dest).is_ok() {
        return err;
    }
    std::io::Error::other(format!("{err}; the copy is in {}", dest.display()))
}

/// Give the parked source its name back after `err`. With the name taken, the
/// error says where the original is.
fn unpark(parked: &Path, source: &Path, err: std::io::Error) -> std::io::Error {
    if new_and_rename::rename_noreplace(parked, source).is_ok() {
        return err;
    }
    std::io::Error::other(format!("{err}; the original is in {}", parked.display()))
}

/// Delete the parked source once nothing needs it any more.
fn remove_parked(parked: &Path) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(hook) = RETIRE_FAILS.take() {
        hook(parked);
        return Err(std::io::Error::other("can't delete it (in a test)"));
    }
    std::fs::remove_file(parked)
}

/// Whether a file moved to the Trash stays the one a program has open. Croft's
/// own Trash on Android copies what comes from another filesystem.
fn trash_keeps_open_files() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if TRASH_COPIES.get() {
        return false;
    }
    !cfg!(target_os = "android")
}

/// Put the source of a finished cross-device move in the Trash.
fn trash_source(source: &Path) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        if let Some(hook) = TRASH_FAILS.take() {
            hook(source);
            return Err(std::io::Error::other("no Trash (in a test)"));
        }
        let dir = std::env::temp_dir().join(format!("croft-test-trash-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::rename(source, unique_destination_in(&dir, source))
    }
    // Renamed there or refused: the `trash` crate copies what is on another
    // filesystem, and would then delete a save it didn't see.
    #[cfg(all(
        not(any(test, feature = "test-hooks")),
        unix,
        not(any(target_os = "macos", target_os = "ios"))
    ))]
    {
        super::freedesktop_trash::trash_by_rename(source).map(drop)
    }
    #[cfg(all(
        not(any(test, feature = "test-hooks")),
        any(not(unix), target_os = "macos", target_os = "ios")
    ))]
    {
        super::move_to_trash(source).map(drop)
    }
}

/// What [`settled_copy`] learned about the files it read.
#[derive(Default)]
struct SourceFiles {
    /// Files read. While one no program had open for writing is held here, the
    /// kernel makes a program that would open it wait.
    held: Vec<std::fs::File>,
    /// Whether a program may have one open, for all the system says, or one
    /// more file than can be held, or may be adding to a folder: one working
    /// in it needs no name to, and no system tells.
    maybe_open: bool,
}

/// Whether `copy` holds exactly what `original` does, with no program known
/// that could still write to `original`.
fn settled_copy(original: &Path, copy: &Path, files: &mut SourceFiles) -> std::io::Result<bool> {
    /// Files kept open at once, well under any limit on them.
    const MAX_HELD: usize = 256;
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
        files.maybe_open = true;
        for name in inside {
            if !settled_copy(&original.join(&name), &copy.join(&name), files)? {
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
    match open_for_writing(&a) {
        Some(true) => return Ok(false),
        Some(false) => {}
        None => files.maybe_open = true,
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
            if files.held.len() < MAX_HELD {
                files.held.push(a);
            } else {
                // Let go, it can be opened again by way of its folder.
                files.maybe_open = true;
            }
            return Ok(true);
        }
        b.read_exact(&mut from_b[..n])?;
        if from_a[..n] != from_b[..n] {
            return Ok(false);
        }
    }
}

/// Whether any program has `file` open for writing, or `None` where that can't
/// be told. Linux grants a read lease only when none has, and then makes one
/// that opens it wait until `file` is closed.
fn open_for_writing(file: &std::fs::File) -> Option<bool> {
    #[cfg(any(test, feature = "test-hooks"))]
    if WRITERS_UNKNOWN.get() {
        return None;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd as _;
        let fd = file.as_raw_fd();
        // A program opening the file during the lease has the kernel signal
        // croft: by default with SIGIO, which would end it. SIGURG is ignored.
        const F_SETSIG: libc::c_int = 10;
        if unsafe { libc::fcntl(fd, F_SETSIG, libc::SIGURG) } != 0 {
            return None;
        }
        // A child being started, by croft too, shares what its parent has open
        // until it runs its program, and lets go of it then.
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) } == 0 {
                return Some(false);
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                return None;
            }
            if std::time::Instant::now() >= until {
                return Some(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = file;
        None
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
        // Croft's alone until all is in it, then as open as the source is.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new().mode(0o700).create(dest)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(dest)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let from = entry.path();
            let to = dest.join(entry.file_name());
            copy_recursive_exclusive(&from, &to)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // The owner's rights stay whole, so that the copy can be moved and
            // cleaned up, and so does what the folder it is in passes on.
            let passed_on = std::fs::metadata(dest)?.permissions().mode() & 0o7000;
            let mode = meta.permissions().mode() & 0o777 | 0o700 | passed_on;
            let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(mode));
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
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        // No one else's to open before it has the source's permissions.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut writer = opts.open(dest)?;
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

//! Replacing a file only while it still holds what croft last saw there (#983, #990).
//!
//! Checking a file and then writing it leaves a gap another program can save
//! into, and an advisory lock only stops programs that take one. Here the new
//! contents are staged in a sibling file and the two are swapped in one step,
//! so whatever was at the path at that instant is in croft's hands afterwards,
//! where it can be checked and, if it is someone else's save, put back.
//! Where no such step exists the file is refused untouched, never written
//! some less careful way: the caller decides what to do about it.
//!
//! Every step goes through a descriptor of the file's folder, opened without
//! following a link anywhere on the way, so swapping a folder for a link
//! meanwhile can't send the write somewhere else.
//!
//! A program with the replaced file still open can write to it afterwards.
//! Linux says whether there is one. Where nothing does (macOS, some network
//! filesystems), the replaced file itself is set aside in croft's state
//! folder instead of deleted, so such a write lands in a file that can still
//! be found. It stays there until nothing can have it open any more.
//!
//! What is about to be swapped is noted in the state folder first and struck
//! off afterwards, so [`recover`] can finish the job of a croft that ended in
//! between, and no version is left under a name nobody knows.

use std::path::{Path, PathBuf};

/// The `(device, inode)` pair that names a file whatever its path.
pub type FileId = (u64, u64);

/// What became of a [`replace_if`].
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file held what was expected and is now the one with this identity,
    /// holding the new contents. When the old version was opened by another
    /// program meanwhile and couldn't be deleted, it is in the file named here.
    Replaced {
        id: FileId,
        stranded: Option<PathBuf>,
    },
    /// Someone else changed the file, and it holds their version. When a
    /// version of theirs could be neither put back nor kept, it was left in
    /// the file named here.
    Changed { stranded: Option<PathBuf> },
    /// The file can't be swapped safely, for the reason given. Untouched.
    Refused(&'static str),
}

/// Replace the regular file at `target` with `bytes`, provided `expected`
/// accepts its identity and contents at the moment of the
/// swap.
///
/// `target` must already be canonical: a symlink anywhere in it is refused
/// rather than followed. `keep` is handed any version by someone else that a
/// still newer one supersedes, and says whether it stored it; croft deletes a
/// version only when it is one it wrote, the one `expected` accepted, or one
/// `keep` stored. An error means the file was left as it was.
#[cfg(unix)]
pub fn replace_if(
    target: &Path,
    bytes: &[u8],
    expected: impl Fn(FileId, &[u8]) -> bool,
    keep: impl Fn(&[u8]) -> bool,
) -> std::io::Result<Outcome> {
    unix::replace_if(target, bytes, &expected, &keep)
}

/// Read the regular file at the canonical path `target`, following no link
/// anywhere in it. `None` when there is no such file any more.
pub fn read(target: &Path) -> std::io::Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    return unix::read(target);
    // Nothing here can write it back, so there is no reason to read it.
    #[cfg(not(unix))]
    {
        let _ = target;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// What [`recover`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Files whose last save is back, at the path or with `keep`.
    pub back: Vec<PathBuf>,
    /// Files whose displaced version another program still has open, each with
    /// where that version is.
    pub waiting: Vec<(PathBuf, PathBuf)>,
}

/// Settle what a croft that ended in the middle of [`replace_if`] left behind:
/// put a file back at its empty path, and a version croft displaced but had
/// not accepted back on top, or hand it to `keep` when a newer one is there.
/// One that can't be settled yet is left for the next call.
pub fn recover(keep: impl Fn(&Path, &[u8]) -> bool) -> Recovered {
    #[cfg(unix)]
    return unix::recover(&keep);
    #[cfg(not(unix))]
    {
        let _ = keep;
        Recovered::default()
    }
}

/// Nothing here can swap two files in one step.
#[cfg(not(unix))]
pub fn replace_if(
    _target: &Path,
    _bytes: &[u8],
    _expected: impl Fn(FileId, &[u8]) -> bool,
    _keep: impl Fn(&[u8]) -> bool,
) -> std::io::Result<Outcome> {
    Ok(Outcome::Refused("this system can't swap two files"))
}

#[cfg(unix)]
mod unix {
    use super::{FileId, Outcome, Recovered};
    use std::ffi::{CStr, CString, OsStr};
    use std::io::{Error, ErrorKind, Read as _, Result, Write as _};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::{Component, Path, PathBuf};

    /// Swaps attempted while another program keeps saving the same file.
    const MAX_SWAPS: usize = 8;

    fn c_name(name: &OsStr) -> Result<CString> {
        CString::new(name.as_bytes()).map_err(|e| Error::new(ErrorKind::InvalidInput, e))
    }

    fn check(rc: libc::c_int) -> Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::last_os_error())
        }
    }

    /// Names the contents of a file.
    fn digest(bytes: &[u8]) -> String {
        use sha2::Digest as _;
        sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn changed() -> Outcome {
        Outcome::Changed { stranded: None }
    }

    /// What is at a path: enough to tell one version of a file from another,
    /// including two files with the same text.
    struct Version {
        id: FileId,
        bytes: Vec<u8>,
        writers: Writers,
    }

    impl Version {
        fn in_use(&self) -> bool {
            matches!(self.writers, Writers::Some)
        }

        fn same(&self, other: &Self) -> bool {
            self.id == other.id && self.bytes == other.bytes && self.in_use() == other.in_use()
        }
    }

    /// Whether a program has a file open for writing, so that the bytes read
    /// from it may not be its last.
    enum Writers {
        /// None. While the file is held here, the kernel makes one that would
        /// open it wait.
        None(Option<std::fs::File>),
        Some,
        /// The system or the filesystem doesn't say.
        Unknown,
    }

    /// An open folder, and the names in it.
    struct Folder {
        fd: OwnedFd,
        /// Where the folder is, for messages.
        path: PathBuf,
    }

    impl Folder {
        /// Open the absolute `path` one component at a time, following no link.
        fn open(path: &Path) -> Result<Self> {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let access = libc::O_PATH;
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let access = libc::O_RDONLY;
            let flags = access | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let open = |at: libc::c_int, name: &CStr| {
                let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
                if fd < 0 {
                    return Err(Error::last_os_error());
                }
                Ok(unsafe { OwnedFd::from_raw_fd(fd) })
            };
            let mut fd = None;
            for part in path.components() {
                fd = Some(match (part, &fd) {
                    (Component::RootDir, None) => open(libc::AT_FDCWD, c"/")?,
                    (Component::Normal(name), Some(at)) => {
                        let at: &OwnedFd = at;
                        open(at.as_raw_fd(), &c_name(name)?)?
                    }
                    _ => return Err(ErrorKind::InvalidInput.into()),
                });
            }
            Ok(Self {
                fd: fd.ok_or(ErrorKind::InvalidInput)?,
                path: path.to_path_buf(),
            })
        }

        /// Write `bytes` to a new file in this folder that carries the mode,
        /// group and extended attributes of `like`. `None` when one of them
        /// can't be carried over or the folder takes no new file.
        fn stage(
            &self,
            like: &std::fs::File,
            meta: &std::fs::Metadata,
            bytes: &[u8],
        ) -> Result<Option<CString>> {
            #[cfg(any(test, feature = "test-hooks"))]
            super::test_hooks::before_stage();
            let name = c_name(OsStr::new(&format!(
                ".croft-save-{}",
                crate::paths::random_hex_nonce()
            )))?;
            let flags =
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let mode: libc::c_uint = 0o600;
            let fd = unsafe { libc::openat(self.fd.as_raw_fd(), name.as_ptr(), flags, mode) };
            if fd < 0 {
                let e = Error::last_os_error();
                return match e.kind() {
                    ErrorKind::PermissionDenied => Ok(None),
                    _ => Err(e),
                };
            }
            let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
            let carried = file.write_all(bytes).and_then(|()| {
                // Private until its group and access list are in place: the
                // mode alone could let in someone the original keeps out.
                let grouped = file.metadata()?.gid() == meta.gid()
                    || unsafe { libc::fchown(fd, libc::uid_t::MAX, meta.gid()) } == 0;
                if !grouped || !copy_attributes(like, &file) {
                    return Ok(false);
                }
                file.set_permissions(meta.permissions())?;
                Ok(true)
            });
            match carried {
                Ok(true) => Ok(Some(name)),
                Ok(false) => {
                    self.remove(&name);
                    Ok(None)
                }
                Err(e) => {
                    self.remove(&name);
                    Err(e)
                }
            }
        }

        /// Open the regular file `name`, or `None` when it is missing or is
        /// something else.
        fn file(&self, name: &CStr) -> Result<Option<(std::fs::File, std::fs::Metadata)>> {
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            let fd = unsafe { libc::openat(self.fd.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                let e = Error::last_os_error();
                return match e.raw_os_error() {
                    Some(libc::ENOENT | libc::ELOOP | libc::ENXIO) => Ok(None),
                    _ => Err(e),
                };
            }
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            Ok(meta.is_file().then_some((file, meta)))
        }

        /// The version at `name`, or `None` when it can't be told.
        fn version(&self, name: &CStr) -> Option<Version> {
            let mut version = self.held_version(name)?;
            if let Writers::None(held) = &mut version.writers {
                *held = None;
            }
            Some(version)
        }

        /// [`Self::version`], with programs that would open the file for
        /// writing made to wait until it is dropped.
        fn held_version(&self, name: &CStr) -> Option<Version> {
            let (mut file, meta) = self.file(name).ok()??;
            // Asked before reading: with no writer left, what is read is final.
            let known = writers(&file);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).ok()?;
            Some(Version {
                id: (meta.dev(), meta.ino()),
                bytes,
                writers: match known {
                    Some(true) => Writers::Some,
                    Some(false) => Writers::None(Some(file)),
                    None => Writers::Unknown,
                },
            })
        }

        fn swap(&self, a: &CStr, b: &CStr) -> Result<()> {
            #[cfg(any(test, feature = "test-hooks"))]
            super::test_hooks::before_swap(&self.path.join(OsStr::from_bytes(b.to_bytes())))?;
            let fd = self.fd.as_raw_fd();
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                let flags = libc::RENAME_EXCHANGE as libc::c_uint;
                check(unsafe {
                    libc::syscall(libc::SYS_renameat2, fd, a.as_ptr(), fd, b.as_ptr(), flags)
                } as libc::c_int)
            }
            #[cfg(target_os = "macos")]
            {
                check(unsafe {
                    libc::renameatx_np(fd, a.as_ptr(), fd, b.as_ptr(), libc::RENAME_SWAP)
                })
            }
            #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
            {
                let _ = (fd, a, b);
                Err(Error::from_raw_os_error(libc::ENOSYS))
            }
        }

        /// Give the file `from` the second name `to`, which must be free.
        fn link(&self, from: &CStr, to: &CStr) -> Result<()> {
            let fd = self.fd.as_raw_fd();
            check(unsafe { libc::linkat(fd, from.as_ptr(), fd, to.as_ptr(), 0) })
        }

        fn rename(&self, from: &CStr, to: &CStr) -> Result<()> {
            let fd = self.fd.as_raw_fd();
            check(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
        }

        fn remove(&self, name: &CStr) {
            unsafe { libc::unlinkat(self.fd.as_raw_fd(), name.as_ptr(), 0) };
        }

        /// Delete `name`, which holds `version`, unless a program could still
        /// write to it and lose that. Says whether the name is gone.
        fn discard(&self, name: &CStr, version: &Version, parked: &mut Vec<Parked>) -> bool {
            match &version.writers {
                // Still none: one that has begun to open it breaks the lease.
                Writers::None(Some(file)) if lease_holds(file) => {}
                Writers::None(_) | Writers::Some => return false,
                Writers::Unknown => {
                    if !parked.iter().any(|p| p.id == version.id) {
                        let Some(new) = Parked::link(self, name, version) else {
                            return false;
                        };
                        parked.push(new);
                    }
                }
            }
            self.remove(name);
            true
        }

        /// Undo a swap that put `placed` at `name` and left `displaced`, a
        /// newer save, at `stage`. If going back displaces anything but what
        /// was just put there, yet another save landed meanwhile and belongs
        /// on top instead, so swap again until nothing new turns up.
        fn put_back(
            &self,
            stage: &CStr,
            name: &CStr,
            placed: Version,
            mut displaced: Option<Version>,
        ) -> PutBack {
            let mut placed = Some(placed);
            let mut first = true;
            for _ in 1..MAX_SWAPS {
                // Let go of it, so a program waiting to write to it does.
                if let Some(Version {
                    writers: Writers::None(held),
                    ..
                }) = &mut displaced
                {
                    *held = None;
                }
                if self.swap(stage, name).is_err() {
                    return PutBack::Not;
                }
                let returned = self.version(stage);
                if let (Some(a), Some(b)) = (&returned, &placed)
                    && a.same(b)
                {
                    return match returned {
                        Some(v) if first => PutBack::First(v),
                        _ => PutBack::Newer,
                    };
                }
                placed = displaced;
                displaced = returned;
                first = false;
            }
            PutBack::Newer
        }

        /// The outcome when `name` holds a version of someone else's that is
        /// not at its own path any more: `keep` it, or leave it and say where.
        fn superseded(
            &self,
            name: &CStr,
            keep: &dyn Fn(&[u8]) -> bool,
            parked: &mut Vec<Parked>,
        ) -> Outcome {
            if self
                .held_version(name)
                .is_some_and(|v| !v.in_use() && keep(&v.bytes) && self.discard(name, &v, parked))
            {
                return changed();
            }
            self.stranded(name)
        }

        fn stranded(&self, name: &CStr) -> Outcome {
            Outcome::Changed {
                stranded: Some(self.path.join(OsStr::from_bytes(name.to_bytes()))),
            }
        }
    }

    /// What is left at the staging name after [`Folder::put_back`].
    enum PutBack {
        /// The version the undone swap had placed.
        First(Version),
        /// A save that a newer one took the path from.
        Newer,
        /// The swap failed, so either may be at the path.
        Not,
    }

    /// How many times [`writers`] asks, 5 ms apart: far longer than a process
    /// takes to start its program, and too short to notice when a file really
    /// is open elsewhere.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const STARTING_PROCESS_WAITS: u32 = 20;

    /// Whether any program has `file` open for writing, or `None` where that
    /// can't be told. Linux grants a read lease only when none has, and then
    /// makes one that opens it wait until `file` is closed.
    ///
    /// A process that is just starting briefly holds copies of every file its
    /// parent had open, until it runs its own program. croft starts git and
    /// language servers all the time, so a file it saved a moment ago can look
    /// open for writing. Ask again for a short while before believing it.
    fn writers(file: &std::fs::File) -> Option<bool> {
        #[cfg(any(test, feature = "test-hooks"))]
        if super::test_hooks::WRITERS_UNKNOWN.get() {
            return None;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let fd = file.as_raw_fd();
            // A program opening the file during the lease has the kernel signal
            // croft: by default with SIGIO, which would end it. SIGURG is ignored.
            const F_SETSIG: libc::c_int = 10;
            if unsafe { libc::fcntl(fd, F_SETSIG, libc::SIGURG) } != 0 {
                return None;
            }
            for wait in (0..STARTING_PROCESS_WAITS).rev() {
                if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) } == 0 {
                    return Some(false);
                }
                if Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                    return None;
                }
                if wait > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            Some(true)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = file;
            None
        }
    }

    /// Whether the lease [`writers`] took on `file` is still whole.
    fn lease_holds(file: &std::fs::File) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLEASE) == libc::F_RDLCK }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = file;
            false
        }
    }

    /// Make `dir` in croft's state folder, if it isn't there. Another croft can
    /// make it at the same moment: the second look then finds it.
    fn private_dir(dir: &Path) -> Option<()> {
        std::fs::create_dir_all(dir.parent()?).ok()?;
        let ensure = || crate::paths::ensure_private_dir(dir);
        ensure().or_else(|_| ensure()).ok()
    }

    /// A second name, in croft's state folder, for a file a program may still
    /// have open. It keeps the file itself, not a copy, so whatever is
    /// written to it later is there.
    struct Parked {
        id: FileId,
        path: PathBuf,
    }

    impl Parked {
        /// How long a parked file nobody wrote to is kept at the least.
        const KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

        fn dir() -> PathBuf {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                super::test_hooks::park_dir()
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            crate::paths::state_dir().join("replaced")
        }

        /// The file beside a parked one that says where it came from.
        fn origin(path: &Path) -> PathBuf {
            path.with_extension("path")
        }

        /// Park the file `name` of `folder`. `None` when the state folder is
        /// on another filesystem or takes no link.
        fn link(folder: &Folder, name: &CStr, version: &Version) -> Option<Self> {
            let id = version.id;
            let dir = Self::dir();
            private_dir(&dir)?;
            static PRUNE: std::sync::Once = std::sync::Once::new();
            PRUNE.call_once(|| Self::prune(&dir, std::time::SystemTime::now()));
            let path = dir.join(crate::paths::random_hex_nonce());
            let from = folder.path.join(OsStr::from_bytes(name.to_bytes()));
            let boot = boot().unwrap_or_default();
            let noted = format!("{boot}\n{}\n", digest(&version.bytes));
            let origin = [noted.as_bytes(), from.as_os_str().as_bytes()].concat();
            std::fs::write(Self::origin(&path), origin).ok()?;
            let parked = Self { id, path };
            let to = c_name(parked.path.as_os_str()).ok()?;
            let at = folder.fd.as_raw_fd();
            let linked =
                unsafe { libc::linkat(at, name.as_ptr(), libc::AT_FDCWD, to.as_ptr(), 0) == 0 };
            let same = linked
                && std::fs::symlink_metadata(&parked.path).is_ok_and(|m| (m.dev(), m.ino()) == id);
            if !same {
                parked.forget();
                return None;
            }
            Some(parked)
        }

        /// Remove it again: the file has a name elsewhere.
        fn forget(self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(Self::origin(&self.path));
        }

        /// Delete the files parked long enough ago, except those written to
        /// since, which hold the only copy of someone's save, and those a
        /// program could still write to: they stay until that is ruled out.
        pub(super) fn prune(dir: &Path, now: std::time::SystemTime) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let origin = entry.path();
                if origin.extension() != Some(OsStr::new("path")) {
                    continue;
                }
                let path = origin.with_extension("");
                let Ok(since) = std::fs::symlink_metadata(&origin).and_then(|m| m.modified())
                else {
                    continue;
                };
                let old = now.duration_since(since).is_ok_and(|age| age > Self::KEEP);
                if !old {
                    continue;
                }
                let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
                let opened = std::fs::File::options()
                    .read(true)
                    .custom_flags(flags)
                    .open(&path);
                let (Ok(mut file), Ok(origin)) = (opened, std::fs::read(&origin)) else {
                    continue;
                };
                // Ruled out before the file is read, so that no write can come
                // between that and its removal.
                if !never_written_again(&file, &origin) {
                    continue;
                }
                // Its contents, not its time: some filesystems only count
                // seconds, and a save can be over within the one it was parked.
                let mut bytes = Vec::new();
                let parked = origin.split(|b| *b == b'\n').nth(1);
                if file.read_to_end(&mut bytes).is_ok() && parked == Some(digest(&bytes).as_bytes())
                {
                    Self { id: (0, 0), path }.forget();
                }
            }
        }
    }

    /// A note in croft's state folder that a swap is under way. It is locked
    /// for as long, so a note that can be locked is one whose croft has ended.
    struct Underway {
        _locked: std::fs::File,
        note: PathBuf,
    }

    /// What such a note says.
    struct Noted {
        /// The file croft staged, and what it held.
        ours: FileId,
        new: String,
        /// The version croft accepted: what it held, and which file it was.
        /// Notes from before the latter was written down lack it.
        was: String,
        was_id: Option<FileId>,
        stage: CString,
        target: PathBuf,
    }

    /// How far [`Noted::settle`] got.
    enum Settled {
        Done,
        /// Only croft's own text is left to clean up.
        Later,
        /// Someone's version is still at this path, and in use.
        Waiting(PathBuf),
    }

    impl Underway {
        fn dir() -> PathBuf {
            let mut dir = Parked::dir().into_os_string();
            dir.push("-underway");
            dir.into()
        }

        /// `None` when the state folder takes no note.
        fn note(target: &Path, stage: &CStr, ours: &Version, was: &Was) -> Option<Self> {
            let dir = Self::dir();
            private_dir(&dir)?;
            let note = dir.join(crate::paths::random_hex_nonce());
            let mut file = std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(&note)
                .ok()?;
            let ((dev, ino), new) = (ours.id, digest(&ours.bytes));
            let stage = stage.to_str().ok()?;
            let (held, (was_dev, was_ino)) = (&was.held, was.id);
            let says = format!("{dev} {ino} {new} {held} {stage} {was_dev} {was_ino}\n");
            // Locked while still empty: with anything in it, it has an owner.
            let noted = file.lock().and_then(|()| {
                file.write_all(&[says.as_bytes(), target.as_os_str().as_bytes(), b"\n"].concat())
            });
            if noted.is_err() {
                let _ = std::fs::remove_file(&note);
                return None;
            }
            Some(Self {
                _locked: file,
                note,
            })
        }

        fn finish(self) {
            let _ = std::fs::remove_file(&self.note);
        }
    }

    impl Noted {
        fn parse(note: &[u8]) -> Option<Self> {
            let end = note.iter().position(|b| *b == b'\n')?;
            let mut says = std::str::from_utf8(&note[..end]).ok()?.split(' ');
            let mut next = || says.next();
            Some(Self {
                ours: (next()?.parse().ok()?, next()?.parse().ok()?),
                new: next()?.to_string(),
                was: next()?.to_string(),
                stage: CString::new(next()?).ok()?,
                was_id: match (next(), next()) {
                    (Some(dev), Some(ino)) => Some((dev.parse().ok()?, ino.parse().ok()?)),
                    _ => None,
                },
                target: OsStr::from_bytes(note[end + 1..].strip_suffix(b"\n")?).into(),
            })
        }

        /// Whether `v` is the file croft staged, as croft left it.
        fn is_ours(&self, v: &Version) -> bool {
            v.id == self.ours && digest(&v.bytes) == self.new
        }

        /// Whether `v` is the version croft had accepted for replacement.
        fn is_accepted(&self, v: &Version) -> bool {
            digest(&v.bytes) == self.was && self.was_id.is_none_or(|id| id == v.id)
        }

        /// Finish or undo the replacement; an error when neither can be told
        /// to be right. `rescued` is set when someone's version is back.
        fn settle(
            &self,
            keep: &dyn Fn(&Path, &[u8]) -> bool,
            rescued: &mut bool,
        ) -> Result<Settled> {
            let (Some(parent), Some(leaf)) = (self.target.parent(), self.target.file_name()) else {
                return Ok(Settled::Done);
            };
            let folder = match Folder::open(parent) {
                Ok(folder) => folder,
                Err(e) => {
                    return match e.raw_os_error() {
                        Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR) => Ok(Settled::Done),
                        _ => Err(e),
                    };
                }
            };
            let target = c_name(leaf)?;
            for name in [&self.stage, &aside(&self.stage)?] {
                let settled = self.settle_name(&folder, name, &target, keep, rescued)?;
                if !matches!(settled, Settled::Done) {
                    return Ok(settled);
                }
            }
            Ok(Settled::Done)
        }

        /// [`Self::settle`] for what is left at `name`.
        fn settle_name(
            &self,
            folder: &Folder,
            name: &CStr,
            target: &CStr,
            keep: &dyn Fn(&Path, &[u8]) -> bool,
            rescued: &mut bool,
        ) -> Result<Settled> {
            if folder.file(name)?.is_none() {
                return Ok(Settled::Done);
            }
            let waiting = || Settled::Waiting(folder.path.join(OsStr::from_bytes(name.to_bytes())));
            let Some(left) = folder.held_version(name) else {
                return Ok(Settled::Later);
            };
            let mut parked = Vec::new();
            let now = folder.file(target)?;
            let now = now.map(|(_, meta)| (meta.dev(), meta.ino()));
            if left.id == self.ours && now == Some(self.ours) {
                // Two names for one file, and the other one stays.
                folder.remove(name);
                return Ok(Settled::Done);
            }
            if self.is_ours(&left) {
                return Ok(match folder.discard(name, &left, &mut parked) {
                    true => Settled::Done,
                    false => Settled::Later,
                });
            }
            if left.in_use() {
                return Ok(waiting());
            }
            if now.is_none() {
                folder.link(name, target)?;
                folder.remove(name);
                *rescued = true;
                return Ok(Settled::Done);
            }
            if self.is_accepted(&left) {
                return Ok(match folder.discard(name, &left, &mut parked) {
                    true => Settled::Done,
                    false => waiting(),
                });
            }
            // Someone's save, and croft's text at its path: trade places.
            if let Some(at) = folder.version(target).filter(|v| self.is_ours(v)) {
                if at.in_use() || folder.swap(name, target).is_err() {
                    return Ok(waiting());
                }
                let displaced = folder.held_version(name);
                if let Some(v) = &displaced
                    && self.is_ours(v)
                    && folder.discard(name, v, &mut parked)
                {
                    *rescued = true;
                    return Ok(Settled::Done);
                }
                // A newer save got there first, or is about to: that one
                // belongs on top.
                if !matches!(folder.put_back(name, target, left, displaced), PutBack::Not)
                    && !folder.version(target).is_none_or(|v| self.is_ours(&v))
                {
                    return Ok(self.keep_left(folder, name, keep, rescued));
                }
                return Ok(waiting());
            }
            drop(left);
            Ok(self.keep_left(folder, name, keep, rescued))
        }

        /// Hand the superseded save at `name` to `keep`.
        fn keep_left(
            &self,
            folder: &Folder,
            name: &CStr,
            keep: &dyn Fn(&Path, &[u8]) -> bool,
            rescued: &mut bool,
        ) -> Settled {
            let keep = |bytes: &[u8]| keep(&self.target, bytes);
            match folder.superseded(name, &keep, &mut Vec::new()) {
                Outcome::Changed {
                    stranded: Some(path),
                } => Settled::Waiting(path),
                _ => {
                    *rescued = true;
                    Settled::Done
                }
            }
        }
    }

    /// The name the old version goes by in [`move_aside`].
    fn aside(stage: &CStr) -> Result<CString> {
        c_name(OsStr::from_bytes(&[stage.to_bytes(), b"-old"].concat()))
    }

    pub(super) fn recover(keep: &dyn Fn(&Path, &[u8]) -> bool) -> Recovered {
        let mut found = Recovered::default();
        let notes = std::fs::read_dir(Underway::dir());
        for note in notes.into_iter().flatten().flatten() {
            let path = note.path();
            let Ok(mut file) = std::fs::File::open(&path) else {
                continue;
            };
            if file.try_lock().is_err() {
                continue;
            }
            let mut says = Vec::new();
            // An empty one may be a croft's that is about to lock it.
            let Some(noted) = file
                .read_to_end(&mut says)
                .ok()
                .and_then(|_| Noted::parse(&says))
            else {
                continue;
            };
            let mut rescued = false;
            match noted.settle(keep, &mut rescued) {
                Ok(Settled::Done) => {
                    let _ = std::fs::remove_file(&path);
                }
                Ok(Settled::Waiting(at)) => found.waiting.push((noted.target.clone(), at)),
                Ok(Settled::Later) | Err(_) => {}
            }
            if rescued {
                found.back.push(noted.target);
            }
        }
        found
    }

    pub(super) fn read(target: &Path) -> Result<Option<Vec<u8>>> {
        let (Some(parent), Some(leaf)) = (target.parent(), target.file_name()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let folder = match Folder::open(parent) {
            Ok(folder) => folder,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR) => Ok(None),
                    _ => Err(e),
                };
            }
        };
        let Some((mut file, _)) = folder.file(&c_name(leaf)?)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// Whether no program can still have the parked `file` open for writing.
    /// Its folder is croft's alone, so none can open it anew. Where the system
    /// can't say, an open file still can't outlive a restart of the computer,
    /// unless it is on a disk another computer has mounted too.
    fn never_written_again(file: &std::fs::File, origin: &[u8]) -> bool {
        match writers(file) {
            Some(open) => !open,
            None => {
                let parked = origin.split(|b| *b == b'\n').next().unwrap_or_default();
                !parked.is_empty()
                    && boot().is_some_and(|now| now.as_bytes() != parked)
                    && on_this_computer(file)
            }
        }
    }

    /// What names this run of the computer, from one start to the next.
    fn boot() -> Option<String> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(boot) = super::test_hooks::BOOT.get() {
            return Some(boot.to_string());
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        #[cfg(target_os = "macos")]
        let boot = {
            let mut text = [0u8; 64];
            let mut len = text.len();
            let read = unsafe {
                libc::sysctlbyname(
                    c"kern.bootsessionuuid".as_ptr(),
                    text.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if read != 0 {
                return None;
            }
            CStr::from_bytes_until_nul(&text)
                .ok()?
                .to_str()
                .ok()?
                .to_string()
        };
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        let boot = String::new();
        let boot = boot.trim();
        (!boot.is_empty()).then(|| boot.to_string())
    }

    /// Whether `file` is known to be on a disk only this computer writes to.
    fn on_this_computer(file: &std::fs::File) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if super::test_hooks::BOOT.get().is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        {
            let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
            unsafe {
                libc::fstatfs(file.as_raw_fd(), fs.as_mut_ptr()) == 0
                    && fs.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
            }
        }
        // Elsewhere a local disk answers `writers`.
        #[cfg(not(target_os = "macos"))]
        {
            let _ = file;
            false
        }
    }

    /// [`Parked::prune`] of `dir`, as if it were `now`.
    #[cfg(test)]
    pub(super) fn prune_parked(dir: &Path, now: std::time::SystemTime) {
        Parked::prune(dir, now);
    }

    /// Copy the extended attributes of `from` onto `to`. False when one can't
    /// be carried over.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn copy_attributes(from: &std::fs::File, to: &std::fs::File) -> bool {
        let from = PathBuf::from(format!("/proc/self/fd/{}", from.as_raw_fd()));
        crate::prefs::copy_xattrs(to.as_raw_fd(), &from)
    }

    /// Copy the extended attributes and access control list of `from` onto
    /// `to`. macOS puts attributes on most files it handles, so refusing all
    /// of those would refuse nearly everything.
    #[cfg(target_os = "macos")]
    fn copy_attributes(from: &std::fs::File, to: &std::fs::File) -> bool {
        let what = libc::COPYFILE_XATTR | libc::COPYFILE_ACL;
        let (from, to) = (from.as_raw_fd(), to.as_raw_fd());
        unsafe { libc::fcopyfile(from, to, std::ptr::null_mut(), what) == 0 }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    fn copy_attributes(_from: &std::fs::File, _to: &std::fs::File) -> bool {
        true
    }

    pub(super) fn replace_if(
        target: &Path,
        bytes: &[u8],
        expected: &dyn Fn(FileId, &[u8]) -> bool,
        keep: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Outcome> {
        let (Some(parent), Some(leaf)) = (target.parent(), target.file_name()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let folder = match Folder::open(parent) {
            Ok(folder) => folder,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR) => Ok(changed()),
                    _ => Err(e),
                };
            }
        };
        let name = c_name(leaf)?;
        let accepts =
            |v: Option<&Version>| v.is_some_and(|v| !v.in_use() && expected(v.id, &v.bytes));
        let Some((like, meta)) = folder.file(&name)? else {
            return Ok(changed());
        };
        // Turning away a file that has already changed needs no swap, so its
        // owner never sees croft's contents there, even for a moment.
        let now = folder.version(&name);
        if now.as_ref().is_some_and(Version::in_use) {
            return Ok(Outcome::Refused("another program has it open for writing"));
        }
        if !accepts(now.as_ref()) {
            return Ok(changed());
        }
        if meta.nlink() > 1 {
            return Ok(Outcome::Refused("it has other hard links"));
        }
        if meta.uid() != unsafe { libc::geteuid() } {
            return Ok(Outcome::Refused("it belongs to another user"));
        }
        // Swapping needs no leave to write the file, so it has to be asked for
        // here: whoever marked it read-only meant its contents to stay.
        if meta.mode() & 0o200 == 0 {
            return Ok(Outcome::Refused("it is read-only"));
        }
        // Where croft can't ask who has the file open, it must be able to keep
        // the file itself. Found out now, while refusing still costs nothing.
        let mut parked = match &now {
            Some(v) if matches!(v.writers, Writers::Unknown) => {
                let Some(parked) = Parked::link(&folder, &name, v) else {
                    return Ok(Outcome::Refused(
                        "croft can't tell here whether another program has it open",
                    ));
                };
                vec![parked]
            }
            _ => Vec::new(),
        };
        let Some(now) = now else {
            return Ok(changed());
        };
        let was = Was {
            id: now.id,
            held: digest(&now.bytes),
        };
        let terms = Terms {
            accepts: &accepts,
            keep,
            was,
        };
        let done = place(&folder, &name, (&like, &meta), bytes, &terms, &mut parked);
        // Back at its own path, the file needs no second name.
        let at_path = folder.file(&name).ok().flatten();
        let at_path = at_path.map(|(_, m)| (m.dev(), m.ino()));
        for parked in parked {
            if at_path == Some(parked.id) {
                parked.forget();
            }
        }
        done
    }

    /// What decides the fate of the version found at the path.
    struct Terms<'a> {
        accepts: &'a dyn Fn(Option<&Version>) -> bool,
        keep: &'a dyn Fn(&[u8]) -> bool,
        /// The version accepted when last looked at.
        was: Was,
    }

    struct Was {
        id: FileId,
        held: String,
    }

    /// Stage `bytes` beside `name` and put them there, if `terms` still accept
    /// what they replace.
    fn place(
        folder: &Folder,
        name: &CStr,
        (like, meta): (&std::fs::File, &std::fs::Metadata),
        bytes: &[u8],
        terms: &Terms,
        parked: &mut Vec<Parked>,
    ) -> Result<Outcome> {
        let Some(stage) = folder.stage(like, meta, bytes)? else {
            return Ok(Outcome::Refused(
                "its folder or attributes rule out a safe swap",
            ));
        };
        let Some(ours) = folder.version(&stage) else {
            folder.remove(&stage);
            return Ok(changed());
        };
        let target = folder.path.join(OsStr::from_bytes(name.to_bytes()));
        let Some(underway) = Underway::note(&target, &stage, &ours, &terms.was) else {
            folder.remove(&stage);
            return Ok(Outcome::Refused(
                "croft's state folder can't take a note of it",
            ));
        };
        let done = swap_in(folder, name, &stage, ours, terms, parked);
        underway.finish();
        done
    }

    /// Swap `stage`, holding `ours`, with `name`, and back if `terms` don't
    /// accept what that displaced.
    fn swap_in(
        folder: &Folder,
        name: &CStr,
        stage: &CStr,
        ours: Version,
        terms: &Terms,
        parked: &mut Vec<Parked>,
    ) -> Result<Outcome> {
        if let Err(e) = folder.swap(stage, name) {
            return match e.raw_os_error() {
                Some(libc::ENOSYS | libc::EINVAL | libc::ENOTSUP) => {
                    move_aside(folder, name, stage, ours.id, terms, parked)
                }
                Some(libc::ENOENT) => {
                    folder.remove(stage);
                    Ok(changed())
                }
                _ => {
                    folder.remove(stage);
                    Err(e)
                }
            };
        }
        let displaced = folder.held_version(stage);
        if (terms.accepts)(displaced.as_ref())
            && let Some(old) = &displaced
            && folder.discard(stage, old, parked)
        {
            return Ok(Outcome::Replaced {
                id: ours.id,
                stranded: None,
            });
        }
        // Someone saved in the gap, or is about to: their version goes back.
        match folder.put_back(stage, name, ours, displaced) {
            // Croft's version may still be the one at the path, so theirs
            // stays in plain sight rather than only in `keep`.
            PutBack::Not => return Ok(folder.stranded(stage)),
            PutBack::First(ours) => {
                if folder
                    .held_version(stage)
                    .is_some_and(|v| v.same(&ours) && folder.discard(stage, &v, parked))
                {
                    return Ok(changed());
                }
            }
            PutBack::Newer => {}
        }
        Ok(folder.superseded(stage, terms.keep, parked))
    }

    /// The same replacement on a filesystem without the swap (NFS, many FUSE
    /// ones): `name` is moved aside, checked there, and whichever version
    /// belongs at the path is linked in, which fails rather than replace a
    /// file created meanwhile. For that moment the path is empty.
    fn move_aside(
        folder: &Folder,
        name: &CStr,
        stage: &CStr,
        ours: FileId,
        terms: &Terms,
        parked: &mut Vec<Parked>,
    ) -> Result<Outcome> {
        let aside = aside(stage)?;
        // Trying a link first: once the file is aside, there must be a way back.
        if folder.link(stage, &aside).is_err() {
            folder.remove(stage);
            return Ok(Outcome::Refused("this filesystem can't swap two files"));
        }
        folder.remove(&aside);
        if let Err(e) = folder.rename(name, &aside) {
            folder.remove(stage);
            return match e.raw_os_error() {
                Some(libc::ENOENT) => Ok(changed()),
                _ => Err(e),
            };
        }
        #[cfg(any(test, feature = "test-hooks"))]
        super::test_hooks::path_is_empty(&folder.path.join(OsStr::from_bytes(name.to_bytes())));
        let old = folder.held_version(&aside);
        let accepted = (terms.accepts)(old.as_ref());
        let linked = folder.link(if accepted { stage } else { &aside }, name);
        folder.remove(stage);
        // Croft's text is at the path, or a file saved there meanwhile, which
        // is the newest and stays. The old version goes, if nobody has it open.
        let drop_old = |parked: &mut Vec<Parked>| match &old {
            Some(old) if folder.discard(&aside, old, parked) => None,
            _ => Some(folder.path.join(OsStr::from_bytes(aside.to_bytes()))),
        };
        match linked {
            Ok(()) if accepted => Ok(Outcome::Replaced {
                id: ours,
                stranded: drop_old(parked),
            }),
            Ok(()) => {
                folder.remove(&aside);
                Ok(changed())
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if accepted {
                    return Ok(Outcome::Changed {
                        stranded: drop_old(parked),
                    });
                }
                drop(old);
                Ok(folder.superseded(&aside, terms.keep, parked))
            }
            Err(e) => match folder.link(&aside, name) {
                Ok(()) => {
                    folder.remove(&aside);
                    Err(e)
                }
                Err(_) => Ok(folder.stranded(&aside)),
            },
        }
    }
}

/// Lets a test act as the other program: run right before each swap, with the
/// path about to be replaced.
#[cfg(all(any(test, feature = "test-hooks"), unix))]
pub mod test_hooks {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&Path) -> std::io::Result<()>>;
    type Once = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static BEFORE_SWAP: RefCell<Option<Hook>> = const { RefCell::new(None) };
        /// Runs once while a file is moved aside and nothing is at its path.
        pub(super) static WHILE_EMPTY: RefCell<Option<Once>> =
            const { RefCell::new(None) };
    }

    thread_local! {
        /// Runs once right before the new contents are staged.
        pub static BEFORE_STAGE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        /// Act as a system that can't say who has a file open.
        pub static WRITERS_UNKNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Names this run of the computer, on a disk of its own.
        pub static BOOT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
        /// Where files are parked, instead of this process's own folder.
        pub static PARK_DIR: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn before_stage() {
        if let Some(hook) = BEFORE_STAGE.take() {
            hook();
        }
    }

    pub(super) fn park_dir() -> std::path::PathBuf {
        PARK_DIR.with_borrow(Clone::clone).unwrap_or_else(|| {
            std::env::temp_dir().join(format!("croft-replaced-{}", std::process::id()))
        })
    }

    /// Run `body` with `hook` called before every swap. An error from the hook
    /// fails that swap.
    pub fn with_before_swap<T>(
        hook: impl FnMut(&Path) -> std::io::Result<()> + 'static,
        body: impl FnOnce() -> T,
    ) -> T {
        BEFORE_SWAP.set(Some(Box::new(hook)));
        let out = body();
        BEFORE_SWAP.set(None);
        out
    }

    pub(super) fn path_is_empty(target: &Path) {
        if let Some(hook) = WHILE_EMPTY.take() {
            hook(target);
        }
    }

    pub(super) fn before_swap(target: &Path) -> std::io::Result<()> {
        BEFORE_SWAP.with_borrow_mut(|hook| hook.as_mut().map_or(Ok(()), |hook| hook(target)))
    }
}

#[cfg(all(
    test,
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().canonicalize().unwrap().join("f.txt");
        std::fs::write(&file, "old").unwrap();
        (dir, file)
    }

    fn names(dir: &tempfile::TempDir) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Replace "old" with "new", saving each of `saves` (in place, or through a
    /// rename) just before the swap of the same number. Returns the outcome
    /// and the versions handed to `keep`, which stores them if `can_keep`.
    fn race(file: &Path, saves: &[(&'static str, bool)], can_keep: bool) -> (Outcome, Vec<String>) {
        let mut saves = std::collections::VecDeque::from(saves.to_vec());
        let kept = RefCell::new(Vec::new());
        let outcome = test_hooks::with_before_swap(
            move |target| {
                match saves.pop_front() {
                    Some((text, true)) => {
                        let other = target.with_file_name("other");
                        std::fs::write(&other, text)?;
                        std::fs::rename(&other, target)?;
                    }
                    Some((text, false)) if !text.is_empty() => std::fs::write(target, text)?,
                    _ => {}
                }
                Ok(())
            },
            || {
                replace_if(
                    file,
                    b"new",
                    |_, now| now == b"old",
                    |bytes| {
                        kept.borrow_mut()
                            .push(String::from_utf8(bytes.to_vec()).unwrap());
                        can_keep
                    },
                )
            },
        )
        .unwrap();
        (outcome, kept.into_inner())
    }

    const CHANGED: Outcome = Outcome::Changed { stranded: None };

    /// That `file` was replaced, is the one the outcome names, and left nothing.
    #[track_caller]
    fn assert_replaced(outcome: Outcome, file: &Path) {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(file).unwrap();
        let id = (meta.dev(), meta.ino());
        assert_eq!(outcome, Outcome::Replaced { id, stranded: None });
    }

    /// A save landing after the last check, in place or by rename, survives.
    #[test]
    fn a_save_between_the_check_and_the_swap_is_put_back() {
        for by_rename in [false, true] {
            let (dir, file) = setup();
            let (outcome, kept) = race(&file, &[("theirs", by_rename)], true);
            assert_eq!(outcome, CHANGED);
            assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
            assert!(kept.is_empty(), "nothing of theirs was superseded");
            assert_eq!(names(&dir), ["f.txt"]);
        }
        let (dir, file) = setup();
        assert_replaced(race(&file, &[], true).0, &file);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(names(&dir), ["f.txt"]);
    }

    /// Of two saves in a row the newer ends up at the path, and the older is
    /// kept, or left beside it when it can't be.
    #[test]
    fn a_second_save_during_the_put_back_stays_on_top() {
        let saves = [("first", true), ("second", true)];
        let (dir, file) = setup();
        let (outcome, kept) = race(&file, &saves, true);
        assert_eq!(outcome, CHANGED);
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(kept, ["first"]);
        assert_eq!(names(&dir), ["f.txt"]);

        let (_dir, file) = setup();
        let Outcome::Changed {
            stranded: Some(left),
        } = race(&file, &saves, false).0
        else {
            panic!("a version that could not be kept must be reported");
        };
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(std::fs::read(left).unwrap(), b"first");
    }

    /// Files that can't be swapped are refused with their contents and links
    /// as they were, and a different file with the same text is not theirs.
    #[test]
    fn unsafe_and_foreign_files_are_left_alone() {
        let (dir, file) = setup();
        let link = dir.path().join("link");
        std::fs::hard_link(&file, &link).unwrap();
        let outcome = race(&file, &[], true).0;
        assert_eq!(outcome, Outcome::Refused("it has other hard links"));
        assert_eq!(std::fs::read(&link).unwrap(), b"old");
        std::fs::remove_file(&link).unwrap();

        let id = {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::metadata(&file).unwrap();
            (meta.dev(), meta.ino())
        };
        std::fs::write(dir.path().join("twin"), "old").unwrap();
        std::fs::rename(dir.path().join("twin"), &file).unwrap();
        let outcome = replace_if(&file, b"new", |now, _| now == id, |_| true).unwrap();
        assert_eq!(outcome, CHANGED);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);
    }

    /// A process that is only starting holds croft's own handles for a moment.
    /// That is no other program's save, so the swap waits for it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_handle_held_for_a_moment_by_a_starting_process_does_not_refuse_the_swap() {
        let (_dir, file) = setup();
        let held = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        let released = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(held);
        });
        let outcome = race(&file, &[], true).0;
        released.join().unwrap();
        assert!(matches!(outcome, Outcome::Replaced { .. }), "{outcome:?}");
    }

    /// A program holding the file open may still save through that handle after
    /// the swap, so it is refused before one, and put back when it opened the
    /// file in between: its later write lands in the file at the path.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_file_open_elsewhere_for_writing_keeps_its_place() {
        use std::io::Write as _;
        use std::rc::Rc;

        let open = |file: &Path| std::fs::OpenOptions::new().append(true).open(file).unwrap();
        let (dir, file) = setup();
        let writer = open(&file);
        let outcome = race(&file, &[], true).0;
        assert_eq!(
            outcome,
            Outcome::Refused("another program has it open for writing")
        );
        drop(writer);

        let writer = Rc::new(RefCell::new(None));
        let opened = Rc::clone(&writer);
        let outcome = test_hooks::with_before_swap(
            move |target| {
                opened.borrow_mut().get_or_insert_with(|| open(target));
                Ok(())
            },
            || replace_if(&file, b"new", |_, now| now == b"old", |_| true).unwrap(),
        );
        assert_eq!(outcome, CHANGED);
        let mut writer = writer.borrow_mut().take().unwrap();
        writer.write_all(b" and more").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"old and more");
        assert_eq!(names(&dir), ["f.txt"]);
    }

    /// Where nothing says who has a file open, the replaced file itself is set
    /// aside, so a save through a handle opened before is still there. It goes
    /// after a week, once the computer has restarted, unless it was written to.
    #[test]
    fn a_replaced_file_is_parked_where_writers_cant_be_told() {
        use std::io::Write as _;
        test_hooks::WRITERS_UNKNOWN.set(true);
        test_hooks::BOOT.set(Some("first"));
        let (dir, file) = setup();
        let park = tempfile::tempdir().unwrap();
        test_hooks::PARK_DIR.set(Some(park.path().join("replaced")));
        let parked = || -> Vec<PathBuf> {
            let found = std::fs::read_dir(park.path().join("replaced")).unwrap();
            let mut found: Vec<_> = found.map(|e| e.unwrap().path()).collect();
            found.sort();
            found
        };
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        assert_replaced(race(&file, &[], true).0, &file);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(names(&dir), ["f.txt"]);
        let found = parked();
        assert_eq!(std::fs::read(&found[0]).unwrap(), b"old");
        let noted = std::fs::read_to_string(&found[1]).unwrap();
        assert!(noted.starts_with("first\n") && noted.ends_with(file.to_str().unwrap()));

        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(8 * 86_400);
        // Not written to yet, but a program could still have it open.
        unix::prune_parked(&park.path().join("replaced"), later);
        writer.write_all(b" and more").unwrap();
        assert_eq!(std::fs::read(&found[0]).unwrap(), b"old and more");
        test_hooks::BOOT.set(Some("second"));
        unix::prune_parked(&park.path().join("replaced"), later);
        assert_eq!(std::fs::read(&found[0]).unwrap(), b"old and more");
        // Not even when its time says otherwise, as one counted in seconds can.
        let since = std::fs::metadata(&found[1]).unwrap().modified().unwrap();
        writer.set_modified(since).unwrap();
        unix::prune_parked(&park.path().join("replaced"), later);
        assert_eq!(std::fs::read(&found[0]).unwrap(), b"old and more");
        writer.set_len(3).unwrap();
        unix::prune_parked(&park.path().join("replaced"), std::time::SystemTime::now());
        assert_eq!(parked().len(), 2, "too young");
        unix::prune_parked(&park.path().join("replaced"), later);
        assert!(parked().is_empty());

        // Put back at its own path, it keeps no second name, but croft's text,
        // which was there for a moment, does; and with nowhere to park it, it
        // is not replaced at all.
        std::fs::write(&file, "old").unwrap();
        assert_eq!(race(&file, &[("theirs", false)], true).0, CHANGED);
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert_eq!(parked().len(), 2);
        assert_eq!(std::fs::read(&parked()[0]).unwrap(), b"new");
        std::fs::write(&file, "old").unwrap();
        std::fs::write(park.path().join("file"), "").unwrap();
        test_hooks::PARK_DIR.set(Some(park.path().join("file")));
        assert!(matches!(race(&file, &[], true).0, Outcome::Refused(_)));
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);
        test_hooks::PARK_DIR.set(None);
        test_hooks::WRITERS_UNKNOWN.set(false);
        test_hooks::BOOT.set(None);
    }

    /// Where the system does say who has a file open, a parked one goes only
    /// once nobody has, restarted or not.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_parked_file_stays_while_a_program_has_it_open() {
        use std::io::Write as _;
        let (dir, file) = setup();
        let folder = file.parent().unwrap();
        let origin = folder.join("f.path");
        let old = "cba06b5736faf67e54b07b561eae94395e774c517a7d910a54369e1263ccfbd4";
        std::fs::write(&origin, format!("first\n{old}\n/somewhere/f.txt")).unwrap();
        std::fs::rename(&file, folder.join("f")).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(8 * 86_400);
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(folder.join("f"))
            .unwrap();
        unix::prune_parked(folder, later);
        writer.write_all(b" and more").unwrap();
        assert_eq!(std::fs::read(folder.join("f")).unwrap(), b"old and more");
        writer.set_len(3).unwrap();
        drop(writer);
        // Another test's child process can hold a copy of it for a moment.
        for _ in 0..100 {
            unix::prune_parked(folder, later);
            if names(&dir).is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("still there: {:?}", names(&dir));
    }

    /// Without the swap call the file is moved aside and linked back in: an
    /// unchanged one is replaced, a changed one returns, and a file saved
    /// while the path is empty stays.
    #[test]
    fn a_filesystem_without_the_swap_is_replaced_by_way_of_a_link() {
        let run = |file: &Path, save: Option<&'static str>, meanwhile: Option<&'static str>| {
            test_hooks::WHILE_EMPTY.set(meanwhile.map(|text| {
                Box::new(move |target: &Path| std::fs::write(target, text).unwrap()) as Box<_>
            }));
            test_hooks::with_before_swap(
                move |target| {
                    if let Some(text) = save {
                        std::fs::write(target, text)?;
                    }
                    Err(std::io::Error::from_raw_os_error(libc::EINVAL))
                },
                || replace_if(file, b"new", |_, now| now == b"old", |_| false).unwrap(),
            )
        };
        let (dir, file) = setup();
        assert_replaced(run(&file, None, None), &file);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(names(&dir), ["f.txt"]);

        for (save, meanwhile) in [(Some("theirs"), None), (None, Some("theirs"))] {
            let (dir, file) = setup();
            assert_eq!(run(&file, save, meanwhile), CHANGED);
            assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
            assert_eq!(names(&dir), ["f.txt"]);
        }

        let (_dir, file) = setup();
        let Outcome::Changed {
            stranded: Some(left),
        } = run(&file, Some("first"), Some("second"))
        else {
            panic!("a version that could not be kept must be reported");
        };
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(std::fs::read(left).unwrap(), b"first");
    }

    /// A file marked read-only is not changed by way of its folder, and what is
    /// staged for one stays private until it has all of the original's limits.
    #[test]
    fn a_read_only_file_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, file) = setup();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        let outcome = race(&file, &[], true).0;
        assert_eq!(outcome, Outcome::Refused("it is read-only"));
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);
    }

    /// A croft that ends in the middle of a replacement, at any point, leaves
    /// nothing the next one can't put right: the path is never left empty, a
    /// save made meanwhile is back on top or kept, and no sibling remains.
    #[test]
    fn a_replacement_cut_short_is_settled_by_the_next_croft() {
        let state = tempfile::tempdir().unwrap();
        test_hooks::PARK_DIR.set(Some(state.path().join("replaced")));
        let cut = |file: &Path, swaps: bool, save: Option<&'static str>, at: &'static str| {
            let mut save = save;
            let mut swapped = 0;
            let hook = move |target: &Path| {
                swapped += 1;
                if swapped == 2 {
                    panic!("cut short");
                }
                if let Some(text) = save.take() {
                    std::fs::write(target, text)?;
                }
                if at == "staged" {
                    panic!("cut short");
                }
                if swaps {
                    return Ok(());
                }
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            };
            if at == "empty" {
                test_hooks::WHILE_EMPTY.set(Some(Box::new(|_| panic!("cut short"))));
            }
            let file = file.to_path_buf();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                test_hooks::with_before_swap(hook, || {
                    let accept = |_, now: &[u8]| {
                        if at == "displaced"
                            && file.parent().unwrap().read_dir().unwrap().count() == 2
                        {
                            panic!("cut short");
                        }
                        now == b"old"
                    };
                    replace_if(&file, b"new", accept, |_| true)
                })
            }))
            .unwrap_err();
        };
        // Another test's child process can hold a note's lock for a moment.
        let recovered = || {
            let mut kept = RefCell::new(Vec::new());
            let mut found = Vec::new();
            for _ in 0..100 {
                let now = recover(|_, bytes| {
                    kept.borrow_mut()
                        .push(String::from_utf8_lossy(bytes).into_owned());
                    true
                });
                assert_eq!(now.waiting, []);
                found.extend(now.back);
                let left = std::fs::read_dir(state.path().join("replaced-underway"));
                if left.unwrap().next().is_none() {
                    return (found, std::mem::take(kept.get_mut()));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("never settled");
        };
        let none: Vec<String> = Vec::new();

        // Before the swap: the file was never touched.
        let (dir, file) = setup();
        cut(&file, true, None, "staged");
        assert_eq!(names(&dir).len(), 2);
        assert_eq!(recovered(), (vec![], none.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);

        // Swapped, and the old version not looked at yet.
        let (dir, file) = setup();
        cut(&file, true, None, "displaced");
        assert_eq!(recovered(), (vec![], none.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(names(&dir), ["f.txt"]);

        // Swapped, with someone's save displaced: it goes back on top...
        let (dir, file) = setup();
        cut(&file, true, Some("theirs"), "");
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(recovered(), (vec![file.clone()], none.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert_eq!(names(&dir), ["f.txt"]);

        // ...or is kept, when a newer one is there by now.
        let (dir, file) = setup();
        cut(&file, true, Some("theirs"), "");
        std::fs::write(&file, "newer").unwrap();
        assert_eq!(
            recovered(),
            (vec![file.clone()], vec!["theirs".to_string()])
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"newer");
        assert_eq!(names(&dir), ["f.txt"]);

        // Moved aside, with nothing at the path.
        let (dir, file) = setup();
        cut(&file, false, None, "empty");
        assert!(!file.exists());
        assert_eq!(recovered(), (vec![file.clone()], none.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);

        // Someone saves once more while croft puts their earlier save back:
        // the later one stays on top.
        let (dir, file) = setup();
        cut(&file, true, Some("theirs"), "");
        let mut saves = vec!["later"];
        let save = move |target: &Path| match saves.pop() {
            Some(text) => std::fs::write(target, text),
            None => Ok(()),
        };
        assert_eq!(
            test_hooks::with_before_swap(save, recovered),
            (vec![file.clone()], vec!["theirs".to_string()])
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"later");
        assert_eq!(names(&dir), ["f.txt"]);

        // The same text in another file is not what croft had accepted.
        let (dir, file) = setup();
        let resaved = dir.path().join("resaved");
        std::fs::write(&resaved, "old").unwrap();
        let mut once = Some(resaved.clone());
        let id = |p: &Path| {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(p).unwrap().ino()
        };
        let theirs = id(&resaved);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let hook = move |target: &Path| match once.take() {
                Some(resaved) => std::fs::rename(resaved, target),
                None => panic!("cut short"),
            };
            test_hooks::with_before_swap(hook, || {
                let first = std::cell::Cell::new(true);
                replace_if(&file, b"new", |_, _| first.replace(false), |_| true)
            })
        }))
        .unwrap_err();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(
            test_hooks::with_before_swap(|_| Ok(()), recovered),
            (vec![file.clone()], none)
        );
        assert_eq!(id(&file), theirs);
        assert_eq!(names(&dir), ["f.txt"]);
        test_hooks::PARK_DIR.set(None);
    }

    /// While a program has croft's text open, recovery leaves both files be;
    /// what that program then writes is not lost.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn recovery_waits_for_a_program_writing_to_either_file() {
        let state = tempfile::tempdir().unwrap();
        test_hooks::PARK_DIR.set(Some(state.path().join("replaced")));
        let (dir, file) = setup();
        let mut swapped = 0;
        let hook = move |target: &Path| {
            swapped += 1;
            assert!(swapped < 2, "cut short");
            std::fs::write(target, "theirs")
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            test_hooks::with_before_swap(hook, || {
                replace_if(&file, b"new", |_, now| now == b"old", |_| true)
            })
        }))
        .unwrap_err();
        let open = |p: &Path| std::fs::File::options().append(true).open(p).unwrap();
        let stage = names(&dir).into_iter().find(|n| n != "f.txt").unwrap();
        let stage = dir.path().join(stage);
        let kept = RefCell::new(Vec::new());
        // Another test's child process can hold the note's lock for a moment.
        let recover = || {
            for _ in 0..100 {
                let now = recover(|_, bytes| {
                    kept.borrow_mut().push(bytes.to_vec());
                    true
                });
                if now != Recovered::default() {
                    return now;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("never settled");
        };
        let waiting = Recovered {
            back: vec![],
            waiting: vec![(file.clone(), stage.clone())],
        };
        for path in [&stage, &file] {
            let writer = open(path);
            assert_eq!(recover(), waiting);
            drop(writer);
        }
        let mut writer = open(&file);
        assert_eq!(recover(), waiting);
        std::io::Write::write_all(&mut writer, b" and more").unwrap();
        drop(writer);
        assert_eq!(recover().back, std::slice::from_ref(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"new and more");
        assert_eq!(kept.into_inner(), [b"theirs"]);
        assert_eq!(names(&dir), ["f.txt"]);
        test_hooks::PARK_DIR.set(None);
    }

    /// A folder replaced by a link after croft looked never sends the write
    /// through that link, even to a file with the expected contents.
    #[test]
    fn a_folder_swapped_for_a_link_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (inside, outside, parked) = (root.join("in"), root.join("out"), root.join("parked"));
        for dir in [&inside, &outside] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("f.txt"), "old").unwrap();
        }
        let file = inside.join("f.txt");
        let redirect = {
            let (inside, outside, parked) = (inside.clone(), outside.clone(), parked.clone());
            move || {
                std::fs::rename(&inside, &parked).unwrap();
                std::os::unix::fs::symlink(&outside, &inside).unwrap();
            }
        };
        // During the swap: the folder croft opened is the one written.
        let mut once = Some(redirect.clone());
        let outcome = test_hooks::with_before_swap(
            move |_| {
                if let Some(redirect) = once.take() {
                    redirect();
                }
                Ok(())
            },
            || replace_if(&file, b"new", |_, now| now == b"old", |_| true).unwrap(),
        );
        assert_replaced(outcome, &parked.join("f.txt"));
        assert_eq!(std::fs::read(parked.join("f.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(outside.join("f.txt")).unwrap(), b"old");

        // Before the new contents are staged: they never reach the other folder.
        std::fs::remove_file(&inside).unwrap();
        std::fs::rename(&parked, &inside).unwrap();
        std::fs::write(&file, "old").unwrap();
        test_hooks::BEFORE_STAGE.set(Some(Box::new(redirect.clone())));
        let outcome = replace_if(&file, b"new", |_, now| now == b"old", |_| true).unwrap();
        assert_replaced(outcome, &parked.join("f.txt"));
        assert_eq!(std::fs::read(parked.join("f.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&parked).unwrap().count(), 1);
        assert_eq!(std::fs::read(outside.join("f.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);

        // Before it all: refused.
        let outcome = replace_if(&file, b"new", |_, now| now == b"old", |_| true).unwrap();
        assert_eq!(outcome, CHANGED);
        assert_eq!(std::fs::read(outside.join("f.txt")).unwrap(), b"old");
    }
}

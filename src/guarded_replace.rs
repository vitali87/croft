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

use std::path::{Path, PathBuf};

/// The `(device, inode)` pair that names a file whatever its path.
pub(crate) type FileId = (u64, u64);

/// What became of a [`replace_if`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The file held what was expected and now holds the new contents.
    Replaced,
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
pub(crate) fn replace_if(
    target: &Path,
    bytes: &[u8],
    expected: impl Fn(FileId, &[u8]) -> bool,
    keep: impl Fn(&[u8]) -> bool,
) -> std::io::Result<Outcome> {
    unix::replace_if(target, bytes, &expected, &keep)
}

/// Nothing here can swap two files in one step.
#[cfg(not(unix))]
pub(crate) fn replace_if(
    _target: &Path,
    _bytes: &[u8],
    _expected: impl Fn(FileId, &[u8]) -> bool,
    _keep: impl Fn(&[u8]) -> bool,
) -> std::io::Result<Outcome> {
    Ok(Outcome::Refused("this system can't swap two files"))
}

#[cfg(unix)]
mod unix {
    use super::{FileId, Outcome};
    use std::ffi::{CStr, CString, OsStr};
    use std::io::{Error, ErrorKind, Read as _, Result};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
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

    fn changed() -> Outcome {
        Outcome::Changed { stranded: None }
    }

    /// What is at a path: enough to tell one version of a file from another,
    /// including two files with the same text.
    #[derive(PartialEq, Eq)]
    struct Version {
        id: FileId,
        bytes: Vec<u8>,
        /// A program still has the file open for writing, so these bytes may
        /// not be its last. Only Linux can tell.
        in_use: bool,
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

        /// `name` in this very folder, for code that only takes paths. On
        /// Linux it reaches the folder through its descriptor. Elsewhere it
        /// is the plain path, and a file created in a folder put there
        /// meanwhile is not found by the steps that follow.
        fn path_to(&self, name: &OsStr) -> PathBuf {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                let through = PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()));
                if through.is_dir() {
                    return through.join(name);
                }
            }
            self.path.join(name)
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
            let (mut file, meta) = self.file(name).ok()??;
            // Asked before reading: with no writer left, what is read is final.
            let in_use = open_for_writing(&file);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).ok()?;
            Some(Version {
                id: (meta.dev(), meta.ino()),
                bytes,
                in_use,
            })
        }

        fn swap(&self, a: &CStr, b: &CStr) -> Result<()> {
            #[cfg(test)]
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

        /// The outcome when `name` holds a version of someone else's that is
        /// not at its own path any more: `keep` it, or leave it and say where.
        fn superseded(
            &self,
            name: &CStr,
            version: Option<&Version>,
            keep: &dyn Fn(&[u8]) -> bool,
        ) -> Outcome {
            if version.is_some_and(|v| !v.in_use && keep(&v.bytes)) {
                self.remove(name);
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

    /// Whether any program has `file` open for writing. Linux grants a read
    /// lease only when none has. False where that can't be asked.
    fn open_for_writing(file: &std::fs::File) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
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
            Error::last_os_error().raw_os_error() == Some(libc::EAGAIN)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = file;
            false
        }
    }

    #[cfg(not(target_os = "macos"))]
    use crate::prefs::copy_xattrs as copy_attributes;

    /// Copy the extended attributes and access control list of `from` onto the
    /// open file `to`. macOS puts attributes on most files it handles, so
    /// refusing all of those would refuse nearly everything.
    #[cfg(target_os = "macos")]
    fn copy_attributes(to: libc::c_int, from: &Path) -> bool {
        let Ok(from) = std::fs::File::open(from) else {
            return false;
        };
        let what = libc::COPYFILE_XATTR | libc::COPYFILE_ACL;
        unsafe { libc::fcopyfile(from.as_raw_fd(), to, std::ptr::null_mut(), what) == 0 }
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
            |v: Option<&Version>| v.is_some_and(|v| !v.in_use && expected(v.id, &v.bytes));
        let Some((_, meta)) = folder.file(&name)? else {
            return Ok(changed());
        };
        // Turning away a file that has already changed needs no swap, so its
        // owner never sees croft's contents there, even for a moment.
        let now = folder.version(&name);
        if now.as_ref().is_some_and(|v| v.in_use) {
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
        let staged =
            match crate::prefs::write_aside(&folder.path_to(leaf), &meta, bytes, copy_attributes) {
                Ok(staged) => staged,
                Err(crate::prefs::Aside::Failed(e)) => return Err(e),
                Err(crate::prefs::Aside::InPlace) => {
                    return Ok(Outcome::Refused(
                        "its folder or attributes rule out a safe swap",
                    ));
                }
            };
        let stage = c_name(staged.file_name().unwrap_or_default())?;
        let Some(ours) = folder.version(&stage) else {
            // Written into a folder that took this one's place.
            let _ = std::fs::remove_file(&staged);
            return Ok(changed());
        };
        if let Err(e) = folder.swap(&stage, &name) {
            return match e.raw_os_error() {
                Some(libc::ENOSYS | libc::EINVAL | libc::ENOTSUP) => {
                    move_aside(&folder, &name, &stage, &accepts, keep)
                }
                Some(libc::ENOENT) => {
                    folder.remove(&stage);
                    Ok(changed())
                }
                _ => {
                    folder.remove(&stage);
                    Err(e)
                }
            };
        }
        let mut displaced = folder.version(&stage);
        if accepts(displaced.as_ref()) {
            folder.remove(&stage);
            return Ok(Outcome::Replaced);
        }
        // Someone saved in the gap, or is about to. Put their version back; if
        // that displaces anything but what was just put there, a newer save
        // landed meanwhile and belongs on top instead, so swap again until
        // nothing new turns up.
        let mut placed = Some(ours);
        let mut placed_is_ours = true;
        for _ in 1..MAX_SWAPS {
            if folder.swap(&stage, &name).is_err() {
                // Croft's version may still be the one at the path, so theirs
                // stays in plain sight rather than only in `keep`.
                return Ok(folder.stranded(&stage));
            }
            let returned = folder.version(&stage);
            let settled = returned.is_some() && returned == placed;
            placed = displaced;
            displaced = returned;
            if settled {
                if placed_is_ours {
                    folder.remove(&stage);
                    return Ok(changed());
                }
                break;
            }
            placed_is_ours = false;
        }
        Ok(folder.superseded(&stage, displaced.as_ref(), keep))
    }

    /// The same replacement on a filesystem without the swap (NFS, many FUSE
    /// ones): `name` is moved aside, checked there, and whichever version
    /// belongs at the path is linked in, which fails rather than replace a
    /// file created meanwhile. For that moment the path is empty.
    fn move_aside(
        folder: &Folder,
        name: &CStr,
        stage: &CStr,
        accepts: &dyn Fn(Option<&Version>) -> bool,
        keep: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Outcome> {
        let aside = c_name(OsStr::from_bytes(&[stage.to_bytes(), b"-old"].concat()))?;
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
        #[cfg(test)]
        super::test_hooks::path_is_empty(&folder.path.join(OsStr::from_bytes(name.to_bytes())));
        let old = folder.version(&aside);
        let accepted = accepts(old.as_ref());
        let linked = folder.link(if accepted { stage } else { &aside }, name);
        folder.remove(stage);
        match linked {
            Ok(()) => {
                folder.remove(&aside);
                Ok(if accepted {
                    Outcome::Replaced
                } else {
                    changed()
                })
            }
            // A file saved there meanwhile is the newest, and stays.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if accepted {
                    folder.remove(&aside);
                    return Ok(changed());
                }
                Ok(folder.superseded(&aside, old.as_ref(), keep))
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
#[cfg(all(test, unix))]
pub(crate) mod test_hooks {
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

    /// Run `body` with `hook` called before every swap. An error from the hook
    /// fails that swap.
    pub(crate) fn with_before_swap<T>(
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
        assert_eq!(race(&file, &[], true).0, Outcome::Replaced);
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
        assert_eq!(run(&file, None, None), Outcome::Replaced);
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
        assert_eq!(outcome, Outcome::Replaced);
        assert_eq!(std::fs::read(parked.join("f.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(outside.join("f.txt")).unwrap(), b"old");

        // Before it: refused.
        let outcome = replace_if(&file, b"new", |_, now| now == b"old", |_| true).unwrap();
        assert_eq!(outcome, CHANGED);
        assert_eq!(std::fs::read(outside.join("f.txt")).unwrap(), b"old");
    }
}

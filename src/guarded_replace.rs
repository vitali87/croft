//! Replacing a file only while it still holds what croft last saw there (#983, #990).
//!
//! Checking a file and then writing it leaves a gap another program can save
//! into, and an advisory lock only stops programs that take one. Here the new
//! contents are staged in a sibling file and the two are swapped in one step,
//! so whatever was at the path at that instant is in croft's hands afterwards,
//! where it can be checked and, if it is someone else's save, put back.
//! Where the swap is impossible the file is refused untouched, never written
//! some less careful way: the caller decides what to do about it.

use std::path::{Path, PathBuf};

/// Swaps attempted while another program keeps saving the same file.
const MAX_SWAPS: usize = 8;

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

/// What is at a path: enough to tell one version of a file from another,
/// including two files with the same text.
#[derive(PartialEq, Eq)]
struct Version {
    id: Option<(u64, u64)>,
    bytes: Vec<u8>,
}

impl Version {
    /// `None` when there is nothing there, or nothing that is a regular file.
    fn at(path: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_file().then_some(())?;
        Some(Self {
            id: file_id(&meta),
            bytes: std::fs::read(path).ok()?,
        })
    }
}

/// The `(device, inode)` pair that names the file behind `meta`, where the
/// platform has one.
pub(crate) fn file_id(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Replace the regular file at `target` with `bytes`, provided `expected`
/// accepts its identity and contents at the moment of the swap.
///
/// `target` must already be canonical: a symlink there is refused rather than
/// followed. `keep` is handed any version by someone else that a still newer
/// one supersedes, and says whether it stored it; croft deletes a version only
/// when it is one it wrote, the one `expected` accepted, or one `keep` stored.
/// An error means the file was left as it was.
pub(crate) fn replace_if(
    target: &Path,
    bytes: &[u8],
    expected: impl Fn(Option<(u64, u64)>, &[u8]) -> bool,
    keep: impl Fn(&[u8]) -> bool,
) -> std::io::Result<Outcome> {
    let changed = || Outcome::Changed { stranded: None };
    let meta = match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(changed()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(changed()),
        Err(e) => return Err(e),
    };
    // Turning away a file that has already changed needs no swap, so its
    // owner never sees croft's contents there, even for a moment.
    if !Version::at(target).is_some_and(|now| expected(now.id, &now.bytes)) {
        return Ok(changed());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.nlink() > 1 {
            return Ok(Outcome::Refused("it has other hard links"));
        }
        if meta.uid() != unsafe { libc::geteuid() } {
            return Ok(Outcome::Refused("it belongs to another user"));
        }
    }
    let staged = match crate::prefs::write_aside(target, &meta, bytes) {
        Ok(staged) => staged,
        Err(crate::prefs::Aside::Failed(e)) => return Err(e),
        Err(crate::prefs::Aside::InPlace) => {
            return Ok(Outcome::Refused(
                "its folder or attributes rule out a safe swap",
            ));
        }
    };
    let Some(ours) = Version::at(&staged) else {
        let _ = std::fs::remove_file(&staged);
        return Err(std::io::Error::other("the staged copy disappeared"));
    };
    if let Err(e) = swap(&staged, target) {
        let _ = std::fs::remove_file(&staged);
        return match e.raw_os_error() {
            Some(libc::ENOENT) => Ok(changed()),
            #[cfg(unix)]
            Some(libc::ENOSYS | libc::EINVAL | libc::ENOTSUP) => {
                Ok(Outcome::Refused("this filesystem can't swap two files"))
            }
            _ if e.kind() == std::io::ErrorKind::Unsupported => {
                Ok(Outcome::Refused("this system can't swap two files"))
            }
            _ => Err(e),
        };
    }
    let mut displaced = Version::at(&staged);
    if displaced
        .as_ref()
        .is_some_and(|was| expected(was.id, &was.bytes))
    {
        let _ = std::fs::remove_file(&staged);
        return Ok(Outcome::Replaced);
    }
    // Someone saved in the gap. Put their version back; if that displaces
    // anything but what was just put there, a newer save landed meanwhile and
    // belongs on top instead, so swap again until nothing new turns up.
    let mut placed = Some(ours);
    let mut placed_is_ours = true;
    for _ in 1..MAX_SWAPS {
        if swap(&staged, target).is_err() {
            // Croft's version may still be the one at the path, so theirs
            // stays in plain sight rather than only in `keep`.
            return Ok(Outcome::Changed {
                stranded: Some(staged),
            });
        }
        let returned = Version::at(&staged);
        let settled = returned.is_some() && returned == placed;
        placed = displaced;
        displaced = returned;
        if settled {
            if placed_is_ours || displaced.as_ref().is_some_and(|v| keep(&v.bytes)) {
                let _ = std::fs::remove_file(&staged);
                return Ok(changed());
            }
            break;
        }
        placed_is_ours = false;
    }
    if displaced.as_ref().is_some_and(|v| keep(&v.bytes)) {
        let _ = std::fs::remove_file(&staged);
        return Ok(changed());
    }
    Ok(Outcome::Changed {
        stranded: Some(staged),
    })
}

/// Swap the files at `a` and `b` in one step.
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    test_hooks::before_swap(b)?;
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let c_path = |p: &Path| {
            std::ffi::CString::new(p.as_os_str().as_bytes())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
        };
        let (a, b) = (c_path(a)?, c_path(b)?);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                a.as_ptr(),
                libc::AT_FDCWD,
                b.as_ptr(),
                libc::RENAME_EXCHANGE as libc::c_uint,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    {
        let _ = (a, b);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Lets a test act as the other program: run right before each swap, with the
/// path about to be replaced.
#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&Path) -> std::io::Result<()>>;

    thread_local! {
        static BEFORE_SWAP: RefCell<Option<Hook>> = const { RefCell::new(None) };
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

        let outcome = test_hooks::with_before_swap(
            |_| Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
            || replace_if(&file, b"new", |_, _| true, |_| true).unwrap(),
        );
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");

        let id = file_id(&std::fs::symlink_metadata(&file).unwrap());
        std::fs::write(dir.path().join("twin"), "old").unwrap();
        std::fs::rename(dir.path().join("twin"), &file).unwrap();
        let outcome = replace_if(&file, b"new", |now, _| now == id, |_| true).unwrap();
        assert_eq!(outcome, CHANGED);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(names(&dir), ["f.txt"]);
    }
}

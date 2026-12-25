//! croft's own way into the freedesktop.org trash: on Android, where the `trash`
//! crate has none (#2062), and for an entry that must get there as it is, where
//! that crate may copy it instead (#984).

use super::new_and_rename::rename_noreplace;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "android")]
pub fn trash_one(path: &Path) -> io::Result<(PathBuf, PathBuf)> {
    trash_into(&trash_dir()?, path, move_entry)
}

/// Move `path` to a trash on its own filesystem, by a rename and never by a
/// copy, so that what a program still writes to it is there too. With no such
/// trash it fails, and `path` stays.
#[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
pub fn trash_by_rename(path: &Path) -> io::Result<(PathBuf, PathBuf)> {
    match trash_dir().and_then(|home| trash_into(&home, path, rename_noreplace)) {
        Err(_) => trash_into(&mounted_trash(path)?, path, rename_noreplace),
        trashed => trashed,
    }
}

/// The user's trash at the top of the filesystem `path` is on.
fn mounted_trash(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("path has no folder"))?
        .canonicalize()?;
    let on = fs::metadata(&dir)?.dev();
    let top = dir
        .ancestors()
        .take_while(|a| fs::metadata(a).is_ok_and(|m| m.dev() == on))
        .last()
        .unwrap_or(&dir);
    let uid = unsafe { libc::getuid() };
    let trash = top.join(format!(".Trash-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&trash) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = fs::symlink_metadata(&trash)?;
    if !meta.is_dir() || meta.uid() != uid {
        return Err(io::Error::other(format!(
            "{} is not the user's trash",
            trash.display()
        )));
    }
    Ok(trash)
}

/// Move `path` into the folder `trash` with `move_entry`, which must not
/// replace what is there.
fn trash_into(
    trash: &Path,
    path: &Path,
    move_entry: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<(PathBuf, PathBuf)> {
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;

    let base = path
        .file_name()
        .ok_or_else(|| io::Error::other("path has no file name"))?;
    let name = unique_name(&files, &info, base);

    // Spec: write the .trashinfo entry before moving the file so a reader
    // never sees a trashed file whose origin has not been recorded yet.
    let info_path = info.join(format!("{name}.trashinfo"));
    let origin = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut entry = fs::File::create_new(&info_path)?;
    write!(
        entry,
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode(origin.as_os_str().as_encoded_bytes()),
        deletion_date()
    )?;

    let dest = files.join(&name);
    if let Err(e) = move_entry(path, &dest) {
        // The move failed: drop the info record so we never leak a
        // .trashinfo pointing at a file that was never trashed.
        let _ = fs::remove_file(&info_path);
        return Err(e);
    }
    Ok((dest, info_path))
}

fn trash_dir() -> io::Result<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("Trash"));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".local/share/Trash"))
}

/// Pick a name unused in both `files/` and `info/`, suffixing `.1`, `.2`,
/// ... on collision so two same-named deletions never clobber each other.
fn unique_name(files: &Path, info: &Path, base: &OsStr) -> String {
    let base = base.to_string_lossy();
    let taken =
        |name: &str| files.join(name).exists() || info.join(format!("{name}.trashinfo")).exists();
    if !taken(&base) {
        return base.into_owned();
    }
    let mut n = 1u64;
    loop {
        let candidate = format!("{base}.{n}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Percent-encode per the spec (RFC 2396): keep unreserved bytes and the
/// `/` separators literal, escape everything else as `%XX`.
fn percent_encode(bytes: &[u8]) -> String {
    const UNRESERVED: &[u8] = b"-_.!~*'()";
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || UNRESERVED.contains(&b) || b == b'/' {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex(b >> 4));
            out.push(hex(b & 0x0f));
        }
    }
    out
}

fn hex(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}

/// Local-time `YYYY-MM-DDThh:mm:ss` via libc, already a croft dependency,
/// so no date crate is pulled in for one android-only field.
fn deletion_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Rename when possible; fall back to recursive copy+remove across a
/// filesystem boundary (EXDEV), e.g. trashing from /sdcard into $HOME.
#[cfg(target_os = "android")]
fn move_entry(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_recursive(src, dst)?;
            remove_recursive(src)
        }
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "android")]
fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::symlink_metadata(src)?.is_dir() {
        fs::create_dir_all(dst)?;
        for child in fs::read_dir(src)? {
            let child = child?;
            copy_recursive(&child.path(), &dst.join(child.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

#[cfg(target_os = "android")]
fn remove_recursive(src: &Path) -> io::Result<()> {
    if fs::symlink_metadata(src)?.is_dir() {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_trashed_as_it_is_or_not_at_all() {
        use std::os::unix::fs::MetadataExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let trash = tmp.path().join("Trash");
        for (contents, name) in [("one", "a b"), ("two", "a b.1")] {
            let entry = tmp.path().join("a b");
            fs::create_dir(&entry).unwrap();
            fs::write(entry.join("f"), contents).unwrap();
            let inode = fs::metadata(entry.join("f")).unwrap().ino();
            let (at, info) = trash_into(&trash, &entry, rename_noreplace).unwrap();
            assert_eq!(at, trash.join("files").join(name));
            assert_eq!(fs::metadata(at.join("f")).unwrap().ino(), inode);
            let info = fs::read_to_string(info).unwrap();
            assert!(info.contains("/a%20b\n"), "{info}");
            assert!(!entry.exists());
        }

        // A trash on another filesystem, where there is one to try.
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        let dev = |path: &Path| fs::metadata(path).unwrap().dev();
        if dev(other.path()) == dev(tmp.path()) {
            return;
        }
        let entry = tmp.path().join("stays");
        fs::write(&entry, "here").unwrap();
        assert!(trash_into(other.path(), &entry, rename_noreplace).is_err());
        assert_eq!(fs::read_to_string(&entry).unwrap(), "here");
        for dir in ["files", "info"] {
            let left = fs::read_dir(other.path().join(dir)).unwrap().count();
            assert_eq!(left, 0, "{dir}");
        }
    }
}

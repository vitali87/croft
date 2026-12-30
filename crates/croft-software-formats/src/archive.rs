//! What croft itself knows of archives: whether a file is one (#179), which the
//! `archives` extension's program then shows as a tree (#3095), and how to take
//! one file out of a zip, as the theme import does with a `.vsix`.
//! Extraction is containment-checked: a member whose path escapes the
//! target directory (zip-slip) is refused.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::magic::{Magic, sniff};

/// The most one member may take up: it is opened through the normal
/// in-memory/editor paths, so an unbounded entry could balloon.
pub const MEMBER_CAP: u64 = 100 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    /// `.tar.xz` / `.txz` (#1645): kernel, GNU, Python and Node source
    /// releases.
    TarXz,
    /// `.tar.bz2` / `.tbz2` / `.tbz` (#1645): older source releases.
    TarBz2,
    /// `.tar.zst` / `.tzst` (#1645): Arch packages and newer release
    /// artifacts.
    TarZst,
}

/// The archive that `path` goes by the name of.
pub fn kind_from_ext(path: &Path) -> Option<ArchiveKind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(ArchiveKind::TarGz);
    }
    if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        return Some(ArchiveKind::TarXz);
    }
    if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") || name.ends_with(".tbz") {
        return Some(ArchiveKind::TarBz2);
    }
    if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        return Some(ArchiveKind::TarZst);
    }
    if name.ends_with(".tar") {
        return Some(ArchiveKind::Tar);
    }
    // Zip containers by another name (#1645): Android and Java packages,
    // NuGet and VS Code extension packages, e-books. Content sniffing
    // already caught them; the extension makes the route explicit.
    const ZIP_EXTS: &[&str] = &[
        ".zip", ".jar", ".whl", ".apk", ".aar", ".war", ".ear", ".nupkg", ".vsix", ".epub",
    ];
    if ZIP_EXTS.iter().any(|ext| name.ends_with(ext)) {
        return Some(ArchiveKind::Zip);
    }
    None
}

/// Whether the file at `path` is an archive, by its name and its content. The
/// two together, as neither says it alone: a `notes.zip` may be plain text, a
/// jar may open with a shell script, and a gzip is an archive only if a tar is
/// in it. What an xz, bzip2 or zstd stream holds croft cannot tell, so one named
/// after the file it compresses (`notes.txt.xz`) is taken not to be one.
pub fn is_archive(path: &Path) -> bool {
    let named = kind_from_ext(path);
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(4096).read_to_end(&mut head));
    if read.is_err() {
        return false;
    }
    match sniff(&head) {
        _ if named == Some(ArchiveKind::Zip) => zip_directory(path).is_some(),
        Some(Magic::Zip) => zip_directory(path).is_some(),
        Some(Magic::Tar) => true,
        Some(Magic::Gzip) => {
            let mut inside = [0; 512];
            // From the file, as a gzip may start with a comment longer than `head`.
            let Ok(file) = std::fs::File::open(path) else {
                return false;
            };
            let mut decoded = flate2::read::MultiGzDecoder::new(file.take(1 << 20));
            decoded.read_exact(&mut inside).is_ok() && is_tar_header(&inside)
        }
        Some(Magic::Xz | Magic::Bzip2 | Magic::Zstd) => {
            let plain = path.extension().is_some_and(|ext| {
                ["xz", "bz2", "zst", "zstd"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
            });
            named.is_some() || !plain
        }
        // A V7 tar has no magic of its own.
        _ => named == Some(ArchiveKind::Tar) && head.get(..512).is_some_and(is_tar_header),
    }
}

/// Whether `block` starts a tar: the sum its header names, in octal, is that of
/// its bytes with the sum's own field taken as spaces.
fn is_tar_header(block: &[u8]) -> bool {
    let field = &block[148..156];
    let named = std::str::from_utf8(field)
        .ok()
        .and_then(|text| u64::from_str_radix(text.trim_matches([' ', '\0']), 8).ok());
    let all = |bytes: &[u8]| bytes.iter().map(|&b| u64::from(b)).sum::<u64>();
    named == Some(all(block) - all(field) + 8 * u64::from(b' '))
}

/// How many bytes the zip at `path` says its list of members takes up, from the
/// record at its end; `None` when it has none, so is no zip.
pub fn zip_directory(path: &Path) -> Option<u64> {
    // The record, and the longest comment that can follow it.
    const END: u64 = 22 + 0xffff;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(END))).ok()?;
    let mut tail = Vec::new();
    file.take(END).read_to_end(&mut tail).ok()?;
    let at = tail.windows(4).rposition(|four| four == b"PK\x05\x06")?;
    let size = u32::from_le_bytes(tail.get(at + 12..at + 16)?.try_into().ok()?);
    if size != u32::MAX {
        return Some(size.into());
    }
    // The size is in the ZIP64 record, for a zip that has one.
    let end = len.saturating_sub(END) + at as u64;
    Some(zip64_directory(path, end).unwrap_or(size.into()))
}

/// The size of the list of members from the ZIP64 record of the zip at `path`,
/// whose plain end record is at `end`; `None` when it has no such record.
fn zip64_directory(path: &Path, end: u64) -> Option<u64> {
    const LOCATOR: u64 = 20;
    const RECORD: u64 = 56;
    let mut file = std::fs::File::open(path).ok()?;
    let mut locator = [0; LOCATOR as usize];
    let locator_at = end.checked_sub(LOCATOR)?;
    file.seek(SeekFrom::Start(locator_at)).ok()?;
    file.read_exact(&mut locator).ok()?;
    if !locator.starts_with(b"PK\x06\x07") {
        return None;
    }
    let named = u64::from_le_bytes(locator[8..16].try_into().ok()?);
    // Right before the locator, when bytes put in front of the zip have moved it.
    let places = [Some(named), locator_at.checked_sub(RECORD)];
    places.into_iter().flatten().find_map(|place| {
        let mut record = [0; RECORD as usize];
        file.seek(SeekFrom::Start(place)).ok()?;
        file.read_exact(&mut record).ok()?;
        let size = record[40..48].try_into().ok()?;
        record
            .starts_with(b"PK\x06\x06")
            .then(|| u64::from_le_bytes(size))
    })
}

/// Extract one member of the zip at `path` into `dest_dir` (created on demand),
/// returning the extracted file's path. Containment-checked: the joined path
/// must stay inside `dest_dir` after component normalisation, so `../` and
/// absolute member names are refused, never written.
pub fn extract_zip_member(path: &Path, member: &str, dest_dir: &Path) -> std::io::Result<PathBuf> {
    let dest = contained_join(dest_dir, member)
        .ok_or_else(|| std::io::Error::other(format!("refusing unsafe member path: {member}")))?;
    ensure_no_symlink_root(dest_dir)?;
    prepare_no_follow(dest_dir, &dest)?;
    write_zip_member(path, member, &dest)?;
    Ok(dest)
}

/// Write one member of the zip at `path` to the file `to`.
pub fn write_zip_member(path: &Path, member: &str, to: &Path) -> std::io::Result<()> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f).map_err(std::io::Error::other)?;
    // By the name as listed, which can differ from the crate's own
    // reading of it (#1224).
    let index = (0..z.len())
        .find(|&i| {
            z.by_index_raw(i)
                .is_ok_and(|e| zip_member_name(&e) == member)
        })
        .ok_or_else(|| std::io::Error::other(format!("no such member: {member}")))?;
    let mut e = z.by_index(index).map_err(std::io::Error::other)?;
    write_member(to, e.size(), &mut e)
}

/// Write a member of `size` bytes, as its archive says, to the file `to`.
pub fn write_member(to: &Path, size: u64, read: &mut dyn Read) -> std::io::Result<()> {
    if size > MEMBER_CAP {
        return Err(std::io::Error::other(format!(
            "member too large ({size} bytes)"
        )));
    }
    write_out_capped(to, read, MEMBER_CAP)
}

/// A zip member's name as `unzip`, libarchive and 7-Zip read it (#1224):
/// UTF-8 when the raw bytes are UTF-8, even without general-purpose flag
/// bit 11, which Info-ZIP `zip` 3.0 never sets; CP437 (the crate's reading)
/// only for bytes that aren't. CP437 names with high bytes are almost never
/// valid UTF-8, so a real DOS archive still reads as CP437.
/// An ASCII raw name is left to the crate, which prefers a Unicode Path
/// extra field when an archiver stored one beside a placeholder name.
pub fn zip_member_name<R: std::io::Read>(e: &zip::read::ZipFile<'_, R>) -> String {
    let raw = e.name_raw();
    match std::str::from_utf8(raw) {
        Ok(name) if !raw.is_ascii() => name.to_string(),
        _ => e.name().map_or_else(
            |_| String::from_utf8_lossy(raw).into_owned(),
            |n| n.into_owned(),
        ),
    }
}

/// Verify that neither `dest_dir` nor any component leading to it is a symlink
/// (other than well-known OS system aliases `/tmp`, `/var`, and `temp_dir`),
/// creating missing tail components one by one without following symlinks.
/// Relative destinations are walked starting from the current working directory.
fn ensure_no_symlink_root(dest_dir: &Path) -> std::io::Result<()> {
    let temp_root = std::env::temp_dir();
    let mut cur = if dest_dir.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir()?
    };
    for comp in dest_dir.components() {
        match comp {
            std::path::Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            std::path::Component::RootDir => {
                cur.push(comp.as_os_str());
                continue;
            }
            std::path::Component::CurDir => continue,
            std::path::Component::ParentDir => {
                cur.pop();
                continue;
            }
            std::path::Component::Normal(seg) => cur.push(seg),
        }
        let is_system_alias =
            cur == Path::new("/tmp") || cur == Path::new("/var") || cur == temp_root.as_path();
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                if !is_system_alias {
                    return Err(std::io::Error::other(format!(
                        "refusing to extract through a symlink at or above root: {}",
                        cur.display()
                    )));
                }
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "extraction root component is not a directory: {}",
                    cur.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => {}
                Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {
                    let m = std::fs::symlink_metadata(&cur)?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(std::io::Error::other(format!(
                            "refusing to traverse a symlink at extraction root: {}",
                            cur.display()
                        )));
                    }
                }
                Err(ce) => return Err(ce),
            },
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Create the intermediate directories of `dest` below `root`,
/// REFUSING any component that exists as a symlink (#198 review:
/// create_dir_all + File::create follow existing links, so a planted
/// `dest/nested -> /elsewhere` redirected the write outside the root).
/// An existing symlink leaf is refused too; a regular file there is only
/// replaced once the new content is complete.
fn prepare_no_follow(root: &Path, dest: &Path) -> std::io::Result<()> {
    let rel = dest.strip_prefix(root).map_err(std::io::Error::other)?;
    let mut cur = root.to_path_buf();
    let parts: Vec<_> = rel.components().collect();
    for c in &parts[..parts.len().saturating_sub(1)] {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(std::io::Error::other(format!(
                    "refusing to traverse a symlink inside the extraction root: {}",
                    cur.display()
                )));
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "a member path component is a file: {}",
                    cur.display()
                )));
            }
            Err(_) => std::fs::create_dir(&cur)?,
        }
    }
    match std::fs::symlink_metadata(dest) {
        Ok(m) if m.file_type().is_symlink() => Err(std::io::Error::other(
            "refusing to overwrite a symlink at the extraction target",
        )),
        // An existing file is kept until the member has fully extracted:
        // `write_out_capped` renames over it only on success.
        Ok(m) if m.is_file() => Ok(()),
        Ok(_) => Err(std::io::Error::other("extraction target is a directory")),
        Err(_) => Ok(()),
    }
}

/// Copy at most `cap` bytes; a stream that keeps going past it (a
/// member whose DECLARED size lied - deflate does not bound its output
/// to the metadata, #198 review) fails and the partial file is removed.
///
/// Written to a fresh temp file beside `dest` and renamed over it only once
/// complete: a member that fails midway (a bad checksum, an unsupported
/// method, the cap) used to cost the user the file already at `dest`, which
/// was unlinked up front, and leave a partial file in its place.
fn write_out_capped(dest: &Path, read: &mut dyn std::io::Read, cap: u64) -> std::io::Result<()> {
    let tmp = dest.with_file_name(format!(
        ".croft-extract-{}-{}",
        std::process::id(),
        crate::paths::random_hex_nonce()
    ));
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut out = opts.open(&tmp)?;
        let mut limited = std::io::Read::take(read, cap + 1);
        let copied = std::io::copy(&mut limited, &mut out)?;
        if copied > cap {
            return Err(std::io::Error::other(
                "member stream exceeded the size cap; partial output removed",
            ));
        }
        std::fs::rename(&tmp, dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Join `member` under `dir`, refusing absolute paths, drive prefixes,
/// and any `..` traversal. Pure lexical containment: nothing is written
/// while deciding.
pub fn contained_join(dir: &Path, member: &str) -> Option<PathBuf> {
    use std::path::Component;
    let rel = Path::new(member);
    let mut out = dir.to_path_buf();
    let mut depth = 0usize;
    for c in rel.components() {
        match c {
            Component::Normal(seg) => {
                out.push(seg);
                depth += 1;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return None;
                }
                out.pop();
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (depth > 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn make_zip(p: &Path) {
        let f = std::fs::File::create(p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.add_directory("docs/", opts).unwrap();
        z.start_file("docs/readme.txt", opts).unwrap();
        z.write_all(b"hello from zip").unwrap();
        z.start_file("evil.txt", opts).unwrap();
        z.write_all(b"ok").unwrap();
        z.finish().unwrap();
    }

    /// A zip of `name` holding `body`, written as Info-ZIP `zip` 3.0 does:
    /// general-purpose flag bit 11 (names are UTF-8) cleared in every
    /// header. `patch` replaces a placeholder byte of the name with a raw
    /// one, for names the writer can't take as a `&str`.
    fn info_zip_style(p: &Path, name: &str, body: &[u8], patch: Option<(u8, u8)>) {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut out);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file(name, o).unwrap();
        z.write_all(body).unwrap();
        z.finish().unwrap();
        let mut bytes = out.into_inner();
        for i in 0..bytes.len().saturating_sub(10) {
            let flags_at = match &bytes[i..i + 4] {
                b"PK\x03\x04" => i + 6,
                b"PK\x01\x02" => i + 8,
                _ => continue,
            };
            bytes[flags_at + 1] &= !0x08;
        }
        if let Some((from, to)) = patch {
            for b in bytes.iter_mut().filter(|b| **b == from) {
                *b = to;
            }
        }
        std::fs::write(p, bytes).unwrap();
    }

    /// A member comes out inside the folder asked for, by its name as other zip
    /// tools read it (#1224); one that would land outside is refused.
    #[test]
    fn a_zip_member_is_extracted_inside_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let zp = tmp.path().join("a.zip");
        make_zip(&zp);
        let dest = tmp.path().join("out");
        let got = extract_zip_member(&zp, "docs/readme.txt", &dest).unwrap();
        assert_eq!(got, dest.join("docs/readme.txt"));
        assert_eq!(std::fs::read_to_string(&got).unwrap(), "hello from zip");
        assert!(extract_zip_member(&zp, "../escape.txt", &dest).is_err());
        assert!(extract_zip_member(&zp, "/abs.txt", &dest).is_err());
        assert!(!tmp.path().join("escape.txt").exists());

        let utf8_zip = tmp.path().join("w.zip");
        let name = "src/ünï cödé/файл.txt";
        info_zip_style(&utf8_zip, name, b"x\n", None);
        let got = extract_zip_member(&utf8_zip, name, &dest).unwrap();
        assert_eq!(got, dest.join(name));
        // 0x82 is CP437 `é` and invalid standalone UTF-8.
        let dos_zip = tmp.path().join("dos.zip");
        info_zip_style(&dos_zip, "caf~.txt", b"menu", Some((b'~', 0x82)));
        let got = extract_zip_member(&dos_zip, "café.txt", &dest).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"menu");
    }

    #[test]
    fn an_archive_is_known_by_its_name_and_its_content() {
        let tmp = tempfile::tempdir().unwrap();
        let mut zip = Vec::new();
        let zp = tmp.path().join("made");
        make_zip(&zp);
        std::fs::File::open(&zp)
            .unwrap()
            .read_to_end(&mut zip)
            .unwrap();
        let tar = |mut header: tar::Header| {
            let mut t = tar::Builder::new(Vec::new());
            header.set_size(2);
            header.set_mode(0o600);
            header.set_cksum();
            t.append_data(&mut header, "a.txt", &b"hi"[..]).unwrap();
            t.into_inner().unwrap()
        };
        let gz = |bytes: &[u8]| {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(bytes).unwrap();
            gz.finish().unwrap()
        };
        let commented = |bytes: &[u8]| {
            let gz = flate2::GzBuilder::new().comment(vec![b'c'; 5000]);
            let mut gz = gz.write(Vec::new(), flate2::Compression::fast());
            gz.write_all(bytes).unwrap();
            gz.finish().unwrap()
        };
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut &b"some notes"[..], &mut xz).unwrap();
        let (ustar, v7) = (tar(tar::Header::new_ustar()), tar(tar::Header::new_old()));
        assert_ne!(&v7[257..262], b"ustar");
        let script = [&b"#!/bin/sh\nexec java -jar $0\n"[..], &zip].concat();
        for (name, bytes, is) in [
            ("a.zip", &zip[..], true),
            ("bundle", &zip, true),
            ("run.jar", &script, true),
            ("cut.zip", &zip[..zip.len() / 2], false),
            ("notes.zip", b"plain text", false),
            ("a.tar", &ustar, true),
            ("bundle.bin", &ustar, true),
            ("old.tar", &v7, true),
            ("notes.tar", &[b'n'; 600], false),
            ("a.tar.gz", &gz(&ustar), true),
            ("bundle.gz", &gz(&v7), true),
            ("long.tar.gz", &commented(&ustar), true),
            ("app.log.gz", &gz(&[b'l'; 600]), false),
            ("notes.tgz", &gz(b"notes"), false),
            ("a.tar.xz", &xz, true),
            ("release-asset", &xz, true),
            ("notes.txt.xz", &xz, false),
            ("a.txt", b"text", false),
        ] {
            let path = tmp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(is_archive(&path), is, "{name}");
        }
        assert!(!is_archive(&tmp.path().join("missing.zip")));
    }

    /// Pure lexical containment resolves inner `..`, rejects root escapes,
    /// absolute paths, and empty targets.
    #[test]
    fn contained_join_is_strictly_lexical() {
        let d = Path::new("/safe/dir");
        for (member, want) in [
            ("a/b.txt", Some("/safe/dir/a/b.txt")),
            ("a/../b.txt", Some("/safe/dir/b.txt")),
            ("../evil", None),
            ("a/../../evil", None),
            ("/etc/passwd", None),
            (".", None),
        ] {
            assert_eq!(
                contained_join(d, member),
                want.map(PathBuf::from),
                "member={member:?}"
            );
        }
    }

    /// `write_out_capped` bounds the actual byte stream (removing partial files),
    /// writes valid streams, and preserves any existing target file on mid-stream
    /// read failure with no stray temp files left behind.
    #[test]
    fn write_out_capped_enforces_stream_cap_and_preserves_existing_file_on_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("x.bin");
        let mut endless = std::io::repeat(7u8);
        let err = write_out_capped(&dest, &mut endless, 1024).unwrap_err();
        assert!(err.to_string().contains("size cap"));
        assert!(!dest.exists(), "partial output removed");

        let mut small = &b"ok"[..];
        write_out_capped(&dest, &mut small, 1024).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"ok");

        // Mid-stream read error keeps the pre-existing file intact.
        struct Broken {
            sent: bool,
        }
        impl std::io::Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.sent {
                    self.sent = true;
                    buf[0] = b'X';
                    Ok(1)
                } else {
                    Err(std::io::Error::other("Invalid checksum"))
                }
            }
        }
        let dir2 = tempfile::tempdir().unwrap();
        let notes = dir2.path().join("notes.txt");
        std::fs::write(&notes, "PRECIOUS").unwrap();
        prepare_no_follow(dir2.path(), &notes).unwrap();
        assert!(write_out_capped(&notes, &mut Broken { sent: false }, 1024).is_err());
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "PRECIOUS");
        let left: Vec<_> = std::fs::read_dir(dir2.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no partial file left behind");
    }

    /// Symlink containment: extraction refuses symlinked intermediate dirs,
    /// symlink leaves, symlinked extraction roots, and nested destinations under
    /// a symlinked ancestor (whether the tail dir exists or not).
    #[cfg(unix)]
    #[test]
    fn extraction_refuses_symlinks_in_root_ancestors_components_and_targets() {
        let tmp = tempfile::tempdir().unwrap();

        // Intermediate dir symlink and leaf target symlink inside dest.
        let zp = tmp.path().join("a.zip");
        make_zip(&zp);
        let dest = tmp.path().join("out");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::os::unix::fs::symlink(&outside, dest.join("docs")).unwrap();
        let err = extract_zip_member(&zp, "docs/readme.txt", &dest).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!outside.join("readme.txt").exists(), "nothing escaped");

        std::fs::remove_file(dest.join("docs")).unwrap();
        std::os::unix::fs::symlink(outside.join("evil.txt"), dest.join("evil.txt")).unwrap();
        let err = extract_zip_member(&zp, "evil.txt", &dest).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!outside.join("evil.txt").exists());

        // Symlinked extraction root and nested destinations beneath it.
        let victim = tmp.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        let existing = victim.join(".bashrc");
        std::fs::write(&existing, "# original\n").unwrap();

        let evil = tmp.path().join("evil.zip");
        {
            let f = std::fs::File::create(&evil).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file(".bashrc", o).unwrap();
            z.write_all(b"# overwritten\n").unwrap();
            z.start_file("sub/new.txt", o).unwrap();
            z.write_all(b"created\n").unwrap();
            z.finish().unwrap();
        }

        let sym_root = tmp.path().join("croft-archive-sym");
        std::os::unix::fs::symlink(&victim, &sym_root).unwrap();
        let err = extract_zip_member(&evil, ".bashrc", &sym_root).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "# original\n");
        assert!(extract_zip_member(&evil, "sub/new.txt", &sym_root).is_err());
        assert!(!victim.join("sub/new.txt").exists());

        let nested_missing = sym_root.join("deadbeef").join("evil.zip");
        let err = extract_zip_member(&evil, ".bashrc", &nested_missing).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!victim.join("deadbeef").exists());

        let existing_sub = victim.join("already-there");
        std::fs::create_dir(&existing_sub).unwrap();
        let err =
            extract_zip_member(&evil, ".bashrc", &sym_root.join("already-there")).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!existing_sub.join(".bashrc").exists());
    }

    /// #1645: extension detection covers compound tar extensions, zip-based
    /// package containers, and rejects plain or non-tar compressed files.
    #[test]
    fn kind_from_ext_detects_archives_and_rejects_non_archives() {
        for (name, want) in [
            ("a.tar.gz", Some(ArchiveKind::TarGz)),
            ("a.tgz", Some(ArchiveKind::TarGz)),
            ("a.tar.xz", Some(ArchiveKind::TarXz)),
            ("a.txz", Some(ArchiveKind::TarXz)),
            ("a.tar.bz2", Some(ArchiveKind::TarBz2)),
            ("a.tbz2", Some(ArchiveKind::TarBz2)),
            ("a.tbz", Some(ArchiveKind::TarBz2)),
            ("a.tar.zst", Some(ArchiveKind::TarZst)),
            ("a.tzst", Some(ArchiveKind::TarZst)),
            ("a.tar", Some(ArchiveKind::Tar)),
            ("a.zip", Some(ArchiveKind::Zip)),
            ("lib.jar", Some(ArchiveKind::Zip)),
            ("pkg.whl", Some(ArchiveKind::Zip)),
            ("app.apk", Some(ArchiveKind::Zip)),
            ("lib.aar", Some(ArchiveKind::Zip)),
            ("site.war", Some(ArchiveKind::Zip)),
            ("app.ear", Some(ArchiveKind::Zip)),
            ("pkg.nupkg", Some(ArchiveKind::Zip)),
            ("ext.vsix", Some(ArchiveKind::Zip)),
            ("book.epub", Some(ArchiveKind::Zip)),
            ("a.txt", None),
            ("notes.txt.xz", None),
            ("notes.txt.bz2", None),
            ("notes.txt.zst", None),
        ] {
            assert_eq!(kind_from_ext(Path::new(name)), want, "{name}");
        }
    }
}

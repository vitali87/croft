//! How the program reads an archive (#179): its members, listed without
//! touching payloads, and one member on demand.

use std::path::Path;

use croft_software_formats::archive::{
    ArchiveKind, kind_from_ext, write_member, write_zip_member, zip_directory, zip_member_name,
};
use croft_software_formats::magic::{Magic, sniff};

/// Listing cap for tar-family archives (#198 review): walking tar
/// headers must read THROUGH every payload (and a GzDecoder is not
/// seekable), so listing cost is proportional to the archive - unlike
/// zip's central directory.
pub const TAR_LIST_CAP: u64 = 100 * 1024 * 1024;

/// The longest list of members a zip may have, in bytes (#493): reading it
/// allocates a name, an extra field, a comment and an entry per member, before
/// anything says how many there are. An entry is 46 bytes and its name, so this
/// admits some 178,000 of them at the very most; a large library's jar, measured
/// with 38,000, takes 3.2 MB in all.
pub const ZIP_LIST_CAP: u64 = 8 * 1024 * 1024;

/// A reader that fails once more than `remaining` bytes have been
/// pulled through it (#198 review): the compressed size of a tar.gz
/// says nothing about the DECODED bytes a listing walk must read.
struct CappedRead<R> {
    inner: R,
    remaining: u64,
}

impl<R: std::io::Read> std::io::Read for CappedRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::other(
                "archive expands past the listing cap",
            ));
        }
        let take = buf
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..take])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// The tar a `.tar.xz` holds, decoded whole: `lzma-rs` has no streaming xz
/// reader. So the listing cap is checked against the size the stream's own
/// index declares before a byte is decoded (an unreadable index is refused,
/// as the installer refuses it), and the output is capped again in case the
/// index lies. A decoded stream that is not a tar, a plain `notes.txt.xz`,
/// is an error (here or in the header walk).
fn xz_tar_bytes(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let past_cap = |size: String| {
        std::io::Error::other(format!("archive expands past the listing cap ({size})"))
    };
    let bytes = std::fs::read(path)?;
    let declared = croft_software_formats::io_cap::xz_declared_size(&bytes)
        .ok_or_else(|| std::io::Error::other("the xz index cannot be read"))?;
    if declared > cap {
        return Err(past_cap(format!("{declared} bytes")));
    }
    let mut sink = croft_software_formats::io_cap::Capped {
        buf: Vec::new(),
        cap,
    };
    if let Err(e) = lzma_rs::xz_decompress(&mut std::io::Cursor::new(&bytes), &mut sink) {
        // The sink's refusal: the index understated the stream.
        let e = format!("{e:?}");
        return Err(if e.contains("ceiling") {
            past_cap(String::from("more than its index declares"))
        } else {
            std::io::Error::other(format!("xz: {e}"))
        });
    }
    // `tar::Archive` validates the headers (a checksum per member) as the
    // caller walks them, so a V7 tar with no `ustar` magic and an empty tar
    // with no blocks at all both list. A tar is whole 512-byte blocks, so
    // anything else, a plain `notes.txt.xz`, is refused here without a walk.
    let tar = sink.buf;
    if !tar.len().is_multiple_of(512) {
        return Err(std::io::Error::other("not a tar archive"));
    }
    Ok(tar)
}

/// A zstd stream read frame after frame, as `zstd -d` reads it (#1645):
/// `ruzstd`'s own reader stops at the end of the first frame, and `pzstd`
/// writes several, each behind a skippable frame.
struct ZstdFrames<R> {
    source: R,
    frame: ruzstd::decoding::FrameDecoder,
}

impl<R: std::io::BufRead> std::io::Read for ZstdFrames<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use ruzstd::decoding::BlockDecodingStrategy;
        use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
        loop {
            // A fresh decoder counts as a finished frame, so the first pass
            // falls through to reading the first header.
            while self.frame.can_collect() == 0 && !self.frame.is_finished() {
                self.frame
                    .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                    .map_err(|e| std::io::Error::other(format!("zstd: {e}")))?;
            }
            if self.frame.can_collect() > 0 || buf.is_empty() {
                return self.frame.read(buf);
            }
            if self.source.fill_buf()?.is_empty() {
                return Ok(0);
            }
            match self.frame.reset(&mut self.source) {
                Ok(()) => {}
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let mut skip = std::io::Read::take(&mut self.source, length.into());
                    if std::io::copy(&mut skip, &mut std::io::sink())? < u64::from(length) {
                        return Err(std::io::Error::other("zstd: truncated skippable frame"));
                    }
                }
                Err(e) => return Err(std::io::Error::other(format!("zstd: {e}"))),
            }
        }
    }
}

/// The tar inside a tar-family archive, decoded. A compressed one fails once
/// more than `cap` decoded bytes have been read: its size on disk says
/// nothing about what it expands to (#198 review). A plain tar is bounded by
/// the source-size gate in [`list`].
pub fn tar_stream(
    path: &Path,
    kind: ArchiveKind,
    cap: u64,
) -> std::io::Result<Box<dyn std::io::Read>> {
    let f = std::fs::File::open(path)?;
    let decoded: Box<dyn std::io::Read> = match kind {
        ArchiveKind::TarGz => Box::new(flate2::read::GzDecoder::new(f)),
        ArchiveKind::TarXz => {
            return Ok(Box::new(std::io::Cursor::new(xz_tar_bytes(path, cap)?)));
        }
        // Multi-stream, as `bzip2 -d` reads what `pbzip2` and `lbzip2` write.
        ArchiveKind::TarBz2 => Box::new(bzip2::read::MultiBzDecoder::new(f)),
        ArchiveKind::TarZst => Box::new(ZstdFrames {
            source: std::io::BufReader::new(f),
            frame: ruzstd::decoding::FrameDecoder::new(),
        }),
        _ => return Ok(Box::new(f)),
    };
    Ok(Box::new(CappedRead {
        inner: decoded,
        remaining: cap,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Member path as stored (forward slashes).
    pub path: String,
    pub size: u64,
    pub dir: bool,
}

/// What the file at `path` is: what its name says, else what its first bytes
/// say. A virtual machine's `.ova` is a tar.
pub fn kind(path: &Path) -> std::io::Result<ArchiveKind> {
    use std::io::Read as _;
    if let Some(kind) = kind_from_ext(path) {
        return Ok(kind);
    }
    let mut head = Vec::new();
    let file = std::fs::File::open(path)?;
    file.take(4096).read_to_end(&mut head)?;
    Ok(match sniff(&head) {
        Some(Magic::Tar) => ArchiveKind::Tar,
        Some(Magic::Gzip) => ArchiveKind::TarGz,
        Some(Magic::Xz) => ArchiveKind::TarXz,
        Some(Magic::Bzip2) => ArchiveKind::TarBz2,
        Some(Magic::Zstd) => ArchiveKind::TarZst,
        _ => ArchiveKind::Zip,
    })
}

/// List members without reading payloads: the zip central directory, or
/// one pass over tar headers (gz inflates header-by-header, still no
/// payload retention).
pub fn list(path: &Path, kind: ArchiveKind) -> std::io::Result<Vec<ArchiveEntry>> {
    let mut entries: Vec<ArchiveEntry> = Vec::new();
    if kind == ArchiveKind::Zip {
        // Before the open, not after: the constructor below is where
        // the per-member cost is paid.
        if let Some(size) = zip_directory(path).filter(|&size| size > ZIP_LIST_CAP) {
            return Err(std::io::Error::other(format!(
                "too many files in it to list ({size} bytes of names)"
            )));
        }
        let f = std::fs::File::open(path)?;
        let mut z = zip::ZipArchive::new(f).map_err(std::io::Error::other)?;
        for i in 0..z.len() {
            let e = z.by_index_raw(i).map_err(std::io::Error::other)?;
            entries.push(ArchiveEntry {
                path: zip_member_name(&e),
                size: e.size(),
                dir: e.is_dir(),
            });
        }
        return Ok(entries);
    }
    let len = std::fs::metadata(path)?.len();
    if len > TAR_LIST_CAP {
        return Err(std::io::Error::other(format!(
            "tar archive too large to list ({len} bytes)"
        )));
    }
    // The DECODED bytes are capped too: a small .tar.gz can expand
    // far past the source-size gate above (#198 review).
    let mut a = tar::Archive::new(tar_stream(path, kind, TAR_LIST_CAP)?);
    for entry in a.entries()? {
        let e = entry?;
        let hdr = e.header();
        entries.push(ArchiveEntry {
            path: e.path()?.to_string_lossy().into_owned(),
            size: hdr.size().unwrap_or(0),
            dir: hdr.entry_type().is_dir(),
        });
    }
    Ok(entries)
}

/// Write the member `member` to the file `to`.
pub fn extract(path: &Path, kind: ArchiveKind, member: &str, to: &Path) -> std::io::Result<()> {
    if kind == ArchiveKind::Zip {
        return write_zip_member(path, member, to);
    }
    // Under the listing's cap: a member it listed lies within it.
    let mut a = tar::Archive::new(tar_stream(path, kind, TAR_LIST_CAP)?);
    for entry in a.entries()? {
        let mut e = entry?;
        if e.path()?.to_string_lossy() == member {
            return write_member(to, e.header().size().unwrap_or(0), &mut e);
        }
    }
    Err(std::io::Error::other(format!("no such member: {member}")))
}

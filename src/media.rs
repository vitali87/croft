//! Audio/video info view (#183, #1590). Rust reads bounded header windows
//! for an immediate card. The post-frame worker can add stream metadata
//! from ffprobe and a poster frame from ffmpeg, both optional.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes read from the head (and tail for some formats): headers only.
const HEAD_BYTES: usize = 512 * 1024;

#[derive(Debug, Default, PartialEq)]
pub struct MediaInfo {
    pub format: String,
    pub codec: Option<String>,
    pub duration_s: Option<f64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub tags: Vec<(String, String)>,
    pub streams: Vec<(String, String)>,
    pub poster: Option<std::path::PathBuf>,
}

pub fn extension_is_media(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp3"
            | "wav"
            | "flac"
            | "m4a"
            | "mp4"
            | "mov"
            | "m4v"
            | "m4b"
            | "3gp"
            | "mkv"
            | "webm"
            | "ogg"
            | "oga"
            | "opus"
            | "avi"
            | "aac"
            | "aiff"
            | "aif"
            | "ts"
            | "mts"
            | "m2ts"
    )
}

/// Use this on bytes the editor has already read. A `.ts` extension alone
/// is ambiguous, and a file called `recording.bin` can be a real video.
pub fn has_media_magic(head: &[u8]) -> bool {
    other_container(head).is_some()
        || head.starts_with(b"fLaC")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE"))
        || is_movie(head)
}

fn is_movie(head: &[u8]) -> bool {
    // AVIF and HEIF images also have an ISO file type box.
    head.get(4..8) == Some(b"ftyp")
        && matches!(be32(head, 0), Some(1 | 12..=65536))
        && !matches!(
            head.get(8..12),
            Some(b"avif" | b"avis" | b"heic" | b"heix" | b"mif1" | b"msf1")
        )
}

/// Formats for which the fallback can show at least the container. Check
/// signatures, including the subtype of RIFF/FORM, before calling any tool.
fn other_container(head: &[u8]) -> Option<(&'static str, Option<&'static str>)> {
    let prefix = &head[..head.len().min(4096)];
    let contains = |needle: &[u8]| prefix.windows(needle.len()).any(|s| s == needle);
    if head.starts_with(b"\x1a\x45\xdf\xa3") {
        return Some((
            if contains(b"webm") {
                "WebM"
            } else {
                "Matroska"
            },
            None,
        ));
    }
    if head.starts_with(b"OggS\0") {
        let codec = if contains(b"OpusHead") {
            Some("Opus")
        } else if contains(b"\x01vorbis") {
            Some("Vorbis")
        } else {
            None
        };
        return Some(("Ogg", codec));
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        return Some(("AVI", None));
    }
    if head.starts_with(b"FORM") && matches!(head.get(8..12), Some(b"AIFF" | b"AIFC")) {
        return Some(("AIFF", None));
    }
    if head.len() >= 7 && head[0] == 0xff && head[1] & 0xf6 == 0xf0 && (head[2] >> 2) & 0x0f < 13 {
        return Some(("ADTS", Some("AAC")));
    }
    // Three sync bytes one packet apart. M2TS prepends a 4-byte timestamp.
    if [(0, 188), (4, 192)].into_iter().any(|(start, stride)| {
        (0..3).all(|i| {
            let at = start + i * stride;
            head.get(at) == Some(&0x47) && head.get(at + 3).is_some_and(|b| b & 0x30 != 0)
        })
    }) && head[..head.len().min(576)].contains(&0)
    {
        return Some(("MPEG transport stream", None));
    }
    None
}

/// Parse what the head declares. `None` when nothing recognisable.
pub fn probe(path: &Path) -> Option<MediaInfo> {
    probe_deferred(path, false).map(|(info, _)| info)
}

/// Build an initial media card purely from bytes the caller has already read,
/// doing zero disk I/O before croft's first frame (#1590). Returns
/// `(info, needs_full_probe)` where `needs_full_probe` asks the post-frame
/// worker to run [`probe`] when the provided slice is shorter than the full
/// header window or a container deferred extra seeks.
pub fn probe_bytes(head: &[u8], file_len: u64) -> Option<(MediaInfo, bool)> {
    let truncated = (head.len() as u64) < file_len.min(HEAD_BYTES as u64);
    let (info, deferred) = probe_head(head, None, file_len, true)?;
    Some((info, deferred || truncated))
}

/// Like [`probe`], optionally deferring any extra seek/read beyond `HEAD_BYTES`
/// (such as an MP3 whose embedded ID3v2 cover art pushes the first MPEG frame
/// past 512 KiB) so launch-path opens never add blocking disk I/O before
/// croft's first frame (#1111). Returns `(info, needs_full_probe)`.
pub fn probe_deferred(path: &Path, defer_extra_io: bool) -> Option<(MediaInfo, bool)> {
    let len = std::fs::metadata(path).ok()?.len();
    let mut head = vec![0u8; len.min(HEAD_BYTES as u64) as usize];
    let mut f = std::fs::File::open(path).ok()?;
    f.read_exact(&mut head).ok()?;
    probe_head(&head, Some(&mut f), len, defer_extra_io)
}

fn probe_head(
    head: &[u8],
    file: Option<&mut std::fs::File>,
    len: u64,
    defer_extra_io: bool,
) -> Option<(MediaInfo, bool)> {
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE") {
        return parse_wav(head, len).map(|info| (info, false));
    }
    if head.starts_with(b"fLaC") {
        return parse_flac(head).map(|info| (info, false));
    }
    if let Some((format, codec)) = other_container(head) {
        return Some((
            MediaInfo {
                format: format.into(),
                codec: codec.map(String::from),
                ..Default::default()
            },
            false,
        ));
    }
    if head.starts_with(b"ID3") || parse_mpeg_frame_header(head, 0).is_some() {
        return parse_mp3(head, file, len, defer_extra_io);
    }
    if is_movie(head) {
        let mut info = MediaInfo {
            format: match head.get(8..12) {
                Some(b"qt  ") => "QuickTime (MOV)",
                Some(b"M4A " | b"M4B ") => "MPEG-4 audio",
                Some(b) if b.starts_with(b"3gp") => "3GP",
                _ => "MP4/MOV container",
            }
            .into(),
            ..Default::default()
        };
        let mut reader = Mp4Reader {
            head,
            file: if defer_extra_io { None } else { file },
            deferred: false,
            seeks_left: 256,
        };
        reader.walk(0, len, &mut info, 0);
        return Some((info, reader.deferred));
    }
    None
}

fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn le32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn le16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn wav_format_tag_name(tag: u16) -> Option<&'static str> {
    match tag {
        1 => Some("PCM"),
        3 => Some("IEEE float"),
        6 => Some("A-law"),
        7 => Some("mu-law"),
        85 => Some("MP3"),
        _ => None,
    }
}

/// Tail 14 bytes of Microsoft's standard `KSDATAFORMAT_SUBTYPE_*` GUIDs
/// (`{XXXXXXXX-0000-0010-8000-00AA00389B71}`), whose first two LE bytes carry
/// the classic WAV format tag (#1111).
const WAVE_SUBFORMAT_GUID_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

fn parse_wav(head: &[u8], file_len: u64) -> Option<MediaInfo> {
    // Walk RIFF chunks for fmt and data.
    let mut i = 12usize;
    let mut info = MediaInfo {
        format: String::from("WAV (PCM audio)"),
        ..Default::default()
    };
    let mut byte_rate = 0u32;
    let mut data_len = None;
    while i + 8 <= head.len() {
        let id = &head[i..i + 4];
        let sz = le32(head, i + 4)? as usize;
        if id == b"fmt " {
            info.codec = le16(head, i + 8).map(|tag| {
                if tag == 0xfffe
                    && sz >= 40
                    && head.get(i + 34..i + 48) == Some(&WAVE_SUBFORMAT_GUID_TAIL)
                    && let Some(sub_tag) = le16(head, i + 32)
                {
                    match wav_format_tag_name(sub_tag) {
                        Some(name) => format!("{name} (extensible)"),
                        None => format!("extensible format tag {sub_tag}"),
                    }
                } else {
                    match wav_format_tag_name(tag) {
                        Some(name) => String::from(name),
                        None => format!("format tag {tag}"),
                    }
                }
            });
            info.channels = le16(head, i + 10);
            info.sample_rate = le32(head, i + 12);
            byte_rate = le32(head, i + 16).unwrap_or(0);
        } else if id == b"data" {
            data_len = Some(sz as u64);
        }
        i += 8 + sz + (sz & 1);
    }
    let data = data_len.unwrap_or_else(|| file_len.saturating_sub(44));
    if byte_rate > 0 {
        info.duration_s = Some(data as f64 / byte_rate as f64);
        info.bitrate_kbps = Some(byte_rate * 8 / 1000);
    }
    Some(info)
}

fn parse_flac(head: &[u8]) -> Option<MediaInfo> {
    // STREAMINFO is the first metadata block: 34 bytes at offset 8.
    let b = head.get(8..8 + 34)?;
    let sample_rate = ((b[10] as u32) << 12) | ((b[11] as u32) << 4) | ((b[12] as u32) >> 4);
    let channels = (((b[12] >> 1) & 0x07) + 1) as u16;
    let total: u64 = (((b[13] & 0x0f) as u64) << 32)
        | ((b[14] as u64) << 24)
        | ((b[15] as u64) << 16)
        | ((b[16] as u64) << 8)
        | (b[17] as u64);
    Some(MediaInfo {
        format: String::from("FLAC (lossless audio)"),
        codec: Some(String::from("FLAC")),
        duration_s: (sample_rate > 0 && total > 0).then(|| total as f64 / sample_rate as f64),
        sample_rate: Some(sample_rate),
        channels: Some(channels),
        ..Default::default()
    })
}

/// Decoded fields of one MPEG Layer III frame header (MPEG-1, MPEG-2, or
/// MPEG-2.5, #1111).
#[derive(Clone, Copy, Debug)]
struct MpegFrameHeader {
    mpeg1: bool,
    version_bits: u8,
    bitrate_kbps: u32,
    sample_rate: u32,
    channels: u16,
    samples_per_frame: u32,
    frame_len: usize,
}

fn parse_mpeg_frame_header(buf: &[u8], off: usize) -> Option<MpegFrameHeader> {
    let b0 = *buf.get(off)?;
    let b1 = *buf.get(off + 1)?;
    let b2 = *buf.get(off + 2)?;
    let b3 = *buf.get(off + 3)?;
    if b0 != 0xff || (b1 & 0xe0) != 0xe0 {
        return None;
    }
    let version_bits = (b1 >> 3) & 0x03;
    let layer_bits = (b1 >> 1) & 0x03;
    // Version 1 is reserved; only Layer III (`0b01`) is MP3.
    if version_bits == 1 || layer_bits != 1 {
        return None;
    }
    let mpeg1 = version_bits == 3;
    const MPEG1_BITRATES: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const MPEG2_BITRATES: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const MPEG1_RATES: [u32; 4] = [44100, 48000, 32000, 0];
    const MPEG2_RATES: [u32; 4] = [22050, 24000, 16000, 0];
    const MPEG25_RATES: [u32; 4] = [11025, 12000, 8000, 0];

    let bitrate_kbps = if mpeg1 {
        MPEG1_BITRATES[(b2 >> 4) as usize]
    } else {
        MPEG2_BITRATES[(b2 >> 4) as usize]
    };
    let rate_idx = ((b2 >> 2) & 0x03) as usize;
    let sample_rate = match version_bits {
        3 => MPEG1_RATES[rate_idx],
        2 => MPEG2_RATES[rate_idx],
        0 => MPEG25_RATES[rate_idx],
        _ => 0,
    };
    if bitrate_kbps == 0 || sample_rate == 0 {
        return None;
    }
    let padding = ((b2 >> 1) & 0x01) as usize;
    let channels = if ((b3 >> 6) & 0x03) == 3 { 1 } else { 2 };
    let samples_per_frame = if mpeg1 { 1152 } else { 576 };
    let coeff = if mpeg1 { 144usize } else { 72usize };
    let frame_len = coeff * (bitrate_kbps as usize) * 1000 / (sample_rate as usize) + padding;
    if frame_len < 4 {
        return None;
    }
    Some(MpegFrameHeader {
        mpeg1,
        version_bits,
        bitrate_kbps,
        sample_rate,
        channels,
        samples_per_frame,
        frame_len,
    })
}

/// Metadata carried by a `Xing`, `Info` (LAME CBR), or `VBRI` header frame.
struct VbrTag {
    is_cbr_info: bool,
    frames: u32,
    bytes: Option<u32>,
}

fn parse_vbr_tag(buf: &[u8], off: usize, hdr: MpegFrameHeader) -> Option<VbrTag> {
    let side_info = match (hdr.mpeg1, hdr.channels) {
        (true, 1) | (false, 2) => 17usize,
        (true, _) => 32usize,
        (false, _) => 9usize,
    };
    let xing_off = off + 4 + side_info;
    if let Some(tag) = buf.get(xing_off..xing_off + 4)
        && (tag == b"Xing" || tag == b"Info")
    {
        let flags = be32(buf, xing_off + 4)?;
        let mut cursor = xing_off + 8;
        let frames = if (flags & 0x01) != 0 {
            let n = be32(buf, cursor)?;
            cursor += 4;
            n
        } else {
            return None;
        };
        let bytes = if (flags & 0x02) != 0 {
            be32(buf, cursor)
        } else {
            None
        };
        if frames > 0 {
            return Some(VbrTag {
                is_cbr_info: tag == b"Info",
                frames,
                bytes,
            });
        }
    }
    let vbri_off = off + 36;
    if buf.get(vbri_off..vbri_off + 4) == Some(b"VBRI") {
        let bytes = be32(buf, vbri_off + 10);
        let frames = be32(buf, vbri_off + 14)?;
        if frames > 0 {
            return Some(VbrTag {
                is_cbr_info: false,
                frames,
                bytes,
            });
        }
    }
    None
}

fn synchsafe32(b: &[u8], i: usize) -> Option<u32> {
    let s = b.get(i..i + 4)?;
    Some(
        (((s[0] & 0x7f) as u32) << 21)
            | (((s[1] & 0x7f) as u32) << 14)
            | (((s[2] & 0x7f) as u32) << 7)
            | ((s[3] & 0x7f) as u32),
    )
}

fn parse_mp3(
    head: &[u8],
    file: Option<&mut std::fs::File>,
    file_len: u64,
    defer_extra_io: bool,
) -> Option<(MediaInfo, bool)> {
    let mut info = MediaInfo {
        format: String::from("MP3 (MPEG audio)"),
        codec: Some(String::from("MPEG Layer III")),
        ..Default::default()
    };
    let mut id3_end: u64 = 0;
    // The ten-byte ID3 header must be there before its size is read: a
    // truncated file starting `ID3` indexed past its end and crashed croft.
    if head.starts_with(b"ID3") && head.len() >= 10 {
        let major = head[3];
        let flags = head[5];
        let size = synchsafe32(head, 6)? as usize;
        let footer = if (flags & 0x10) != 0 { 10usize } else { 0usize };
        // Text frames: TIT2/TPE1/TALB, ID3v2.3+ layout.
        let mut i = 10usize;
        let end = (10 + size).min(head.len());
        while i + 10 < end {
            let id = &head[i..i + 4];
            let fsz = if major == 4 {
                synchsafe32(head, i + 4)? as usize
            } else {
                be32(head, i + 4)? as usize
            };
            if fsz == 0 || i + 10 + fsz > end {
                break;
            }
            if let Ok(name) = std::str::from_utf8(id)
                && matches!(name, "TIT2" | "TPE1" | "TALB")
            {
                let body = &head[i + 10..i + 10 + fsz];
                // The first byte declares the ENCODING (#202 review):
                // strip it unconditionally and decode accordingly, or a
                // UTF-8/UTF-16 tag keeps a stray control byte.
                let text = match body.split_first() {
                    Some((0, rest)) => encoding_rs::WINDOWS_1252.decode(rest).0.into_owned(),
                    Some((1, rest)) => {
                        let (enc, skip) = match rest.get(0..2) {
                            Some([0xfe, 0xff]) => (encoding_rs::UTF_16BE, 2),
                            Some([0xff, 0xfe]) => (encoding_rs::UTF_16LE, 2),
                            _ => (encoding_rs::UTF_16LE, 0),
                        };
                        enc.decode(&rest[skip..]).0.into_owned()
                    }
                    Some((2, rest)) => encoding_rs::UTF_16BE.decode(rest).0.into_owned(),
                    Some((3, rest)) => String::from_utf8_lossy(rest).into_owned(),
                    _ => String::new(),
                };
                let label = match name {
                    "TIT2" => "title",
                    "TPE1" => "artist",
                    _ => "album",
                };
                let clean = text.trim_matches('\0').trim().to_string();
                if !clean.is_empty() {
                    info.tags.push((label.to_string(), clean));
                }
            }
            i += 10 + fsz;
        }
        id3_end = (10 + size + footer) as u64;
    }

    // When embedded cover art pushes the first MPEG frame past `HEAD_BYTES`
    // (512 KB), seek past the ID3v2 tag to read a bounded frame-scan window
    // instead of giving up (#1111). Before the first frame, defer that extra
    // seek/read to a background job so launch never blocks on extra disk I/O.
    const AUDIO_WINDOW: usize = 64 * 1024;
    let mut sought_buf = Vec::new();
    let mut deferred = false;
    let (scan_buf, scan_base): (&[u8], u64) = if (id3_end as usize) < head.len() {
        (&head[id3_end as usize..], id3_end)
    } else if id3_end < file_len {
        if let Some(file) = file.filter(|_| !defer_extra_io) {
            let want = AUDIO_WINDOW.min((file_len - id3_end) as usize);
            sought_buf.resize(want, 0);
            if file.seek(SeekFrom::Start(id3_end)).is_ok()
                && file.read_exact(&mut sought_buf).is_ok()
            {
                (&sought_buf, id3_end)
            } else {
                (&[], id3_end)
            }
        } else {
            deferred = true;
            (&[], id3_end)
        }
    } else {
        (&[], id3_end)
    };

    // Locate the first MPEG Layer III frame header, preferring one whose
    // computed length lands on a matching second header (or carries a
    // Xing/Info/VBRI tag) to reject false syncs inside padding.
    let mut first_candidate: Option<(usize, MpegFrameHeader)> = None;
    let mut chosen: Option<(usize, MpegFrameHeader)> = None;
    let mut off = 0usize;
    while off + 4 <= scan_buf.len() {
        if let Some(hdr) = parse_mpeg_frame_header(scan_buf, off) {
            if first_candidate.is_none() {
                first_candidate = Some((off, hdr));
            }
            let has_vbr = parse_vbr_tag(scan_buf, off, hdr).is_some();
            let next_matches = off + hdr.frame_len + 4 <= scan_buf.len()
                && parse_mpeg_frame_header(scan_buf, off + hdr.frame_len).is_some_and(|next| {
                    next.version_bits == hdr.version_bits && next.sample_rate == hdr.sample_rate
                });
            if has_vbr || next_matches {
                chosen = Some((off, hdr));
                break;
            }
        }
        off += 1;
    }

    if let Some((frame_off, hdr)) = chosen.or(first_candidate) {
        let audio_start = scan_base + frame_off as u64;
        info.sample_rate = Some(hdr.sample_rate);
        info.channels = Some(hdr.channels);
        if let Some(vbr) = parse_vbr_tag(scan_buf, frame_off, hdr) {
            let duration_s =
                (vbr.frames as f64) * (hdr.samples_per_frame as f64) / (hdr.sample_rate as f64);
            info.duration_s = Some(duration_s);
            // For LAME CBR `Info` frames, the metadata frame itself is often
            // encoded at a smaller bitrate than the audio (e.g. 56 vs 64 kbps);
            // take the audio bitrate from the next frame when available, else
            // compute average bitrate from byte count and duration (#1111).
            let next_cbr = if vbr.is_cbr_info {
                parse_mpeg_frame_header(scan_buf, frame_off + hdr.frame_len)
                    .filter(|n| {
                        n.version_bits == hdr.version_bits && n.sample_rate == hdr.sample_rate
                    })
                    .map(|n| n.bitrate_kbps)
            } else {
                None
            };
            let avg_kbps = if duration_s > 0.0 {
                let total_bytes = vbr
                    .bytes
                    .filter(|&b| b > 0)
                    .map(u64::from)
                    .unwrap_or_else(|| file_len.saturating_sub(audio_start));
                let kbps = ((total_bytes as f64) * 8.0 / (duration_s * 1000.0)).round() as u32;
                (kbps > 0).then_some(kbps)
            } else {
                None
            };
            info.bitrate_kbps = next_cbr.or(avg_kbps).or(Some(hdr.bitrate_kbps));
        } else {
            info.bitrate_kbps = Some(hdr.bitrate_kbps);
            info.duration_s = Some(
                (file_len.saturating_sub(audio_start)) as f64 * 8.0
                    / (hdr.bitrate_kbps as f64 * 1000.0),
            );
        }
    }
    Some((info, deferred))
}

/// Read movie headers by absolute offset. On a normal fast-start file all
/// reads hit the initial window. For a trailing `moov`, skip `mdat` without
/// reading it, even for a 64-bit box. Never allocate from a box length.
struct Mp4Reader<'a> {
    head: &'a [u8],
    /// Absent on the launch path. Request a post-frame job on the first miss.
    file: Option<&'a mut std::fs::File>,
    deferred: bool,
    /// Bound extra I/O even for an input with millions of tiny boxes.
    seeks_left: usize,
}

impl Mp4Reader<'_> {
    fn read<const N: usize>(&mut self, offset: u64) -> Option<[u8; N]> {
        if let Ok(start) = usize::try_from(offset)
            && let Some(bytes) = self.head.get(start..).and_then(|tail| tail.get(..N))
        {
            return bytes.try_into().ok();
        }
        let Some(file) = self.file.as_mut() else {
            self.deferred = true;
            return None;
        };
        self.seeks_left = self.seeks_left.checked_sub(1)?;
        let mut bytes = [0; N];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    /// A sample description starts with version/flags and an entry count.
    /// Keep each distinct sample type, including unfamiliar FourCCs. A
    /// container brand (e.g. `isom`) says nothing about the codecs inside.
    fn sample_entries(&mut self, body: u64, end: u64, info: &mut MediaInfo) {
        if end - body < 8 {
            return;
        }
        let Some(count) = self.read(body + 4) else {
            return;
        };
        let mut pos = body + 8;
        for _ in 0..u32::from_be_bytes(count).min(32) {
            if end - pos < 8 {
                break;
            }
            let Some(header) = self.read::<8>(pos) else {
                break;
            };
            let size = u64::from(be32(&header, 0).unwrap());
            if size < 8 || size > end - pos {
                break;
            }
            let fourcc = &header[4..];
            if fourcc
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b' ')
            {
                let codec = match fourcc {
                    b"avc1" => "H.264 (avc1)",
                    b"avc3" => "H.264 (avc3)",
                    b"hvc1" => "HEVC (hvc1)",
                    b"hev1" => "HEVC (hev1)",
                    b"av01" => "AV1 (av01)",
                    b"mp4a" => "mp4a",
                    _ => std::str::from_utf8(fourcc).unwrap().trim(),
                };
                if !codec.is_empty() {
                    let list = info.codec.get_or_insert_with(String::new);
                    if !list.split(", ").any(|s| s == codec) {
                        if !list.is_empty() {
                            list.push_str(", ");
                        }
                        list.push_str(codec);
                    }
                }
            }
            pos += size;
        }
    }

    /// Box sizes include their own header. Validate against the enclosing
    /// box before doing arithmetic on a declared length or descending.
    fn walk(&mut self, mut pos: u64, end: u64, info: &mut MediaInfo, depth: u8) {
        if depth > 6 {
            return;
        }
        while end - pos >= 8 && !self.deferred {
            let Some(header) = self.read::<8>(pos) else {
                break;
            };
            let (size, header_len) = match be32(&header, 0).unwrap() {
                0 => (end - pos, 8),
                1 if end - pos >= 16 => {
                    let Some(large) = self.read(pos + 8) else {
                        break;
                    };
                    (u64::from_be_bytes(large), 16)
                }
                n => (u64::from(n), 8),
            };
            if size < header_len || size > end - pos {
                break;
            }
            let body = pos + header_len;
            let next = pos + size;
            match &header[4..] {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                    self.walk(body, next, info, depth + 1)
                }
                b"stsd" => self.sample_entries(body, next, info),
                b"mvhd" if next - body >= 20 => {
                    let Some(mvhd) = self.read::<20>(body) else {
                        break;
                    };
                    let (scale, duration) = match mvhd[0] {
                        0 => (
                            be32(&mvhd, 12).unwrap(),
                            u64::from(be32(&mvhd, 16).unwrap()),
                        ),
                        1 if next - body >= 32 => {
                            let Some(times) = self.read::<12>(body + 20) else {
                                break;
                            };
                            (
                                be32(&times, 0).unwrap(),
                                u64::from_be_bytes(times[4..].try_into().unwrap()),
                            )
                        }
                        _ => {
                            pos = next;
                            continue;
                        }
                    };
                    if scale != 0 {
                        info.duration_s = Some(duration as f64 / f64::from(scale));
                    }
                }
                b"tkhd" if next - body >= 84 => {
                    let Some(dims) = self.read::<8>(next - 8) else {
                        break;
                    };
                    let w = be32(&dims, 0).unwrap() >> 16;
                    let h = be32(&dims, 4).unwrap() >> 16;
                    if w > 0 && h > 0 {
                        info.width = Some(w);
                        info.height = Some(h);
                    }
                }
                _ => {}
            }
            pos = next;
        }
    }
}

/// Only let the optional tools open local media, never playlists, network
/// protocols or arbitrary demuxers selected by misleading file contents.
const INPUT_FORMATS: &str =
    "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,ogg,avi,mp3,flac,wav,aiff,mpegts,aac";

/// Runs after the first frame. Keep the header card if the tools are absent,
/// a timeout fires, or the probe produces unusable output.
pub fn details(
    path: &Path,
    mut info: MediaInfo,
    more: bool,
    unwanted: &AtomicBool,
) -> Option<MediaInfo> {
    if unwanted.load(Ordering::Relaxed) {
        return None;
    }
    if more {
        info = probe(path)?;
    }
    let path = std::path::absolute(path).ok()?;
    if let Some(bytes) = stream_metadata(&path, unwanted) {
        apply_stream_metadata(&mut info, &bytes);
    }
    if unwanted.load(Ordering::Relaxed) {
        return None;
    }
    if info.width.is_some()
        && let Ok(scratch) = crate::paths::media_scratch_dir()
    {
        info.poster = poster_frame(&path, &scratch, unwanted);
    }
    Some(info)
}

fn stream_metadata(path: &Path, unwanted: &AtomicBool) -> Option<Vec<u8>> {
    let ran = crate::proc::Bounded {
        stdout: crate::proc::Keep::All { cap: 256 * 1024 },
        stderr: crate::proc::Keep::Nothing,
        apart: crate::proc::Apart::No,
        limit: std::time::Duration::from_secs(2),
        retry_busy: false,
    }
    .run_unless(
        crate::proc::command("ffprobe")
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                INPUT_FORMATS,
                "-of",
                "json",
                "-show_entries",
                "format=duration,bit_rate:stream=codec_type,codec_name,width,height,avg_frame_rate,sample_rate,channels:stream_tags=language:stream_disposition=attached_pic",
                "-i",
            ])
            .arg(path),
        unwanted,
    )?.ok()?;
    ran.status.success().then(|| ran.stdout.into_bytes())
}

/// ffprobe returns some numbers as JSON strings and others as numbers.
/// Treat malformed and "N/A" fields as missing, retaining the header value.
fn number(v: &serde_json::Value) -> Option<u32> {
    v.as_u64()
        .and_then(|n| n.try_into().ok())
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
}

fn rate(value: &str) -> Option<f64> {
    let (n, d) = value.split_once('/')?;
    let fps = n.parse::<f64>().ok()? / d.parse::<f64>().ok()?;
    (fps.is_finite() && fps > 0.).then_some(fps)
}

/// Only copy identifiers into synthesized Markdown, never arbitrary metadata
/// from the container (such as a stream title or a path).
fn identifier(value: &serde_json::Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn apply_stream_metadata(info: &mut MediaInfo, bytes: &[u8]) {
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let format = &data["format"];
    let duration = &format["duration"];
    if let Some(d) = duration
        .as_f64()
        .or_else(|| duration.as_str()?.parse().ok())
        && d.is_finite()
        && d > 0.0
    {
        info.duration_s = Some(d);
    }
    if let Some(bits) = number(&format["bit_rate"]) {
        info.bitrate_kbps = Some(bits.div_ceil(1000));
    }
    let Some(streams) = data["streams"].as_array() else {
        return;
    };
    let mut codecs = Vec::new();
    let mut rows = Vec::new();
    for (index, stream) in streams.iter().enumerate() {
        let Some(kind) = identifier(&stream["codec_type"]) else {
            continue;
        };
        let codec = identifier(&stream["codec_name"]).unwrap_or("unknown");
        let mut fields = vec![codec.to_owned()];
        let cover = stream["disposition"]["attached_pic"] == 1;
        if !cover
            && matches!(kind, "video" | "audio")
            && codec != "unknown"
            && !codecs.contains(&codec)
        {
            codecs.push(codec);
        }
        if kind == "video" {
            if let (Some(w), Some(h)) = (number(&stream["width"]), number(&stream["height"])) {
                fields.push(format!("{w} x {h}"));
                if !cover {
                    info.width.get_or_insert(w);
                    info.height.get_or_insert(h);
                }
            }
            if !cover && let Some(fps) = stream["avg_frame_rate"].as_str().and_then(rate) {
                fields.push(format!(
                    "{} fps",
                    format!("{fps:.3}")
                        .trim_end_matches('0')
                        .trim_end_matches('.')
                ));
            }
        } else if kind == "audio" {
            if let Some(hz) = number(&stream["sample_rate"]) {
                info.sample_rate.get_or_insert(hz);
                fields.push(format!("{hz} Hz"));
            }
            if let Some(ch) = number(&stream["channels"]).and_then(|n| u16::try_from(n).ok()) {
                info.channels.get_or_insert(ch);
                fields.push(format!("{ch} ch"));
            }
        }
        if let Some(lang) = identifier(&stream["tags"]["language"]).filter(|s| *s != "und") {
            fields.push(lang.to_owned());
        }
        let label = if cover { "cover" } else { kind };
        rows.push((format!("{label} {}", index + 1), fields.join(" · ")));
    }
    if !codecs.is_empty() {
        info.codec = Some(codecs.join(", "));
    }
    info.streams = rows;
}

/// Render a header-only or enriched info card. All subprocesses run on the
/// worker, so opening or repainting the card never waits for ffmpeg.
pub fn to_markdown(path: &Path, info: &MediaInfo) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut md = format!(
        "# {name}

"
    );
    md.push_str(
        "|property|value|
|---|---|
",
    );
    md.push_str(&format!(
        "|format|{}|
",
        info.format
    ));
    let esc = |t: &str| t.replace('\\', "\\\\").replace('|', "\\|");
    if let Some(c) = &info.codec {
        md.push_str(&format!(
            "|codec|{}|
",
            esc(c)
        ));
    }
    if let Some(d) = info.duration_s {
        let m = (d / 60.0).floor() as u64;
        md.push_str(&format!(
            "|duration|{m}:{:04.1}|
",
            d - (m as f64) * 60.0
        ));
    }
    if let (Some(w), Some(h)) = (info.width, info.height) {
        md.push_str(&format!(
            "|dimensions|{w} x {h}|
"
        ));
    }
    if let Some(r) = info.sample_rate {
        md.push_str(&format!(
            "|sample rate|{r} Hz|
"
        ));
    }
    if let Some(c) = info.channels {
        md.push_str(&format!(
            "|channels|{c}|
"
        ));
    }
    if let Some(b) = info.bitrate_kbps {
        md.push_str(&format!(
            "|bitrate|{b} kbps|
"
        ));
    }
    if let Ok(meta) = std::fs::metadata(path) {
        md.push_str(&format!(
            "|size|{} bytes|
",
            meta.len()
        ));
    }
    for (k, v) in info.streams.iter().chain(&info.tags) {
        // Escape pipes/backslashes (#202 review): tag text is arbitrary
        // and must not restructure the synthesised table.
        md.push_str(&format!(
            "|{}|{}|
",
            esc(k),
            esc(v)
        ));
    }
    md.push('\n');
    // Poster frame for video files, when ffmpeg exists.
    if let Some(poster) = &info.poster {
        md.push_str(&format!(
            "![poster]({})

",
            poster.display()
        ));
    }
    md.push_str(
        "Playback is not available in a terminal. Media: Open in System Player (palette) hands the file to your OS.\n",
    );
    md
}

/// How long ffmpeg may take to pull a video's poster frame.
const POSTER_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Maximum encoded PNG bytes accepted from ffmpeg on stdout for a poster frame.
const MAX_POSTER_BYTES: usize = 32 * 1024 * 1024;

fn poster_frame(path: &Path, scratch: &Path, unwanted: &AtomicBool) -> Option<std::path::PathBuf> {
    use std::hash::{Hash as _, Hasher as _};
    crate::paths::ensure_private_dir(scratch).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    let meta = std::fs::metadata(path).ok()?;
    meta.len().hash(&mut h);
    // mtime joins the key (#202 review): a re-encode landing at the
    // same byte length must not serve a stale poster forever.
    if let Ok(m) = meta.modified()
        && let Ok(d) = m.duration_since(std::time::UNIX_EPOCH)
    {
        d.as_nanos().hash(&mut h);
    }
    let out = scratch.join(format!("poster-{:016x}.png", h.finish()));
    // Never follow symlinks when checking the cache: a planted poster symlink
    // would otherwise redirect reads to an arbitrary victim file.
    match std::fs::symlink_metadata(&out) {
        Ok(m) if m.file_type().is_symlink() => return None,
        Ok(m) if m.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                // SAFETY: geteuid has no preconditions and cannot fail.
                if m.uid() != unsafe { libc::geteuid() } {
                    return None;
                }
            }
            return Some(out);
        }
        Ok(_) => return None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    // Bounded (#202 review): a wedged ffmpeg is killed at the limit, so it
    // cannot stall the open. First open of a given video only - the poster
    // is hash-cached thereafter. ffmpeg writes PNG bytes to stdout rather than
    // opening a path on disk (`-y <path>` follows symlinks), and croft writes
    // the file itself with O_CREAT|O_EXCL (mode 0600) inside the verified
    // 0700 scratch directory.
    let mut png = Vec::new();
    for seek in ["1", "0"] {
        let ran = crate::proc::Bounded {
            stdout: crate::proc::Keep::All {
                cap: MAX_POSTER_BYTES,
            },
            stderr: crate::proc::Keep::Nothing,
            apart: crate::proc::Apart::No,
            limit: POSTER_LIMIT,
            retry_busy: false,
        }
        .run_unless(
            std::process::Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "quiet",
                    "-protocol_whitelist",
                    "file",
                    "-format_whitelist",
                    INPUT_FORMATS,
                    "-ss",
                    seek,
                    "-i",
                ])
                .arg(path)
                .args([
                    "-frames:v",
                    "1",
                    "-f",
                    "image2pipe",
                    "-vcodec",
                    "png",
                    "pipe:1",
                ]),
            unwanted,
        )?
        .ok()?;
        if !ran.status.success() {
            return None;
        }
        png = ran.stdout.into_bytes();
        if png.starts_with(b"\x89PNG\r\n\x1a\n") {
            break;
        }
    }
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    crate::paths::write_private_no_follow(scratch, &out, &png).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn truncated_mp3_and_mp4_headers_do_not_crash() {
        let tmp = tempfile::tempdir().unwrap();
        let mp3 = tmp.path().join("x.mp3");
        std::fs::write(&mp3, b"ID3\x03\x00").unwrap();
        assert!(probe(&mp3).is_some());
        // ftyp, then moov holding a version-1 mvhd with only 20 body bytes.
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&16u32.to_be_bytes());
        mp4.extend_from_slice(b"ftypisom\0\0\0\0");
        let mvhd_body = [&[1u8][..], &[0u8; 19][..]].concat();
        let mvhd_len = 8 + mvhd_body.len() as u32;
        mp4.extend_from_slice(&(8 + mvhd_len).to_be_bytes());
        mp4.extend_from_slice(b"moov");
        mp4.extend_from_slice(&mvhd_len.to_be_bytes());
        mp4.extend_from_slice(b"mvhd");
        mp4.extend_from_slice(&mvhd_body);
        let path = tmp.path().join("x.mp4");
        std::fs::write(&path, &mp4).unwrap();
        let info = probe(&path).unwrap();
        assert_eq!(info.duration_s, None);
    }

    #[test]
    fn wav_header_yields_duration_and_rates() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.wav");
        let mut f = std::fs::File::create(&p).unwrap();
        let sample_rate = 8000u32;
        let byte_rate = sample_rate * 2;
        let data = vec![0u8; (byte_rate * 2) as usize]; // 2 seconds
        let mut hdr = Vec::new();
        hdr.extend_from_slice(b"RIFF");
        hdr.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        hdr.extend_from_slice(b"WAVEfmt ");
        hdr.extend_from_slice(&16u32.to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes());
        hdr.extend_from_slice(&sample_rate.to_le_bytes());
        hdr.extend_from_slice(&byte_rate.to_le_bytes());
        hdr.extend_from_slice(&2u16.to_le_bytes());
        hdr.extend_from_slice(&16u16.to_le_bytes());
        hdr.extend_from_slice(b"data");
        hdr.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.write_all(&hdr).unwrap();
        f.write_all(&data).unwrap();
        let info = probe(&p).unwrap();
        assert_eq!(info.sample_rate, Some(8000));
        assert_eq!(info.channels, Some(1));
        assert!((info.duration_s.unwrap() - 2.0).abs() < 0.01);
    }

    #[test]
    fn flac_streaminfo_parses() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.flac");
        let mut b = Vec::new();
        b.extend_from_slice(b"fLaC");
        b.extend_from_slice(&[0x80, 0, 0, 34]); // last block, STREAMINFO, len 34
        let mut si = [0u8; 34];
        // sample rate 44100 = 0xAC44 -> bits [10..12]+high nibble of 12
        si[10] = 0x0A;
        si[11] = 0xC4;
        si[12] = 0x40 | ((2 - 1) << 1); // stereo
        // total samples = 44100 (1 second)
        si[14] = 0x00;
        si[15] = 0x00;
        si[16] = 0xAC;
        si[17] = 0x44;
        b.extend_from_slice(&si);
        std::fs::write(&p, &b).unwrap();
        let info = probe(&p).unwrap();
        assert_eq!(info.sample_rate, Some(44100));
        assert_eq!(info.channels, Some(2));
        assert!((info.duration_s.unwrap() - 1.0).abs() < 0.001);
    }

    #[test]
    fn mp3_id3_tags_and_frame_header_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.mp3");
        let mut b = Vec::new();
        let title = b"Song Name";
        let frame_size = 1 + title.len();
        let tag_size = 10 + frame_size;
        b.extend_from_slice(b"ID3\x03\x00\x00");
        b.extend_from_slice(&[
            ((tag_size >> 21) & 0x7f) as u8,
            ((tag_size >> 14) & 0x7f) as u8,
            ((tag_size >> 7) & 0x7f) as u8,
            (tag_size & 0x7f) as u8,
        ]);
        b.extend_from_slice(b"TIT2");
        b.extend_from_slice(&(frame_size as u32).to_be_bytes());
        b.extend_from_slice(&[0, 0]);
        b.push(0);
        b.extend_from_slice(title);
        // pad to declared tag size then a 128kbps 44.1k frame header
        while b.len() < 10 + tag_size {
            b.push(0);
        }
        b.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        b.extend_from_slice(&vec![0u8; 32000]); // ~2s at 128kbps
        std::fs::write(&p, &b).unwrap();
        let info = probe(&p).unwrap();
        assert_eq!(info.bitrate_kbps, Some(128));
        assert_eq!(info.sample_rate, Some(44100));
        assert!(
            info.tags
                .iter()
                .any(|(k, v)| k == "title" && v == "Song Name")
        );
        assert!((info.duration_s.unwrap() - 2.0).abs() < 0.1);
    }

    fn mp4_movie() -> Vec<u8> {
        let mut mvhd = vec![0u8; 108];
        mvhd[..4].copy_from_slice(&108u32.to_be_bytes());
        mvhd[4..8].copy_from_slice(b"mvhd");
        // version 0: timescale at body[12..16], duration at [16..20]
        mvhd[8 + 12..8 + 16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[8 + 16..8 + 20].copy_from_slice(&5000u32.to_be_bytes());
        let mut tkhd = vec![0u8; 100];
        tkhd[..4].copy_from_slice(&100u32.to_be_bytes());
        tkhd[4..8].copy_from_slice(b"tkhd");
        let bl = 100 - 8;
        tkhd[8 + bl - 8..8 + bl - 4].copy_from_slice(&(640u32 << 16).to_be_bytes());
        tkhd[8 + bl - 4..].copy_from_slice(&(480u32 << 16).to_be_bytes());
        let trak_len = 8 + tkhd.len();
        let moov_len = 8 + mvhd.len() + trak_len;
        let mut b = Vec::new();
        b.extend_from_slice(&(moov_len as u32).to_be_bytes());
        b.extend_from_slice(b"moov");
        b.extend_from_slice(&mvhd);
        b.extend_from_slice(&(trak_len as u32).to_be_bytes());
        b.extend_from_slice(b"trak");
        b.extend_from_slice(&tkhd);
        b
    }

    const FTYP: &[u8] = b"\0\0\0\x10ftypisom\0\0\0\0";

    #[test]
    fn mp4_mvhd_and_tkhd_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.mp4");
        let b = [FTYP, &mp4_movie()].concat();
        std::fs::write(&p, &b).unwrap();
        let info = probe(&p).unwrap();
        assert!((info.duration_s.unwrap() - 5.0).abs() < 0.001);
        assert_eq!(info.width, Some(640));
        assert_eq!(info.height, Some(480));
    }

    #[test]
    fn mp4_skips_media_data_and_defers_only_out_of_window_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("video.mov");
        for large in [false, true] {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(FTYP).unwrap();
            let len = 1u32 << 20;
            f.write_all(&if large { 1u32 } else { len }.to_be_bytes())
                .unwrap();
            f.write_all(b"mdat").unwrap();
            if large {
                f.write_all(&u64::from(len).to_be_bytes()).unwrap();
            }
            f.seek(SeekFrom::Start(FTYP.len() as u64 + u64::from(len)))
                .unwrap();
            f.write_all(b"\0\0\0\x08free").unwrap();
            f.write_all(&mp4_movie()).unwrap();
            let (partial, needs_followup) = probe_deferred(&path, true).unwrap();
            assert!(needs_followup && partial.duration_s.is_none());
            let (complete, pending) = probe_deferred(&path, false).unwrap();
            assert!(!pending);
            assert_eq!(complete.duration_s, Some(5.0));
            assert_eq!((complete.width, complete.height), (Some(640), Some(480)));
        }
        // A fast-start movie followed by a to-EOF mdat needs no tail read.
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(FTYP).unwrap();
        f.write_all(&mp4_movie()).unwrap();
        f.write_all(b"\0\0\0\0mdat").unwrap();
        f.set_len(1 << 20).unwrap();
        let (info, pending) = probe_deferred(&path, true).unwrap();
        assert_eq!(info.duration_s, Some(5.0));
        assert!(!pending);
    }

    #[test]
    fn mp4_honours_extended_and_to_end_boxes_and_rejects_invalid_lengths() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sound.m4a");
        let movie = mp4_movie();
        let mut large = b"\0\0\0\x01moov".to_vec();
        large.extend_from_slice(&(movie.len() as u64 + 8).to_be_bytes());
        for header in [b"\0\0\0\0moov".as_slice(), &large] {
            std::fs::write(&path, [FTYP, header, &movie[8..]].concat()).unwrap();
            assert_eq!(probe(&path).unwrap().duration_s, Some(5.0));
        }
        for bad in [
            b"\0\0\0\0mdat".as_slice(),
            b"\0\0\0\x07mdat",
            b"\0\0\0\x01mdat\xff\xff\xff\xff\xff\xff\xff\xff",
            b"\0\0\0\x01mdat\0\0\0\0\0\0\0\x08",
        ] {
            std::fs::write(&path, [FTYP, bad, &movie].concat()).unwrap();
            assert_eq!(probe(&path).unwrap().duration_s, None);
        }
    }

    #[test]
    fn mp4_checks_parent_extent_and_reads_version_one_duration() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("movie.mp4");
        let mut bytes = [FTYP, b"\0\0\0\x30moov\0\0\0\x28mvhd"].concat();
        bytes.push(1);
        bytes.extend_from_slice(&[0; 19]);
        bytes.extend_from_slice(&1_000_000u32.to_be_bytes());
        bytes.extend_from_slice(&5_000_000_000u64.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(probe(&path).unwrap().duration_s, Some(5000.0));
        // The same mvhd now crosses its parent's boundary by a single byte.
        bytes[FTYP.len() + 3] -= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(probe(&path).unwrap().duration_s, None);
    }

    #[test]
    fn sniffed_containers_keep_a_useful_card_without_ffprobe() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("recording.bin");
        for (bytes, format, codec) in [
            (b"\x1a\x45\xdf\xa3\x87matroska".as_slice(), "Matroska", None),
            (b"\x1a\x45\xdf\xa3\x84webm", "WebM", None),
            (b"OggS\0\0\x01vorbis", "Ogg", Some("Vorbis")),
            (b"OggS\0\0OpusHead", "Ogg", Some("Opus")),
            (b"RIFF\0\0\0\0AVI ", "AVI", None),
            (b"FORM\0\0\0\0AIFC", "AIFF", None),
            (b"\xff\xf1\x50\x40\0\x80\xfc", "ADTS", Some("AAC")),
        ] {
            assert!(has_media_magic(bytes));
            std::fs::write(&p, bytes).unwrap();
            let info = probe(&p).unwrap();
            assert_eq!(info.format, format);
            assert_eq!(info.codec.as_deref(), codec);
        }
        assert!(!has_media_magic(b"RIFF\0\0\0\0WEBP"));
        assert!(!has_media_magic(b"\0\0\0\x20ftypavif"));
        assert!(!has_media_magic(b"let ftype = 'audio';"));
        assert!(extension_is_media("OpUs") && extension_is_media("M4B"));
    }

    #[test]
    fn mp4_codec_comes_from_each_sample_description_and_never_from_the_brand() {
        fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("clip.mp4");
        std::fs::write(&path, [FTYP, &mp4_movie()].concat()).unwrap();
        assert!(probe(&path).unwrap().codec.is_none());
        let mut tracks = Vec::new();
        for fourcc in [b"avc1", b"mp4a", b"avc1", b"ABCD"] {
            let mut bytes = b"\0\0\0\0\0\0\0\x01".to_vec();
            bytes.extend(boxed(fourcc, &[0; 8]));
            for kind in [b"stsd", b"stbl", b"minf", b"mdia", b"trak"] {
                bytes = boxed(kind, &bytes);
            }
            tracks.extend(bytes);
        }
        std::fs::write(&path, [FTYP, &boxed(b"moov", &tracks)].concat()).unwrap();
        let info = probe(&path).unwrap();
        assert_eq!(info.codec.as_deref(), Some("H.264 (avc1), mp4a, ABCD"));
    }

    #[test]
    fn ffprobe_reports_streams_and_ignores_invalid_fields_and_cover_art() {
        let mut info = MediaInfo {
            duration_s: Some(45.),
            ..Default::default()
        };
        apply_stream_metadata(&mut info, b"not JSON");
        apply_stream_metadata(
            &mut info,
            br#"{
          "format":{"duration":"N/A","bit_rate":"512000"},
          "streams":[
            {"codec_type":"video","codec_name":"mjpeg","width":32,"height":32,
                "disposition":{"attached_pic":1}},
            {"codec_type":"video","codec_name":"h264","width":1280,"height":720,
                "avg_frame_rate":"30000/1001","tags":{"language":"und"}},
            {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2,
                "tags":{"language":"eng"}},
            {"codec_type":"subtitle","codec_name":"subrip","tags":{"language":"bad|row"}},
            {"codec_type":"audio","codec_name":"aac"}
          ]
        }"#,
        );
        assert_eq!(info.codec.as_deref(), Some("h264, aac"));
        assert_eq!((info.width, info.height), (Some(1280), Some(720)));
        assert_eq!(info.duration_s, Some(45.));
        assert_eq!(info.bitrate_kbps, Some(512));
        let md = to_markdown(Path::new("clip.mkv"), &info);
        assert!(
            md.contains("|video 2|h264 · 1280 x 720 · 29.97 fps|"),
            "{md}"
        );
        assert!(md.contains("|audio 3|aac · 48000 Hz · 2 ch · eng|"), "{md}");
        assert!(
            md.contains("|subtitle 4|subrip|") && !md.contains("bad|row"),
            "{md}"
        );
        assert!(rate("0/0").is_none() && rate("1/0").is_none());
        assert!(details(Path::new("unused"), info, false, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn junk_is_not_media() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x.mp3");
        std::fs::write(&p, b"nothing here").unwrap();
        assert!(probe(&p).is_none());
    }

    /// #1111: VBR MP3 with a Xing header uses frame count for duration and
    /// average bitrate instead of dividing file size by the Xing frame bitrate.
    #[test]
    fn mp3_vbr_xing_and_lame_cbr_info_frames_compute_accurate_duration_and_bitrate() {
        let tmp = tempfile::tempdir().unwrap();

        // 1) VBR MPEG-1 stereo (44100 Hz, 1152 samples/frame): 1150 frames ≈ 30.04 s,
        //    total audio bytes = 375_500 (~100 kbps), Xing header frame at 64 kbps.
        let p_vbr = tmp.path().join("vbr.mp3");
        let mut vbr = vec![0u8; 209]; // 64 kbps @ 44100 Hz frame = 208 B
        vbr[0..4].copy_from_slice(&[0xff, 0xfb, 0x50, 0x00]); // MPEG-1 L3, idx 5 (64k), 44100, stereo
        // Side info for MPEG-1 stereo = 32 -> Xing at +36
        vbr[36..40].copy_from_slice(b"Xing");
        vbr[40..44].copy_from_slice(&0x0000_0003u32.to_be_bytes()); // frames + bytes flags
        vbr[44..48].copy_from_slice(&1150u32.to_be_bytes());
        vbr[48..52].copy_from_slice(&375_500u32.to_be_bytes());
        std::fs::write(&p_vbr, &vbr).unwrap();
        let info = probe(&p_vbr).unwrap();
        assert_eq!(info.sample_rate, Some(44100));
        assert_eq!(info.channels, Some(2));
        let want_dur = 1150.0 * 1152.0 / 44100.0;
        assert!(
            (info.duration_s.unwrap() - want_dur).abs() < 0.01,
            "got {:?}",
            info.duration_s
        );
        assert_eq!(info.bitrate_kbps, Some(100));

        // 2) LAME CBR mono 64 kbps (125 s): first frame is 56 kbps `Info` at +21,
        //    second frame at +182 is 64 kbps audio.
        let p_cbr = tmp.path().join("cbr_lame.mp3");
        let frames_125s = (125.0_f64 * 44100.0 / 1152.0).round() as u32; // 4785 frames
        let frame0_len = 144 * 56_000 / 44100; // 182 B
        let mut cbr = vec![0u8; frame0_len + 208];
        // MPEG-1 L3, idx 4 (56 kbps), 44100 Hz, mono (0xC0)
        cbr[0..4].copy_from_slice(&[0xff, 0xfb, 0x40, 0xc0]);
        cbr[21..25].copy_from_slice(b"Info");
        cbr[25..29].copy_from_slice(&0x0000_0001u32.to_be_bytes()); // frames flag
        cbr[29..33].copy_from_slice(&frames_125s.to_be_bytes());
        // Second frame at +182: MPEG-1 L3, idx 5 (64 kbps), 44100 Hz, mono
        cbr[frame0_len..frame0_len + 4].copy_from_slice(&[0xff, 0xfb, 0x50, 0xc0]);
        std::fs::write(&p_cbr, &cbr).unwrap();
        let cbr_info = probe(&p_cbr).unwrap();
        assert_eq!(cbr_info.sample_rate, Some(44100));
        assert_eq!(cbr_info.channels, Some(1));
        assert_eq!(cbr_info.bitrate_kbps, Some(64));
        assert!(
            (cbr_info.duration_s.unwrap() - 125.0).abs() < 0.1,
            "got {:?}",
            cbr_info.duration_s
        );
    }

    /// #1111: MPEG-2 Layer III (22050 Hz, 32 kbps, mono) uses MPEG-2 tables
    /// instead of MPEG-1 tables (which misread it as 44100 Hz / 96 kbps).
    #[test]
    fn mp3_mpeg2_22khz_uses_mpeg2_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("voice_22k.mp3");
        // MPEG-2 (`version=2`, `layer=1`, no CRC -> 0xf3), bitrate idx 4 (32 kbps in MPEG-2),
        // sample rate idx 0 (22050 Hz in MPEG-2), mono (0xc0).
        let mut b = vec![0u8; 40_000]; // 10 s at 32 kbps = 40,000 B
        b[0..4].copy_from_slice(&[0xff, 0xf3, 0x40, 0xc0]);
        std::fs::write(&p, &b).unwrap();
        let info = probe(&p).unwrap();
        assert_eq!(info.sample_rate, Some(22050));
        assert_eq!(info.bitrate_kbps, Some(32));
        assert_eq!(info.channels, Some(1));
        assert!(
            (info.duration_s.unwrap() - 10.0).abs() < 0.1,
            "got {:?}",
            info.duration_s
        );
    }

    /// #1111: MP3 with embedded cover art larger than `HEAD_BYTES` (512 KB)
    /// seeks past the ID3v2 tag to read the first audio frame.
    #[test]
    fn mp3_with_large_id3v2_cover_art_still_probes_audio_frame() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("cover_art.mp3");
        let tag_size: usize = 600 * 1024; // > 512 KB HEAD_BYTES
        let mut b = Vec::with_capacity(10 + tag_size + 32_000);
        b.extend_from_slice(b"ID3\x03\x00\x00");
        b.extend_from_slice(&[
            ((tag_size >> 21) & 0x7f) as u8,
            ((tag_size >> 14) & 0x7f) as u8,
            ((tag_size >> 7) & 0x7f) as u8,
            (tag_size & 0x7f) as u8,
        ]);
        b.resize(10 + tag_size, 0);
        // 128 kbps, 44100 Hz, stereo frame followed by 32,000 B (~2 s)
        b.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        b.resize(10 + tag_size + 32_000, 0);
        std::fs::write(&p, &b).unwrap();
        let (partial, deferred) = probe_deferred(&p, true).unwrap();
        assert!(
            deferred,
            "large ID3v2 tag must defer extra seek/read when defer_extra_io is true"
        );
        assert!(
            partial.sample_rate.is_none() && partial.duration_s.is_none(),
            "deferred probe returns the partial card without blocking on extra disk I/O"
        );
        let (info, deferred) = probe_deferred(&p, false).unwrap();
        assert!(!deferred);
        assert_eq!(info.sample_rate, Some(44100));
        assert_eq!(info.bitrate_kbps, Some(128));
        assert!(
            (info.duration_s.unwrap() - 2.0).abs() < 0.1,
            "got {:?}",
            info.duration_s
        );
    }

    /// #1111: 24-bit WAV with `WAVE_FORMAT_EXTENSIBLE` (`0xFFFE`) resolves its
    /// SubFormat GUID instead of reporting `format tag 65534`.
    #[test]
    fn wav_extensible_resolves_subformat_guid() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("tone24.wav");
        let sample_rate = 48_000u32;
        let byte_rate = sample_rate * 3; // 24-bit mono
        let data_len = byte_rate * 2; // 2 seconds
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(4 + 8 + 40 + 8 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&0xfffeu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&sample_rate.to_le_bytes());
        b.extend_from_slice(&byte_rate.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes()); // block align
        b.extend_from_slice(&24u16.to_le_bytes()); // bits per sample
        b.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        b.extend_from_slice(&24u16.to_le_bytes()); // valid bits
        b.extend_from_slice(&4u32.to_le_bytes()); // channel mask
        // SubFormat GUID: PCM (0x0001) + KSDATAFORMAT_SUBTYPE tail
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&WAVE_SUBFORMAT_GUID_TAIL);
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.resize(b.len() + data_len as usize, 0);
        std::fs::write(&p, &b).unwrap();
        let info = probe(&p).unwrap();
        assert_eq!(info.codec.as_deref(), Some("PCM (extensible)"));
        assert_eq!(info.sample_rate, Some(48_000));
        assert_eq!(info.channels, Some(1));
        assert!((info.duration_s.unwrap() - 2.0).abs() < 0.01);
    }

    #[cfg(unix)]
    #[test]
    fn poster_frame_refuses_symlinked_scratch_and_planted_poster_symlink() {
        use std::hash::{Hash as _, Hasher as _};
        let tmp = tempfile::tempdir().unwrap();
        let clip = tmp.path().join("clip.mp4");
        std::fs::write(&clip, b"not-a-video").unwrap();
        let victim = tmp.path().join("notes.md");
        std::fs::write(&victim, "# victim notes\n").unwrap();

        let meta = std::fs::metadata(&clip).unwrap();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        clip.hash(&mut h);
        meta.len().hash(&mut h);
        if let Ok(m) = meta.modified()
            && let Ok(d) = m.duration_since(std::time::UNIX_EPOCH)
        {
            d.as_nanos().hash(&mut h);
        }
        let key = h.finish();

        // Case 1: planted poster symlink must never be accepted as a cache hit.
        let scratch = tmp.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let poster_link = scratch.join(format!("poster-{key:016x}.png"));
        std::os::unix::fs::symlink(&victim, &poster_link).unwrap();
        assert!(
            poster_frame(&clip, &scratch, &AtomicBool::new(false)).is_none(),
            "planted poster symlink must not redirect reads"
        );
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "# victim notes\n"
        );

        // Case 2: symlinked scratch dir must be refused.
        let real_dir = tmp.path().join("real-dir");
        std::fs::create_dir(&real_dir).unwrap();
        let sym_scratch = tmp.path().join("sym-scratch");
        std::os::unix::fs::symlink(&real_dir, &sym_scratch).unwrap();
        assert!(poster_frame(&clip, &sym_scratch, &AtomicBool::new(false)).is_none());
    }

    #[test]
    fn probe_bytes_uses_already_read_slice_and_defers_full_probe_when_truncated() {
        let avi_head = b"RIFF\0\0\0\0AVI ";
        let (info, more) = probe_bytes(avi_head, 64 << 20).expect("large AVI head");
        assert_eq!(info.format, "AVI");
        assert!(more, "truncated head of a large file must defer full probe");

        let (info, more) = probe_bytes(avi_head, avi_head.len() as u64).expect("complete AVI");
        assert_eq!(info.format, "AVI");
        assert!(!more, "complete bytes need no reread before ffprobe/poster");

        let mp4 = [FTYP, &mp4_movie()].concat();
        let (info, more) = probe_bytes(&mp4, mp4.len() as u64).expect("complete MP4");
        assert_eq!(info.width, Some(640));
        assert_eq!(info.height, Some(480));
        assert!(!more);

        let (info, more) = probe_bytes(FTYP, 1024 * 1024).expect("truncated MP4 head");
        assert_eq!(info.format, "MP4/MOV container");
        assert!(more, "truncated MP4 head must defer full probe");
    }
}

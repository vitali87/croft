//! Size-capped decompression helpers shared by the archive browser and
//! binary provision installers.

/// The uncompressed size an xz stream declares in its index, read from the
/// stream footer without decoding anything, or `None` when the footer or
/// index cannot be read. Only a single-stream file is understood, which is
/// what `xz` and cargo-dist produce; a concatenation of streams reads as
/// unreadable and is refused by the caller, on the conservative side.
pub fn xz_declared_size(bytes: &[u8]) -> Option<u64> {
    // Stream footer, last 12 bytes: CRC32, backward size (index size / 4 - 1),
    // stream flags, "YZ". The index precedes it: 0x00, a record count, then
    // per record the unpadded and uncompressed sizes as 7-bit varints.
    let n = bytes.len();
    if n < 12 || &bytes[n - 2..] != b"YZ" {
        return None;
    }
    let backward = u32::from_le_bytes(bytes[n - 8..n - 4].try_into().ok()?) as usize;
    let index_size = backward.checked_add(1)?.checked_mul(4)?;
    let index_start = n.checked_sub(12)?.checked_sub(index_size)?;
    let index = &bytes[index_start..n - 12];
    if index.first() != Some(&0) {
        return None;
    }
    let mut pos = 1;
    let records = xz_varint(index, &mut pos)?;
    let mut total: u64 = 0;
    for _ in 0..records {
        let _unpadded = xz_varint(index, &mut pos)?;
        total = total.checked_add(xz_varint(index, &mut pos)?)?;
    }
    Some(total)
}

/// One xz multibyte integer: little-endian 7-bit groups, high bit continues.
fn xz_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for i in 0..9 {
        let b = *buf.get(*pos)?;
        *pos += 1;
        value |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// A `Write` sink that refuses to grow past `cap`: nothing past the ceiling
/// is kept, so nothing past it can reach the disk. It bounds what is
/// unpacked, not the decoder's own buffering; the declared-size check in
/// `extract_tar_xz_capped` is what keeps an oversize stream from being
/// decoded at all.
pub struct Capped {
    pub buf: Vec<u8>,
    pub cap: u64,
}

impl std::io::Write for Capped {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if (self.buf.len() as u64).saturating_add(data.len() as u64) > self.cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("decompressed data exceeds the {}-byte ceiling", self.cap),
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

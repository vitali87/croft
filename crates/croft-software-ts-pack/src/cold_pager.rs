//! Runtime bridge to `src/cold_pager.c`: fast C zstd decompression for
//! bundled tree-sitter parse tables and demand-paged cold ELF segment support.

unsafe extern "C" {
    fn croft_cold_pager_reinstall();
    fn croft_cold_pager_trigger_prewarm();
    fn croft_zstd_decompress(dst: *mut u8, dst_cap: usize, src: *const u8, src_len: usize)
    -> usize;
    fn croft_lzma1_decompress(
        dst: *mut u8,
        dst_len: usize,
        src: *const u8,
        src_len: usize,
    ) -> usize;
}

/// Re-installs the cold-segment SIGSEGV demand pager after Rust's
/// `std::rt::lang_start_internal` registers its stack-overflow handler,
/// chaining any non-cold fault back to Rust's handler. Zero-cost no-op on
/// unpacked binaries.
#[inline(always)]
pub fn reinstall_after_rust_init() {
    unsafe { croft_cold_pager_reinstall() };
}

/// Wakes the background prewarmer thread (when running a packed binary) so
/// warm TUI code and read-only data decompress on another core in parallel
/// with startup. Zero-cost no-op on unpacked binaries.
#[inline(always)]
pub fn trigger_prewarm() {
    unsafe { croft_cold_pager_trigger_prewarm() };
}

/// Decompresses a single zstd frame `src` into `dst` using the bundled C zstd
/// decoder (~1.5 GB/s). Returns the exact decompressed byte count on success.
pub(crate) fn decompress_zstd(src: &[u8], dst: &mut [u8]) -> Result<usize, ()> {
    let n = unsafe { croft_zstd_decompress(dst.as_mut_ptr(), dst.len(), src.as_ptr(), src.len()) };
    if n == usize::MAX { Err(()) } else { Ok(n) }
}

/// Decompresses a raw LZMA1 stream (prefixed with 1-byte LZMA properties) into
/// `dst` using the bundled zero-malloc C LZMA1 decoder.
pub(crate) fn decompress_lzma1(src: &[u8], dst: &mut [u8]) -> Result<usize, ()> {
    let n = unsafe { croft_lzma1_decompress(dst.as_mut_ptr(), dst.len(), src.as_ptr(), src.len()) };
    if n == usize::MAX { Err(()) } else { Ok(n) }
}

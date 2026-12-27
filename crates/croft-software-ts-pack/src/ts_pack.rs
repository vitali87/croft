//! Lazy zstd-compressed tree-sitter parse tables.
//!
//! Each grammar's static parse tables are serialized and compressed at build
//! time (`build_ts_pack.rs`) while `ts_lex`, `ts_lex_keywords`, and
//! `scanner.c` compile natively. On the first open of a language, its tables
//! are decompressed once into an 8-byte-aligned `'static` buffer and wired
//! into an ABI-exact `TSLanguage`, yielding zero startup cost and identical
//! steady-state parse throughput.

#![allow(clippy::too_many_arguments)]

use std::ffi::{c_char, c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;

use tree_sitter_language::LanguageFn;

#[repr(C)]
struct TSLanguageMetadata {
    major_version: u8,
    minor_version: u8,
    patch_version: u8,
}

#[repr(C)]
struct TSExternalScanner {
    states: *const bool,
    symbol_map: *const u16,
    create: Option<unsafe extern "C" fn() -> *mut c_void>,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    scan: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const bool) -> bool>,
    serialize: Option<unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_uint>,
    deserialize: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_uint)>,
}

/// Exact C ABI layout of `struct TSLanguage` (ABI 14 & 15, 288 bytes, align 8).
#[repr(C)]
struct TSLanguageRaw {
    abi_version: u32,
    symbol_count: u32,
    alias_count: u32,
    token_count: u32,
    external_token_count: u32,
    state_count: u32,
    large_state_count: u32,
    production_id_count: u32,
    field_count: u32,
    max_alias_sequence_length: u16,
    parse_table: *const u16,
    small_parse_table: *const u16,
    small_parse_table_map: *const u32,
    parse_actions: *const u8,
    symbol_names: *const *const c_char,
    field_names: *const *const c_char,
    field_map_slices: *const u32,
    field_map_entries: *const u8,
    symbol_metadata: *const u8,
    public_symbol_map: *const u16,
    alias_map: *const u16,
    alias_sequences: *const u16,
    lex_modes: *const u8,
    lex_fn: Option<unsafe extern "C" fn(*mut c_void, u16) -> bool>,
    keyword_lex_fn: Option<unsafe extern "C" fn(*mut c_void, u16) -> bool>,
    keyword_capture_token: u16,
    external_scanner: TSExternalScanner,
    primary_state_ids: *const u16,
    name: *const c_char,
    reserved_words: *const u16,
    max_reserved_word_set_size: u16,
    supertype_count: u32,
    supertype_symbols: *const u16,
    supertype_map_slices: *const u32,
    supertype_map_entries: *const u16,
    metadata: TSLanguageMetadata,
}

struct ExtScannerFns {
    create: unsafe extern "C" fn() -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    scan: unsafe extern "C" fn(*mut c_void, *mut c_void, *const bool) -> bool,
    serialize: unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_uint,
    deserialize: unsafe extern "C" fn(*mut c_void, *const c_char, c_uint),
}

fn unpack_cstr_ptrs(packed: &'static [u8], expected: usize) -> *const *const c_char {
    if packed.is_empty() || expected == 0 {
        return ptr::null();
    }
    let mut ptrs: Vec<*const c_char> = Vec::with_capacity(expected);
    let mut i = 0usize;
    while i < packed.len() && ptrs.len() < expected {
        if packed[i] == 0 {
            ptrs.push(ptr::null());
            i += 1;
        } else {
            i += 1;
            let start = i;
            while i < packed.len() && packed[i] != 0 {
                i += 1;
            }
            ptrs.push(packed[start..].as_ptr() as *const c_char);
            i += 1; // skip NUL
        }
    }
    Box::leak(ptrs.into_boxed_slice()).as_ptr()
}

fn inflate_language(
    blob: &[u8],
    lex_fn: unsafe extern "C" fn(*mut c_void, u16) -> bool,
    keyword_lex_fn: Option<unsafe extern "C" fn(*mut c_void, u16) -> bool>,
    ext_fns: Option<ExtScannerFns>,
) -> *const () {
    let hdr_word = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    let is_lzma1 = (hdr_word & 0x8000_0000) != 0;
    let raw_len = (hdr_word & 0x7FFF_FFFF) as usize;
    let words = raw_len.div_ceil(8);
    let mut aligned: Box<[u64]> = vec![0u64; words].into_boxed_slice();
    let dst: &mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(aligned.as_mut_ptr() as *mut u8, raw_len) };
    let decoded = if is_lzma1 {
        crate::cold_pager::decompress_lzma1(&blob[4..], dst)
    } else {
        crate::cold_pager::decompress_zstd(&blob[4..], dst)
    }
    .expect("bundled tree-sitter table decompression");
    assert_eq!(decoded, raw_len, "bundled tree-sitter table size mismatch");

    let leaked: &'static [u64] = Box::leak(aligned);
    let buf: &'static [u8] =
        unsafe { std::slice::from_raw_parts(leaked.as_ptr() as *const u8, raw_len) };

    let mut hdr = [0u32; 36];
    for (i, slot) in hdr.iter_mut().enumerate() {
        let o = i * 4;
        *slot = u32::from_ne_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
    }

    let mut sec_slices: [&'static [u8]; 21] = [&[]; 21];
    let mut off = 144usize;
    for i in 0..21 {
        off = (off + 7) & !7;
        let len = hdr[15 + i] as usize;
        sec_slices[i] = &buf[off..off + len];
        off += len;
    }

    let ptr_or_null = |s: &'static [u8]| -> *const u8 {
        if s.is_empty() {
            ptr::null()
        } else {
            s.as_ptr()
        }
    };

    let total_symbols = (hdr[1] + hdr[2]) as usize;
    let field_count = hdr[8] as usize;
    let meta_packed = hdr[13];

    let symbol_names = unpack_cstr_ptrs(sec_slices[19], total_symbols);
    let field_names = unpack_cstr_ptrs(sec_slices[20], field_count + 1);

    let external_scanner = match ext_fns {
        Some(f) => TSExternalScanner {
            states: ptr_or_null(sec_slices[11]) as *const bool,
            symbol_map: ptr_or_null(sec_slices[12]) as *const u16,
            create: Some(f.create),
            destroy: Some(f.destroy),
            scan: Some(f.scan),
            serialize: Some(f.serialize),
            deserialize: Some(f.deserialize),
        },
        None => TSExternalScanner {
            states: ptr_or_null(sec_slices[11]) as *const bool,
            symbol_map: ptr_or_null(sec_slices[12]) as *const u16,
            create: None,
            destroy: None,
            scan: None,
            serialize: None,
            deserialize: None,
        },
    };

    let lang = Box::new(TSLanguageRaw {
        abi_version: hdr[0],
        symbol_count: hdr[1],
        alias_count: hdr[2],
        token_count: hdr[3],
        external_token_count: hdr[4],
        state_count: hdr[5],
        large_state_count: hdr[6],
        production_id_count: hdr[7],
        field_count: hdr[8],
        max_alias_sequence_length: hdr[9] as u16,
        parse_table: ptr_or_null(sec_slices[0]) as *const u16,
        small_parse_table: ptr_or_null(sec_slices[1]) as *const u16,
        small_parse_table_map: ptr_or_null(sec_slices[2]) as *const u32,
        parse_actions: ptr_or_null(sec_slices[3]),
        symbol_names,
        field_names,
        field_map_slices: ptr_or_null(sec_slices[4]) as *const u32,
        field_map_entries: ptr_or_null(sec_slices[5]),
        symbol_metadata: ptr_or_null(sec_slices[6]),
        public_symbol_map: ptr_or_null(sec_slices[7]) as *const u16,
        alias_map: ptr_or_null(sec_slices[8]) as *const u16,
        alias_sequences: ptr_or_null(sec_slices[9]) as *const u16,
        lex_modes: ptr_or_null(sec_slices[10]),
        lex_fn: Some(lex_fn),
        keyword_lex_fn,
        keyword_capture_token: hdr[10] as u16,
        external_scanner,
        primary_state_ids: ptr_or_null(sec_slices[13]) as *const u16,
        name: ptr_or_null(sec_slices[18]) as *const c_char,
        reserved_words: ptr_or_null(sec_slices[14]) as *const u16,
        max_reserved_word_set_size: hdr[11] as u16,
        supertype_count: hdr[12],
        supertype_symbols: ptr_or_null(sec_slices[15]) as *const u16,
        supertype_map_slices: ptr_or_null(sec_slices[16]) as *const u32,
        supertype_map_entries: ptr_or_null(sec_slices[17]) as *const u16,
        metadata: TSLanguageMetadata {
            major_version: (meta_packed & 0xff) as u8,
            minor_version: ((meta_packed >> 8) & 0xff) as u8,
            patch_version: ((meta_packed >> 16) & 0xff) as u8,
        },
    });
    Box::into_raw(lang) as *const ()
}

include!(concat!(env!("OUT_DIR"), "/ts_generated.rs"));

//! Build-time tree-sitter grammar table compressor and lex-only C builder.
//!
//! Each tree-sitter grammar's compiled C object is ~93-99% sparse constant
//! parse tables (21+ MB across croft's 25 grammars) and only ~1 MB of lexer
//! code (`ts_lex` / `ts_lex_keywords` / `scanner.c`). Here we:
//! 1. Read the exact in-memory `TSLanguage` tables from the build-dependency
//!    grammar crates (zero C table parsing, 100% ABI 14 & 15 fidelity).
//! 2. Serialize each grammar's tables + symbol/field string tables into an
//!    8-byte-aligned binary buffer and compress it with zstd level 19 (~1.3 MB
//!    total across all 25 grammars — a 93.6% reduction).
//! 3. Strip the huge static table arrays from each grammar's `parser.c`,
//!    compile only `ts_lex`, `ts_lex_keywords`, and `scanner.c` for the target
//!    with `-Oz -fno-unwind-tables`, and emit `$OUT_DIR/ts_generated.rs` with
//!    lazy `OnceLock` decompressors + all upstream query constants.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_char, c_uint, c_void};
use std::fs;
use std::path::{Path, PathBuf};

#[repr(C)]
#[derive(Clone, Copy)]
struct TSLanguageMetadata {
    major_version: u8,
    minor_version: u8,
    patch_version: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TSMapSlice {
    index: u16,
    length: u16,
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

/// ABI 14 prefix (first 232 bytes). Never read ABI 15 fields unless `abi_version >= 15`.
#[repr(C)]
struct TSLanguageAbi14 {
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
    field_map_slices: *const TSMapSlice,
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
}

#[repr(C)]
struct TSLanguageAbi15 {
    base: TSLanguageAbi14,
    name: *const c_char,
    reserved_words: *const u16,
    max_reserved_word_set_size: u16,
    supertype_count: u32,
    supertype_symbols: *const u16,
    supertype_map_slices: *const TSMapSlice,
    supertype_map_entries: *const u16,
    metadata: TSLanguageMetadata,
}

const SKIP_PREFIXES: &[&str] = &[
    "static const char * const ts_symbol_names[",
    "static const TSSymbol ts_symbol_map[",
    "static const TSSymbolMetadata ts_symbol_metadata[",
    "static const char * const ts_field_names[",
    "static const TSMapSlice ts_field_map_slices[",
    "static const TSFieldMapSlice ts_field_map_slices[",
    "static const TSFieldMapEntry ts_field_map_entries[",
    "static const TSSymbol ts_alias_sequences[",
    "static const uint16_t ts_non_terminal_alias_map[",
    "static const TSStateId ts_primary_state_ids[",
    "static const TSSymbol ts_reserved_words[",
    "static const TSSymbol ts_supertype_symbols[",
    "static const TSMapSlice ts_supertype_map_slices[",
    "static const TSSymbol ts_supertype_map_entries[",
    "static const TSLexMode ts_lex_modes[",
    "static const TSLexerMode ts_lex_modes[",
    "static const uint16_t ts_parse_table[",
    "static const uint16_t ts_small_parse_table[",
    "static const uint32_t ts_small_parse_table_map[",
    "static const TSParseActionEntry ts_parse_actions[",
    "static const TSSymbol ts_external_scanner_symbol_map[",
    "static const bool ts_external_scanner_states[",
    "TS_PUBLIC const TSLanguage *tree_sitter_",
];

struct GrammarSpec {
    id: &'static str,
    crate_name: &'static str,
    src_subpath: &'static str,
    ext_prefix: Option<&'static str>,
    lang_fn: tree_sitter_language::LanguageFn,
}

fn push_aligned_8(buf: &mut Vec<u8>) {
    let rem = buf.len() % 8;
    if rem != 0 {
        buf.resize(buf.len() + (8 - rem), 0);
    }
}

fn pack_cstr_array(ptrs: *const *const c_char, count: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if ptrs.is_null() || count == 0 {
        return out;
    }
    for i in 0..count {
        let p = unsafe { *ptrs.add(i) };
        if p.is_null() {
            out.push(0);
        } else {
            out.push(1);
            let bytes = unsafe { CStr::from_ptr(p).to_bytes_with_nul() };
            out.extend_from_slice(bytes);
        }
    }
    out
}

unsafe fn serialize_language(raw_ptr: *const ()) -> Vec<u8> {
    let l = unsafe { &*(raw_ptr as *const TSLanguageAbi14) };
    let is_v15 = l.abi_version >= 15;
    let total_symbols = (l.symbol_count + l.alias_count) as usize;
    let state_count = l.state_count as usize;
    let large_state_count = l.large_state_count as usize;
    let symbol_count = l.symbol_count as usize;
    let token_count = l.token_count as usize;
    let prod_count = l.production_id_count as usize;
    let ext_count = l.external_token_count as usize;

    // 0. parse_table
    let parse_table_slice: &[u16] =
        if !l.parse_table.is_null() && large_state_count > 0 && symbol_count > 0 {
            unsafe { std::slice::from_raw_parts(l.parse_table, large_state_count * symbol_count) }
        } else {
            &[]
        };

    // 2. small_parse_table_map
    let small_states = state_count.saturating_sub(large_state_count);
    let small_map_slice: &[u32] = if !l.small_parse_table_map.is_null() && small_states > 0 {
        unsafe { std::slice::from_raw_parts(l.small_parse_table_map, small_states) }
    } else {
        &[]
    };

    // 1. small_parse_table + scan referenced action indices
    let mut max_action_idx: usize = 0;
    for state in 0..large_state_count {
        let row = state * symbol_count;
        for sym in 0..token_count.min(symbol_count) {
            let v = parse_table_slice[row + sym] as usize;
            if v > max_action_idx {
                max_action_idx = v;
            }
        }
    }

    let mut small_len = 0usize;
    if !l.small_parse_table.is_null() && !small_map_slice.is_empty() {
        for &offset in small_map_slice {
            let mut p = offset as usize;
            let group_count = unsafe { *l.small_parse_table.add(p) } as usize;
            p += 1;
            for _ in 0..group_count {
                let section_val = unsafe { *l.small_parse_table.add(p) } as usize;
                let sym_cnt = unsafe { *l.small_parse_table.add(p + 1) } as usize;
                p += 2;
                let mut has_terminal = false;
                for j in 0..sym_cnt {
                    let sym = unsafe { *l.small_parse_table.add(p + j) } as usize;
                    if sym < token_count {
                        has_terminal = true;
                    }
                }
                if has_terminal && section_val > max_action_idx {
                    max_action_idx = section_val;
                }
                p += sym_cnt;
            }
            if p > small_len {
                small_len = p;
            }
        }
    }
    let small_table_bytes: &[u8] = if small_len > 0 {
        unsafe { std::slice::from_raw_parts(l.small_parse_table as *const u8, small_len * 2) }
    } else {
        &[]
    };

    // 3. parse_actions (each TSParseActionEntry is 8 bytes; byte 0 of header is count)
    // Walk ALL referenced action indices (not just max_action_idx) to find the true max end.
    let mut max_action_end: usize = 1;
    if !l.parse_actions.is_null() {
        let mut check_idx = |idx: usize| {
            let cnt = unsafe { *l.parse_actions.add(idx * 8) } as usize;
            let end = idx + 1 + cnt;
            if end > max_action_end {
                max_action_end = end;
            }
        };
        check_idx(0);
        for state in 0..large_state_count {
            let row = state * symbol_count;
            for sym in 0..token_count.min(symbol_count) {
                let v = parse_table_slice[row + sym] as usize;
                if v != 0 {
                    check_idx(v);
                }
            }
        }
        if !l.small_parse_table.is_null() && !small_map_slice.is_empty() {
            for &offset in small_map_slice {
                let mut p = offset as usize;
                let group_count = unsafe { *l.small_parse_table.add(p) } as usize;
                p += 1;
                for _ in 0..group_count {
                    let section_val = unsafe { *l.small_parse_table.add(p) } as usize;
                    let sym_cnt = unsafe { *l.small_parse_table.add(p + 1) } as usize;
                    p += 2;
                    let mut has_terminal = false;
                    for j in 0..sym_cnt {
                        let sym = unsafe { *l.small_parse_table.add(p + j) } as usize;
                        if sym < token_count {
                            has_terminal = true;
                        }
                    }
                    if has_terminal && section_val != 0 {
                        check_idx(section_val);
                    }
                    p += sym_cnt;
                }
            }
        }
    }
    let parse_actions_bytes: &[u8] = if !l.parse_actions.is_null() {
        unsafe { std::slice::from_raw_parts(l.parse_actions, max_action_end * 8) }
    } else {
        &[]
    };

    // 4 & 5. field_map_slices & field_map_entries
    let field_slices_slice: &[TSMapSlice] = if !l.field_map_slices.is_null() && prod_count > 0 {
        unsafe { std::slice::from_raw_parts(l.field_map_slices, prod_count) }
    } else {
        &[]
    };
    let field_entries_len = field_slices_slice
        .iter()
        .map(|s| s.index as usize + s.length as usize)
        .max()
        .unwrap_or(0);
    let field_entries_bytes: &[u8] = if !l.field_map_entries.is_null() && field_entries_len > 0 {
        unsafe { std::slice::from_raw_parts(l.field_map_entries, field_entries_len * 4) }
    } else {
        &[]
    };

    // 6. symbol_metadata (3 bytes per symbol)
    let sym_meta_bytes: &[u8] = if !l.symbol_metadata.is_null() && total_symbols > 0 {
        unsafe { std::slice::from_raw_parts(l.symbol_metadata, total_symbols * 3) }
    } else {
        &[]
    };

    // 7. public_symbol_map (u16 per symbol)
    let pub_sym_bytes: &[u8] = if !l.public_symbol_map.is_null() && total_symbols > 0 {
        unsafe { std::slice::from_raw_parts(l.public_symbol_map as *const u8, total_symbols * 2) }
    } else {
        &[]
    };

    // 8. alias_map (0-terminated groups)
    let alias_map_bytes: &[u8] = if !l.alias_map.is_null() {
        let mut idx = 0usize;
        loop {
            let sym = unsafe { *l.alias_map.add(idx) };
            idx += 1;
            if sym == 0 {
                break;
            }
            let cnt = unsafe { *l.alias_map.add(idx) } as usize;
            idx += 1 + cnt;
        }
        unsafe { std::slice::from_raw_parts(l.alias_map as *const u8, idx * 2) }
    } else {
        &[]
    };

    // 9. alias_sequences
    let alias_seq_len = prod_count * (l.max_alias_sequence_length as usize);
    let alias_seq_bytes: &[u8] = if !l.alias_sequences.is_null() && alias_seq_len > 0 {
        unsafe { std::slice::from_raw_parts(l.alias_sequences as *const u8, alias_seq_len * 2) }
    } else {
        &[]
    };

    // 10. lex_modes (ABI 14: 4 bytes/state, ABI 15: 6 bytes/state)
    let mode_stride = if is_v15 { 6 } else { 4 };
    let lex_modes_bytes: &[u8] = if !l.lex_modes.is_null() && state_count > 0 {
        unsafe { std::slice::from_raw_parts(l.lex_modes, state_count * mode_stride) }
    } else {
        &[]
    };
    let mut max_ext_state = 0usize;
    let mut max_rw_set = 0usize;
    for s in 0..state_count {
        let base = s * mode_stride;
        let ext_st =
            u16::from_ne_bytes([lex_modes_bytes[base + 2], lex_modes_bytes[base + 3]]) as usize;
        if ext_st > max_ext_state {
            max_ext_state = ext_st;
        }
        if is_v15 {
            let rw =
                u16::from_ne_bytes([lex_modes_bytes[base + 4], lex_modes_bytes[base + 5]]) as usize;
            if rw > max_rw_set {
                max_rw_set = rw;
            }
        }
    }

    // 11 & 12. external_scanner states & symbol_map
    let ext_states_bytes: &[u8] = if !l.external_scanner.states.is_null() && ext_count > 0 {
        unsafe {
            std::slice::from_raw_parts(
                l.external_scanner.states as *const u8,
                (max_ext_state + 1) * ext_count,
            )
        }
    } else {
        &[]
    };
    let ext_sym_map_bytes: &[u8] = if !l.external_scanner.symbol_map.is_null() && ext_count > 0 {
        unsafe {
            std::slice::from_raw_parts(l.external_scanner.symbol_map as *const u8, ext_count * 2)
        }
    } else {
        &[]
    };

    // 13. primary_state_ids
    let primary_ids_bytes: &[u8] = if !l.primary_state_ids.is_null() && state_count > 0 {
        unsafe { std::slice::from_raw_parts(l.primary_state_ids as *const u8, state_count * 2) }
    } else {
        &[]
    };

    // ABI 15 extras
    let mut max_rw_set_size: u16 = 0;
    let mut supertype_count: u32 = 0;
    let mut meta_packed: u32 = 0;
    let mut reserved_bytes: &[u8] = &[];
    let mut supertype_syms_bytes: &[u8] = &[];
    let mut supertype_slices_bytes: &[u8] = &[];
    let mut supertype_entries_bytes: &[u8] = &[];
    let mut name_bytes: &[u8] = &[];

    if is_v15 {
        let l15 = unsafe { &*(raw_ptr as *const TSLanguageAbi15) };
        max_rw_set_size = l15.max_reserved_word_set_size;
        supertype_count = l15.supertype_count;
        meta_packed = (l15.metadata.major_version as u32)
            | ((l15.metadata.minor_version as u32) << 8)
            | ((l15.metadata.patch_version as u32) << 16);
        if !l15.name.is_null() {
            name_bytes = unsafe { CStr::from_ptr(l15.name).to_bytes_with_nul() };
        }
        if !l15.reserved_words.is_null() && max_rw_set_size > 0 {
            let rw_len = (max_rw_set + 1) * (max_rw_set_size as usize);
            reserved_bytes =
                unsafe { std::slice::from_raw_parts(l15.reserved_words as *const u8, rw_len * 2) };
        }
        if !l15.supertype_symbols.is_null() && supertype_count > 0 {
            let st_syms = unsafe {
                std::slice::from_raw_parts(l15.supertype_symbols, supertype_count as usize)
            };
            supertype_syms_bytes = unsafe {
                std::slice::from_raw_parts(
                    l15.supertype_symbols as *const u8,
                    (supertype_count as usize) * 2,
                )
            };
            if !l15.supertype_map_slices.is_null() {
                let max_st = st_syms.iter().copied().max().unwrap_or(0) as usize;
                let st_slices =
                    unsafe { std::slice::from_raw_parts(l15.supertype_map_slices, max_st + 1) };
                supertype_slices_bytes = unsafe {
                    std::slice::from_raw_parts(
                        l15.supertype_map_slices as *const u8,
                        (max_st + 1) * 4,
                    )
                };
                if !l15.supertype_map_entries.is_null() {
                    let max_ent = st_syms
                        .iter()
                        .map(|&s| {
                            let sl = st_slices[s as usize];
                            sl.index as usize + sl.length as usize
                        })
                        .max()
                        .unwrap_or(0);
                    if max_ent > 0 {
                        supertype_entries_bytes = unsafe {
                            std::slice::from_raw_parts(
                                l15.supertype_map_entries as *const u8,
                                max_ent * 2,
                            )
                        };
                    }
                }
            }
        }
    }

    // 19 & 20. Packed string tables
    let sym_names_packed = pack_cstr_array(l.symbol_names, total_symbols);
    let field_names_packed = if !l.field_names.is_null() {
        pack_cstr_array(l.field_names, (l.field_count as usize) + 1)
    } else {
        Vec::new()
    };

    let parse_table_bytes: &[u8] = if !parse_table_slice.is_empty() {
        unsafe {
            std::slice::from_raw_parts(
                parse_table_slice.as_ptr() as *const u8,
                parse_table_slice.len() * 2,
            )
        }
    } else {
        &[]
    };
    let small_map_bytes: &[u8] = if !small_map_slice.is_empty() {
        unsafe {
            std::slice::from_raw_parts(
                small_map_slice.as_ptr() as *const u8,
                small_map_slice.len() * 4,
            )
        }
    } else {
        &[]
    };
    let field_slices_bytes: &[u8] = if !field_slices_slice.is_empty() {
        unsafe {
            std::slice::from_raw_parts(
                field_slices_slice.as_ptr() as *const u8,
                field_slices_slice.len() * 4,
            )
        }
    } else {
        &[]
    };

    let sections: [&[u8]; 21] = [
        parse_table_bytes,
        small_table_bytes,
        small_map_bytes,
        parse_actions_bytes,
        field_slices_bytes,
        field_entries_bytes,
        sym_meta_bytes,
        pub_sym_bytes,
        alias_map_bytes,
        alias_seq_bytes,
        lex_modes_bytes,
        ext_states_bytes,
        ext_sym_map_bytes,
        primary_ids_bytes,
        reserved_bytes,
        supertype_syms_bytes,
        supertype_slices_bytes,
        supertype_entries_bytes,
        name_bytes,
        &sym_names_packed,
        &field_names_packed,
    ];

    // Header: 15 scalar u32s + 21 section byte-lengths = 36 u32s = 144 bytes (8-byte aligned!).
    let mut header = [0u32; 36];
    header[0] = l.abi_version;
    header[1] = l.symbol_count;
    header[2] = l.alias_count;
    header[3] = l.token_count;
    header[4] = l.external_token_count;
    header[5] = l.state_count;
    header[6] = l.large_state_count;
    header[7] = l.production_id_count;
    header[8] = l.field_count;
    header[9] = l.max_alias_sequence_length as u32;
    header[10] = l.keyword_capture_token as u32;
    header[11] = max_rw_set_size as u32;
    header[12] = supertype_count;
    header[13] = meta_packed;
    header[14] = u32::from(l.keyword_lex_fn.is_some());
    for (i, sec) in sections.iter().enumerate() {
        header[15 + i] = sec.len() as u32;
    }

    let mut out =
        Vec::with_capacity(144 + sections.iter().map(|s| (s.len() + 7) & !7).sum::<usize>());
    for w in header {
        out.extend_from_slice(&w.to_ne_bytes());
    }
    for sec in sections {
        push_aligned_8(&mut out);
        out.extend_from_slice(sec);
    }
    push_aligned_8(&mut out);
    out
}

/// Walk upward from `root` (and check sibling `croft-software-<ver>` when
/// unpacked inside `$CARGO_HOME/registry/src/*`) to locate `Cargo.lock`.
fn locate_cargo_lock(root: &Path) -> Option<PathBuf> {
    for dir in root.ancestors() {
        let cand = dir.join("Cargo.lock");
        if cand.is_file() {
            return Some(cand);
        }
    }
    if let Some(parent) = root.parent() {
        let sibling = parent
            .join(format!("croft-software-{}", env!("CARGO_PKG_VERSION")))
            .join("Cargo.lock");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    None
}

/// Fallback version discovery when `croft-software-ts-pack` is compiled from a
/// standalone registry tarball with no accessible `Cargo.lock`: scan Cargo's
/// active source directories (`CARGO_VENDOR_DIR`, active vendor dir, and
/// `$CARGO_HOME/registry/src/*`) for unpacked `tree-sitter-*` and `zstd-sys`
/// directories, picking the highest semver tuple per crate.
fn scan_unpacked_versions(root: &Path) -> HashMap<String, String> {
    let cargo_home = cargo_home_dir();
    let env_lookup = |k: &str| std::env::var(k).ok();
    let mut dirs = Vec::new();
    if let Some(v) = env_lookup("CARGO_VENDOR_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        dirs.push(if p.is_absolute() { p } else { root.join(p) });
    }
    if let Some(vdir) = resolve_active_vendor_dir(root, cargo_home.as_deref(), &env_lookup) {
        dirs.push(vdir);
    }
    if let Some(ref home) = cargo_home {
        let reg_src = home.join("registry").join("src");
        if let Ok(entries) = fs::read_dir(&reg_src) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }
    let parse_ver = |v: &str| -> Option<(u64, u64, u64)> {
        let core = v.split('-').next()?;
        let mut parts = core.split('.');
        Some((
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ))
    };
    let mut best: HashMap<String, ((u64, u64, u64), String)> = HashMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some((crate_name, ver)) = name.rsplit_once('-') else {
                continue;
            };
            if !(crate_name.starts_with("tree-sitter-") || crate_name == "zstd-sys") {
                continue;
            }
            let Some(key) = parse_ver(ver) else {
                continue;
            };
            best.entry(crate_name.to_string())
                .and_modify(|cur| {
                    if key > cur.0 {
                        *cur = (key, ver.to_string());
                    }
                })
                .or_insert((key, ver.to_string()));
        }
    }
    best.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// Resolve the exact versions of `tree-sitter-*` and `zstd-sys` reachable from
/// the `croft-software-ts-pack` package in `Cargo.lock` (falling back to
/// unpacked registry/vendor directories when no lockfile is present).
///
/// Walking dependency edges starting at `croft-software-ts-pack` ensures that
/// if a lockfile ever pins multiple versions of the same crate (for example via
/// a workspace member or dev-dependency), we always pick the version actually
/// linked into croft rather than whichever stanza happens to appear last.
fn parse_lock_versions(root: &Path) -> HashMap<String, String> {
    if let Some(lock_path) = locate_cargo_lock(root) {
        let lock = fs::read_to_string(&lock_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", lock_path.display()));
        return parse_lock_versions_from_str(&lock);
    }
    scan_unpacked_versions(root)
}

/// Pure lockfile parser separated out so it can be exercised directly on
/// synthetic multi-version lockfiles.
fn parse_lock_versions_from_str(lock: &str) -> HashMap<String, String> {
    struct Pkg {
        name: String,
        version: String,
        deps: Vec<(String, Option<String>)>,
    }

    let mut pkgs: Vec<Pkg> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_ver: Option<String> = None;
    let mut cur_deps: Vec<(String, Option<String>)> = Vec::new();
    let mut in_deps = false;

    let flush = |pkgs: &mut Vec<Pkg>,
                 name: &mut Option<String>,
                 ver: &mut Option<String>,
                 deps: &mut Vec<(String, Option<String>)>| {
        if let (Some(n), Some(v)) = (name.take(), ver.take()) {
            pkgs.push(Pkg {
                name: n,
                version: v,
                deps: std::mem::take(deps),
            });
        } else {
            deps.clear();
        }
    };

    for line in lock.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            flush(&mut pkgs, &mut cur_name, &mut cur_ver, &mut cur_deps);
            in_deps = false;
        } else if in_deps {
            if trimmed == "]" {
                in_deps = false;
            } else if let Some(quoted) = trimmed.strip_prefix('"')
                && let Some(end) = quoted.find('"')
            {
                let spec = &quoted[..end];
                let mut parts = spec.split_whitespace();
                if let Some(dname) = parts.next() {
                    let dver = parts.next().map(str::to_string);
                    cur_deps.push((dname.to_string(), dver));
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("name = \"")
            && let Some(n) = rest.strip_suffix('"')
        {
            cur_name = Some(n.to_string());
        } else if let Some(rest) = trimmed.strip_prefix("version = \"")
            && let Some(v) = rest.strip_suffix('"')
        {
            cur_ver = Some(v.to_string());
        } else if trimmed == "dependencies = [" {
            in_deps = true;
        }
    }
    flush(&mut pkgs, &mut cur_name, &mut cur_ver, &mut cur_deps);

    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, pkg) in pkgs.iter().enumerate() {
        by_name.entry(pkg.name.as_str()).or_default().push(idx);
    }

    let mut map = HashMap::new();
    let root_name = env!("CARGO_PKG_NAME");
    if let Some(root_indices) = by_name.get(root_name) {
        let mut visited: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<usize> = VecDeque::new();
        for &idx in root_indices {
            if visited.insert(idx) {
                queue.push_back(idx);
            }
        }
        while let Some(idx) = queue.pop_front() {
            let pkg = &pkgs[idx];
            if pkg.name.starts_with("tree-sitter-") || pkg.name == "zstd-sys" {
                map.entry(pkg.name.clone())
                    .or_insert_with(|| pkg.version.clone());
            }
            for (dname, dver) in &pkg.deps {
                let Some(cands) = by_name.get(dname.as_str()) else {
                    continue;
                };
                let target = match dver {
                    Some(v) => cands.iter().copied().find(|&i| pkgs[i].version == *v),
                    None if cands.len() == 1 => Some(cands[0]),
                    None => cands.first().copied(),
                };
                if let Some(next) = target
                    && visited.insert(next)
                {
                    queue.push_back(next);
                }
            }
        }
    }

    // Fallback for any crate not reached via dependency edges.
    for pkg in &pkgs {
        if pkg.name.starts_with("tree-sitter-") || pkg.name == "zstd-sys" {
            map.entry(pkg.name.clone())
                .or_insert_with(|| pkg.version.clone());
        }
    }
    map
}

/// Resolve Cargo's home directory (`CARGO_HOME`, else `$HOME/.cargo` or
/// `%USERPROFILE%\.cargo`).
fn cargo_home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".cargo"))
}

#[derive(Default, Clone)]
struct CargoSourceEntry {
    replace_with: Option<String>,
    directory: Option<PathBuf>,
}

/// Strip a trailing TOML `#` comment outside single/double quotes.
fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, c) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_double = false;
            }
        } else if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else {
            match c {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

/// Parse a single basic (`"..."`) or literal (`'...'`) TOML string value.
fn parse_toml_string(val: &str) -> Option<String> {
    let val = val.trim();
    if let Some(rest) = val.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => out.push(other),
                },
                other => out.push(other),
            }
        }
        None
    } else if let Some(rest) = val.strip_prefix('\'') {
        rest.split_once('\'').map(|(s, _)| s.to_string())
    } else {
        None
    }
}

/// Parse a TOML dotted key (`source.crates-io`, `source."crates-io"`, etc.)
/// into its unquoted path segments.
fn split_toml_dotted_keys(raw: &str) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    let mut rest = raw.trim();
    if rest.is_empty() {
        return None;
    }
    loop {
        rest = rest.trim_start();
        if let Some(after_q) = rest.strip_prefix('"') {
            let mut key = String::new();
            let mut escaped = false;
            let mut end_idx = None;
            for (idx, c) in after_q.char_indices() {
                if escaped {
                    key.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    end_idx = Some(idx);
                    break;
                } else {
                    key.push(c);
                }
            }
            let idx = end_idx?;
            keys.push(key);
            rest = &after_q[idx + 1..];
        } else if let Some(after_q) = rest.strip_prefix('\'') {
            let (key, tail) = after_q.split_once('\'')?;
            keys.push(key.to_string());
            rest = tail;
        } else {
            let end = rest
                .find(|c: char| c == '.' || c.is_whitespace())
                .unwrap_or(rest.len());
            let bare = &rest[..end];
            if bare.is_empty() {
                return None;
            }
            keys.push(bare.to_string());
            rest = &rest[end..];
        }
        rest = rest.trim_start();
        if rest.is_empty() {
            return Some(keys);
        }
        rest = rest.strip_prefix('.')?;
    }
}

/// Split a TOML `key = value` line on the first `=` outside quotes.
fn split_toml_key_value(line: &str) -> Option<(&str, &str)> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, c) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_double = false;
            }
        } else if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else {
            match c {
                '"' => in_double = true,
                '\'' => in_single = true,
                '=' => return Some((&line[..idx], &line[idx + 1..])),
                _ => {}
            }
        }
    }
    None
}

/// Split comma-separated entries inside a single-line TOML inline table `{ ... }`
/// without breaking on commas inside quotes.
fn split_toml_inline_entries(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut start = 0;
    for (idx, c) in inner.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_double = false;
            }
        } else if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else {
            match c {
                '"' => in_double = true,
                '\'' => in_single = true,
                ',' => {
                    parts.push(&inner[start..idx]);
                    start = idx + 1;
                }
                _ => {}
            }
        }
    }
    parts.push(&inner[start..]);
    parts
}

fn record_source_field(
    sources: &mut HashMap<String, CargoSourceEntry>,
    source_name: &str,
    field: &str,
    raw_val: &str,
    base_dir: &Path,
) {
    match field {
        "replace-with" => {
            if let Some(target) = parse_toml_string(raw_val)
                && !target.is_empty()
            {
                sources
                    .entry(source_name.to_string())
                    .or_default()
                    .replace_with
                    .get_or_insert(target);
            }
        }
        "directory" => {
            if let Some(dir_str) = parse_toml_string(raw_val)
                && !dir_str.is_empty()
            {
                let p = PathBuf::from(dir_str);
                let resolved = if p.is_absolute() { p } else { base_dir.join(p) };
                sources
                    .entry(source_name.to_string())
                    .or_default()
                    .directory
                    .get_or_insert(resolved);
            }
        }
        _ => {}
    }
}

/// Merge `[source.*]` definitions (`replace-with` and `directory`) from a Cargo
/// `config(.toml)` into `sources`, keeping earlier higher-precedence values and
/// resolving relative `directory` paths against `base_dir`.
fn parse_cargo_config_sources(
    config_text: &str,
    base_dir: &Path,
    sources: &mut HashMap<String, CargoSourceEntry>,
) {
    let mut cur_table: Vec<String> = Vec::new();
    for raw_line in config_text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line.starts_with("[[") {
                cur_table.clear();
            } else {
                cur_table = split_toml_dotted_keys(&line[1..line.len() - 1]).unwrap_or_default();
            }
            continue;
        }
        let Some((lhs, rhs)) = split_toml_key_value(line) else {
            continue;
        };
        let Some(lhs_keys) = split_toml_dotted_keys(lhs) else {
            continue;
        };
        let mut full_path = cur_table.clone();
        full_path.extend(lhs_keys);

        if full_path.first().map(String::as_str) != Some("source") {
            continue;
        }
        if full_path.len() == 3 {
            record_source_field(sources, &full_path[1], &full_path[2], rhs, base_dir);
        } else if full_path.len() == 2 {
            let rhs_trim = rhs.trim();
            if let Some(inner) = rhs_trim.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                for item in split_toml_inline_entries(inner) {
                    if let Some((ik, iv)) = split_toml_key_value(item)
                        && let Some(ikeys) = split_toml_dotted_keys(ik)
                        && ikeys.len() == 1
                    {
                        record_source_field(sources, &full_path[1], &ikeys[0], iv, base_dir);
                    }
                }
            }
        }
    }
}

/// Read the active Cargo config file (`config` before `config.toml`, matching
/// Cargo's precedence within a single directory) if either exists.
fn read_cargo_config_in_dir(cfg_dir: &Path) -> Option<String> {
    for cfg_name in ["config", "config.toml"] {
        let cfg_path = cfg_dir.join(cfg_name);
        if cfg_path.is_file() {
            return fs::read_to_string(&cfg_path).ok();
        }
    }
    None
}

/// Convert a `[source.<source_name>] <field>` pair into Cargo's environment
/// variable name (`CARGO_SOURCE_<NAME>_<FIELD>`).
fn cargo_source_env_key(source_name: &str, field: &str) -> String {
    let mut key = String::from("CARGO_SOURCE_");
    for c in source_name.chars() {
        if c == '-' {
            key.push('_');
        } else {
            key.push(c.to_ascii_uppercase());
        }
    }
    key.push('_');
    for c in field.chars() {
        if c == '-' {
            key.push('_');
        } else {
            key.push(c.to_ascii_uppercase());
        }
    }
    key
}

/// Resolve the active directory source replacing `crates-io`, following Cargo's
/// config precedence (env overrides, nearest ancestor `.cargo/config(.toml)`,
/// then `$CARGO_HOME/config(.toml)` with relative paths anchored at the parent
/// of the config's containing directory).
fn resolve_active_vendor_dir(
    manifest_dir: &Path,
    cargo_home: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let mut sources: HashMap<String, CargoSourceEntry> = HashMap::new();

    for ancestor in manifest_dir.ancestors() {
        if let Some(text) = read_cargo_config_in_dir(&ancestor.join(".cargo")) {
            parse_cargo_config_sources(&text, ancestor, &mut sources);
        }
    }

    if let Some(home) = cargo_home
        && let Some(text) = read_cargo_config_in_dir(home)
    {
        let abs_home = if home.is_absolute() {
            home.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(home))
                .unwrap_or_else(|_| home.to_path_buf())
        };
        let base_dir = abs_home.parent().unwrap_or(&abs_home);
        parse_cargo_config_sources(&text, base_dir, &mut sources);
    }

    let mut current = String::from("crates-io");
    let mut visited = HashSet::new();
    while visited.insert(current.clone()) {
        let env_key = cargo_source_env_key(&current, "replace-with");
        let next = env_lookup(&env_key).filter(|v| !v.is_empty()).or_else(|| {
            sources
                .get(&current)
                .and_then(|entry| entry.replace_with.clone())
        });
        match next {
            Some(target) if !target.is_empty() => current = target,
            _ => break,
        }
    }

    if current == "crates-io" {
        return None;
    }

    let dir_env_key = cargo_source_env_key(&current, "directory");
    if let Some(dir_str) = env_lookup(&dir_env_key).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir_str);
        return Some(if p.is_absolute() {
            p
        } else {
            manifest_dir.join(p)
        });
    }
    sources
        .get(&current)
        .and_then(|entry| entry.directory.clone())
}

/// Return `true` when `dir/Cargo.toml` belongs to `crate_name` at `version`
/// (used to disambiguate unversioned `vendor/<crate>` directories).
fn vendored_dir_matches(dir: &Path, crate_name: &str, version: &str) -> bool {
    let Ok(toml) = fs::read_to_string(dir.join("Cargo.toml")) else {
        return false;
    };
    let mut in_pkg = false;
    let mut name_ok = false;
    let mut ver_ok = false;
    for raw_line in toml.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_pkg = trimmed == "[package]";
            continue;
        }
        if !in_pkg {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && let Some(val) = parse_toml_string(v)
        {
            let k = k.trim();
            if k == "name" && val == crate_name {
                name_ok = true;
            } else if k == "version" && val == version {
                ver_ok = true;
            }
        }
    }
    name_ok && ver_ok
}

fn find_crate_in_vendor_dir(vdir: &Path, crate_name: &str, version: &str) -> Option<PathBuf> {
    let folder = format!("{crate_name}-{version}");
    let versioned = vdir.join(&folder);
    if versioned.is_dir() {
        return Some(versioned);
    }
    let unversioned = vdir.join(crate_name);
    if unversioned.is_dir() && vendored_dir_matches(&unversioned, crate_name, version) {
        return Some(unversioned);
    }
    None
}

/// Locate the unpacked source directory for `crate_name` at `version`, matching
/// Cargo's active source selection (`CARGO_VENDOR_DIR`, active `[source.crates-io]`
/// `replace-with` directory, then `$CARGO_HOME/registry/src/*`, with local
/// `vendor/` only as a last-resort fallback when the registry cache is empty).
fn find_crate_dir(manifest_dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    let cargo_home = cargo_home_dir();
    find_crate_dir_with_env(
        manifest_dir,
        cargo_home.as_deref(),
        crate_name,
        version,
        &|k| std::env::var(k).ok(),
    )
}

fn find_crate_dir_with_env(
    manifest_dir: &Path,
    cargo_home: Option<&Path>,
    crate_name: &str,
    version: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> PathBuf {
    let folder = format!("{crate_name}-{version}");
    let mut searched = Vec::new();

    // 1. Explicit override for vendored/offline builds.
    if let Some(v) = env_lookup("CARGO_VENDOR_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        let vdir = if p.is_absolute() {
            p
        } else {
            manifest_dir.join(p)
        };
        if let Some(found) = find_crate_in_vendor_dir(&vdir, crate_name, version) {
            return found;
        }
        searched.push(vdir);
    }

    // 2. Active Cargo `[source.crates-io]` `replace-with` directory source.
    let active_vendor_dir = resolve_active_vendor_dir(manifest_dir, cargo_home, env_lookup);
    if let Some(ref vdir) = active_vendor_dir {
        if let Some(found) = find_crate_in_vendor_dir(vdir, crate_name, version) {
            return found;
        }
        searched.push(vdir.clone());
    }

    // 3. Cargo's unpacked registry cache (`$CARGO_HOME/registry/src/*`).
    if let Some(home) = cargo_home {
        let reg_src = home.join("registry").join("src");
        if let Ok(entries) = fs::read_dir(&reg_src) {
            for entry in entries.flatten() {
                let cand = entry.path().join(&folder);
                if cand.is_dir() {
                    return cand;
                }
            }
        }
        searched.push(reg_src);
    }

    // 4. Last-resort fallback for CLI `--config` vendored builds where no
    //    config file records `replace-with` and the registry cache is empty.
    if active_vendor_dir.is_none() {
        for ancestor in manifest_dir.ancestors() {
            let vendor = ancestor.join("vendor");
            if vendor.is_dir() {
                if let Some(found) = find_crate_in_vendor_dir(&vendor, crate_name, version) {
                    return found;
                }
                searched.push(vendor);
            }
        }
    }

    let places: Vec<String> = searched.iter().map(|p| p.display().to_string()).collect();
    panic!(
        "could not locate locked crate source {folder} (searched: {}). \
         If you ran `cargo install` without `--locked`, rerun with `cargo install --locked` \
         so Cargo resolves the exact versions pinned in Cargo.lock.",
        places.join(", ")
    );
}

fn strip_parser_c(src_text: &str, id: &str) -> (String, bool) {
    let mut out = String::with_capacity(src_text.len() / 8);
    let mut skipping = false;
    let mut skip_end = "};";
    let mut has_kw = false;
    for line in src_text.split_inclusive('\n') {
        if skipping {
            if line.trim_end() == skip_end {
                skipping = false;
            }
            continue;
        }
        if SKIP_PREFIXES.iter().any(|p| line.starts_with(p)) {
            skipping = true;
            skip_end = if line.starts_with("TS_PUBLIC ") {
                "}"
            } else {
                "};"
            };
            continue;
        }
        if line.starts_with("static bool ts_lex(") {
            out.push_str(&line.replacen(
                "static bool ts_lex(",
                &format!("bool croft_ts_lex_{id}("),
                1,
            ));
            continue;
        }
        if line.starts_with("static bool ts_lex_keywords(") {
            has_kw = true;
            out.push_str(&line.replacen(
                "static bool ts_lex_keywords(",
                &format!("bool croft_ts_lex_kw_{id}("),
                1,
            ));
            continue;
        }
        out.push_str(line);
    }
    (out, has_kw)
}

fn fnv1a_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
}

fn fnv1a_file(path: &Path) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    if let Ok(bytes) = fs::read(path) {
        fnv1a_bytes(&mut h, &bytes);
    }
    h
}

fn static_lib_exists(out_dir: &Path, name: &str) -> bool {
    out_dir.join(format!("lib{name}.a")).is_file() || out_dir.join(format!("{name}.lib")).is_file()
}

fn env_or_empty(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

const CC_ENV_KEYS: &[&str] = &[
    "CC",
    "CFLAGS",
    "AR",
    "ARFLAGS",
    "CRATE_CC_NO_DEFAULTS",
    "HOST_CC",
    "HOST_CFLAGS",
    "HOST_AR",
    "HOST_ARFLAGS",
    "HOST_CRATE_CC_NO_DEFAULTS",
    "TARGET_CC",
    "TARGET_CFLAGS",
    "TARGET_AR",
    "TARGET_ARFLAGS",
    "TARGET_CRATE_CC_NO_DEFAULTS",
    "MACOSX_DEPLOYMENT_TARGET",
    "IPHONEOS_DEPLOYMENT_TARGET",
    "TVOS_DEPLOYMENT_TARGET",
    "WATCHOS_DEPLOYMENT_TARGET",
    "XROS_DEPLOYMENT_TARGET",
    "ANDROID_NDK_HOME",
    "CARGO_VENDOR_DIR",
];

const CC_TARGET_PREFIXES: &[&str] = &["CC", "CFLAGS", "AR", "ARFLAGS", "CRATE_CC_NO_DEFAULTS"];

fn emit_cc_env_rerun_watches(target: &str) {
    let target_us = target.replace('-', "_");
    for key in CC_ENV_KEYS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    for prefix in CC_TARGET_PREFIXES {
        println!("cargo:rerun-if-env-changed={prefix}_{target}");
        println!("cargo:rerun-if-env-changed={prefix}_{target_us}");
    }
}

fn cc_env_fingerprint(target: &str) -> String {
    let target_us = target.replace('-', "_");
    let mut s = String::new();
    for key in ["TARGET", "HOST", "PROFILE", "OPT_LEVEL", "DEBUG"]
        .into_iter()
        .chain(CC_ENV_KEYS.iter().copied())
    {
        s.push_str(key);
        s.push('=');
        s.push_str(&env_or_empty(key));
        s.push('\n');
    }
    for prefix in CC_TARGET_PREFIXES {
        for suffix in [target, target_us.as_str()] {
            let k = format!("{prefix}_{suffix}");
            s.push_str(&k);
            s.push('=');
            s.push_str(&env_or_empty(&k));
            s.push('\n');
        }
    }
    s
}

struct ProbedFlags {
    common: Vec<&'static str>,
    has_o2: bool,
    has_oz: bool,
}

fn probe_c_flags(is_full_release: bool) -> ProbedFlags {
    if !is_full_release {
        return ProbedFlags {
            common: Vec::new(),
            has_o2: false,
            has_oz: false,
        };
    }
    let probe = cc::Build::new();
    let mut common = Vec::new();
    for flag in [
        "-fno-unwind-tables",
        "-fno-asynchronous-unwind-tables",
        "-ffunction-sections",
        "-fdata-sections",
    ] {
        if probe.is_flag_supported(flag).unwrap_or(false) {
            common.push(flag);
        }
    }
    let has_o2 = probe.is_flag_supported("-O2").unwrap_or(false);
    let has_oz = probe.is_flag_supported("-Oz").unwrap_or(false);
    ProbedFlags {
        common,
        has_o2,
        has_oz,
    }
}

fn build_worker_count() -> usize {
    std::env::var("NUM_JOBS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
        .unwrap_or(4)
        .clamp(1, 16)
}

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    build_grammars_and_cold_pager(Path::new(&manifest_dir), Path::new(&out_dir));
}

/// Build compressed tree-sitter grammar libraries and the decompress-only C
/// zstd + cold-pager runtime, reusing cached `$OUT_DIR` artifacts whenever
/// their inputs (toolchain, profile, locked crate versions, and sources) are
/// unchanged and parallelizing clean builds across all available cores.
pub fn build_grammars_and_cold_pager(manifest_dir: &Path, out_dir: &Path) {
    let build_rs = manifest_dir.join("build.rs");
    println!("cargo:rerun-if-changed={}", build_rs.display());
    let pager_c = manifest_dir.join("src").join("cold_pager.c");
    println!("cargo:rerun-if-changed={}", pager_c.display());

    let target = env_or_empty("TARGET");
    emit_cc_env_rerun_watches(&target);

    let versions = parse_lock_versions(manifest_dir);
    let specs: &[GrammarSpec] = &[
        GrammarSpec {
            id: "bash",
            crate_name: "tree-sitter-bash",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_bash"),
            lang_fn: tree_sitter_bash::LANGUAGE,
        },
        GrammarSpec {
            id: "c",
            crate_name: "tree-sitter-c",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_c::LANGUAGE,
        },
        GrammarSpec {
            id: "c_sharp",
            crate_name: "tree-sitter-c-sharp",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_c_sharp"),
            lang_fn: tree_sitter_c_sharp::LANGUAGE,
        },
        GrammarSpec {
            id: "containerfile",
            crate_name: "tree-sitter-containerfile",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_containerfile"),
            lang_fn: tree_sitter_containerfile::LANGUAGE,
        },
        GrammarSpec {
            id: "cpp",
            crate_name: "tree-sitter-cpp",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_cpp"),
            lang_fn: tree_sitter_cpp::LANGUAGE,
        },
        GrammarSpec {
            id: "css",
            crate_name: "tree-sitter-css",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_css"),
            lang_fn: tree_sitter_css::LANGUAGE,
        },
        GrammarSpec {
            id: "go",
            crate_name: "tree-sitter-go",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_go::LANGUAGE,
        },
        GrammarSpec {
            id: "html",
            crate_name: "tree-sitter-html",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_html"),
            lang_fn: tree_sitter_html::LANGUAGE,
        },
        GrammarSpec {
            id: "java",
            crate_name: "tree-sitter-java",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_java::LANGUAGE,
        },
        GrammarSpec {
            id: "javascript",
            crate_name: "tree-sitter-javascript",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_javascript"),
            lang_fn: tree_sitter_javascript::LANGUAGE,
        },
        GrammarSpec {
            id: "json",
            crate_name: "tree-sitter-json",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_json::LANGUAGE,
        },
        GrammarSpec {
            id: "lua",
            crate_name: "tree-sitter-lua",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_lua"),
            lang_fn: tree_sitter_lua::LANGUAGE,
        },
        GrammarSpec {
            id: "make",
            crate_name: "tree-sitter-make",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_make::LANGUAGE,
        },
        GrammarSpec {
            id: "markdown",
            crate_name: "tree-sitter-md",
            src_subpath: "tree-sitter-markdown/src",
            ext_prefix: Some("tree_sitter_markdown"),
            lang_fn: tree_sitter_md::LANGUAGE,
        },
        GrammarSpec {
            id: "markdown_inline",
            crate_name: "tree-sitter-md",
            src_subpath: "tree-sitter-markdown-inline/src",
            ext_prefix: Some("tree_sitter_markdown_inline"),
            lang_fn: tree_sitter_md::INLINE_LANGUAGE,
        },
        GrammarSpec {
            id: "python",
            crate_name: "tree-sitter-python",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_python"),
            lang_fn: tree_sitter_python::LANGUAGE,
        },
        GrammarSpec {
            id: "ql",
            crate_name: "tree-sitter-ql",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_ql::LANGUAGE,
        },
        GrammarSpec {
            id: "ql_dbscheme",
            crate_name: "tree-sitter-ql-dbscheme",
            src_subpath: "src",
            ext_prefix: None,
            lang_fn: tree_sitter_ql_dbscheme::LANGUAGE,
        },
        GrammarSpec {
            id: "ruby",
            crate_name: "tree-sitter-ruby",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_ruby"),
            lang_fn: tree_sitter_ruby::LANGUAGE,
        },
        GrammarSpec {
            id: "rust",
            crate_name: "tree-sitter-rust",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_rust"),
            lang_fn: tree_sitter_rust::LANGUAGE,
        },
        GrammarSpec {
            id: "sql",
            crate_name: "tree-sitter-sequel",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_sql"),
            lang_fn: tree_sitter_sequel::LANGUAGE,
        },
        GrammarSpec {
            id: "toml",
            crate_name: "tree-sitter-toml-ng",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_toml"),
            lang_fn: tree_sitter_toml_ng::LANGUAGE,
        },
        GrammarSpec {
            id: "tsx",
            crate_name: "tree-sitter-typescript",
            src_subpath: "tsx/src",
            ext_prefix: Some("tree_sitter_tsx"),
            lang_fn: tree_sitter_typescript::LANGUAGE_TSX,
        },
        GrammarSpec {
            id: "typescript",
            crate_name: "tree-sitter-typescript",
            src_subpath: "typescript/src",
            ext_prefix: Some("tree_sitter_typescript"),
            lang_fn: tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        },
        GrammarSpec {
            id: "xml",
            crate_name: "tree-sitter-xml",
            src_subpath: "xml/src",
            ext_prefix: Some("tree_sitter_xml"),
            lang_fn: tree_sitter_xml::LANGUAGE_XML,
        },
        GrammarSpec {
            id: "yaml",
            crate_name: "tree-sitter-yaml",
            src_subpath: "src",
            ext_prefix: Some("tree_sitter_yaml"),
            lang_fn: tree_sitter_yaml::LANGUAGE,
        },
    ];

    let env_fp = cc_env_fingerprint(&target);
    let build_ts_hash = fnv1a_file(&manifest_dir.join("build.rs"));
    let pager_c_hash = fnv1a_file(&pager_c);

    let mut ts_stamp = format!("ts-pack-v4\nbuild_ts={build_ts_hash:016x}\n{env_fp}");
    for spec in specs {
        let ver = versions
            .get(spec.crate_name)
            .unwrap_or_else(|| panic!("missing {} in Cargo.lock", spec.crate_name));
        ts_stamp.push_str(spec.id);
        ts_stamp.push('=');
        ts_stamp.push_str(ver);
        ts_stamp.push('\n');
    }

    let zstd_ver = versions
        .get("zstd-sys")
        .expect("zstd-sys present in Cargo.lock");
    let pager_stamp = format!(
        "cold-pager-v4\nbuild_ts={build_ts_hash:016x}\npager_c={pager_c_hash:016x}\nzstd-sys={zstd_ver}\n{env_fp}"
    );

    let blobs_dir = out_dir.join("ts_blobs");
    let ts_stamp_path = out_dir.join(".ts_pack.stamp");
    let pager_stamp_path = out_dir.join(".cold_pager.stamp");

    let ts_cached = fs::read_to_string(&ts_stamp_path).ok().as_deref() == Some(ts_stamp.as_str())
        && out_dir.join("ts_generated.rs").is_file()
        && specs.iter().all(|s| {
            static_lib_exists(out_dir, &format!("croft_ts_{}", s.id))
                && blobs_dir.join(format!("{}.zst", s.id)).is_file()
        });

    let pager_cached = fs::read_to_string(&pager_stamp_path).ok().as_deref()
        == Some(pager_stamp.as_str())
        && static_lib_exists(out_dir, "croft_cold_pager");

    if ts_cached && pager_cached {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        for spec in specs {
            println!("cargo:rustc-link-lib=static=croft_ts_{}", spec.id);
        }
        println!("cargo:rustc-link-lib=static=croft_cold_pager");
        return;
    }

    // Invalidate prior completion stamps before mutating any native output so
    // an interrupted rebuild can never let an earlier stamp authorize a mixed
    // set of blobs, generated Rust, or static archives if inputs later revert.
    if !ts_cached {
        let _ = fs::remove_file(&ts_stamp_path);
    }
    if !pager_cached {
        let _ = fs::remove_file(&pager_stamp_path);
    }

    let opt_level = env_or_empty("OPT_LEVEL");
    let is_release = opt_level != "0" && !opt_level.is_empty();
    let is_full_release = opt_level == "3";
    let probed = probe_c_flags(is_full_release);

    if !ts_cached {
        let c_dir = out_dir.join("ts_c");
        fs::create_dir_all(&blobs_dir).expect("create ts_blobs");
        fs::create_dir_all(&c_dir).expect("create ts_c");
    }

    // Keep all mainstream grammars in fast C zstd (~1 ms inflate) with -O2
    // lexers; in full release builds compress only the largest/less-common
    // tables with LZMA1 (lc=0, lp=2, pb=2 for u16/u32 parse tables) and compile
    // their lexers at -Oz. Non-full-release profiles (dev, test, remote-fast)
    // use fast zstd level 1 and skip LZMA1 so build time stays low.
    const HOT_GRAMMARS: &[&str] = &[
        "rust",
        "c_sharp",
        "cpp",
        "c",
        "markdown",
        "markdown_inline",
        "python",
        "typescript",
        "tsx",
        "javascript",
        "go",
        "java",
        "json",
        "yaml",
        "html",
        "css",
        "bash",
        "toml",
    ];
    let zstd_level = if is_full_release { 22 } else { 1 };

    let compress_lzma1 = |raw: &[u8]| -> Option<Vec<u8>> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("xz")
            .args([
                "--format=raw",
                "--lzma1=preset=6,lc=0,lp=2,pb=2,dict=4MiB",
                "-c",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let out = std::thread::scope(|s| {
            let writer = s.spawn(move || {
                let mut stdin = stdin;
                let _ = stdin.write_all(raw);
            });
            let res = child.wait_with_output();
            let _ = writer.join();
            res
        })
        .ok()?;
        if !out.status.success() || out.stdout.len() < 5 {
            return None;
        }
        // Prefix with 1-byte LZMA1 properties: (pb=2 * 5 + lp=2) * 9 + lc=0 = 108
        let mut res = Vec::with_capacity(1 + out.stdout.len());
        res.push((2u8 * 5 + 2) * 9);
        res.extend_from_slice(&out.stdout);
        Some(res)
    };

    // Resolve crate directories up front (fast filesystem lookup, avoids repeating
    // cargo config parsing in worker threads).
    let grammar_dirs: Vec<PathBuf> = if ts_cached {
        Vec::new()
    } else {
        specs
            .iter()
            .map(|spec| {
                let ver = versions
                    .get(spec.crate_name)
                    .unwrap_or_else(|| panic!("missing {} in Cargo.lock", spec.crate_name));
                find_crate_dir(manifest_dir, spec.crate_name, ver)
            })
            .collect()
    };
    let zstd_lib_dir = if pager_cached {
        None
    } else {
        Some(
            find_crate_dir(manifest_dir, "zstd-sys", zstd_ver)
                .join("zstd")
                .join("lib"),
        )
    };

    let c_dir = out_dir.join("ts_c");
    let results: Vec<std::sync::Mutex<Option<(usize, bool)>>> = (0..specs.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    // Schedule grammars largest-parser-first (Longest Processing Time First)
    // so heavy C lexers (c_sharp, cpp, sql, typescript, tsx, ruby, rust) start
    // immediately instead of creating a single-core straggler tail.
    let mut grammar_order: Vec<usize> = if ts_cached {
        Vec::new()
    } else {
        (0..specs.len()).collect()
    };
    if !grammar_order.is_empty() {
        let parser_sizes: Vec<u64> = specs
            .iter()
            .enumerate()
            .map(|(idx, spec)| {
                fs::metadata(grammar_dirs[idx].join(spec.src_subpath).join("parser.c"))
                    .map(|m| m.len())
                    .unwrap_or(0)
            })
            .collect();
        grammar_order.sort_by(|&a, &b| parser_sizes[b].cmp(&parser_sizes[a]));
    }
    let total_tasks = grammar_order.len() + usize::from(!pager_cached);
    let next_task = std::sync::atomic::AtomicUsize::new(0);
    let workers = build_worker_count().min(total_tasks.max(1));

    let run_cold_pager = || {
        let zstd_lib = zstd_lib_dir.as_ref().unwrap();
        let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let use_amd64_asm = target_arch == "x86_64" && target_os == "linux";

        let mut build = cc::Build::new();
        build
            .cargo_metadata(false)
            .std("c11")
            .opt_level(if is_full_release {
                3
            } else if is_release {
                1
            } else {
                0
            })
            .debug(false)
            .warnings(false)
            .include(zstd_lib)
            .include(zstd_lib.join("common"))
            .include(zstd_lib.join("decompress"))
            .define("ZSTD_STRIP_ERROR_STRINGS", "1")
            .define("ZSTD_LEGACY_SUPPORT", "0")
            .define("ZSTD_MULTITHREAD", "0");
        for flag in &probed.common {
            build.flag(flag);
        }
        build
            .file(&pager_c)
            .file(zstd_lib.join("common/debug.c"))
            .file(zstd_lib.join("common/entropy_common.c"))
            .file(zstd_lib.join("common/error_private.c"))
            .file(zstd_lib.join("common/fse_decompress.c"))
            .file(zstd_lib.join("common/xxhash.c"))
            .file(zstd_lib.join("common/zstd_common.c"))
            .file(zstd_lib.join("decompress/huf_decompress.c"))
            .file(zstd_lib.join("decompress/zstd_ddict.c"))
            .file(zstd_lib.join("decompress/zstd_decompress.c"))
            .file(zstd_lib.join("decompress/zstd_decompress_block.c"));

        if use_amd64_asm {
            build.file(zstd_lib.join("decompress/huf_decompress_amd64.S"));
        } else {
            build.define("ZSTD_DISABLE_ASM", "1");
        }

        build.compile("croft_cold_pager");
    };

    let run_grammar = |idx: usize| {
        let spec = &specs[idx];
        let src_dir = grammar_dirs[idx].join(spec.src_subpath);
        let parser_path = src_dir.join("parser.c");
        let scanner_path = src_dir.join("scanner.c");
        let is_hot = HOT_GRAMMARS.contains(&spec.id);

        // 1. Serialize & compress in-memory TSLanguage tables
        let raw_ptr = unsafe { (spec.lang_fn.into_raw())() };
        let raw_blob = unsafe { serialize_language(raw_ptr) };
        let (codec_flag, compressed) = if is_full_release && !is_hot {
            if let Some(lz) = compress_lzma1(&raw_blob) {
                (0x8000_0000u32, lz)
            } else {
                (
                    0u32,
                    zstd::bulk::compress(&raw_blob, zstd_level)
                        .unwrap_or_else(|e| panic!("zstd compress {} failed: {e}", spec.id)),
                )
            }
        } else {
            (
                0u32,
                zstd::bulk::compress(&raw_blob, zstd_level)
                    .unwrap_or_else(|e| panic!("zstd compress {} failed: {e}", spec.id)),
            )
        };
        let mut file_bytes = Vec::with_capacity(4 + compressed.len());
        let hdr = (raw_blob.len() as u32) | codec_flag;
        file_bytes.extend_from_slice(&hdr.to_le_bytes());
        file_bytes.extend_from_slice(&compressed);
        let blob_len = file_bytes.len();
        let blob_path = blobs_dir.join(format!("{}.zst", spec.id));
        if fs::read(&blob_path).ok().as_deref() != Some(file_bytes.as_slice()) {
            fs::write(&blob_path, &file_bytes).expect("write ts blob");
        }

        // 2. Strip static tables from parser.c and compile lex-only + scanner.c
        let parser_src = fs::read_to_string(&parser_path).expect("read parser.c");
        let (stripped_c, has_kw) = strip_parser_c(&parser_src, spec.id);
        let lex_c_path = c_dir.join(format!("lex_{}.c", spec.id));
        if fs::read_to_string(&lex_c_path).ok().as_deref() != Some(stripped_c.as_str()) {
            fs::write(&lex_c_path, &stripped_c).expect("write lex c");
        }

        let mut build = cc::Build::new();
        build
            .cargo_metadata(false)
            .std("c11")
            .debug(false)
            .include(&src_dir)
            .file(&lex_c_path)
            .warnings(false);
        for flag in &probed.common {
            build.flag(flag);
        }
        if is_full_release {
            if is_hot && probed.has_o2 {
                build.flag("-O2");
            } else if !is_hot && probed.has_oz {
                build.flag("-Oz");
            }
        } else if is_release {
            build.opt_level(1);
        } else {
            build.opt_level(0);
        }
        if scanner_path.exists() {
            build.file(&scanner_path);
        }
        build.compile(&format!("croft_ts_{}", spec.id));

        *results[idx].lock().unwrap() = Some((blob_len, has_kw));
    };

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let task = next_task.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if task >= total_tasks {
                        break;
                    }
                    if !pager_cached && task == 0 {
                        run_cold_pager();
                    } else {
                        let order_pos = if !pager_cached { task - 1 } else { task };
                        run_grammar(grammar_order[order_pos]);
                    }
                }
            });
        }
    });

    if !ts_cached {
        let mut gen_rs = String::new();
        gen_rs.push_str("// Auto-generated by build.rs (build_ts_pack.rs)\n");

        for (idx, spec) in specs.iter().enumerate() {
            let (blob_len, has_kw) = results[idx]
                .lock()
                .unwrap()
                .expect("grammar worker produced result");
            let id = spec.id;
            gen_rs.push_str(&format!(
                "unsafe extern \"C\" {{\n    fn croft_ts_lex_{id}(lexer: *mut c_void, state: u16) -> bool;\n"
            ));
            if has_kw {
                gen_rs.push_str(&format!(
                    "    fn croft_ts_lex_kw_{id}(lexer: *mut c_void, state: u16) -> bool;\n"
                ));
            }
            if let Some(ext) = spec.ext_prefix {
                gen_rs.push_str(&format!(
                    "    fn {ext}_external_scanner_create() -> *mut c_void;\n\
                     fn {ext}_external_scanner_destroy(p: *mut c_void);\n\
                     fn {ext}_external_scanner_scan(p: *mut c_void, l: *mut c_void, w: *const bool) -> bool;\n\
                     fn {ext}_external_scanner_serialize(p: *mut c_void, b: *mut c_char) -> c_uint;\n\
                     fn {ext}_external_scanner_deserialize(p: *mut c_void, b: *const c_char, n: c_uint);\n"
                ));
            }
            gen_rs.push_str("}\n");

            let kw_expr = if has_kw {
                format!("Some(croft_ts_lex_kw_{id})")
            } else {
                "None".to_string()
            };
            let ext_expr = if let Some(ext) = spec.ext_prefix {
                format!(
                    "Some(ExtScannerFns {{ create: {ext}_external_scanner_create, destroy: {ext}_external_scanner_destroy, scan: {ext}_external_scanner_scan, serialize: {ext}_external_scanner_serialize, deserialize: {ext}_external_scanner_deserialize }})"
                )
            } else {
                "None".to_string()
            };

            gen_rs.push_str(&format!(
                "unsafe extern \"C\" fn load_{id}() -> *const () {{\n\
                     static SLOT: OnceLock<usize> = OnceLock::new();\n\
                     *SLOT.get_or_init(|| {{\n\
                         #[cfg_attr(target_os = \"linux\", unsafe(link_section = \".rodata.ts_pack\"))]\n\
                         static BLOB: [u8; {blob_len}] = *include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ts_blobs/{id}.zst\"));\n\
                         inflate_language(&BLOB, croft_ts_lex_{id}, {kw_expr}, {ext_expr}) as usize\n\
                     }}) as *const ()\n\
                 }}\n\
                 const LANG_FN_{upper}: LanguageFn = unsafe {{ LanguageFn::from_raw(load_{id}) }};\n",
                upper = id.to_ascii_uppercase(),
            ));
        }

        // 4. Emit all query string constants verbatim from the build-dep crates
        let queries: &[(&str, &str, &str)] = &[
            (
                "tree_sitter_bash",
                "HIGHLIGHT_QUERY",
                tree_sitter_bash::HIGHLIGHT_QUERY,
            ),
            (
                "tree_sitter_c",
                "HIGHLIGHT_QUERY",
                tree_sitter_c::HIGHLIGHT_QUERY,
            ),
            (
                "tree_sitter_containerfile",
                "HIGHLIGHTS_QUERY",
                tree_sitter_containerfile::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_cpp",
                "HIGHLIGHT_QUERY",
                tree_sitter_cpp::HIGHLIGHT_QUERY,
            ),
            (
                "tree_sitter_c_sharp",
                "HIGHLIGHTS_QUERY",
                tree_sitter_c_sharp::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_css",
                "HIGHLIGHTS_QUERY",
                tree_sitter_css::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_go",
                "HIGHLIGHTS_QUERY",
                tree_sitter_go::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_html",
                "HIGHLIGHTS_QUERY",
                tree_sitter_html::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_java",
                "HIGHLIGHTS_QUERY",
                tree_sitter_java::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_javascript",
                "HIGHLIGHT_QUERY",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
            ),
            (
                "tree_sitter_javascript",
                "INJECTIONS_QUERY",
                tree_sitter_javascript::INJECTIONS_QUERY,
            ),
            (
                "tree_sitter_javascript",
                "LOCALS_QUERY",
                tree_sitter_javascript::LOCALS_QUERY,
            ),
            (
                "tree_sitter_json",
                "HIGHLIGHTS_QUERY",
                tree_sitter_json::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_lua",
                "HIGHLIGHTS_QUERY",
                tree_sitter_lua::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_lua",
                "INJECTIONS_QUERY",
                tree_sitter_lua::INJECTIONS_QUERY,
            ),
            (
                "tree_sitter_lua",
                "LOCALS_QUERY",
                tree_sitter_lua::LOCALS_QUERY,
            ),
            (
                "tree_sitter_make",
                "HIGHLIGHTS_QUERY",
                tree_sitter_make::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_md",
                "HIGHLIGHT_QUERY_BLOCK",
                tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
            ),
            (
                "tree_sitter_md",
                "HIGHLIGHT_QUERY_INLINE",
                tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
            ),
            (
                "tree_sitter_md",
                "INJECTION_QUERY_INLINE",
                tree_sitter_md::INJECTION_QUERY_INLINE,
            ),
            (
                "tree_sitter_python",
                "HIGHLIGHTS_QUERY",
                tree_sitter_python::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_ql",
                "HIGHLIGHTS_QUERY",
                tree_sitter_ql::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_ruby",
                "HIGHLIGHTS_QUERY",
                tree_sitter_ruby::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_ruby",
                "LOCALS_QUERY",
                tree_sitter_ruby::LOCALS_QUERY,
            ),
            (
                "tree_sitter_rust",
                "HIGHLIGHTS_QUERY",
                tree_sitter_rust::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_rust",
                "INJECTIONS_QUERY",
                tree_sitter_rust::INJECTIONS_QUERY,
            ),
            (
                "tree_sitter_sequel",
                "HIGHLIGHTS_QUERY",
                tree_sitter_sequel::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_toml_ng",
                "HIGHLIGHTS_QUERY",
                tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_typescript",
                "HIGHLIGHTS_QUERY",
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ),
            (
                "tree_sitter_typescript",
                "LOCALS_QUERY",
                tree_sitter_typescript::LOCALS_QUERY,
            ),
            (
                "tree_sitter_xml",
                "XML_HIGHLIGHT_QUERY",
                tree_sitter_xml::XML_HIGHLIGHT_QUERY,
            ),
            (
                "tree_sitter_yaml",
                "HIGHLIGHTS_QUERY",
                tree_sitter_yaml::HIGHLIGHTS_QUERY,
            ),
        ];

        let mut by_mod: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
        for &(m, k, v) in queries {
            by_mod.entry(m).or_default().push((k, v));
        }

        let mod_langs: &[(&str, &[(&str, &str)])] = &[
            ("tree_sitter_bash", &[("LANGUAGE", "LANG_FN_BASH")]),
            ("tree_sitter_c", &[("LANGUAGE", "LANG_FN_C")]),
            ("tree_sitter_c_sharp", &[("LANGUAGE", "LANG_FN_C_SHARP")]),
            (
                "tree_sitter_containerfile",
                &[("LANGUAGE", "LANG_FN_CONTAINERFILE")],
            ),
            ("tree_sitter_cpp", &[("LANGUAGE", "LANG_FN_CPP")]),
            ("tree_sitter_css", &[("LANGUAGE", "LANG_FN_CSS")]),
            ("tree_sitter_go", &[("LANGUAGE", "LANG_FN_GO")]),
            ("tree_sitter_html", &[("LANGUAGE", "LANG_FN_HTML")]),
            ("tree_sitter_java", &[("LANGUAGE", "LANG_FN_JAVA")]),
            (
                "tree_sitter_javascript",
                &[("LANGUAGE", "LANG_FN_JAVASCRIPT")],
            ),
            ("tree_sitter_json", &[("LANGUAGE", "LANG_FN_JSON")]),
            ("tree_sitter_lua", &[("LANGUAGE", "LANG_FN_LUA")]),
            ("tree_sitter_make", &[("LANGUAGE", "LANG_FN_MAKE")]),
            (
                "tree_sitter_md",
                &[
                    ("LANGUAGE", "LANG_FN_MARKDOWN"),
                    ("INLINE_LANGUAGE", "LANG_FN_MARKDOWN_INLINE"),
                ],
            ),
            ("tree_sitter_python", &[("LANGUAGE", "LANG_FN_PYTHON")]),
            ("tree_sitter_ql", &[("LANGUAGE", "LANG_FN_QL")]),
            (
                "tree_sitter_ql_dbscheme",
                &[("LANGUAGE", "LANG_FN_QL_DBSCHEME")],
            ),
            ("tree_sitter_ruby", &[("LANGUAGE", "LANG_FN_RUBY")]),
            ("tree_sitter_rust", &[("LANGUAGE", "LANG_FN_RUST")]),
            ("tree_sitter_sequel", &[("LANGUAGE", "LANG_FN_SQL")]),
            ("tree_sitter_toml_ng", &[("LANGUAGE", "LANG_FN_TOML")]),
            (
                "tree_sitter_typescript",
                &[
                    ("LANGUAGE_TYPESCRIPT", "LANG_FN_TYPESCRIPT"),
                    ("LANGUAGE_TSX", "LANG_FN_TSX"),
                ],
            ),
            ("tree_sitter_xml", &[("LANGUAGE_XML", "LANG_FN_XML")]),
            ("tree_sitter_yaml", &[("LANGUAGE", "LANG_FN_YAML")]),
        ];

        for &(m, langs) in mod_langs {
            gen_rs.push_str(&format!("pub mod {m} {{\n    use super::*;\n"));
            for &(cname, target) in langs {
                gen_rs.push_str(&format!("    pub const {cname}: LanguageFn = {target};\n"));
            }
            if let Some(qs) = by_mod.get(m) {
                for &(qname, qval) in qs {
                    gen_rs.push_str(&format!("    pub const {qname}: &str = {qval:?};\n"));
                }
            }
            gen_rs.push_str("}\n");
        }

        let gen_path = out_dir.join("ts_generated.rs");
        if fs::read_to_string(&gen_path).ok().as_deref() != Some(gen_rs.as_str()) {
            fs::write(&gen_path, gen_rs).expect("write ts_generated.rs");
        }
        fs::write(&ts_stamp_path, &ts_stamp).expect("write ts_pack stamp");
    }

    if !pager_cached {
        fs::write(&pager_stamp_path, &pager_stamp).expect("write cold_pager stamp");
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    for spec in specs {
        println!("cargo:rustc-link-lib=static=croft_ts_{}", spec.id);
    }
    println!("cargo:rustc-link-lib=static=croft_cold_pager");
}

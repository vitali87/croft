#!/usr/bin/env python3
"""Post-link ELF cold-segment packer for croft.

Supports up to 8 demand-paged cold regions inside a standard PIE ELF64 binary:
  LOAD_R:
    - WARM_RO / COLD_RO: pre-first-frame TUI .rodata (PROT_READ, optionally prewarmed)
    - POST_RO:           post-first-frame background .rodata (PROT_READ, lazy)
    - ICE_RO:            never-touched cold .rodata (PROT_READ, LZMA1)
    - COLD_EH:           .gcc_except_table + .eh_frame_hdr + .eh_frame (PROT_READ, LZMA1)
  LOAD_RX:
    - FAST_TEXT:         empty-workspace pre-first-frame .text (PROT_READ|PROT_EXEC, prewarmed)
    - WARM_TEXT:         workload-clustered pre-first-frame TUI .text (PROT_READ|PROT_EXEC, lazy)
    - POST_TEXT:         post-first-frame background .text (PROT_READ|PROT_EXEC, lazy)
    - ICE_TEXT:          cold .text (PROT_READ|PROT_EXEC, LZMA1 + PIE BCJ)

All virtual addresses stay 100% identical; compressed holes are removed from
the file on disk and replaced with PROT_NONE (p_filesz=0) PT_LOAD reservations,
and a read-only tail PT_LOAD carries the relocated PHDRs, optional trained zstd
dictionary, chunk table, and compressed chunks.
"""

import argparse
import concurrent.futures
import ctypes
import lzma
import os
import re
import struct
import subprocess
import tempfile

PT_LOAD = 1
PT_DYNAMIC = 2
PT_PHDR = 6
PT_TLS = 7
PT_GNU_EH_FRAME = 0x6474E550
PT_GNU_RELRO = 0x6474E552

PF_X = 1
PF_W = 2
PF_R = 4

PROT_READ = 1
PROT_EXEC = 4

FLAG_BCJ_X86 = 1
FLAG_USE_DICT = 2
FLAG_LZMA1 = 4
FLAG_LZ4 = 8
FLAG_BCJ_E8 = 16
FLAG_PREWARM = 32
FLAG_PREWARM_TRIGGER = 64

COLD_MAGIC = 0x43524F4654504B31  # "CROFTPK1"
PAGE_SIZE = 4096

ALWAYS_HOT_PREFIXES = (
    "_start",
    "_init",
    "_fini",
    "croft_cold_pager",
    "cold_segv_handler",
    "cold_prewarm_worker",
    "materialize_chunk_claimed",
    "prewarm_one_chunk",
    "prewarm_atfork_",
    "ensure_zstd_contexts",
    "ensure_ddict",
    "acquire_zstd_slot",
    "release_zstd_slot",
    "spin_futex_",
    "pager_lock_",
    "lz4_block_decode",
    "bcj_e8_decode",
    "bcj_x86_decode",
    "forward_non_cold_segv",
    "croft_zstd_decompress",
    "croft_lzma1_decompress",
    "lzma1_decode",
    "lzma_",
    "CROFT_COLD_META",
    "ZSTD_",
    "HUF_",
    "FSE_",
    "XXH",
    "BIT_",
    "ERR_",
    "HIST_",
)

_LZ4_LIB = None


def _get_lz4():
    global _LZ4_LIB
    if _LZ4_LIB is None:
        lib = ctypes.CDLL("liblz4.so.1")
        lib.LZ4_compress_HC.argtypes = [
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_int,
        ]
        lib.LZ4_compress_HC.restype = ctypes.c_int
        lib.LZ4_decompress_safe.argtypes = [
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_int,
            ctypes.c_int,
        ]
        lib.LZ4_decompress_safe.restype = ctypes.c_int
        _LZ4_LIB = lib
    return _LZ4_LIB


def align_up(x: int, a: int) -> int:
    return (x + a - 1) & ~(a - 1)


def align_down(x: int, a: int) -> int:
    return x & ~(a - 1)


def _pie_bcj_xform(v: int, pc: int, encode: bool) -> int:
    u = (v + 0x02000000) & 0xFFFFFFFF
    if u < 0x04000000:
        w = ((u + pc) if encode else (u - pc)) & 0x03FFFFFF
        return (w - 0x02000000) & 0xFFFFFFFF
    return v


def _e8_bcj(buf: bytes, pc: int, encode: bool) -> bytes:
    b = bytearray(buf)
    n = len(b)
    i = 0
    while i + 5 <= n:
        op = b[i]
        if op == 0xE8 or op == 0xE9:
            v = struct.unpack_from("<I", b, i + 1)[0]
            struct.pack_into("<I", b, i + 1, _pie_bcj_xform(v, pc + i + 5, encode))
            i += 5
        else:
            i += 1
    return bytes(b)


def _pie_bcj(buf: bytes, pc: int, encode: bool) -> bytes:
    b = bytearray(buf)
    n = len(b)
    i = 0
    while i < n:
        op = b[i]
        if (op == 0xE8 or op == 0xE9) and i + 5 <= n:
            v = struct.unpack_from("<I", b, i + 1)[0]
            struct.pack_into("<I", b, i + 1, _pie_bcj_xform(v, pc + i + 5, encode))
            i += 5
        elif (
            (op == 0x48 or op == 0x4C)
            and i + 7 <= n
            and (b[i + 1] == 0x8D or b[i + 1] == 0x8B)
            and (b[i + 2] & 0xC7) == 0x05
        ):
            v = struct.unpack_from("<I", b, i + 3)[0]
            struct.pack_into("<I", b, i + 3, _pie_bcj_xform(v, pc + i + 7, encode))
            i += 7
        elif op == 0xFF and i + 6 <= n and (b[i + 1] == 0x15 or b[i + 1] == 0x25):
            v = struct.unpack_from("<I", b, i + 2)[0]
            struct.pack_into("<I", b, i + 2, _pie_bcj_xform(v, pc + i + 6, encode))
            i += 6
        elif (
            op == 0x0F
            and i + 7 <= n
            and (b[i + 1] == 0x10 or b[i + 1] == 0x28 or b[i + 1] == 0x29)
            and (b[i + 2] & 0xC7) == 0x05
        ):
            v = struct.unpack_from("<I", b, i + 3)[0]
            struct.pack_into("<I", b, i + 3, _pie_bcj_xform(v, pc + i + 7, encode))
            i += 7
        else:
            i += 1
    return bytes(b)


def bcj_encode(buf: bytes, pc: int, mode: str) -> bytes:
    if mode == "pie":
        return _pie_bcj(buf, pc, True)
    if mode == "e8":
        return _e8_bcj(buf, pc, True)
    return buf


def bcj_decode(buf: bytes, pc: int, mode: str) -> bytes:
    if mode == "pie":
        return _pie_bcj(buf, pc, False)
    if mode == "e8":
        return _e8_bcj(buf, pc, False)
    return buf


def bcj_x86_encode(buf: bytes, pc: int) -> bytes:
    return _pie_bcj(buf, pc, True)


def bcj_x86_decode(buf: bytes, pc: int) -> bytes:
    return _pie_bcj(buf, pc, False)


def parse_sections(elf_path: str) -> dict[str, tuple[int, int, int]]:
    out = subprocess.check_output(["readelf", "-S", "-W", elf_path], text=True)
    secs: dict[str, tuple[int, int, int]] = {}
    for line in out.splitlines():
        m = re.match(
            r"\s*\[\s*\d+\]\s+(\S+)\s+\S+\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)",
            line,
        )
        if m:
            secs[m.group(1)] = (
                int(m.group(2), 16),
                int(m.group(3), 16),
                int(m.group(4), 16),
            )
    return secs


def parse_nm_text_symbols(unstripped_elf: str) -> list[tuple[int, int, str]]:
    out = subprocess.check_output(["nm", "-n", "--print-size", unstripped_elf], text=True)
    syms: list[tuple[int, int, str]] = []
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 4 and parts[2] in ("t", "T", "w", "W"):
            syms.append((int(parts[0], 16), int(parts[1], 16), parts[3]))
        elif len(parts) == 3 and parts[1] in ("t", "T", "w", "W"):
            syms.append((int(parts[0], 16), 16, parts[2]))
    return syms


def compress_chunk(job: tuple[bytes, str, str | None, int, tuple[int, int, int], int, int]) -> bytes:
    chunk, codec, dict_path, level, lz_lcpb, lz_preset, lz4_level = job
    if codec == "lz4":
        if lz4_level <= 0:
            return b""
        lib = _get_lz4()
        cap = len(chunk) + len(chunk) // 16 + 1024
        dst = ctypes.create_string_buffer(cap)
        csz = lib.LZ4_compress_HC(chunk, dst, len(chunk), cap, lz4_level)
        if csz <= 0 or csz >= len(chunk):
            return b""
        return dst.raw[:csz]
    if codec == "lzma1":
        lc, lp, pb = lz_lcpb
        prop = (pb * 5 + lp) * 9 + lc
        dict_sz = min(max(65536, align_up(len(chunk), 65536)), 32 * 1024 * 1024)
        preset_val = (lz_preset - 10) | lzma.PRESET_EXTREME if lz_preset >= 10 else lz_preset
        comp = bytes([prop]) + lzma.compress(
            chunk,
            format=lzma.FORMAT_RAW,
            filters=[{
                "id": lzma.FILTER_LZMA1,
                "preset": preset_val,
                "lc": lc,
                "lp": lp,
                "pb": pb,
                "dict_size": dict_sz,
            }],
        )
    else:
        cmd = ["zstd"]
        if level > 19:
            cmd.append("--ultra")
        cmd.extend([f"-{level}", "-c"])
        if dict_path is not None:
            cmd.extend(["-D", dict_path])
        comp = subprocess.run(cmd, input=chunk, capture_output=True, check=True).stdout
    if len(comp) >= len(chunk):
        return b""
    return comp


def verify_chunk(
    raw_orig: bytes,
    enc_raw: bytes,
    comp: bytes,
    codec: str,
    dict_path: str | None,
    bcj_mode: str,
    bcj_pc: int | None,
) -> None:
    if not comp:
        dec = enc_raw
    elif codec == "lz4":
        lib = _get_lz4()
        out = ctypes.create_string_buffer(len(raw_orig))
        rc = lib.LZ4_decompress_safe(comp, out, len(comp), len(raw_orig))
        if rc != len(raw_orig):
            raise RuntimeError(f"lz4 verify failed: rc={rc} expected={len(raw_orig)}")
        dec = out.raw[:rc]
    elif codec == "lzma1":
        prop = comp[0]
        lc = prop % 9
        rem = prop // 9
        lp = rem % 5
        pb = rem // 5
        dict_sz = min(max(65536, align_up(len(raw_orig), 65536)), 32 * 1024 * 1024)
        dec = lzma.decompress(
            comp[1:],
            format=lzma.FORMAT_RAW,
            filters=[{
                "id": lzma.FILTER_LZMA1,
                "lc": lc,
                "lp": lp,
                "pb": pb,
                "dict_size": dict_sz,
            }],
        )
    else:
        cmd = ["zstd", "-d", "-c"]
        if dict_path is not None:
            cmd.extend(["-D", dict_path])
        dec = subprocess.run(cmd, input=comp, capture_output=True, check=True).stdout
    if bcj_pc is not None and bcj_mode != "none":
        dec = bcj_decode(dec, bcj_pc, bcj_mode)
    if dec != raw_orig:
        raise RuntimeError(f"chunk verify mismatch: {len(dec)} vs {len(raw_orig)}")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--unstripped", required=True)
    ap.add_argument("--stripped", required=True)
    ap.add_argument("--hot-syms", default="")
    ap.add_argument("--section-tiers", action="store_true",
                    help="Pack linker-script output sections .text.fast (FAST_TEXT), .text.warm (WARM_TEXT), and .text (ICE_TEXT) directly")
    ap.add_argument("--pack-emp-ro", action="store_true",
                    help="Include .rodata.emp at the front of COLD_RO (chunk 0) instead of keeping it uncompressed")
    ap.add_argument("--split-ro-tiers", action="store_true",
                    help="Pack .rodata.emp/.rodata.warm as WARM_RO (prewarmed fast codec) and .rodata as ICE_RO (lzma1/cold)")
    ap.add_argument("--warm-ro-codec", choices=("lz4", "zstd", "lzma1"), default="lz4")
    ap.add_argument("--warm-ro-chunk-kb", type=int, default=512)
    ap.add_argument("--post-ro-codec", choices=("lz4", "zstd", "lzma1"), default="zstd")
    ap.add_argument("--post-ro-chunk-kb", type=int, default=0)
    ap.add_argument("--output", required=True)
    ap.add_argument("--chunk-kb", type=int, default=4096,
                    help="Cold ICE .text chunk size in KiB (0 = whole region)")
    ap.add_argument("--fast-end-kb", type=int, default=0,
                    help="If > max-hot-kb, split HOT..fast_end into FAST_TEXT (LZ4/fast tier)")
    ap.add_argument("--fast-chunk-kb", type=int, default=64,
                    help="FAST_TEXT chunk size in KiB")
    ap.add_argument("--fast-codec", choices=("lz4", "zstd", "lzma1"), default="lz4")
    ap.add_argument("--fast-bcj", choices=("none", "e8", "pie"), default="none")
    ap.add_argument("--warm-chunk-kb", type=int, default=64,
                    help="WARM_TEXT chunk size in KiB")
    ap.add_argument("--warm-codec", choices=("lz4", "zstd", "lzma1"), default="zstd")
    ap.add_argument("--warm-bcj", choices=("none", "e8", "pie"), default="e8")
    ap.add_argument("--post-chunk-kb", type=int, default=512,
                    help="POST_TEXT chunk size in KiB (0 = whole region)")
    ap.add_argument("--post-codec", dest="post_text_codec", choices=("lz4", "zstd", "lzma1"), default="lzma1")
    ap.add_argument("--post-bcj", choices=("none", "e8", "pie"), default="pie")
    ap.add_argument("--warm-end-kb", type=int, default=0,
                    help="If > fast-end-kb, split .text into FAST/WARM/ICE")
    ap.add_argument("--ice-bcj", choices=("none", "e8", "pie"), default="pie")
    ap.add_argument("--ro-chunk-kb", type=int, default=32,
                    help="COLD_RO chunk size in KiB (0 = whole region)")
    ap.add_argument("--eh-chunk-kb", type=int, default=0,
                    help="COLD_EH chunk size in KiB (0 = whole region)")
    ap.add_argument("--text-codec", choices=("lz4", "zstd", "lzma1"), default="lzma1")
    ap.add_argument("--ro-codec", choices=("lz4", "zstd", "lzma1"), default="zstd")
    ap.add_argument("--eh-codec", choices=("lz4", "zstd", "lzma1"), default="lzma1")
    ap.add_argument("--lzma-preset", type=int, default=6)
    ap.add_argument("--dict-kb", type=int, default=64,
                    help="Trained zstd dict size in KiB for zstd regions (0 = disabled)")
    ap.add_argument("--zstd-level", type=int, default=22)
    ap.add_argument("--lz4-level", type=int, default=12,
                    help="LZ4-HC compression level (1..12; 0 = raw/uncompressed fast probe)")
    ap.add_argument("--no-eh-pack", action="store_true")
    ap.add_argument("--pack-rodata-after-kb", type=int, default=0,
                    help="If >=0, compress .rodata starting at this KiB offset inside .rodata (leaves .rodata.pager & .rodata.ts_pack uncompressed)")
    ap.add_argument("--pack-text-tail", action="store_true",
                    help="Also compress cold tail of .text before .init/.plt")
    ap.add_argument("--hot-margin-kb", type=int, default=64)
    ap.add_argument("--max-hot-kb", type=int, default=0,
                    help="If >0, cap uncompressed .text prefix to this many KiB (always >= always_hot_end)")
    ap.add_argument("--prewarm", action="store_true",
                    help="Mark WARM_RO/COLD_RO, FAST_TEXT, and WARM_TEXT for background prewarming")
    ap.add_argument("--prewarm-fast-only", action="store_true",
                    help="With --prewarm, only prewarm WARM_RO + FAST_TEXT (leave WARM_TEXT lazy)")
    args = ap.parse_args()

    def resolve_csz(kb: int, reg_len: int) -> int:
        if kb == 0:
            return align_up(reg_len, PAGE_SIZE)
        csz = kb * 1024
        assert csz >= PAGE_SIZE and (csz % PAGE_SIZE) == 0
        return csz

    raw = bytearray(open(args.stripped, "rb").read())
    orig_size = len(raw)

    assert raw[:4] == b"\x7fELF" and raw[4] == 2 and raw[5] == 1
    e_phoff = struct.unpack_from("<Q", raw, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", raw, 54)
    assert e_phentsize == 56
    phdrs = [
        list(struct.unpack_from("<IIQQQQQQ", raw, e_phoff + i * 56))
        for i in range(e_phnum)
    ]

    secs = parse_sections(args.stripped)
    text_va, _text_off, _text_sz = secs[".text"]
    ro_va, _ro_off, ro_sz = secs[".rodata"]
    ts_pack_sec = secs.get(".rodata.ts_pack")
    init_va = min(secs[s][0] for s in (".init", ".fini", ".plt") if s in secs)
    cold_all_sec = secs.get(".text.cold_all")

    load_indices = [i for i, ph in enumerate(phdrs) if ph[0] == PT_LOAD]
    r_idx = next(
        i for i in load_indices
        if phdrs[i][1] == PF_R and phdrs[i][3] <= ro_va < phdrs[i][3] + phdrs[i][6]
    )
    rx_idx = next(
        i for i in load_indices
        if phdrs[i][1] == (PF_R | PF_X) and phdrs[i][3] <= text_va < phdrs[i][3] + phdrs[i][6]
    )
    rw_indices = [i for i in load_indices if phdrs[i][1] == (PF_R | PF_W)]
    assert len(rw_indices) >= 1

    r_ph = phdrs[r_idx]
    rx_ph = phdrs[rx_idx]
    syms = parse_nm_text_symbols(args.unstripped)

    # --- 1. Determine cold ranges inside LOAD_R (sorted, non-overlapping) ---
    r_holes: list[tuple[str, int, int, int]] = []  # (name, start, end, csz)
    if args.split_ro_tiers:
        for wsec in (".rodata.emp", ".rodata.warm"):
            if wsec in secs and secs[wsec][2] > 0:
                wva, _woff, wsz = secs[wsec]
                w_s = align_down(wva, PAGE_SIZE)
                w_e = align_up(wva + wsz, PAGE_SIZE)
                if r_holes:
                    w_s = max(w_s, r_holes[-1][2])
                if w_e > w_s:
                    r_holes.append(("WARM_RO", w_s, w_e, resolve_csz(args.warm_ro_chunk_kb, w_e - w_s)))
        if ".rodata.post" in secs and secs[".rodata.post"][2] > 0:
            pva, _poff, psz = secs[".rodata.post"]
            p_s = align_down(pva, PAGE_SIZE)
            p_e = align_up(pva + psz, PAGE_SIZE)
            if r_holes:
                p_s = max(p_s, r_holes[-1][2])
            if p_e > p_s:
                r_holes.append(("POST_RO", p_s, p_e, resolve_csz(args.post_ro_chunk_kb, p_e - p_s)))
        ro_c_start = align_up(ro_va + max(0, args.pack_rodata_after_kb) * 1024, PAGE_SIZE)
        if r_holes:
            ro_c_start = max(ro_c_start, r_holes[-1][2])
        ro_c_end = align_down(ro_va + ro_sz, PAGE_SIZE)
        if ro_c_end > ro_c_start + PAGE_SIZE:
            r_holes.append(("ICE_RO", ro_c_start, ro_c_end, resolve_csz(args.ro_chunk_kb, ro_c_end - ro_c_start)))
    elif args.pack_rodata_after_kb >= 0:
        ro_base = secs[".rodata.emp"][0] if (args.pack_emp_ro and ".rodata.emp" in secs) else ro_va
        ro_c_start = align_up(ro_base + args.pack_rodata_after_kb * 1024, PAGE_SIZE)
        ro_c_end = align_down(ro_va + ro_sz, PAGE_SIZE)
        if ro_c_end > ro_c_start + PAGE_SIZE:
            r_holes.append(("COLD_RO", ro_c_start, ro_c_end, resolve_csz(args.ro_chunk_kb, ro_c_end - ro_c_start)))

    ro_all_end = ro_va + ro_sz
    if ts_pack_sec is not None:
        ro_all_end = max(ro_all_end, ts_pack_sec[0] + ts_pack_sec[2])
    rx_page_start = align_down(rx_ph[3], PAGE_SIZE)
    cold_eh_start = align_up(ro_all_end, PAGE_SIZE)
    cold_eh_end = min(align_up(r_ph[3] + r_ph[6], PAGE_SIZE), rx_page_start)
    pack_eh = (not args.no_eh_pack) and (cold_eh_end > cold_eh_start)
    if pack_eh:
        r_holes.append(("COLD_EH", cold_eh_start, cold_eh_end, resolve_csz(args.eh_chunk_kb, cold_eh_end - cold_eh_start)))

    # --- 2. Determine cold ranges inside LOAD_RX (sorted, non-overlapping) ---
    rx_holes: list[tuple[str, int, int, int]] = []

    if args.section_tiers:
        if ".text.fast" in secs and secs[".text.fast"][2] > 0:
            fva, _foff, fsz = secs[".text.fast"]
            f_s = align_down(fva, PAGE_SIZE)
            f_e = align_up(fva + fsz, PAGE_SIZE)
            if f_e > f_s:
                rx_holes.append(("FAST_TEXT", f_s, f_e, resolve_csz(args.fast_chunk_kb, f_e - f_s)))
        if ".text.warm" in secs and secs[".text.warm"][2] > 0:
            wva, _woff, wsz = secs[".text.warm"]
            w_s = align_down(wva, PAGE_SIZE)
            w_e = align_up(wva + wsz, PAGE_SIZE)
            if rx_holes:
                w_s = max(w_s, rx_holes[-1][2])
            if w_e > w_s:
                rx_holes.append(("WARM_TEXT", w_s, w_e, resolve_csz(args.warm_chunk_kb, w_e - w_s)))
        if ".text.post" in secs and secs[".text.post"][2] > 0:
            pva, _poff, psz = secs[".text.post"]
            p_s = align_down(pva, PAGE_SIZE)
            p_e = align_up(pva + psz, PAGE_SIZE)
            if rx_holes:
                p_s = max(p_s, rx_holes[-1][2])
            if p_e > p_s:
                rx_holes.append(("POST_TEXT", p_s, p_e, resolve_csz(args.post_chunk_kb, p_e - p_s)))
        ice_s = align_up(text_va, PAGE_SIZE)
        if rx_holes:
            ice_s = max(ice_s, rx_holes[-1][2])
        ice_e = align_down(text_va + _text_sz, PAGE_SIZE)
        if ice_e > ice_s:
            rx_holes.append(("ICE_TEXT", ice_s, ice_e, resolve_csz(args.chunk_kb, ice_e - ice_s)))
    elif args.pack_text_tail:
        hot_names = {
            line.strip()
            for line in open(args.hot_syms, encoding="utf-8")
            if line.strip() and not line.strip().startswith("#")
        } if args.hot_syms else set()
        always_hot_end = text_va
        pgo_ends: list[tuple[int, str]] = []
        for va, sz, name in syms:
            if not (text_va <= va < init_va):
                continue
            end = va + max(sz, 1)
            if any(name.startswith(p) for p in ALWAYS_HOT_PREFIXES):
                always_hot_end = max(always_hot_end, end)
            if name in hot_names:
                pgo_ends.append((end, name))
        pgo_ends.sort()
        max_hot_end = always_hot_end
        if pgo_ends:
            cut = pgo_ends[-1][0]
            for j in range(len(pgo_ends) - 1):
                if pgo_ends[j][0] >= always_hot_end and (pgo_ends[j + 1][0] - pgo_ends[j][0]) > 256 * 1024:
                    cut = pgo_ends[j][0]
                    break
            max_hot_end = max(always_hot_end, cut)
        full_hot_end = align_up(max_hot_end + args.hot_margin_kb * 1024, PAGE_SIZE)
        if args.max_hot_kb > 0:
            cap_va = text_va + args.max_hot_kb * 1024
            hot_cut_va = max(always_hot_end + PAGE_SIZE, min(max_hot_end, cap_va))
            mid_start = align_up(hot_cut_va + args.hot_margin_kb * 1024, PAGE_SIZE)
        else:
            mid_start = full_hot_end
        mid_end = align_down(init_va, PAGE_SIZE)

        cur = mid_start
        if args.fast_end_kb > 0:
            fast_end = min(mid_end, align_up(text_va + args.fast_end_kb * 1024, PAGE_SIZE))
            if fast_end > cur + PAGE_SIZE:
                rx_holes.append(("FAST_TEXT", cur, fast_end, resolve_csz(args.fast_chunk_kb, fast_end - cur)))
                cur = fast_end
        if args.warm_end_kb > 0:
            warm_end = min(mid_end, align_up(text_va + args.warm_end_kb * 1024, PAGE_SIZE))
            if warm_end > cur + PAGE_SIZE:
                rx_holes.append(("WARM_TEXT", cur, warm_end, resolve_csz(args.warm_chunk_kb, warm_end - cur)))
                cur = warm_end
        if mid_end > cur + PAGE_SIZE:
            rname = "ICE_TEXT" if (args.fast_end_kb > 0 or args.warm_end_kb > 0) else "COLD_MID"
            rx_holes.append((rname, cur, mid_end, resolve_csz(args.chunk_kb, mid_end - cur)))

    if cold_all_sec is not None and cold_all_sec[0] >= init_va:
        ca_va, _ca_off, _ca_sz = cold_all_sec
        assert (ca_va & (PAGE_SIZE - 1)) == 0, ".text.cold_all must be 4 KiB aligned"
        next_load_va = min(phdrs[i][3] for i in load_indices if phdrs[i][3] > rx_ph[3])
        ca_end = min(align_up(rx_ph[3] + rx_ph[6], PAGE_SIZE), align_down(next_load_va, PAGE_SIZE))
        if ca_end > ca_va:
            rx_holes.append(("COLD_ALL", ca_va, ca_end, resolve_csz(args.chunk_kb, ca_end - ca_va)))

    assert len(r_holes) + len(rx_holes) <= 8, f"too many regions ({len(r_holes) + len(rx_holes)} > 8)"
    assert rx_holes, "no cold .text regions found to pack!"
    for hname, hs, he, _ in r_holes:
        assert r_ph[3] <= hs < he <= align_up(r_ph[3] + r_ph[6], PAGE_SIZE), (
            f"R hole {hname} [0x{hs:x}..0x{he:x}) outside LOAD_R [0x{r_ph[3]:x}..0x{r_ph[3]+r_ph[6]:x})"
        )
    for hname, hs, he, _ in rx_holes:
        assert rx_ph[3] <= hs < he <= align_up(rx_ph[3] + rx_ph[6], PAGE_SIZE), (
            f"RX hole {hname} [0x{hs:x}..0x{he:x}) outside LOAD_RX [0x{rx_ph[3]:x}..0x{rx_ph[3]+rx_ph[6]:x})"
        )

    # Hard safety check: ZERO ALWAYS_HOT symbols may fall in any cold range!
    for va, sz, name in syms:
        if any(name.startswith(p) for p in ALWAYS_HOT_PREFIXES):
            for hname, hs, he, _ in rx_holes:
                if va + max(sz, 1) > hs and va < he:
                    raise RuntimeError(
                        f"SAFETY VIOLATION: always-hot symbol {name} (0x{va:x}) inside {hname} [0x{hs:x}..0x{he:x})!"
                    )

    hot_r_total = r_ph[6] - sum(he - hs for _, hs, he, _ in r_holes)
    hot_rx_total = rx_ph[6] - sum(he - hs for _, hs, he, _ in rx_holes)
    print(f"[pack] HOT  R  tot: {hot_r_total / 1048576:.2f} MiB uncompressed")
    for hname, hs, he, csz in r_holes:
        print(f"[pack] {hname:11s}: 0x{hs:x} .. 0x{he:x} ({(he - hs) / 1048576:.2f} MiB, csz={csz//1024} KiB)")
    print(f"[pack] HOT  RX tot: {hot_rx_total / 1048576:.2f} MiB uncompressed")
    for hname, hs, he, csz in rx_holes:
        print(f"[pack] {hname:11s}: 0x{hs:x} .. 0x{he:x} ({(he - hs) / 1048576:.2f} MiB, csz={csz//1024} KiB)")

    def slice_from_ph(ph: list[int], va_start: int, va_end: int) -> bytes:
        file_start = ph[2] + (va_start - ph[3])
        avail = max(0, (ph[2] + ph[5]) - file_start)
        need = va_end - va_start
        chunk = bytes(raw[file_start : file_start + min(avail, need)])
        if len(chunk) < need:
            chunk += b"\x00" * (need - len(chunk))
        return chunk

    r_raw_regions = [(hname, hs, he, csz, slice_from_ph(r_ph, hs, he)) for hname, hs, he, csz in r_holes]
    rx_raw_regions = [(hname, hs, he, csz, slice_from_ph(rx_ph, hs, he)) for hname, hs, he, csz in rx_holes]

    regions_meta: list[dict] = []
    chunk_descs: list[tuple[int, int]] = []
    chunks_blob = bytearray()
    dict_bytes = b""

    def rx_codec_bcj(hname: str) -> tuple[str, str]:
        if hname == "FAST_TEXT":
            return args.fast_codec, args.fast_bcj
        if hname == "WARM_TEXT":
            return args.warm_codec, args.warm_bcj
        if hname == "POST_TEXT":
            return args.post_text_codec, args.post_bcj
        return args.text_codec, args.ice_bcj

    with tempfile.TemporaryDirectory() as td:
        dict_path: str | None = None
        # Train a zstd dict on whichever multi-chunk regions use zstd!
        dict_corpus = b""
        dict_target_kind = None
        if args.dict_kb > 0:
            zstd_rx = [
                (hname, hs, rbytes, rx_codec_bcj(hname)[1])
                for hname, hs, _he, csz, rbytes in rx_raw_regions
                if rx_codec_bcj(hname)[0] == "zstd" and len(rbytes) > csz
            ]
            if zstd_rx:
                dict_corpus = b"".join(bcj_encode(rbytes, hs & 0xFFFFFFFF, bmode) for _, hs, rbytes, bmode in zstd_rx)
                dict_target_kind = "text"
            elif args.ro_codec == "zstd":
                for hname, _hs, _he, csz, rbytes in r_raw_regions:
                    if hname == "COLD_RO" and len(rbytes) > csz:
                        dict_corpus = rbytes
                        dict_target_kind = "ro"
                        break
        if dict_corpus and len(dict_corpus) >= 128 * 1024:
            sdir = os.path.join(td, "samples")
            os.mkdir(sdir)
            samp_sz = 8192 if dict_target_kind == "ro" else 16384
            step = max(samp_sz, len(dict_corpus) // 400)
            for idx, o in enumerate(range(0, len(dict_corpus) - samp_sz, step)):
                open(os.path.join(sdir, f"s{idx}"), "wb").write(dict_corpus[o : o + samp_sz])
            dict_path = os.path.join(td, "cold.dict")
            subprocess.run(
                ["zstd", "--train", "-r", sdir, f"--maxdict={args.dict_kb * 1024}", "-o", dict_path],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=True,
            )
            dict_bytes = open(dict_path, "rb").read()
            print(f"[pack] trained zstd dict ({dict_target_kind}): {len(dict_bytes):,} B")

        def pack_region(
            name: str,
            vaddr: int,
            raw_bytes: bytes,
            csz: int,
            prot: int,
            codec: str,
            bcj_mode: str,
            use_dict: bool,
            lz_lcpb: tuple[int, int, int],
            extra_flags: int = 0,
        ) -> None:
            first_idx = len(chunk_descs)
            dp = dict_path if (codec == "zstd" and use_dict and dict_path is not None) else None
            flags = extra_flags
            if bcj_mode == "pie":
                flags |= FLAG_BCJ_X86
            elif bcj_mode == "e8":
                flags |= FLAG_BCJ_E8
            if codec == "lzma1":
                flags |= FLAG_LZMA1
            elif codec == "lz4":
                flags |= FLAG_LZ4
            elif dp is not None:
                flags |= FLAG_USE_DICT

            jobs = []
            raw_chunks: list[tuple[bytes, bytes, int | None]] = []
            for off in range(0, len(raw_bytes), csz):
                c = raw_bytes[off : off + csz]
                bcj_pc = ((vaddr + off) & 0xFFFFFFFF) if bcj_mode != "none" else None
                enc = bcj_encode(c, bcj_pc, bcj_mode) if bcj_pc is not None else c
                jobs.append((enc, codec, dp, args.zstd_level, lz_lcpb, args.lzma_preset, args.lz4_level))
                raw_chunks.append((c, enc, bcj_pc))

            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as ex:
                comps = list(ex.map(compress_chunk, jobs))

            comp_total = 0
            for (orig_c, enc_c, bcj_pc), comp in zip(raw_chunks, comps):
                verify_chunk(orig_c, enc_c, comp, codec, dp, bcj_mode, bcj_pc)
                rel_off = len(chunks_blob)
                if not comp:
                    chunks_blob.extend(enc_c)
                    chunk_descs.append((rel_off, 0))
                    comp_total += len(enc_c)
                else:
                    chunks_blob.extend(comp)
                    chunk_descs.append((rel_off, len(comp)))
                    comp_total += len(comp)

            print(
                f"[pack] region {name:10s} ({codec:5s}/{bcj_mode:4s}): {len(raw_bytes):10,} B -> {comp_total:10,} B "
                f"({100.0 * comp_total / len(raw_bytes):.1f}%, {len(raw_chunks)} chunks)"
            )
            regions_meta.append(
                {
                    "vaddr": vaddr,
                    "size": len(raw_bytes),
                    "chunk_size": csz,
                    "prot": prot,
                    "flags": flags,
                    "first_chunk_index": first_idx,
                    "num_chunks": len(raw_chunks),
                }
            )

        for hname, hs, _he, csz, rbytes in r_raw_regions:
            if hname == "WARM_RO":
                pack_region(
                    hname, hs, rbytes, csz, PROT_READ,
                    args.warm_ro_codec, "none", False, (3, 0, 2),
                    FLAG_PREWARM if args.prewarm else 0,
                )
            elif hname == "POST_RO":
                pack_region(
                    hname, hs, rbytes, csz, PROT_READ,
                    args.post_ro_codec, "none", False, (3, 0, 2),
                    0,
                )
            elif hname == "ICE_RO":
                pack_region(
                    hname, hs, rbytes, csz, PROT_READ,
                    args.ro_codec, "none", False, (3, 0, 2),
                    0,
                )
            elif hname == "COLD_RO":
                pack_region(
                    hname, hs, rbytes, csz, PROT_READ,
                    args.ro_codec, "none", dict_target_kind == "ro", (3, 0, 2),
                    FLAG_PREWARM if args.prewarm else 0,
                )
            else:
                pack_region(
                    hname, hs, rbytes, csz, PROT_READ,
                    args.eh_codec, "none", False, (2, 2, 2),
                )
        for hname, hs, _he, csz, rbytes in rx_raw_regions:
            reg_codec, reg_bcj = rx_codec_bcj(hname)
            ef = 0
            if args.prewarm and (
                hname == "FAST_TEXT" or (hname == "WARM_TEXT" and not args.prewarm_fast_only)
            ):
                ef = FLAG_PREWARM | FLAG_PREWARM_TRIGGER
            pack_region(
                hname, hs, rbytes, csz, PROT_READ | PROT_EXEC,
                reg_codec, reg_bcj, dict_target_kind == "text", (4, 0, 0),
                ef,
            )

    # Compact ELF file on disk
    out = bytearray()

    def pad_for_vaddr(vaddr: int) -> int:
        cur = len(out)
        pad = ((vaddr & (PAGE_SIZE - 1)) - (cur & (PAGE_SIZE - 1))) & (PAGE_SIZE - 1)
        if pad:
            out.extend(b"\x00" * pad)
        return len(out)

    new_phdrs: list[list[int]] = []
    rw_shifts: list[tuple[int, int, int]] = []
    rw_out_spans: list[tuple[int, int]] = []
    max_vaddr = 0

    def emit_split_load(ph: list[int], holes: list[tuple[str, int, int, int]]) -> None:
        _p_type, p_flags, p_offset, p_vaddr, _p_paddr, p_filesz, _p_memsz, _p_align = ph
        cur_va = p_vaddr
        end_va = p_vaddr + p_filesz
        for _hname, hs, he, _csz in holes:
            if hs > cur_va:
                seg_sz = hs - cur_va
                seg_old_off = p_offset + (cur_va - p_vaddr)
                seg_new_off = 0 if cur_va == 0 else pad_for_vaddr(cur_va)
                out.extend(raw[seg_old_off : seg_old_off + seg_sz])
                new_phdrs.append([PT_LOAD, p_flags, seg_new_off, cur_va, cur_va, seg_sz, seg_sz, PAGE_SIZE])
            new_phdrs.append([PT_LOAD, 0, 0, hs, hs, 0, he - hs, PAGE_SIZE])
            cur_va = he
        if end_va > cur_va:
            seg_sz = end_va - cur_va
            seg_old_off = p_offset + (cur_va - p_vaddr)
            seg_new_off = pad_for_vaddr(cur_va)
            out.extend(raw[seg_old_off : seg_old_off + seg_sz])
            new_phdrs.append([PT_LOAD, p_flags, seg_new_off, cur_va, cur_va, seg_sz, seg_sz, PAGE_SIZE])

    for i, ph in enumerate(phdrs):
        p_type, p_flags, p_offset, p_vaddr, p_paddr, p_filesz, p_memsz, p_align = ph
        if p_type == PT_LOAD:
            max_vaddr = max(max_vaddr, p_vaddr + p_memsz)

        if i == r_idx:
            assert p_offset == 0 and p_vaddr == 0
            emit_split_load(ph, r_holes)
        elif i == rx_idx:
            emit_split_load(ph, rx_holes)
        elif p_type == PT_LOAD:
            new_off = pad_for_vaddr(p_vaddr)
            out.extend(raw[p_offset : p_offset + p_filesz])
            rw_shifts.append((p_vaddr, p_vaddr + p_memsz, new_off - p_offset))
            rw_out_spans.append((new_off, p_filesz))
            new_phdrs.append([PT_LOAD, p_flags, new_off, p_vaddr, p_paddr, p_filesz, p_memsz, PAGE_SIZE])
        else:
            new_phdrs.append(list(ph))

    for ph in new_phdrs:
        if ph[0] in (PT_TLS, PT_DYNAMIC, PT_GNU_RELRO):
            for va_s, va_e, delta in rw_shifts:
                if va_s <= ph[3] < va_e:
                    ph[2] += delta
                    break
        elif ph[0] == PT_GNU_EH_FRAME and pack_eh:
            ph[2] = 0

    # Ensure `croft_cold_pager_ctor` is entry [0] of `.init_array`.
    if ".init_array" in secs:
        ia_va, ia_old_off, ia_sz = secs[".init_array"]
        ctor_addrs = [va for va, _sz, name in syms if name == "croft_cold_pager_ctor"]
        if ctor_addrs and ia_sz >= 16 and ia_sz % 8 == 0:
            ctor_va = ctor_addrs[0]
            ia_new_off = None
            for va_s, va_e, delta in rw_shifts:
                if va_s <= ia_va < va_e:
                    ia_new_off = ia_old_off + delta
                    break
            if ia_new_off is not None:
                n_ent = ia_sz // 8
                entries = list(struct.unpack_from(f"<{n_ent}Q", out, ia_new_off))
                if ctor_va in entries and entries[0] != ctor_va:
                    entries.remove(ctor_va)
                    entries.insert(0, ctor_va)
                    struct.pack_into(f"<{n_ent}Q", out, ia_new_off, *entries)
                    print(f"[pack] reordered .init_array so croft_cold_pager_ctor (0x{ctor_va:x}) runs first")

    blob_va = align_up(max_vaddr, PAGE_SIZE)
    blob_off = pad_for_vaddr(blob_va)
    assert (blob_off & (PAGE_SIZE - 1)) == 0 and (blob_va & (PAGE_SIZE - 1)) == 0

    num_final_phdrs = len(new_phdrs) + 1
    phdr_table_sz = num_final_phdrs * 56
    dict_off = align_up(phdr_table_sz, 16)
    chunk_table_off = align_up(dict_off + len(dict_bytes), 8)
    chunks_base_off = align_up(chunk_table_off + len(chunk_descs) * 8, 16)
    blob_total_sz = chunks_base_off + len(chunks_blob)

    new_phdrs.append([PT_LOAD, PF_R, blob_off, blob_va, blob_va, blob_total_sz, blob_total_sz, PAGE_SIZE])

    for ph in new_phdrs:
        if ph[0] == PT_PHDR:
            ph[2] = blob_off
            ph[3] = blob_va
            ph[4] = blob_va
            ph[5] = phdr_table_sz
            ph[6] = phdr_table_sz

    magic_bytes = struct.pack("<Q", COLD_MAGIC)
    hits = []
    for span_off, span_sz in rw_out_spans:
        region = out[span_off : span_off + span_sz]
        pos = region.find(magic_bytes)
        while pos != -1:
            hits.append(span_off + pos)
            pos = region.find(magic_bytes, pos + 8)
    assert len(hits) == 1, f"expected 1 CROFT_COLD_META magic in RW segments, found {len(hits)}"
    meta_file_off = hits[0]

    meta_buf = bytearray()
    meta_buf.extend(
        struct.pack(
            "<QQIIIIII",
            COLD_MAGIC,
            blob_va,
            dict_off,
            len(dict_bytes),
            chunk_table_off,
            len(chunk_descs),
            len(regions_meta),
            0,
        )
    )
    for r in regions_meta:
        meta_buf.extend(
            struct.pack(
                "<QQIIIIII",
                r["vaddr"],
                r["size"],
                r["chunk_size"],
                r["prot"],
                r["flags"],
                r["first_chunk_index"],
                r["num_chunks"],
                0,
            )
        )
    out[meta_file_off : meta_file_off + len(meta_buf)] = meta_buf

    blob_start = len(out)
    assert blob_start == blob_off
    for ph in new_phdrs:
        out.extend(struct.pack("<IIQQQQQQ", *ph))
    out.extend(b"\x00" * (dict_off - (len(out) - blob_start)))
    out.extend(dict_bytes)
    out.extend(b"\x00" * (chunk_table_off - (len(out) - blob_start)))
    for rel_off, comp_sz in chunk_descs:
        out.extend(struct.pack("<II", chunks_base_off + rel_off, comp_sz))
    out.extend(b"\x00" * (chunks_base_off - (len(out) - blob_start)))
    out.extend(chunks_blob)
    assert len(out) - blob_start == blob_total_sz

    struct.pack_into("<Q", out, 32, blob_off)
    struct.pack_into("<Q", out, 40, 0)
    struct.pack_into("<H", out, 56, len(new_phdrs))
    struct.pack_into("<HH", out, 60, 0, 0)

    tmp_out = args.output + ".tmp"
    with open(tmp_out, "wb") as f:
        f.write(out)
    os.chmod(tmp_out, 0o755)
    os.replace(tmp_out, args.output)

    final_size = len(out)
    print(
        f"[pack] DONE: {orig_size:,} B -> {final_size:,} B "
        f"({final_size / 1048576:.3f} MiB, {100.0 * (1.0 - final_size / orig_size):.2f}% packed reduction)"
    )


if __name__ == "__main__":
    main()

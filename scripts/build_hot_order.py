#!/usr/bin/env python3
"""Generate an exact ld.lld --symbol-ordering-file from merged PGO profdata
and an unstripped binary (matching Rust v0 crate disambiguators accurately).

Tier 0 (first in .text): CRT/startup, pager/zstd/lzma, 5 hot tree-sitter lexers.
Tier 1 (next in .text):  All functions executed during PGO training (sorted by
                         descending execution count).
"""

import argparse
import os
import re
import subprocess


ALWAYS_FIRST = [
    "_start",
    "_init",
    "_fini",
    "frame_dummy",
    "register_tm_clones",
    "deregister_tm_clones",
    "__do_global_dtors_aux",
    "croft_cold_pager_ctor",
    "croft_cold_pager_dtor",
    "croft_cold_pager_reinstall",
    "croft_cold_pager_trigger_prewarm",
    "cold_segv_handler",
    "cold_prewarm_worker",
    "materialize_chunk_claimed",
    "prewarm_one_chunk",
    "prewarm_atfork_prepare",
    "prewarm_atfork_parent",
    "prewarm_atfork_child",
    "acquire_zstd_slot",
    "release_zstd_slot",
    "ensure_ddict",
    "spin_futex_lock",
    "spin_futex_unlock",
    "lz4_block_decode",
    "bcj_e8_decode",
    "bcj_x86_decode",
    "forward_non_cold_segv",
    "croft_zstd_decompress",
    "croft_lzma1_decompress",
    "lzma1_decode_with_probs",
    "main",
]

HOT_SUBSTRINGS = (
    "ARGV_INIT_ARRAY",
    "lang_start",
    "stack_overflow",
    "croft_cold_pager",
    "croft_zstd_",
    "croft_lzma1_",
    "lzma1_decode",
    "lzma_",
    "ZSTD_",
    "HUF_",
    "FSE_",
    "XXH",
    "BIT_",
    "HIST_",
    "ERR_",
)

CS_RE = re.compile(r"Cs[0-9A-Za-z]+_")
LLVM_RE = re.compile(r"\.llvm\.\d+$")


def norm(sym: str) -> str:
    return LLVM_RE.sub("", CS_RE.sub("CsX_", sym))


def parse_profdata_counts(llvm_profdata: str, prof_path: str) -> dict[str, int]:
    show_out = subprocess.check_output(
        [llvm_profdata, "show", "--all-functions", "--counts", prof_path],
        text=True,
    )
    hot_counts: dict[str, int] = {}
    cur_fn = None
    cur_max = 0
    for line in show_out.splitlines():
        s = line.strip()
        if s.endswith(":") and not s.startswith(("Hash:", "Counters:", "Function count:", "Block counts:")):
            if cur_fn is not None and cur_max > 0:
                sym = cur_fn.split(";")[-1]
                hot_counts[sym] = max(hot_counts.get(sym, 0), cur_max)
            cur_fn = s[:-1]
            cur_max = 0
        elif s.startswith("Function count:"):
            cur_max = max(cur_max, int(s.split(":", 1)[1].strip()))
        elif s.startswith("Block counts:"):
            for tok in s.split("[", 1)[1].rstrip("]").split(","):
                tok = tok.strip()
                if tok:
                    cur_max = max(cur_max, int(tok))
    if cur_fn is not None and cur_max > 0:
        sym = cur_fn.split(";")[-1]
        hot_counts[sym] = max(hot_counts.get(sym, 0), cur_max)
    return hot_counts


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--profdata", required=True)
    ap.add_argument("--cli-profdata", default="", help="Optional CLI-only profdata placed right after Tier 0")
    ap.add_argument("--binary", required=True, help="Unstripped binary to match exact symbol names against")
    ap.add_argument("--output", required=True)
    args = ap.parse_args()

    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    llvm_profdata = os.path.join(sysroot, "lib/rustlib/x86_64-unknown-linux-gnu/bin/llvm-profdata")

    hot_counts = parse_profdata_counts(llvm_profdata, args.profdata)
    cli_counts = parse_profdata_counts(llvm_profdata, args.cli_profdata) if args.cli_profdata else {}

    norm_counts: dict[str, int] = {}
    for sym, cnt in hot_counts.items():
        ns = norm(sym)
        if cnt > norm_counts.get(ns, 0):
            norm_counts[ns] = cnt

    cli_norm: dict[str, int] = {}
    for sym, cnt in cli_counts.items():
        ns = norm(sym)
        if cnt > cli_norm.get(ns, 0):
            cli_norm[ns] = cnt

    nm_out = subprocess.check_output(["nm", "--defined-only", "--print-size", args.binary], text=True)
    tier0: list[str] = list(ALWAYS_FIRST)
    cli_matched: list[tuple[int, int, str]] = []
    tui_matched: list[tuple[int, int, str]] = []
    for line in nm_out.splitlines():
        parts = line.split()
        if len(parts) == 4 and parts[2] in ("t", "T", "w", "W"):
            sz = int(parts[1], 16)
            sym = parts[3]
        elif len(parts) == 3 and parts[1] in ("t", "T", "w", "W"):
            sz = 16
            sym = parts[2]
        else:
            continue
        if any(k in sym for k in HOT_SUBSTRINGS):
            tier0.append(sym)
        ccnt = cli_counts.get(sym)
        if ccnt is None:
            ccnt = cli_norm.get(norm(sym))
        if ccnt is not None and ccnt > 0:
            cli_matched.append((ccnt, sz, sym))
        cnt = hot_counts.get(sym)
        if cnt is None:
            cnt = norm_counts.get(norm(sym))
        if cnt is not None and cnt > 0:
            tui_matched.append((cnt, sz, sym))

    cli_matched.sort(key=lambda t: (-t[0], t[2]))
    tui_matched.sort(key=lambda t: (-t[0], t[2]))
    seen: set[str] = set()
    ordered: list[str] = []
    for sym in tier0:
        if sym not in seen:
            seen.add(sym)
            ordered.append(sym)
    cli_bytes = 0
    for _cnt, sz, sym in cli_matched:
        if sym not in seen:
            seen.add(sym)
            ordered.append(sym)
            cli_bytes += sz
    tui_bytes = 0
    for _cnt, sz, sym in tui_matched:
        if sym not in seen:
            seen.add(sym)
            ordered.append(sym)
            tui_bytes += sz

    with open(args.output, "w", encoding="utf-8") as f:
        for sym in ordered:
            f.write(sym + "\n")

    print(
        f"[hot_order] cli={len(cli_matched):,} ({cli_bytes / 1024:.0f} KiB), "
        f"tui={len(tui_matched):,} (+{tui_bytes / 1048576:.2f} MiB), "
        f"total ordered={len(ordered):,} -> {args.output}"
    )


if __name__ == "__main__":
    main()

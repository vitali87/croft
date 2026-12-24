#!/usr/bin/env python3
"""ICF-exact 8-tier ELF section convergence for croft release packing.

Iteratively links with `ld.lld -Map` + `--print-icf-sections` and traces
4 KiB raw-probe cold-pager page faults across all 5 CLI and 10 TUI workloads
(both `--zen` and default non-`--zen` sidebar UI, separating main-thread +
fork-child paths from background-thread paths) until:
  - CLI faults = 0 across all 5 CLI workloads
  - Fast TUI workloads (empty_ws, empty_norm, sqlite, tgz, csv, rs, cs, cpp)
    main+fork faults stay inside WARM_RO + FAST_TEXT
  - Heavy TUI workloads (md, svg) main+fork faults stay inside WARM_RO + FAST_TEXT + WARM_TEXT
  - ICE_RO faults = 0 and ICE_TEXT faults = 0 across all 15 workloads (multi-trial)

Output layout (8 compressed cold regions, matching COLD_MAX_REGIONS = 8):
  LOAD_R:
    .rodata.pager   (UNCOMPRESSED)
    .rodata.cli     (UNCOMPRESSED: .rodata.cst* + CLI rodata)
    .rodata.str     (UNCOMPRESSED: .rodata.str1.{1,2,4})
    .rodata.warm    (WARM_RO:      pre-first-frame TUI rodata, prewarmed)
    .rodata.post    (POST_RO:      post-first-frame / bg rodata incl. libring, lazy)
    .rodata         (ICE_RO:       LZMA1, 0 faults on all 15 workloads)
    .rodata.ts_pack (UNCOMPRESSED, already compressed tree-sitter tables)
    .gcc_except_table + .eh_frame_hdr + .eh_frame (COLD_EH: LZMA1)

  LOAD_RX:
    .text.pager     (UNCOMPRESSED)
    .text.cli       (UNCOMPRESSED: CRT + libc_nonshared + all 5 CLI workloads)
    .text.fast      (FAST_TEXT:    fast TUI workloads main+fork code, LZ4/e8, prewarmed)
    .text.warm      (WARM_TEXT:    heavy TUI (md/svg) main+fork code, zstd/pie, prewarmed)
    .text.post      (POST_TEXT:    post-first-frame & background thread code, zstd/pie, lazy)
    .text           (ICE_TEXT:     LZMA1 + PIE BCJ, 0 faults on all 15 workloads)
"""

from __future__ import annotations

import argparse
import bisect
import fcntl
import json
import os
import pty
import re
import select
import shutil
import signal
import sqlite3
import struct
import subprocess
import tarfile
import tempfile
import termios
import time
from collections import defaultdict
from pathlib import Path

COLD_MAGIC = 0x43524F4654504B31  # "CROFTPK1"
PID_PREFIX_RE = re.compile(r"^(?:\[pid\s+)?(\d+)\]?\s+")
MPROT_RE = re.compile(r"mprotect\(0x([0-9a-f]+),\s*(\d+),\s*PROT_NONE\)")
SEGV_RE = re.compile(r"SIGSEGV.*si_addr=0x([0-9a-f]+)")
CLONE_RET_RE = re.compile(r"=\s*(\d+)\s*$")

WORKLOAD_ORDER = ("rs", "cs", "cpp", "md", "sqlite", "csv", "svg", "tgz")
FAST_WORKLOADS = frozenset({"empty_ws", "empty_norm", "sqlite", "tgz", "csv", "rs", "cs", "cpp"})
# Non-mutating scroll sequence (10x PageDown + 10x DownArrow). Avoids
# printable keys like `j` that edit the buffer in VS Code mode and trigger
# an unsaved-changes prompt on Ctrl+Q during PGO training.
SCROLL_KEYS: list[bytes] = [b"\x1b[6~"] * 10 + [b"\x1b[B"] * 10
INTERACTIVE_KEYS: list[bytes] = (
    SCROLL_KEYS
    + [b"\x06", b"f", b"n", b" ", b"\x1b"]
    + [b"\x10", b"m", b"o", b"d", b"\x1b"]
    + [b"\x10", b">", b"w", b"r", b"a", b"p", b"\x1b"]
    + [b"\x02", b"\x02"]
)
EDIT_AND_UNDO_KEYS: list[bytes] = (
    SCROLL_KEYS
    + [b"x", b"y", b"z", b"\x7f", b"!"]
    + [b"\x1a"] * 8
    + [b"\x06", b"f", b"n", b"\x1b"]
)
WORKSPACE_KEYS: list[bytes] = [
    b"\x1b[B",
    b"\x1b[B",
    b"\x1b[C",
    b"\x1b[B",
    b"\r",
    b"\x10",
    b"a",
    b"p",
    b"p",
    b"\x1b",
    b"\x10",
    b">",
    b"s",
    b"h",
    b"o",
    b"w",
    b" ",
    b"s",
    b"e",
    b"a",
    b"r",
    b"c",
    b"h",
    b"\r",
    b"i",
    b"t",
    b"e",
    b"m",
    b"\r",
    b"\x1b",
    b"\x0a",
    b"\x0a",
    b"\x0a",
]


def parse_sections(binary: str) -> dict[str, tuple[int, int]]:
    out = subprocess.check_output(["readelf", "-SW", binary], text=True)
    secs: dict[str, tuple[int, int]] = {}
    for line in out.splitlines():
        m = re.match(
            r"\s*\[\s*\d+\]\s+(\S+)\s+\S+\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",
            line,
        )
        if m:
            secs[m.group(1)] = (int(m.group(2), 16), int(m.group(3), 16))
    return secs


def parse_map(map_path: str):
    """Parse ld.lld -Map file -> sorted list of (va_start, va_end, sec_name, out_sec)."""
    cur_out = ""
    entries: list[tuple[int, int, str, str]] = []
    with open(map_path, encoding="utf-8", errors="replace") as f:
        for line in f:
            ps = line.split()
            if len(ps) < 5 or not ps[3].isdigit():
                continue
            try:
                va = int(ps[0], 16)
                sz = int(ps[2], 16)
            except ValueError:
                continue
            col4 = ps[4]
            if col4.startswith(".") and ":" not in col4:
                cur_out = col4
                continue
            if sz == 0:
                continue
            m = re.search(r":\(([^)]+)\)$", col4)
            if m:
                entries.append((va, va + sz, m.group(1), cur_out))
    entries.sort(key=lambda t: t[0])
    starts = [e[0] for e in entries]
    return entries, starts


def lookup_map(va: int, entries, starts):
    i = bisect.bisect_right(starts, va) - 1
    if i >= 0 and entries[i][0] <= va < entries[i][1]:
        return entries[i]
    return None


def safe_sec_pattern(in_sec: str) -> bool:
    """Return True if input section name can be placed safely by exact name in a linker script."""
    if not in_sec or any(c in in_sec for c in " \t\n(){}*;"):
        return False
    if in_sec in (
        ".rodata",
        ".text",
        ".rodata.str1.1",
        ".rodata.str1.2",
        ".rodata.str1.4",
        ".rodata.str1.8",
        ".rodata.str1.16",
        ".rodata.cst4",
        ".rodata.cst8",
        ".rodata.cst16",
        ".rodata.cst32",
    ):
        return False
    return True


def parse_seed_lds(lds_path: str) -> dict[str, list[str]]:
    """Parse explicit `*(sec_name)` lines grouped by output section from an existing .lds."""
    buckets: dict[str, list[str]] = defaultdict(list)
    cur: str | None = None
    sec_hdr = re.compile(r"^\s*(\.\S+)\s*:\s*ALIGN")
    pat_re = re.compile(r"^\s*\*\(([^)\s]+)\)\s*$")
    for line in Path(lds_path).read_text(encoding="utf-8", errors="replace").splitlines():
        hm = sec_hdr.match(line)
        if hm:
            cur = hm.group(1)
            continue
        if line.strip().startswith("}"):
            cur = None
            continue
        if cur is not None:
            pm = pat_re.match(line)
            if pm and safe_sec_pattern(pm.group(1)):
                buckets[cur].append(pm.group(1))
    return buckets


def get_r0_region(packed_bin: str) -> tuple[int, int]:
    """Read COLD_MAGIC metadata from packed binary to get regions[0].(vaddr, size)."""
    data = Path(packed_bin).read_bytes()
    idx = data.find(struct.pack("<Q", COLD_MAGIC))
    if idx < 0:
        raise RuntimeError(f"COLD_MAGIC not found in {packed_bin}")
    r0_vaddr, r0_size = struct.unpack_from("<QQ", data, idx + 40)
    return r0_vaddr, r0_size


def parse_strace_faults_by_thread(
    strace_text: str, r0_vaddr: int, r0_size: int
) -> tuple[list[int], list[int]]:
    """Return (main_or_fork_faults, bg_thread_faults) as deduplicated PIE-relative VAs in order."""
    pie_base = None
    main_pid: int | None = None
    fork_pids: set[int] = set()
    for line in strace_text.splitlines():
        m = MPROT_RE.search(line)
        if m and int(m.group(2)) == r0_size:
            pie_base = int(m.group(1), 16) - r0_vaddr
            pm = PID_PREFIX_RE.match(line)
            main_pid = int(pm.group(1)) if pm else 0
            break
    if pie_base is None:
        return [], []
    main_faults: list[int] = []
    bg_faults: list[int] = []
    seen_main: set[int] = set()
    seen_bg: set[int] = set()
    for line in strace_text.splitlines():
        if ("clone(" in line or "clone3(" in line) and "CLONE_VM" not in line:
            cm = CLONE_RET_RE.search(line)
            if cm:
                fork_pids.add(int(cm.group(1)))
            continue
        m = SEGV_RE.search(line)
        if not m:
            continue
        va = int(m.group(1), 16) - pie_base
        if va <= 0:
            continue
        pm = PID_PREFIX_RE.match(line)
        tid = int(pm.group(1)) if pm else 0
        if tid == main_pid or tid in fork_pids:
            if va not in seen_main:
                seen_main.add(va)
                main_faults.append(va)
        else:
            if va not in seen_bg:
                seen_bg.add(va)
                bg_faults.append(va)
    return main_faults, bg_faults


def trace_cli(
    binary: str,
    args: list[str],
    r0_vaddr: int,
    r0_size: int,
    stdin_bytes: bytes | None = None,
) -> list[int]:
    with tempfile.NamedTemporaryFile(delete=False) as tf:
        log_path = tf.name
    try:
        env = os.environ.copy()
        env["CROFT_NO_PREWARM"] = "1"
        subprocess.run(
            [
                "strace",
                "-f",
                "-e",
                "trace=mprotect,clone,clone3",
                "-e",
                "signal=SIGSEGV",
                "-o",
                log_path,
                binary,
                *args,
            ],
            input=stdin_bytes,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
            check=True,
        )
        txt = Path(log_path).read_text(encoding="utf-8", errors="replace")
        mf, bf = parse_strace_faults_by_thread(txt, r0_vaddr, r0_size)
        return mf + [v for v in bf if v not in set(mf)]
    finally:
        if os.path.exists(log_path):
            os.unlink(log_path)


def trace_tui(
    binary: str,
    target_path: str,
    r0_vaddr: int,
    r0_size: int,
    send_keys: list[bytes] | None = None,
    settle_s: float = 0.55,
    hard_kill: bool = False,
    home_dir: str | None = None,
    extra_args: list[str] | None = None,
) -> tuple[list[int], list[int]]:
    tui_args = ["--zen"] if extra_args is None else list(extra_args)
    with tempfile.TemporaryDirectory() as tmp:
        log_path = os.path.join(tmp, "strace.log")
        trace_file = os.path.join(tmp, "trace.txt")
        hdir = home_dir if home_dir is not None else tmp
        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        env["HOME"] = hdir
        env["XDG_CONFIG_HOME"] = os.path.join(hdir, "config")
        env["XDG_CACHE_HOME"] = os.path.join(hdir, "cache")
        env["XDG_STATE_HOME"] = os.path.join(hdir, "state")
        env["CROFT_STARTUP_TRACE"] = trace_file
        env["CROFT_NO_PREWARM"] = "1"

        master_fd, slave_fd = pty.openpty()
        fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        proc = subprocess.Popen(
            [
                "strace",
                "-f",
                "-e",
                "trace=mprotect,clone,clone3",
                "-e",
                "signal=SIGSEGV",
                "-o",
                log_path,
                binary,
                target_path,
                *tui_args,
            ],
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            env=env,
            close_fds=True,
            preexec_fn=os.setsid,
        )
        os.close(slave_fd)
        answered_da1 = False
        buf = b""
        deadline = time.perf_counter() + 12.0
        first_frame_t = None
        keys_sent = False
        poll_dt = 0.002 if settle_s == 0.0 else 0.015
        try:
            while time.perf_counter() < deadline:
                if proc.poll() is not None:
                    break
                rlist, _, _ = select.select([master_fd], [], [], poll_dt)
                if rlist:
                    try:
                        chunk = os.read(master_fd, 65536)
                        if chunk:
                            buf += chunk
                            if not answered_da1 and b"\x1b[c" in buf:
                                os.write(master_fd, b"\x1b[?62;c")
                                answered_da1 = True
                    except OSError:
                        break
                if first_frame_t is None and os.path.exists(trace_file):
                    txt = Path(trace_file).read_text(errors="replace")
                    if "First frame " in txt or "First frame" in txt:
                        first_frame_t = time.perf_counter()
                if first_frame_t is not None:
                    if send_keys and not keys_sent:
                        keys_sent = True
                        for k in send_keys:
                            os.write(master_fd, k)
                            # Wait briefly for paint response and drain pending bytes
                            kr, _, _ = select.select([master_fd], [], [], 0.2)
                            if kr:
                                try:
                                    os.read(master_fd, 65536)
                                except OSError:
                                    break
                            while select.select([master_fd], [], [], 0.005)[0]:
                                try:
                                    os.read(master_fd, 65536)
                                except OSError:
                                    break
                    if time.perf_counter() - first_frame_t >= settle_s:
                        break
            sig = signal.SIGKILL if hard_kill else signal.SIGTERM
            try:
                os.killpg(os.getpgid(proc.pid), sig)
            except OSError:
                pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                except OSError:
                    pass
                proc.wait()
        finally:
            os.close(master_fd)
        if first_frame_t is None and os.path.exists(trace_file):
            trace_txt = Path(trace_file).read_text(errors="replace")
            if "First frame" in trace_txt:
                first_frame_t = time.perf_counter()
        if first_frame_t is None:
            raise RuntimeError(
                f"TUI probe for {target_path} failed to record 'First frame' marker "
                f"(exit={proc.returncode})"
            )
        txt = (
            Path(log_path).read_text(encoding="utf-8", errors="replace")
            if os.path.exists(log_path)
            else ""
        )
        return parse_strace_faults_by_thread(txt, r0_vaddr, r0_size)


def warm_home_once(
    binary: str,
    target_path: str,
    home_dir: str,
    extra_args: list[str] | None = None,
) -> None:
    """Run one fast untraced session ending in SIGTERM so config/state dirs match steady-state runs."""
    tui_args = ["--zen"] if extra_args is None else list(extra_args)
    with tempfile.TemporaryDirectory() as tmp:
        trace_file = os.path.join(tmp, "trace.txt")
        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        env["HOME"] = home_dir
        env["XDG_CONFIG_HOME"] = os.path.join(home_dir, "config")
        env["XDG_CACHE_HOME"] = os.path.join(home_dir, "cache")
        env["XDG_STATE_HOME"] = os.path.join(home_dir, "state")
        env["CROFT_STARTUP_TRACE"] = trace_file
        env["CROFT_NO_PREWARM"] = "1"
        mfd, sfd = pty.openpty()
        fcntl.ioctl(sfd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        proc = subprocess.Popen(
            [binary, target_path, *tui_args],
            stdin=sfd,
            stdout=sfd,
            stderr=sfd,
            env=env,
            close_fds=True,
            preexec_fn=os.setsid,
        )
        os.close(sfd)
        buf = b""
        answered = False
        deadline = time.perf_counter() + 6.0
        try:
            while time.perf_counter() < deadline:
                if proc.poll() is not None:
                    break
                r, _, _ = select.select([mfd], [], [], 0.005)
                if r:
                    try:
                        ch = os.read(mfd, 65536)
                        if ch:
                            buf += ch
                            if not answered and b"\x1b[c" in buf:
                                os.write(mfd, b"\x1b[?62;c")
                                answered = True
                    except OSError:
                        break
                if os.path.exists(trace_file) and "First frame" in Path(trace_file).read_text(errors="replace"):
                    time.sleep(0.05)
                    break
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
            except OSError:
                pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                except OSError:
                    pass
                proc.wait()
        finally:
            os.close(mfd)


def make_fixtures(base_dir: str, repo_root: Path) -> dict[str, str]:
    paths: dict[str, str] = {}
    ws_empty = os.path.join(base_dir, "ws_empty")
    os.makedirs(ws_empty, exist_ok=True)
    paths["empty_ws"] = ws_empty

    rs_dst = os.path.join(base_dir, "app_mod.rs")
    rs_src = repo_root / "src/app/mod.rs"
    if rs_src.is_file():
        shutil.copy2(rs_src, rs_dst)
    else:
        with open(rs_dst, "w", encoding="utf-8") as f:
            for i in range(400):
                f.write(
                    f"pub fn item_{i}(x: usize) -> usize {{ x.wrapping_add({i}) }}\n"
                )
    paths["large_rs"] = rs_dst

    cs_path = os.path.join(base_dir, "big.cs")
    with open(cs_path, "w") as f:
        f.write("using System;\nusing System.Collections.Generic;\nnamespace Bench {\n")
        for i in range(600):
            f.write(
                f"  public class Item{i} : IComparable<Item{i}> {{\n"
                f"    public int Id {{ get; set; }} = {i};\n"
                f'    public string Name {{ get; set; }} = "item_{i}";\n'
                f"    public int CompareTo(Item{i} other) => Id.CompareTo(other?.Id ?? 0);\n"
                f"  }}\n"
            )
        f.write("}\n")
    paths["large_cs"] = cs_path

    cpp_path = os.path.join(base_dir, "big.cpp")
    with open(cpp_path, "w") as f:
        f.write("#include <vector>\n#include <string>\nnamespace bench {\n")
        for i in range(600):
            f.write(
                f"  template<typename T> struct Node{i} {{\n"
                f"    T value = {i};\n"
                f"    std::vector<int> xs{{1, 2, 3, {i}}};\n"
                f"    int sum() const {{ int s = 0; for (auto x : xs) s += x; return s; }}\n"
                f"  }};\n"
            )
        f.write("}\n")
    paths["large_cpp"] = cpp_path

    py_path = os.path.join(base_dir, "big.py")
    with open(py_path, "w", encoding="utf-8") as f:
        f.write(
            "from __future__ import annotations\n"
            "from dataclasses import dataclass\n"
            "from typing import Iterable\n\n"
        )
        for i in range(120):
            f.write(
                f"@dataclass\n"
                f"class Item{i}:\n"
                f"    id: int = {i}\n"
                f'    name: str = "item_{i}"\n\n'
                f"    async def score(self, weights: Iterable[float]) -> float:\n"
                f'        tag = f"{{self.name}}:{{self.id}}"\n'
                f"        return sum(w * (self.id + 1) for w in weights) + len(tag)\n\n"
            )
    paths["large_py"] = py_path

    ts_path = os.path.join(base_dir, "big.ts")
    with open(ts_path, "w", encoding="utf-8") as f:
        f.write("export interface RecordItem<T> { id: number; name: string; payload: T; }\n\n")
        for i in range(120):
            f.write(
                f"export async function computeItem{i}<T extends number>(items: RecordItem<T>[]): Promise<number> {{\n"
                f"  let total = {i};\n"
                f"  for (const it of items) {{ total += it.payload + it.name.length; }}\n"
                f"  return total;\n"
                f"}}\n\n"
            )
    paths["large_ts"] = ts_path

    json_path = os.path.join(base_dir, "big.json")
    payload = {
        "name": "croft-pgo-fixture",
        "items": [
            {
                "id": i,
                "label": f"item_{i}",
                "enabled": (i % 2 == 0),
                "tags": [f"tag_{i % 7}", f"group_{i % 3}"],
                "metrics": {"score": round(i * 0.25, 2), "rank": i % 100},
            }
            for i in range(200)
        ],
    }
    with open(json_path, "w", encoding="utf-8") as f:
        json.dump(payload, f, indent=2)
        f.write("\n")
    paths["large_json"] = json_path

    go_path = os.path.join(base_dir, "big.go")
    with open(go_path, "w", encoding="utf-8") as f:
        f.write('package bench\n\nimport "fmt"\n\n')
        for i in range(120):
            f.write(
                f"type Worker{i} struct {{ ID int; Name string }}\n"
                f'func (w Worker{i}) Label() string {{ return fmt.Sprintf("%s:%d", w.Name, w.ID + {i}) }}\n\n'
            )
    paths["large_go"] = go_path

    ws_multi = os.path.join(base_dir, "ws_multi")
    ws_src = os.path.join(ws_multi, "src")
    os.makedirs(ws_src, exist_ok=True)
    shutil.copy2(py_path, os.path.join(ws_src, "app.py"))
    shutil.copy2(ts_path, os.path.join(ws_src, "web.ts"))
    shutil.copy2(go_path, os.path.join(ws_src, "server.go"))
    shutil.copy2(json_path, os.path.join(ws_multi, "config.json"))
    Path(ws_src, "main.rs").write_text(
        'fn main() {\n    let item = "croft-workspace";\n    println!("{item}");\n}\n',
        encoding="utf-8",
    )
    Path(ws_multi, "README.md").write_text(
        "# Workspace Fixture\n\nContains `item` entries for search and tree PGO.\n",
        encoding="utf-8",
    )
    paths["workspace_ws"] = ws_multi

    md_dst = os.path.join(base_dir, "ARCHITECTURE.md")
    md_src = repo_root / "docs/ARCHITECTURE.md"
    if md_src.is_file():
        shutil.copy2(md_src, md_dst)
    else:
        with open(md_dst, "w", encoding="utf-8") as f:
            for i in range(200):
                f.write(f"## Section {i}\n\nParagraph text with `code_{i}` and **bold**.\n\n")
    paths["large_md"] = md_dst

    db_path = os.path.join(base_dir, "bench.sqlite")
    conn = sqlite3.connect(db_path)
    conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, score REAL)")
    conn.executemany(
        "INSERT INTO items (name, score) VALUES (?, ?)",
        [(f"row_{i}", i * 0.125) for i in range(2000)],
    )
    conn.execute("CREATE VIEW top_items AS SELECT id, name, score FROM items WHERE score > 100")
    conn.commit()
    conn.close()
    paths["sqlite"] = db_path

    csv_path = os.path.join(base_dir, "bench.csv")
    with open(csv_path, "w") as f:
        f.write("id,name,category,value,notes\n")
        for i in range(10000):
            f.write(f"{i},item_{i},cat_{i%10},{i*1.5:.2f},sample row {i}\n")
    paths["csv"] = csv_path

    svg_path = os.path.join(base_dir, "bench.svg")
    with open(svg_path, "w") as f:
        f.write('<svg xmlns="http://www.w3.org/2000/svg" width="800" height="600">')
        for i in range(100):
            f.write(
                f'<rect x="{(i*7)%750}" y="{(i*13)%550}" width="40" height="30" '
                f'fill="#3366cc" opacity="0.7"/>'
            )
        f.write('<text x="20" y="50" font-size="32" fill="#111111">Benchmark SVG</text></svg>')
    paths["svg"] = svg_path

    tgz_path = os.path.join(base_dir, "bench.tar.gz")
    with tarfile.open(tgz_path, "w:gz") as tf:
        sample = os.path.join(base_dir, "member.txt")
        Path(sample).write_text("hello archive\n")
        for i in range(500):
            tf.add(sample, arcname=f"dir_{i//50}/file_{i}.txt")
    paths["tgz"] = tgz_path
    return paths


def find_lld() -> str:
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    lld = os.path.join(sysroot, "lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld")
    if os.path.exists(lld):
        return lld
    return "ld.lld"


def relink_with_lds(
    lld: str,
    repro_dir: str,
    lds_path: str,
    map_path: str,
    out_unstripped: str,
    out_stripped: str,
) -> dict[str, set[str]]:
    repro_abs = os.path.abspath(repro_dir)
    lds_abs = os.path.abspath(lds_path)
    map_abs = os.path.abspath(map_path)
    out_unstripped_abs = os.path.abspath(out_unstripped)
    out_stripped_abs = os.path.abspath(out_stripped)
    rsp_abs = os.path.join(repro_abs, "relink_base.rsp")

    dst_lds = os.path.join(repro_abs, "tmp/cur_tiers.lds")
    os.makedirs(os.path.dirname(dst_lds), exist_ok=True)
    Path(dst_lds).write_bytes(Path(lds_abs).read_bytes())
    res = subprocess.run(
        [
            lld,
            f"@{rsp_abs}",
            "--script",
            "tmp/cur_tiers.lds",
            "--print-icf-sections",
            f"-Map={map_abs}",
            "-o",
            out_unstripped_abs,
        ],
        cwd=repro_abs,
        capture_output=True,
        text=True,
        check=True,
    )
    Path(out_stripped_abs).write_bytes(Path(out_unstripped_abs).read_bytes())
    os.chmod(out_stripped_abs, 0o755)
    subprocess.run(["strip", "--strip-all", out_stripped_abs], check=True)
    groups: dict[str, set[str]] = {}
    cur: set[str] | None = None
    sec_re = re.compile(r":\(([^)]+)\)\s*$")
    for line in (res.stdout + "\n" + res.stderr).splitlines():
        m = sec_re.search(line)
        if not m:
            continue
        sec = m.group(1)
        if not safe_sec_pattern(sec):
            continue
        if line.startswith("selected section "):
            cur = {sec}
            groups[sec] = cur
        elif cur is not None and "removing identical section " in line:
            cur.add(sec)
            groups[sec] = cur
    return groups


def expand_icf(secs: list[str], groups: dict[str, set[str]]) -> list[str]:
    out: list[str] = []
    seen: set[str] = set()
    for s in secs:
        for m in groups.get(s) or (s,):
            if m not in seen:
                seen.add(m)
                out.append(m)
    return out


def cluster_warm_by_workload(
    warm_t: list[str],
    warm_workloads: dict[str, set[str]],
    icf_all: dict[str, set[str]],
    excluded: set[str],
) -> list[str]:
    """Order WARM_TEXT into contiguous workload buckets so each TUI workload faults minimal chunks."""
    # Bucket 0: shared across >=2 workloads (or unknown)
    # Buckets 1..8: exclusive to each workload in WORKLOAD_ORDER
    buckets: dict[int, list[str]] = defaultdict(list)
    for s in warm_t:
        ws = warm_workloads.get(s)
        if ws and len(ws) == 1:
            w = next(iter(ws))
            bidx = (WORKLOAD_ORDER.index(w) + 1) if w in WORKLOAD_ORDER else 0
        else:
            bidx = 0
        buckets[bidx].append(s)

    ordered: list[str] = []
    seen: set[str] = set(excluded)
    for bidx in range(len(WORKLOAD_ORDER) + 1):
        for s in buckets.get(bidx, []):
            for m in icf_all.get(s) or (s,):
                if m not in seen:
                    seen.add(m)
                    ordered.append(m)
    return ordered


def write_lds(
    path: str,
    cli_ro: list[str],
    warm_ro: list[str],
    post_ro: list[str],
    cli_t: list[str],
    fast_t: list[str],
    warm_t: list[str],
    post_t: list[str],
) -> None:
    lines = ["SECTIONS {"]
    lines += [
        "  .rodata.cli : ALIGN(4096) {",
        "    *(.rodata.cst4 .rodata.cst8 .rodata.cst16 .rodata.cst32)",
    ]
    for s in cli_ro:
        if s.startswith(".rodata."):
            lines.append(f"    *({s})")
    lines += [
        "    . = ALIGN(4096);",
        "  }",
        "  .rodata.str : ALIGN(4096) {",
        "    *(.rodata.str1.1 .rodata.str1.2 .rodata.str1.4)",
        "    . = ALIGN(4096);",
        "  }",
        "  .rodata.warm : ALIGN(4096) {",
        "    *(EXCLUDE_FILE(*libring-*.rlib) .rodata)",
        "    *(.rodata.*.str1.1 .rodata.*.str1.8 .rodata.str1.8)",
    ]
    for s in warm_ro:
        if s.startswith(".rodata."):
            lines.append(f"    *({s})")
    lines += [
        "    . = ALIGN(4096);",
        "  }",
        "  .rodata.post : ALIGN(4096) {",
        "    *libring-*.rlib:*(.rodata)",
    ]
    for s in post_ro:
        if s.startswith(".rodata."):
            lines.append(f"    *({s})")
    lines += ["    . = ALIGN(4096);", "  }", "} INSERT BEFORE .rodata;", ""]

    lines += [
        "SECTIONS {",
        "  .gcc_except_table : ALIGN(4096) {",
        "    *(.gcc_except_table .gcc_except_table.*)",
        "  }",
        "} INSERT BEFORE .eh_frame_hdr;",
        "",
    ]

    lines += [
        "SECTIONS {",
        "  .text.cli : ALIGN(4096) {",
        "    *Scrt1.o(.text .text.*)",
        "    *crt*.o(.text .text.*)",
        "    *libc_nonshared.a:*(.text .text.*)",
        "    *(.text._start .text._init .text._fini .text.main)",
    ]
    for s in cli_t:
        if s.startswith(".text."):
            lines.append(f"    *({s})")
    lines += ["    . = ALIGN(4096);", "  }", "  .text.fast : ALIGN(4096) {"]
    for s in fast_t:
        if s.startswith(".text."):
            lines.append(f"    *({s})")
    lines += ["    . = ALIGN(4096);", "  }", "  .text.warm : ALIGN(4096) {"]
    for s in warm_t:
        if s.startswith(".text."):
            lines.append(f"    *({s})")
    lines += [
        "    . = ALIGN(4096);",
        "  }",
        "  .text.post : ALIGN(4096) {",
        "    *libring-*.rlib:*(.text)",
    ]
    for s in post_t:
        if s.startswith(".text."):
            lines.append(f"    *({s})")
    lines += ["    . = ALIGN(4096);", "  }", "} INSERT BEFORE .text;", ""]
    Path(path).write_text("\n".join(lines))


def print_secs(binary: str) -> None:
    secs = parse_sections(binary)
    parts = []
    for k in (
        ".rodata.pager",
        ".rodata.cli",
        ".rodata.str",
        ".rodata.warm",
        ".rodata.post",
        ".rodata",
        ".gcc_except_table",
        ".text.pager",
        ".text.cli",
        ".text.fast",
        ".text.warm",
        ".text.post",
        ".text",
    ):
        if k in secs:
            parts.append(f"{k}={secs[k][1] / 1024:.0f}K")
    print("  Sections: " + "  ".join(parts), flush=True)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--repro-dir", required=True)
    ap.add_argument("--cli-order", default="")
    ap.add_argument("--emp-order", default="")
    ap.add_argument("--tui-order", default="")
    ap.add_argument("--seed-lds", default="", help="Optional converged .lds to warm-start CLI + POST tiers")
    ap.add_argument("--resume-lds", default="", help="Optional in-progress 8-tier .lds to resume directly")
    ap.add_argument("--out-prefix", required=True)
    ap.add_argument("--rounds", type=int, default=10)
    ap.add_argument("--cleanup-round", type=int, default=5)
    ap.add_argument("--post-trials", type=int, default=2, help="Extra post-first-frame trials on racy workloads")
    args = ap.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    pack_script = str(repo_root / "scripts/pack_cold_elf.py")
    repro = args.repro_dir
    lld = find_lld()

    lds_path = f"{args.out_prefix}_tiers.lds"
    os.makedirs(os.path.dirname(os.path.abspath(lds_path)), exist_ok=True)
    map_path = f"{args.out_prefix}.map"
    unstripped = f"{args.out_prefix}_unstripped"
    stripped = f"{args.out_prefix}_stripped"
    probe_bin = f"{args.out_prefix}_probe"

    cli_ro: list[str] = []
    warm_ro: list[str] = []
    post_ro: list[str] = []
    cli_t: list[str] = []
    fast_t: list[str] = []
    warm_t: list[str] = []
    post_t: list[str] = []
    warm_workloads: dict[str, set[str]] = defaultdict(set)

    # Read resume/seed BEFORE touching lds_path (in case resume_lds == lds_path).
    icf0: dict[str, set[str]] = {}
    if args.resume_lds:
        seed = parse_seed_lds(args.resume_lds)
        cli_ro = list(seed.get(".rodata.cli", []))
        warm_ro = list(seed.get(".rodata.warm", []))
        post_ro = list(seed.get(".rodata.post", []))
        cli_t = list(seed.get(".text.cli", []))
        fast_t = list(seed.get(".text.fast", []))
        warm_t = list(seed.get(".text.warm", []))
        post_t = list(seed.get(".text.post", []))
        print(
            f"Resumed 8-tier from {args.resume_lds}: cli_ro={len(cli_ro)} warm_ro={len(warm_ro)} "
            f"post_ro={len(post_ro)} cli_t={len(cli_t)} fast_t={len(fast_t)} warm_t={len(warm_t)} post_t={len(post_t)}",
            flush=True,
        )
    else:
        # Initial unsplit link to inspect all input sections and global ICF equivalence classes.
        write_lds(lds_path, [], [], [], [], [], [], [])
        icf0 = relink_with_lds(lld, repro, lds_path, map_path, unstripped, stripped)
        entries0, _ = parse_map(map_path)
        print(f"Initial link: {len(entries0)} map entries, {len(icf0)} ICF sections", flush=True)

        if args.seed_lds:
            seed = parse_seed_lds(args.seed_lds)
            cli_ro = list(seed.get(".rodata.cli", []))
            # Start warm_ro / fast_t / warm_t EMPTY so only exact pre-first-frame sections enter them;
            # place prior warm/fast sets into post_ro / post_t so ICE starts near zero faults.
            post_ro = list(seed.get(".rodata.warm", [])) + list(seed.get(".rodata.post", []))
            cli_t = list(seed.get(".text.cli", []))
            post_t = (
                list(seed.get(".text.fast", []))
                + list(seed.get(".text.warm", []))
                + list(seed.get(".text.post", []))
            )
            print(
                f"Warm-seeded from {args.seed_lds}: cli_ro={len(cli_ro)} post_ro={len(post_ro)} "
                f"cli_t={len(cli_t)} post_t={len(post_t)}",
                flush=True,
            )
        else:
            cli_syms = (
                {l.strip() for l in Path(args.cli_order).read_text().splitlines() if l.strip()}
                if args.cli_order
                else set()
            )
            tui_syms = (
                {l.strip() for l in Path(args.tui_order).read_text().splitlines() if l.strip()}
                if args.tui_order
                else set()
            )
            seen_t: set[str] = set()
            for _va, _ve, in_sec, out_sec in entries0:
                if out_sec != ".text" or not safe_sec_pattern(in_sec):
                    continue
                if in_sec.startswith((".text.split.", ".text.unlikely.")):
                    continue
                sym = re.sub(r"^\.text\.(?:hot\.|startup\.|exit\.)?", "", in_sec)
                is_ts = "croft_ts_lex" in sym or "tree_sitter_" in sym
                if sym in cli_syms and not is_ts and in_sec not in seen_t:
                    seen_t.add(in_sec)
                    cli_t.append(in_sec)
                elif sym in tui_syms and in_sec not in seen_t:
                    seen_t.add(in_sec)
                    post_t.append(in_sec)
            print(f"Seeded cleanly: cli_t={len(cli_t)} post_t={len(post_t)}", flush=True)

    plot_data = ("\n".join(str(i % 1000) for i in range(100_000)) + "\n").encode()
    scroll_keys = list(SCROLL_KEYS)
    cli_jobs = [
        ("ver", ["--version"], None),
        ("info", ["--build-info"], None),
        ("help", ["--help"], None),
        ("tui_parse", ["/tmp", "--zen", "--help"], None),
        ("probe", ["session-host", "--probe"], None),
        ("plot", ["plot", "--text"], plot_data),
    ]

    def is_post_only_bg(in_sec: str) -> bool:
        """Identify background-only TLS/update-check sections (never applied to main-thread faults)."""
        low = in_sec.lower()
        if low.startswith(".rodata."):
            return any(
                tok in low
                for tok in (
                    "ecp_nistz256",
                    "k25519",
                    "rustls",
                    "ureq",
                    "update_check",
                    "webpki",
                    "x509",
                )
            )
        return any(
            tok in low
            for tok in (
                "4ring",
                "ring_core_",
                "ecp_nistz256",
                "k25519",
                "p256_",
                "p384_",
                "poly1305",
                "aes_hw",
                "ghash",
                "sha256",
                "sha512",
                "rustls",
                "ureq",
                "update_check",
                "webpki",
                "x509",
            )
        )

    with tempfile.TemporaryDirectory() as fx_dir:
        fx = make_fixtures(fx_dir, repo_root)
        empty_tui_jobs = [
            ("empty_ws", fx["empty_ws"], ["--zen"], None),
            ("empty_norm", fx["empty_ws"], [], None),
        ]
        other_tui_jobs = [
            ("rs", fx["large_rs"], ["--zen"], scroll_keys),
            ("cs", fx["large_cs"], ["--zen"], scroll_keys),
            ("cpp", fx["large_cpp"], ["--zen"], None),
            ("md", fx["large_md"], ["--zen"], None),
            ("sqlite", fx["sqlite"], ["--zen"], None),
            ("csv", fx["csv"], ["--zen"], None),
            ("svg", fx["svg"], ["--zen"], None),
            ("tgz", fx["tgz"], ["--zen"], None),
        ]
        all_tui_jobs = empty_tui_jobs + other_tui_jobs
        racy_workloads = {"empty_ws", "empty_norm", "rs", "svg", "sqlite"}

        icf_all: dict[str, set[str]] = {k: set(v) for k, v in icf0.items()}

        def merge_icf(new_icf: dict[str, set[str]]) -> None:
            for grp in new_icf.values():
                u = set(grp)
                for m in list(grp):
                    if m in icf_all:
                        u |= icf_all[m]
                for m in u:
                    icf_all[m] = u

        converged = False
        last_counts = (0, 0, 0, 0, 0)
        for rd in range(1, args.rounds + 1):
            cli_ro = expand_icf(list(dict.fromkeys(cli_ro)), icf_all)
            cli_ro_set = set(cli_ro)
            warm_ro = [s for s in expand_icf(list(dict.fromkeys(warm_ro)), icf_all) if s not in cli_ro_set]
            warm_ro_set = set(warm_ro)
            post_ro = [
                s
                for s in expand_icf(list(dict.fromkeys(post_ro)), icf_all)
                if s not in cli_ro_set and s not in warm_ro_set
            ]
            post_ro_set = set(post_ro)

            cli_t = expand_icf(list(dict.fromkeys(cli_t)), icf_all)
            cli_t_set = set(cli_t)
            fast_t = [s for s in expand_icf(list(dict.fromkeys(fast_t)), icf_all) if s not in cli_t_set]
            fast_t_set = set(fast_t)
            warm_t = cluster_warm_by_workload(warm_t, warm_workloads, icf_all, cli_t_set | fast_t_set)
            warm_t_set = set(warm_t)
            post_t = [
                s
                for s in expand_icf(list(dict.fromkeys(post_t)), icf_all)
                if s not in cli_t_set and s not in fast_t_set and s not in warm_t_set
            ]
            post_t_set = set(post_t)

            write_lds(lds_path, cli_ro, warm_ro, post_ro, cli_t, fast_t, warm_t, post_t)
            merge_icf(relink_with_lds(lld, repro, lds_path, map_path, unstripped, stripped))
            entries, starts = parse_map(map_path)

            subprocess.run(
                [
                    "python3",
                    pack_script,
                    "--unstripped", unstripped,
                    "--stripped", stripped,
                    "--split-ro-tiers",
                    "--warm-ro-codec", "lz4",
                    "--warm-ro-chunk-kb", "4",
                    "--post-ro-codec", "lz4",
                    "--post-ro-chunk-kb", "4",
                    "--pack-rodata-after-kb", "0",
                    "--ro-codec", "lz4",
                    "--ro-chunk-kb", "4",
                    "--eh-codec", "lz4",
                    "--eh-chunk-kb", "0",
                    "--section-tiers",
                    "--fast-codec", "lz4",
                    "--fast-chunk-kb", "4",
                    "--fast-bcj", "none",
                    "--warm-codec", "lz4",
                    "--warm-chunk-kb", "4",
                    "--warm-bcj", "none",
                    "--post-codec", "lz4",
                    "--post-chunk-kb", "4",
                    "--post-bcj", "none",
                    "--text-codec", "lz4",
                    "--chunk-kb", "4",
                    "--ice-bcj", "none",
                    "--lz4-level", "0",
                    "--dict-kb", "0",
                    "--output", probe_bin,
                ],
                check=True,
                stdout=subprocess.DEVNULL,
            )
            r0_va, r0_sz = get_r0_region(probe_bin)

            cli_f = emp_pre_nf = tui_pre_nf = ice_ro_f = ice_tx_f = 0
            a_cr = a_wr = a_pr = a_ct = a_ft = a_wt = a_pt = 0
            cli_ro_pages: set[int] = set()
            cli_tx_pages: set[int] = set()
            emp_nf_pages: set[int] = set()
            tui_pre_ro_pages: set[int] = set()
            tui_pre_tx_pages: dict[int, set[str]] = defaultdict(set)
            ice_ro_pages: set[int] = set()
            ice_tx_pages: set[int] = set()

            def promote_post(va: int) -> None:
                nonlocal ice_ro_f, ice_tx_f, a_pr, a_pt
                hit = lookup_map(va, entries, starts)
                if not hit:
                    return
                _, _, in_sec, out_sec = hit
                if out_sec == ".rodata":
                    ice_ro_f += 1
                    ice_ro_pages.add(va & ~4095)
                    if (
                        safe_sec_pattern(in_sec)
                        and in_sec not in cli_ro_set
                        and in_sec not in warm_ro_set
                        and in_sec not in post_ro_set
                    ):
                        post_ro_set.add(in_sec)
                        post_ro.append(in_sec)
                        a_pr += 1
                elif out_sec == ".text":
                    ice_tx_f += 1
                    ice_tx_pages.add(va & ~4095)
                    if (
                        safe_sec_pattern(in_sec)
                        and in_sec not in cli_t_set
                        and in_sec not in fast_t_set
                        and in_sec not in warm_t_set
                        and in_sec not in post_t_set
                    ):
                        post_t_set.add(in_sec)
                        post_t.append(in_sec)
                        a_pt += 1

            # 1. All 5 CLI workloads + TUI arg parse -> 0 faults anywhere
            for _name, cargs, sin in cli_jobs:
                for va in trace_cli(probe_bin, cargs, r0_va, r0_sz, sin):
                    cli_f += 1
                    hit = lookup_map(va, entries, starts)
                    if not hit:
                        continue
                    _, _, in_sec, out_sec = hit
                    if out_sec in (".rodata.warm", ".rodata.post", ".rodata"):
                        cli_ro_pages.add(va & ~4095)
                    elif out_sec in (".text.fast", ".text.warm", ".text.post", ".text"):
                        cli_tx_pages.add(va & ~4095)
                    if not safe_sec_pattern(in_sec):
                        continue
                    if out_sec in (".rodata.warm", ".rodata.post", ".rodata") and in_sec not in cli_ro_set:
                        cli_ro_set.add(in_sec)
                        cli_ro.append(in_sec)
                        a_cr += 1
                    elif out_sec in (".text.fast", ".text.warm", ".text.post", ".text") and in_sec not in cli_t_set:
                        cli_t_set.add(in_sec)
                        cli_t.append(in_sec)
                        a_ct += 1

            # 2. empty_ws (--zen) and empty_norm (default sidebar UI) PRE-first-frame
            #    (cold-HOME + SIGTERM-warmed HOME): main+fork -> WARM_RO + FAST_TEXT; bg -> POST
            for _wname, path, extra_args, _keys in empty_tui_jobs:
                with tempfile.TemporaryDirectory() as emp_home:
                    for p_idx in range(2):
                        if p_idx == 1:
                            warm_home_once(probe_bin, path, emp_home, extra_args=extra_args)
                        emp_main, emp_bg = trace_tui(
                            probe_bin,
                            path,
                            r0_va,
                            r0_sz,
                            settle_s=0.0,
                            hard_kill=True,
                            home_dir=emp_home,
                            extra_args=extra_args,
                        )
                        for is_bg, flist in ((False, emp_main), (True, emp_bg)):
                            for va in flist:
                                hit = lookup_map(va, entries, starts)
                                if not hit:
                                    continue
                                _, _, in_sec, out_sec = hit
                                if is_bg:
                                    promote_post(va)
                                    continue
                                if out_sec in (".rodata.post", ".rodata"):
                                    emp_pre_nf += 1
                                    tui_pre_ro_pages.add(va & ~4095)
                                    if safe_sec_pattern(in_sec) and in_sec not in cli_ro_set and in_sec not in warm_ro_set:
                                        warm_ro_set.add(in_sec)
                                        warm_ro.append(in_sec)
                                        a_wr += 1
                                elif out_sec in (".text.warm", ".text.post", ".text"):
                                    emp_pre_nf += 1
                                    emp_nf_pages.add(va & ~4095)
                                    if safe_sec_pattern(in_sec) and in_sec not in cli_t_set and in_sec not in fast_t_set:
                                        fast_t_set.add(in_sec)
                                        fast_t.append(in_sec)
                                        a_ft += 1

            # 3. Other 8 TUI workloads PRE-first-frame (cold-HOME + SIGTERM-warmed HOME) + scroll keys:
            #    fast workloads main+fork -> FAST_TEXT; md/svg main+fork -> WARM_TEXT; bg -> POST_TEXT
            for wname, path, extra_args, keys in other_tui_jobs:
                is_fast_wl = wname in FAST_WORKLOADS
                with tempfile.TemporaryDirectory() as w_home:
                    runs = [(0, None), (1, None)]
                    if keys:
                        runs.append((2, keys))
                    for r_idx, rkeys in runs:
                        if r_idx == 1:
                            warm_home_once(probe_bin, path, w_home, extra_args=extra_args)
                        mf, bf = trace_tui(
                            probe_bin,
                            path,
                            r0_va,
                            r0_sz,
                            send_keys=rkeys,
                            settle_s=0.0,
                            hard_kill=True,
                            home_dir=w_home,
                            extra_args=extra_args,
                        )
                        for is_bg, flist in ((False, mf), (True, bf)):
                            for va in flist:
                                if is_bg:
                                    promote_post(va)
                                    continue
                                hit = lookup_map(va, entries, starts)
                                if not hit:
                                    continue
                                _, _, in_sec, out_sec = hit
                                if out_sec in (".rodata.post", ".rodata"):
                                    tui_pre_nf += 1
                                    tui_pre_ro_pages.add(va & ~4095)
                                    if safe_sec_pattern(in_sec) and in_sec not in cli_ro_set and in_sec not in warm_ro_set:
                                        warm_ro_set.add(in_sec)
                                        warm_ro.append(in_sec)
                                        a_wr += 1
                                elif is_fast_wl and out_sec in (".text.warm", ".text.post", ".text"):
                                    emp_pre_nf += 1
                                    emp_nf_pages.add(va & ~4095)
                                    if safe_sec_pattern(in_sec) and in_sec not in cli_t_set and in_sec not in fast_t_set:
                                        fast_t_set.add(in_sec)
                                        fast_t.append(in_sec)
                                        a_ft += 1
                                elif not is_fast_wl and out_sec == ".text.warm":
                                    if safe_sec_pattern(in_sec):
                                        warm_workloads[in_sec].add(wname)
                                elif not is_fast_wl and out_sec in (".text.post", ".text"):
                                    tui_pre_nf += 1
                                    tui_pre_tx_pages[va & ~4095].add(wname)
                                    if safe_sec_pattern(in_sec):
                                        warm_workloads[in_sec].add(wname)
                                        if (
                                            in_sec not in cli_t_set
                                            and in_sec not in fast_t_set
                                            and in_sec not in warm_t_set
                                        ):
                                            warm_t_set.add(in_sec)
                                            warm_t.append(in_sec)
                                            a_wt += 1

            # 4. All 10 TUI workloads POST-first-frame (warm-HOME, settle_s=0.55, SIGTERM):
            #    any ICE_RO / ICE_TEXT fault (main OR bg thread) -> POST_RO / POST_TEXT
            run_full_post = (cli_f == 0 and emp_pre_nf == 0 and tui_pre_nf == 0) or (rd == args.rounds)
            if run_full_post or rd == 1:
                for wname, path, extra_args, keys in all_tui_jobs:
                    trials = (args.post_trials if wname in racy_workloads else 2) if run_full_post else 1
                    with tempfile.TemporaryDirectory() as p_home:
                        for _ in range(trials):
                            mf, bf = trace_tui(
                                probe_bin,
                                path,
                                r0_va,
                                r0_sz,
                                send_keys=keys,
                                settle_s=0.55,
                                hard_kill=False,
                                home_dir=p_home,
                                extra_args=extra_args,
                            )
                            for va in mf:
                                promote_post(va)
                            for va in bf:
                                promote_post(va)

            # Late-round shadowed-page cleanup only when few pages remain
            if rd >= args.cleanup_round:
                for va, ve, in_sec, out_sec in entries:
                    if not safe_sec_pattern(in_sec):
                        continue
                    if in_sec.startswith(".text.split."):
                        continue
                    p0 = va & ~4095
                    p1 = (ve - 1) & ~4095
                    if (
                        out_sec in (".rodata.warm", ".rodata.post", ".rodata")
                        and 0 < len(cli_ro_pages) <= 16
                        and any(p in cli_ro_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if in_sec not in cli_ro_set:
                            cli_ro_set.add(in_sec)
                            cli_ro.append(in_sec)
                            a_cr += 1
                    elif (
                        out_sec in (".text.fast", ".text.warm", ".text.post", ".text")
                        and 0 < len(cli_tx_pages) <= 16
                        and any(p in cli_tx_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if in_sec not in cli_t_set:
                            cli_t_set.add(in_sec)
                            cli_t.append(in_sec)
                            a_ct += 1
                    elif (
                        out_sec in (".rodata.post", ".rodata")
                        and 0 < len(tui_pre_ro_pages) <= 24
                        and not is_post_only_bg(in_sec)
                        and any(p in tui_pre_ro_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if in_sec not in cli_ro_set and in_sec not in warm_ro_set:
                            warm_ro_set.add(in_sec)
                            warm_ro.append(in_sec)
                            a_wr += 1
                    elif (
                        out_sec in (".text.warm", ".text.post", ".text")
                        and 0 < len(emp_nf_pages) <= 64
                        and not is_post_only_bg(in_sec)
                        and any(p in emp_nf_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if in_sec not in cli_t_set and in_sec not in fast_t_set:
                            fast_t_set.add(in_sec)
                            fast_t.append(in_sec)
                            a_ft += 1
                    elif (
                        out_sec in (".text.post", ".text")
                        and 0 < len(tui_pre_tx_pages) <= 80
                        and not is_post_only_bg(in_sec)
                        and any(p in tui_pre_tx_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        for p in range(p0, p1 + 1, 4096):
                            if p in tui_pre_tx_pages:
                                warm_workloads[in_sec].update(tui_pre_tx_pages[p])
                        if in_sec not in cli_t_set and in_sec not in fast_t_set and in_sec not in warm_t_set:
                            warm_t_set.add(in_sec)
                            warm_t.append(in_sec)
                            a_wt += 1
                    elif (
                        out_sec == ".rodata"
                        and 0 < len(ice_ro_pages) <= 32
                        and any(p in ice_ro_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if in_sec not in cli_ro_set and in_sec not in warm_ro_set and in_sec not in post_ro_set:
                            post_ro_set.add(in_sec)
                            post_ro.append(in_sec)
                            a_pr += 1
                    elif (
                        out_sec == ".text"
                        and 0 < len(ice_tx_pages) <= 32
                        and any(p in ice_tx_pages for p in range(p0, p1 + 1, 4096))
                    ):
                        if (
                            in_sec not in cli_t_set
                            and in_sec not in fast_t_set
                            and in_sec not in warm_t_set
                            and in_sec not in post_t_set
                        ):
                            post_t_set.add(in_sec)
                            post_t.append(in_sec)
                            a_pt += 1

            last_counts = (cli_f, emp_pre_nf, tui_pre_nf, ice_ro_f, ice_tx_f)
            print(
                f"Rd {rd:2d}: cli={cli_f:2d} emp_pre={emp_pre_nf:3d}({len(emp_nf_pages)}p) "
                f"tui_pre={tui_pre_nf:3d}({len(tui_pre_ro_pages)}r/{len(tui_pre_tx_pages)}t) "
                f"ice_ro={ice_ro_f:3d}({len(ice_ro_pages)}p) ice_tx={ice_tx_f:3d}({len(ice_tx_pages)}p) | "
                f"+{a_cr}cr +{a_wr}wr +{a_pr}pr +{a_ct}ct +{a_ft}ft +{a_wt}wt +{a_pt}pt",
                flush=True,
            )
            print_secs(stripped)
            if (
                run_full_post
                and cli_f == 0
                and emp_pre_nf == 0
                and tui_pre_nf == 0
                and ice_ro_f == 0
                and ice_tx_f == 0
            ):
                converged = True
                print(
                    ">>> CONVERGED TO LITERAL ZERO CLI, ZERO PRE-FIRST-FRAME SPILL, ZERO ICE_RO, AND ZERO ICE_TEXT FAULTS! <<<",
                    flush=True,
                )
                break

    if converged:
        # Preserve the exact linker script and relinked binaries that passed
        # convergence verification above rather than re-clustering untraced.
        print("\n=== FINAL 8-TIER CONVERGED SECTIONS ===", flush=True)
        print_secs(stripped)
        return

    # Save updated intermediate linker script so callers can continue with --resume-lds.
    cli_ro = expand_icf(list(dict.fromkeys(cli_ro)), icf_all)
    cli_ro_set = set(cli_ro)
    warm_ro = [s for s in expand_icf(list(dict.fromkeys(warm_ro)), icf_all) if s not in cli_ro_set]
    warm_ro_set = set(warm_ro)
    post_ro = [
        s
        for s in expand_icf(list(dict.fromkeys(post_ro)), icf_all)
        if s not in cli_ro_set and s not in warm_ro_set
    ]

    cli_t = expand_icf(list(dict.fromkeys(cli_t)), icf_all)
    cli_t_set = set(cli_t)
    fast_t = [s for s in expand_icf(list(dict.fromkeys(fast_t)), icf_all) if s not in cli_t_set]
    fast_t_set = set(fast_t)
    warm_t = cluster_warm_by_workload(warm_t, warm_workloads, icf_all, cli_t_set | fast_t_set)
    warm_t_set = set(warm_t)
    post_t = [
        s
        for s in expand_icf(list(dict.fromkeys(post_t)), icf_all)
        if s not in cli_t_set and s not in fast_t_set and s not in warm_t_set
    ]

    write_lds(lds_path, cli_ro, warm_ro, post_ro, cli_t, fast_t, warm_t, post_t)
    cli_f, emp_pre_nf, tui_pre_nf, ice_ro_f, ice_tx_f = last_counts
    print(
        f"error: failed to converge within {args.rounds} round(s) "
        f"(cli={cli_f}, emp_pre={emp_pre_nf}, tui_pre={tui_pre_nf}, "
        f"ice_ro={ice_ro_f}, ice_tx={ice_tx_f}); saved intermediate linker script at {lds_path}",
        file=sys.stderr,
        flush=True,
    )
    sys.exit(1)


if __name__ == "__main__":
    main()

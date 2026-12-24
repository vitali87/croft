#!/usr/bin/env python3
"""macOS PGO profile collection, merging, and Mach-O verification for croft.

Self-contained stdlib-only helper invoked by `scripts/build_release_macos.sh`
so the macOS release pipeline does not depend on Linux-only ELF/strace tooling.

Subcommands:
  train   Run representative CLI + TUI workloads against a PGO-instrumented
          binary, verify `.profraw` coverage, and merge with `llvm-profdata`.
  verify  Check a built Mach-O binary's architecture, `codesign` validity,
          Hardened Runtime flag, linked Objective-C frameworks, export trie
          size, section breakdown, and optional CLI smoke tests.
"""

from __future__ import annotations

import argparse
import fcntl
import glob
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
import sys
import tarfile
import tempfile
import termios
import time
from pathlib import Path

# Non-mutating scroll sequence (10x PageDown + 10x DownArrow). Avoids
# printable keys like `j` that edit the buffer in VS Code mode and trigger
# an unsaved-changes prompt on Ctrl+Q (which would prevent `atexit` from
# flushing `.profraw`).
SCROLL_KEYS: list[bytes] = [b"\x1b[6~"] * 10 + [b"\x1b[B"] * 10

# Interactive workload exercising scrolling, in-file find (Ctrl+F -> query ->
# Esc), quick open (Ctrl+P -> query -> Esc), command palette (Ctrl+P '>' ->
# query -> Esc), and sidebar toggle (Ctrl+B twice) using strictly non-mutating
# keys so Ctrl+Q exits cleanly without triggering an unsaved-changes prompt.
INTERACTIVE_KEYS: list[bytes] = (
    SCROLL_KEYS
    + [b"\x06", b"f", b"n", b" ", b"\x1b"]
    + [b"\x10", b"m", b"o", b"d", b"\x1b"]
    + [b"\x10", b">", b"w", b"r", b"a", b"p", b"\x1b"]
    + [b"\x02", b"\x02"]
)

# Editing + undo cycle on a disposable fixture copy: scrolls, types a short
# edit burst with Backspace, then undoes cleanly (Ctrl+Z) back to the original
# saved state so Ctrl+Q exits cleanly with zero unsaved-changes prompt while
# training the typing/incremental highlight/LSP sync hot paths.
EDIT_AND_UNDO_KEYS: list[bytes] = (
    SCROLL_KEYS
    + [b"x", b"y", b"z", b"\x7f", b"!"]
    + [b"\x1a"] * 8
    + [b"\x06", b"f", b"n", b"\x1b"]
)

# Workspace workload exercising the file tree, Quick Open, Command Palette,
# workspace search, and terminal panel toggle on a multi-file fixture folder.
# Non-`--zen` opens the terminal panel by default, so an odd number of Ctrl+J
# toggles (hide -> show -> hide) exercises both transitions while leaving focus
# outside the terminal so Ctrl+Q exits cleanly instead of forwarding to the shell.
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

ARCH_FILE_PATTERNS: dict[str, re.Pattern[str]] = {
    "aarch64-apple-darwin": re.compile(r"Mach-O 64-bit.*arm64e?"),
    "x86_64-apple-darwin": re.compile(r"Mach-O 64-bit.*(x86_64|x86-64)"),
}


def find_llvm_profdata(
    explicit: str | None = None,
    host_triple: str | None = None,
) -> str:
    """Locate `llvm-profdata`, preferring the pinned rustc toolchain's copy
    and falling back to Xcode Command Line Tools (`xcrun`) or `PATH`."""
    candidates: list[str] = []
    if explicit:
        candidates.append(explicit)
    env_override = os.environ.get("LLVM_PROFDATA")
    if env_override:
        candidates.append(env_override)

    for cand in candidates:
        if os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
        found = shutil.which(cand)
        if found:
            return found

    try:
        sysroot = subprocess.check_output(
            ["rustc", "--print", "sysroot"], text=True, stderr=subprocess.DEVNULL
        ).strip()
        if not host_triple:
            vv = subprocess.check_output(
                ["rustc", "-vV"], text=True, stderr=subprocess.DEVNULL
            )
            m = re.search(r"^host:\s*(\S+)", vv, re.M)
            host_triple = m.group(1) if m else ""
        if sysroot and host_triple:
            rust_tool = os.path.join(
                sysroot, "lib", "rustlib", host_triple, "bin", "llvm-profdata"
            )
            if os.path.isfile(rust_tool) and os.access(rust_tool, os.X_OK):
                return rust_tool
    except (OSError, subprocess.SubprocessError):
        pass

    try:
        xc = subprocess.check_output(
            ["xcrun", "--find", "llvm-profdata"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        if xc and os.path.isfile(xc) and os.access(xc, os.X_OK):
            return xc
    except (OSError, subprocess.SubprocessError):
        pass

    path_tool = shutil.which("llvm-profdata")
    if path_tool:
        return path_tool

    raise FileNotFoundError(
        "llvm-profdata not found (install Xcode Command Line Tools or "
        "`rustup component add llvm-tools`, or set LLVM_PROFDATA)"
    )


def safe_write(fd: int, data: bytes) -> bool:
    """Write `data` to a PTY master fd, returning False if the child already
    closed the slave side (macOS raises EIO)."""
    try:
        os.write(fd, data)
        return True
    except OSError:
        return False


def make_fixtures(base_dir: str, repo_root: Path) -> dict[str, str]:
    """Create representative local fixtures for TUI PGO training without
    pointing inside the live git worktree (avoids external git I/O noise)."""
    paths: dict[str, str] = {}

    ws_empty = os.path.join(base_dir, "ws_empty")
    os.makedirs(ws_empty, exist_ok=True)
    paths["empty_ws"] = ws_empty

    rs_dst = os.path.join(base_dir, "app_mod.rs")
    rs_src = repo_root / "src" / "app" / "mod.rs"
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
    with open(cs_path, "w", encoding="utf-8") as f:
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
    with open(cpp_path, "w", encoding="utf-8") as f:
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
    md_src = repo_root / "docs" / "ARCHITECTURE.md"
    if md_src.is_file():
        shutil.copy2(md_src, md_dst)
    else:
        with open(md_dst, "w", encoding="utf-8") as f:
            for i in range(200):
                f.write(f"## Section {i}\n\nParagraph text with `code_{i}` and **bold**.\n\n")
    paths["large_md"] = md_dst

    db_path = os.path.join(base_dir, "bench.sqlite")
    conn = sqlite3.connect(db_path)
    try:
        conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, score REAL)")
        conn.executemany(
            "INSERT INTO items (name, score) VALUES (?, ?)",
            [(f"row_{i}", i * 0.125) for i in range(2000)],
        )
        conn.execute(
            "CREATE VIEW top_items AS SELECT id, name, score FROM items WHERE score > 100"
        )
        conn.commit()
    finally:
        conn.close()
    paths["sqlite"] = db_path

    csv_path = os.path.join(base_dir, "bench.csv")
    with open(csv_path, "w", encoding="utf-8") as f:
        f.write("id,name,category,value,notes\n")
        for i in range(10000):
            f.write(f"{i},item_{i},cat_{i % 10},{i * 1.5:.2f},sample row {i}\n")
    paths["csv"] = csv_path

    svg_path = os.path.join(base_dir, "bench.svg")
    with open(svg_path, "w", encoding="utf-8") as f:
        f.write('<svg xmlns="http://www.w3.org/2000/svg" width="800" height="600">')
        for i in range(100):
            f.write(
                f'<rect x="{(i * 7) % 750}" y="{(i * 13) % 550}" width="40" height="30" '
                f'fill="#3366cc" opacity="0.7"/>'
            )
        f.write(
            '<text x="20" y="50" font-size="32" fill="#111111">Benchmark SVG</text></svg>'
        )
    paths["svg"] = svg_path

    tgz_path = os.path.join(base_dir, "bench.tar.gz")
    sample = os.path.join(base_dir, "member.txt")
    Path(sample).write_text("hello archive\n", encoding="utf-8")
    with tarfile.open(tgz_path, "w:gz") as tf:
        for i in range(500):
            tf.add(sample, arcname=f"dir_{i // 50}/file_{i}.txt")
    paths["tgz"] = tgz_path

    return paths


def run_cli_workload(
    binary: str,
    args: list[str],
    prof_dir: str,
    stdin_bytes: bytes | None = None,
) -> None:
    env = os.environ.copy()
    env["LLVM_PROFILE_FILE"] = os.path.join(prof_dir, "cli-%p-%m.profraw")
    subprocess.run(
        [binary, *args],
        input=stdin_bytes,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=True,
    )


def run_tui_workload(
    binary: str,
    target: str,
    extra_args: list[str],
    prof_dir: str,
    keys: list[bytes] | None = None,
    timeout_s: float = 12.0,
) -> int:
    """Launch `binary` inside a macOS PTY, answer DA1, optionally send
    navigation keys, and exit cleanly via Ctrl+Q so `.profraw` flushes."""
    td = tempfile.mkdtemp(prefix="croft-pgo-tui-")
    try:
        env = os.environ.copy()
        env["LLVM_PROFILE_FILE"] = os.path.join(prof_dir, "tui-%p-%m.profraw")
        env["HOME"] = td
        env["XDG_CONFIG_HOME"] = os.path.join(td, "config")
        env["XDG_CACHE_HOME"] = os.path.join(td, "cache")
        env["XDG_STATE_HOME"] = os.path.join(td, "state")
        env["TERM"] = "xterm-256color"
        env["COLORTERM"] = "truecolor"
        env["TERM_PROGRAM"] = "ghostty"

        master_fd, slave_fd = pty.openpty()
        fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        proc = subprocess.Popen(
            [binary, target, *extra_args],
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            env=env,
            close_fds=True,
            preexec_fn=os.setsid,
        )
        os.close(slave_fd)
        buf = b""
        answered_da1 = False
        sent_keys = False
        last_quit_at = 0.0
        quit_retries = 0
        t0 = time.monotonic()
        try:
            while time.monotonic() - t0 < timeout_s:
                if proc.poll() is not None:
                    break
                rlist, _, _ = select.select([master_fd], [], [], 0.04)
                if rlist:
                    try:
                        chunk = os.read(master_fd, 65536)
                    except OSError:
                        break
                    if not chunk:
                        break
                    buf += chunk
                    if not answered_da1 and b"\x1b[c" in buf:
                        if not safe_write(master_fd, b"\x1b[?62;c"):
                            break
                        answered_da1 = True
                now = time.monotonic()
                if not sent_keys and len(buf) > 512 and now - t0 > 0.55:
                    sent_keys = True
                    for key in keys or []:
                        if not safe_write(master_fd, key):
                            break
                        # Drain PTY output while pacing keys so croft never
                        # blocks on a full PTY buffer and bare Esc never
                        # coalesces with the next byte into an Alt+<key> chord.
                        pause = 0.15 if key in (b"\x1b", b"\r", b"\x0a") else 0.03
                        deadline = time.monotonic() + pause
                        while True:
                            rem = deadline - time.monotonic()
                            if rem <= 0 or proc.poll() is not None:
                                break
                            rl, _, _ = select.select([master_fd], [], [], min(rem, 0.02))
                            if rl:
                                try:
                                    if not os.read(master_fd, 65536):
                                        break
                                except OSError:
                                    break
                    deadline = time.monotonic() + 0.25
                    while True:
                        rem = deadline - time.monotonic()
                        if rem <= 0 or proc.poll() is not None:
                            break
                        rl, _, _ = select.select([master_fd], [], [], min(rem, 0.02))
                        if rl:
                            try:
                                if not os.read(master_fd, 65536):
                                    break
                            except OSError:
                                break
                    safe_write(master_fd, b"\x11")
                    last_quit_at = time.monotonic()
                elif sent_keys and proc.poll() is None and now - last_quit_at >= 0.35:
                    # A first-run card or an overlay whose Esc collided with a
                    # slow frame (e.g. inline diagram render) can swallow Ctrl+Q;
                    # alternating Esc and Ctrl+Q 350ms apart dismisses it cleanly
                    # without ever coalescing into Alt+Ctrl+Q.
                    quit_retries += 1
                    retry_key = b"\x1b" if quit_retries % 2 == 1 else b"\x11"
                    if not safe_write(master_fd, retry_key):
                        break
                    last_quit_at = now
            if proc.poll() is None:
                safe_write(master_fd, b"\x11")
                try:
                    proc.wait(timeout=2.5)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
                    except OSError:
                        proc.terminate()
                    try:
                        proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        try:
                            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                        except OSError:
                            proc.kill()
                        proc.wait()
        finally:
            os.close(master_fd)
        return proc.returncode if proc.returncode is not None else -1
    finally:
        # Background tasks (e.g. update check / cache writes) may race rmtree.
        shutil.rmtree(td, ignore_errors=True)


def parse_macho_sections(otool_l_output: str) -> dict[str, int]:
    """Parse `otool -l` output into segment, section, and LINKEDIT byte sizes."""
    res: dict[str, int] = {}
    cur_seg: str | None = None
    cur_sec: str | None = None
    cur_cmd: str | None = None
    for line in otool_l_output.splitlines():
        s = line.strip()
        if s.startswith("cmd "):
            cur_cmd = s.split()[1]
            cur_sec = None
        elif s.startswith("segname "):
            name = s.split()[1]
            if cur_sec is None:
                cur_seg = name
        elif s.startswith("sectname "):
            cur_sec = s.split()[1]
        elif s.startswith("filesize ") and cur_seg and cur_sec is None:
            res[f"SEG:{cur_seg}"] = int(s.split()[1])
        elif s.startswith("size 0x") and cur_seg and cur_sec:
            res[f"{cur_seg},{cur_sec}"] = int(s.split()[1], 16)
        elif s.startswith("export_size "):
            res["LINKEDIT:export_trie"] = int(s.split()[1])
        elif s.startswith("datasize ") and cur_cmd in (
            "LC_FUNCTION_STARTS",
            "LC_CODE_SIGNATURE",
            "LC_DYLD_CHAINED_FIXUPS",
            "LC_DYLD_EXPORTS_TRIE",
        ):
            res[f"LINKEDIT:{cur_cmd}"] = int(s.split()[1])
    return res


def export_trie_bytes(sections: dict[str, int]) -> int:
    """Return the Mach-O export trie size across classic and chained-fixup layouts."""
    if "LINKEDIT:LC_DYLD_EXPORTS_TRIE" in sections:
        return sections["LINKEDIT:LC_DYLD_EXPORTS_TRIE"]
    return sections.get("LINKEDIT:export_trie", 0)


def parse_linked_dylibs(otool_big_l_output: str) -> list[str]:
    """Extract linked dylib/framework paths from `otool -L` output."""
    dylibs: list[str] = []
    for line in otool_big_l_output.splitlines()[1:]:
        s = line.strip()
        if not s:
            continue
        dylibs.append(s.split(" (", 1)[0].strip())
    return dylibs


def check_codesign_flags(
    codesign_dv_output: str,
    require_hardened_runtime: bool = False,
) -> list[str]:
    """Validate `codesign -dv --verbose=2` output and return a list of errors."""
    errors: list[str] = []
    m = re.search(r"flags=0x[0-9a-fA-F]+\(([^)]*)\)", codesign_dv_output)
    if not m:
        errors.append("codesign -dv output missing CodeDirectory flags")
        return errors
    flags = {f.strip() for f in m.group(1).split(",") if f.strip()}
    if require_hardened_runtime and "runtime" not in flags:
        errors.append(
            f"Hardened Runtime (`runtime`) flag missing from CodeDirectory flags: {sorted(flags)}"
        )
    return errors


def check_required_frameworks(
    linked_dylibs: list[str],
    required_frameworks: list[str],
) -> list[str]:
    """Ensure Objective-C / dynamically looked-up Apple frameworks stay linked."""
    errors: list[str] = []
    for fw in required_frameworks:
        needle = f"/{fw}.framework/"
        if not any(needle in d for d in linked_dylibs):
            errors.append(
                f"required macOS framework {fw}.framework is not linked "
                f"(ObjC dynamic class lookup would fail at runtime)"
            )
    return errors


def cmd_train(args: argparse.Namespace) -> int:
    binary = os.path.abspath(args.binary)
    if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
        print(f"error: instrumented binary not executable: {binary}", file=sys.stderr)
        return 1

    llvm_profdata = find_llvm_profdata(args.llvm_profdata)
    work_dir = os.path.abspath(args.work_dir)
    cli_dir = os.path.join(work_dir, "prof-cli")
    tui_dir = os.path.join(work_dir, "prof-tui")
    shutil.rmtree(cli_dir, ignore_errors=True)
    shutil.rmtree(tui_dir, ignore_errors=True)
    os.makedirs(cli_dir, exist_ok=True)
    os.makedirs(tui_dir, exist_ok=True)

    plot_data = ("\n".join(str(i % 1000) for i in range(100_000)) + "\n").encode()
    cli_cases: list[tuple[str, list[str], bytes | None]] = [
        ("version", ["--version"], None),
        ("build_info", ["--build-info"], None),
        ("help", ["--help"], None),
        ("session_probe", ["session-host", "--probe"], None),
        ("plot_text", ["plot", "--text"], plot_data),
    ]
    cli_raws: list[str] = []
    for name, argv, sin in cli_cases:
        case_dir = os.path.join(cli_dir, name)
        os.makedirs(case_dir, exist_ok=True)
        try:
            run_cli_workload(binary, argv, case_dir, stdin_bytes=sin)
        except subprocess.CalledProcessError as exc:
            print(
                f"error: CLI PGO workload {name!r} exited with status {exc.returncode}",
                file=sys.stderr,
            )
            return 1
        case_raws = sorted(
            p
            for p in glob.glob(os.path.join(case_dir, "*.profraw"))
            if os.path.getsize(p) > 0
        )
        if not case_raws:
            print(
                f"error: CLI PGO workload {name!r} produced no non-empty .profraw files",
                file=sys.stderr,
            )
            return 1
        cli_raws.extend(case_raws)

    tui_raws: list[str] = []
    fx_dir = tempfile.mkdtemp(prefix="croft-pgo-fx-")
    try:
        fx = make_fixtures(fx_dir, Path(args.repo_root).resolve())
        tui_cases: list[tuple[str, str, list[str], list[bytes] | None]] = [
            ("empty_zen", fx["empty_ws"], ["--zen"], None),
            ("empty_full", fx["empty_ws"], [], None),
            ("workspace_ws", fx["workspace_ws"], [], WORKSPACE_KEYS),
            ("large_rs", fx["large_rs"], ["--zen"], EDIT_AND_UNDO_KEYS),
            ("large_cs", fx["large_cs"], ["--zen"], SCROLL_KEYS),
            ("large_cpp", fx["large_cpp"], ["--zen"], SCROLL_KEYS),
            ("large_py", fx["large_py"], ["--zen"], INTERACTIVE_KEYS),
            ("large_ts", fx["large_ts"], ["--zen"], INTERACTIVE_KEYS),
            ("large_json", fx["large_json"], ["--zen"], SCROLL_KEYS),
            ("large_go", fx["large_go"], ["--zen"], SCROLL_KEYS),
            ("large_md", fx["large_md"], ["--zen"], INTERACTIVE_KEYS),
            ("sqlite", fx["sqlite"], ["--zen"], None),
            ("csv", fx["csv"], ["--zen"], None),
            ("svg", fx["svg"], ["--zen"], None),
            ("tgz", fx["tgz"], ["--zen"], None),
        ]
        for name, target, extra, keys in tui_cases:
            case_dir = os.path.join(tui_dir, name)
            os.makedirs(case_dir, exist_ok=True)
            t0 = time.monotonic()
            rc = run_tui_workload(binary, target, extra, case_dir, keys=keys)
            dt = time.monotonic() - t0
            case_raws = sorted(
                p
                for p in glob.glob(os.path.join(case_dir, "*.profraw"))
                if os.path.getsize(p) > 0
            )
            print(
                f"  [pgo-train] {name:12s} exit={rc} profiles={len(case_raws)} ({dt:.2f}s)"
            )
            if rc != 0:
                print(
                    f"error: TUI PGO workload {name!r} exited with status {rc}",
                    file=sys.stderr,
                )
                return 1
            if not case_raws:
                print(
                    f"error: TUI PGO workload {name!r} produced no non-empty .profraw files",
                    file=sys.stderr,
                )
                return 1
            tui_raws.extend(case_raws)
    finally:
        shutil.rmtree(fx_dir, ignore_errors=True)

    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    subprocess.run(
        [llvm_profdata, "merge", "-o", args.output, *cli_raws, *tui_raws],
        check=True,
    )
    if args.cli_output:
        os.makedirs(os.path.dirname(os.path.abspath(args.cli_output)), exist_ok=True)
        subprocess.run(
            [llvm_profdata, "merge", "-o", args.cli_output, *cli_raws],
            check=True,
        )

    out_bytes = os.path.getsize(args.output)
    print(
        f"[pgo-train] merged {len(cli_raws)} CLI + {len(tui_raws)} TUI profiles "
        f"-> {args.output} ({out_bytes / 1048576.0:.2f} MiB)"
    )
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    binary = os.path.abspath(args.binary)
    if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
        print(f"error: binary not executable: {binary}", file=sys.stderr)
        return 1

    errors: list[str] = []

    file_out = subprocess.check_output(["file", binary], text=True).strip()
    print(f"[verify] file: {file_out}")
    if args.target:
        pat = ARCH_FILE_PATTERNS.get(args.target)
        if pat is None:
            errors.append(f"unsupported macOS target triple: {args.target}")
        elif not pat.search(file_out):
            errors.append(
                f"binary architecture mismatch for {args.target}: {file_out}"
            )

    cs_verify = subprocess.run(
        ["codesign", "--verify", "--deep", "--strict", "--verbose=2", binary],
        capture_output=True,
        text=True,
    )
    if cs_verify.returncode != 0:
        errors.append(
            f"codesign --verify failed: {(cs_verify.stdout + cs_verify.stderr).strip()}"
        )

    cs_dv = subprocess.run(
        ["codesign", "-dv", "--verbose=2", binary],
        capture_output=True,
        text=True,
    )
    dv_text = cs_dv.stdout + cs_dv.stderr
    if cs_dv.returncode != 0:
        errors.append(f"codesign -dv failed: {dv_text.strip()}")
    else:
        errors.extend(
            check_codesign_flags(
                dv_text, require_hardened_runtime=args.require_hardened_runtime
            )
        )

    otool_l = subprocess.check_output(["otool", "-l", binary], text=True)
    sections = parse_macho_sections(otool_l)
    exp_bytes = export_trie_bytes(sections)
    if args.max_export_trie is not None and exp_bytes > args.max_export_trie:
        errors.append(
            f"Mach-O export trie is {exp_bytes:,} bytes "
            f"(exceeds max {args.max_export_trie:,} bytes)"
        )

    otool_big_l = subprocess.check_output(["otool", "-L", binary], text=True)
    dylibs = parse_linked_dylibs(otool_big_l)
    errors.extend(check_required_frameworks(dylibs, args.require_framework or []))

    total_bytes = os.path.getsize(binary)
    text_bytes = sections.get("__TEXT,__text", 0)
    linkedit_bytes = sections.get("SEG:__LINKEDIT", 0)
    print(
        f"[verify] size={total_bytes:,} B ({total_bytes / 1048576.0:.3f} MiB)  "
        f"__text={text_bytes / 1048576.0:.3f} MiB  "
        f"__LINKEDIT={linkedit_bytes / 1048576.0:.3f} MiB  "
        f"export_trie={exp_bytes:,} B  "
        f"dylibs={len(dylibs)}"
    )

    if args.run_smoke:
        plot_sample = ("\n".join(str(i % 100) for i in range(1000)) + "\n").encode()
        for argv, sin in [
            (["--version"], None),
            (["--build-info"], None),
            (["--help"], None),
            (["session-host", "--probe"], None),
            (["plot", "--text"], plot_sample),
        ]:
            r = subprocess.run(
                [binary, *argv],
                input=sin,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            if r.returncode != 0:
                errors.append(
                    f"CLI smoke check `{' '.join(argv)}` failed (rc={r.returncode}): "
                    f"{r.stderr.decode('utf-8', 'replace').strip()}"
                )
        print("[verify] CLI smoke tests: OK")

    if errors:
        for err in errors:
            print(f"error: {err}", file=sys.stderr)
        return 1
    print("[verify] Mach-O, codesign, and framework checks: PASS")
    return 0


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="command", required=True)

    tr = sub.add_parser("train", help="Collect CLI + TUI PGO profiles and merge them")
    tr.add_argument("--binary", required=True, help="Path to PGO-instrumented croft binary")
    tr.add_argument("--repo-root", required=True, help="Repository root for reference fixtures")
    tr.add_argument("--work-dir", required=True, help="Scratch directory for raw profiles")
    tr.add_argument("--output", required=True, help="Output path for merged .profdata")
    tr.add_argument("--cli-output", default="", help="Optional output path for CLI-only .profdata")
    tr.add_argument("--llvm-profdata", default="", help="Explicit path to llvm-profdata")

    vf = sub.add_parser("verify", help="Verify Mach-O layout, codesign, frameworks, and CLI")
    vf.add_argument("binary", help="Path to built Mach-O croft binary")
    vf.add_argument("--target", default="", help="Expected Rust target triple")
    vf.add_argument(
        "--require-hardened-runtime",
        action="store_true",
        help="Require Hardened Runtime (`runtime`) flag in CodeDirectory",
    )
    vf.add_argument(
        "--require-framework",
        action="append",
        default=[],
        help="Apple framework name (e.g. AppKit, Foundation) that must remain linked",
    )
    vf.add_argument(
        "--max-export-trie",
        type=int,
        default=None,
        help="Fail if Mach-O export trie exceeds this byte count",
    )
    vf.add_argument(
        "--run-smoke",
        action="store_true",
        help="Execute CLI smoke tests against the binary",
    )
    return ap


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.command == "train":
        return cmd_train(args)
    if args.command == "verify":
        return cmd_verify(args)
    return 2


if __name__ == "__main__":
    sys.exit(main())

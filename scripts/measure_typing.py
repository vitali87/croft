#!/usr/bin/env python3
"""Measure how long croft takes to show a typed letter, and to color it.

The latency gate of #3095's phase 5: a language may leave the core only if
typing stays as fast when an extension's program colors it. Runs the real
binary in a terminal with a throwaway HOME, types `return` in the middle of a
generated C++ file, and times its last letter, which makes the word a keyword:

* shown: until the letter is on the screen
* colored: until the whole word is drawn again in its new color

Give --program to have extensions/languages' program color the same code, named
.cu (CUDA), instead of croft's own grammar:

    cargo build --release --locked --bin croft
    cargo build --release --locked -p croft-software-lang --example syntax_colors
    python3 scripts/measure_typing.py target/release/croft
    python3 scripts/measure_typing.py target/release/croft \\
        --program target/release/examples/syntax_colors

Exits with 1 if fewer than 95% of the letters are shown within --budget milliseconds.
"""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import math
import os
import pty
import re
import select
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORD = b"return"
ROWS, COLS = 40, 120
ESCAPES = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[P_^][^\x1b]*\x1b\\|\x1b\[[0-?]*[ -/]*[@-~]|\x1b.")
FRAME_MS = 1000 / 60


def code(lines: int) -> str:
    """About `lines` lines of C++ that do not hold WORD."""
    part = (
        "// adds {0} to every value\n"
        "static void add_{0}(std::vector<int>& values, const char* name) {{\n"
        "    for (auto& value : values) {{\n"
        "        value += {0};\n"
        "    }}\n"
        '    std::printf("%s: %d\\n", name, {0});\n'
        "    \n"
        "}}\n"
    )
    count = max(1, lines // part.count("\n"))
    return "".join(part.format(n) for n in range(count))


def install_program(home: Path, program: Path) -> None:
    """Put the languages extension where croft looks for it."""
    manifest = home / ".config/croft/extensions/languages/extension.toml"
    manifest.parent.mkdir(parents=True)
    shutil.copy(ROOT / "extensions/languages/extension.toml", manifest)
    digest = hashlib.sha256(manifest.read_bytes()).hexdigest()[:16]
    folder = home / f".croft/extensions/languages/0.1.0-{digest}/bin"
    folder.mkdir(parents=True)
    shutil.copy(program, folder / "syntax_colors")


def silence_clangd(home: Path) -> Path:
    """A clangd that never answers, so croft neither downloads nor waits for one."""
    path = home / "bin/clangd"
    path.parent.mkdir()
    path.write_text("#!/bin/sh\nexec cat >/dev/null\n")
    path.chmod(0o700)
    return path.parent


class Screen:
    """croft in a terminal of its own, and what it writes there."""

    def __init__(self, command: list[str], home: Path, cwd: Path) -> None:
        env = {k: v for k, v in os.environ.items() if not k.startswith(("XDG_", "TMUX", "CROFT"))}
        env |= {"HOME": str(home), "TERM": "xterm-256color", "COLORTERM": "truecolor"}
        env |= {"CROFT_NO_UPDATE_CHECK": "1", "PATH": f"{silence_clangd(home)}:{os.environ['PATH']}"}
        self.fd, end = pty.openpty()
        fcntl.ioctl(end, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        self.process = subprocess.Popen(
            command, stdin=end, stdout=end, stderr=end, env=env, cwd=cwd, start_new_session=True
        )
        os.close(end)

    def read(self, seconds: float) -> bytes:
        """What arrives next, or nothing within `seconds`."""
        if not select.select([self.fd], [], [], max(0.0, seconds))[0]:
            return b""
        try:
            return os.read(self.fd, 1 << 16)
        except OSError as error:
            raise SystemExit("croft ended early") from error

    def quiet(self, still: float = 0.15, most: float = 10.0) -> bytes:
        """Everything written until nothing more comes for `still` seconds."""
        seen, end = b"", time.monotonic() + most
        while time.monotonic() < end and (more := self.read(still)):
            seen += more
        return ESCAPES.sub(b"", seen)

    def send(self, keys: bytes) -> None:
        os.write(self.fd, keys)

    def time_key(self, key: bytes, *wanted: bytes, most: float = 5.0) -> list[float]:
        """Milliseconds from pressing `key` until each of `wanted` was drawn in one piece."""
        start, seen, times = time.perf_counter(), b"", {}
        self.send(key)
        while len(times) < len(wanted):
            left = most - (time.perf_counter() - start)
            more = self.read(left) if left > 0 else b""
            if not more:
                missing = [w.decode() for w in wanted if w not in times]
                raise SystemExit(f"never drawn: {missing}; croft wrote {seen[-400:]!r}")
            seen += more
            now = (time.perf_counter() - start) * 1000
            text = ESCAPES.sub(b"", seen)
            for want in wanted:
                if want in text:
                    times.setdefault(want, now)
        return [times[w] for w in wanted]

    def close(self) -> None:
        self.process.kill()
        self.process.wait()
        os.close(self.fd)


def measure(binary: Path, program: Path | None, lines: int, count: int) -> tuple[list[float], list[float]]:
    with tempfile.TemporaryDirectory() as folder:
        home, project = Path(folder) / "home", Path(folder) / "project"
        project.mkdir()
        config = home / ".config/croft/config.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps({"suppress_terminal_warning": True}))
        file = project / ("code.cu" if program else "code.cpp")
        text = code(lines)
        file.write_text(text)
        if program:
            install_program(home, program)
        screen = Screen([str(binary), str(file)], home, project)
        try:
            screen.quiet(1.0)
            if program:
                screen.send(b"\x10")
                screen.quiet()
                screen.send(b">Color code with Language Pack")
                screen.quiet(0.5)
                screen.send(b"\r")
                if b"to allow" not in screen.quiet(0.5):
                    raise SystemExit("croft did not ask to run the program")
                screen.send(b"\r")
                screen.quiet(1.0)
            # The blank line in the middle of the file.
            middle = (text.count("\n") // 16) * 8 + 7
            screen.send(b"\x07")
            screen.quiet()
            screen.send(f"{middle}:5".encode())
            screen.quiet()
            screen.send(b"\r")
            screen.quiet(0.5)
            shown, colored = [], []
            for _ in range(count):
                for letter in WORD[:-1]:
                    screen.send(bytes([letter]))
                    screen.quiet()
                times = screen.time_key(WORD[-1:], WORD[-1:], WORD)
                shown.append(times[0])
                colored.append(times[1])
                screen.quiet()
                screen.send(b"\x7f" * len(WORD))
                screen.quiet()
            return shown, colored
        finally:
            screen.close()


def within_95(times: list[float]) -> float:
    """What at least 95% of `times` stay within."""
    return sorted(times)[math.ceil(0.95 * len(times)) - 1]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--program", type=Path, help="the extension program that colors the code")
    parser.add_argument("--lines", type=int, nargs="+", default=[200, 2000, 20000])
    parser.add_argument("--count", type=int, default=40, help="letters timed for each length")
    parser.add_argument("--budget", type=float, default=FRAME_MS, help="milliseconds")
    args = parser.parse_args()
    late = False
    print(f"{'lines':>7} {'shown, ms (median, 95%)':>25} {'colored, ms (median, 95%)':>27}")
    for lines in args.lines:
        row = []
        for times in measure(args.binary.resolve(), args.program and args.program.resolve(), lines, args.count):
            row += [statistics.median(times), within_95(times)]
        late |= row[1] > args.budget
        print(f"{lines:>7} {row[0]:>17.1f} {row[1]:>7.1f} {row[2]:>19.1f} {row[3]:>7.1f}", flush=True)
    return int(late)


if __name__ == "__main__":
    sys.exit(main())

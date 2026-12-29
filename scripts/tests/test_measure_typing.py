"""Unit tests for scripts/measure_typing.py, with a stand-in for croft."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import measure_typing  # noqa: E402

# Shows each letter at once, and the word in color 100 ms after its last one.
TYPED = r"""
import os, time, tty
tty.setraw(0)
os.write(1, b"ready")
while key := os.read(0, 1):
    os.write(1, b"\x1b[1;5H\x1b[37m" + key)
    if key == b"n":
        time.sleep(0.1)
        os.write(1, b"\x1b[1;1H\x1b[35mret\x1b[1mur\x1b[0mn")
"""


class MeasureTyping(unittest.TestCase):
    def screen(self, program: str) -> measure_typing.Screen:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name)
        screen = measure_typing.Screen([sys.executable, "-c", program], home, home)
        self.addCleanup(screen.close)
        return screen

    def test_the_code_holds_no_word_that_would_be_mistaken_for_the_typed_one(self) -> None:
        text = measure_typing.code(200)
        self.assertEqual(text.count("\n"), 200)
        self.assertNotIn(measure_typing.WORD.decode(), text)

    def test_the_letter_and_the_colored_word_are_timed_apart(self) -> None:
        screen = self.screen(TYPED)
        self.assertEqual(screen.quiet(2.0), b"ready")
        screen.send(b"n")
        shown, colored = screen.time_until(b"n", b"return")
        self.assertLess(shown, colored)
        self.assertGreater(colored, 90)

    def test_a_word_that_is_never_colored_is_an_error(self) -> None:
        screen = self.screen(TYPED)
        screen.quiet(2.0)
        screen.send(b"r")
        with self.assertRaisesRegex(SystemExit, "never drawn"):
            screen.time_until(b"r", b"return", most=0.3)


if __name__ == "__main__":
    unittest.main()

"""Exercise the packaged Python helpers directly, without a notebook server."""
import contextlib
import io
import json
import os
from pathlib import Path
import queue
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

ASSETS = Path("crates/croft-software-formats/assets")
INSTRUMENT = ASSETS / "live_run/instrument.py"


class LiveRun(unittest.TestCase):
    def run_buffer(self, source):
        with tempfile.TemporaryFile() as report:
            fd = report.fileno()
            interpreter = [sys.executable]
            if os.environ.get("COVERAGE_RCFILE"):
                interpreter += ["-m", "coverage", "run"]
            subprocess.run(
                [*interpreter, INSTRUMENT, "buffer.py", str(fd), "3"],
                pass_fds=(fd,), input=source.replace("REPORT_FD", str(fd)),
                text=True, check=True, timeout=10,
            )
            report.seek(0)
            return json.load(report)

    def test_report_and_program_streams_are_separate(self):
        result = self.run_buffer("""\
import io, os, sys
assert not os.get_inheritable(REPORT_FD)
assert sys.argv == ["buffer.py"]
def double(a):
    return a * 2
class Box:
    pass
b = Box()
xs = []
with io.StringIO("3") as buf:
    n: int = int(buf.read())
for i in range(n):
    xs.append(double(i))
b.x, (y, z) = xs[0], xs[1:]
b.x += z
print(b.x, y, z)
sys.stdout.reconfigure(encoding='utf-8')
sys.stdout.buffer.write('ç'.encode())
""")
        self.assertIsNone(result["error"])
        self.assertEqual(result["stdout"], "4 2 4\nç")
        self.assertIn(5, result["covered"])
        self.assertTrue(any("b.x" == v["k"] for line in result["lines"]
                            for v in line.get("vals", [])))

    def test_failures_still_return_reports(self):
        for source, error in [("def :", "SyntaxError"), ("1/0", "ZeroDivisionError"),
                              ("raise SystemExit(3)", "SystemExit")]:
            with self.subTest(source=source):
                result = self.run_buffer(source)
                self.assertIn(error, result["error"]["msg"])
                self.assertEqual(result["error"]["line"], 1)

    def test_a_path_is_never_opened_as_the_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "unrelated")
            path.write_text("preserve")
            run = subprocess.run([sys.executable, INSTRUMENT, "x.py", path, "1"],
                                 input="", text=True, capture_output=True, timeout=10)
            self.assertNotEqual(run.returncode, 0)
            self.assertEqual(path.read_text(), "preserve")


class Notebook(unittest.TestCase):
    def test_the_picked_python_runs_only_the_default_kernel(self):
        for name, ran in (("Python3", sys.executable), ("other", "spec-python")):
            manager = MagicMock()
            kernel = manager.KernelManager.return_value
            kernel.kernel_spec.display_name = name
            kernel.kernel_spec.argv = ["spec-python", "-m", "kernel"]
            client = kernel.client.return_value
            client.get_iopub_msg.side_effect = queue.Empty
            client.get_stdin_msg.side_effect = queue.Empty
            client.get_shell_msg.side_effect = queue.Empty
            specs = MagicMock()
            specs.KernelSpecManager.return_value.get_all_specs.return_value = {
                kind: {"spec": {"display_name": kind, "language": "python"}}
                for kind in ("python3", "other")
            }
            modules = {"jupyter_client": MagicMock(), "jupyter_client.manager": manager,
                       "jupyter_client.kernelspec": specs, "ipykernel": MagicMock()}
            argv = ["bridge.py", name, "/work", "--own-python"]
            with patch.dict(sys.modules, modules), patch.object(sys, "argv", argv), \
                    patch.object(sys, "stdin", io.StringIO('{"op":"shutdown"}\n')), \
                    contextlib.redirect_stdout(io.StringIO()):
                runpy.run_path(str(ASSETS / "jupyter/bridge.py"))
            kernel.start_kernel.assert_called_once_with(cwd="/work")
            self.assertEqual(kernel.kernel_spec.argv, [ran, "-m", "kernel"])

    def test_a_missing_package_is_offered_only_for_the_default_kernel(self):
        # A `None` entry makes the import raise ModuleNotFoundError.
        missing = {"jupyter_client": MagicMock(), "jupyter_client.manager": MagicMock(),
                   "ipykernel": None}
        broken = {"jupyter_client": None, "jupyter_client.manager": None}
        for modules, flags, event in ((missing, ["--own-python"], "needsipykernel"),
                                      (broken, [], "error")):
            out = io.StringIO()
            with patch.dict(sys.modules, modules), contextlib.redirect_stdout(out), \
                    patch.object(sys, "argv", ["bridge.py", "python3", "/work", *flags]), \
                    self.assertRaises(SystemExit):
                runpy.run_path(str(ASSETS / "jupyter/bridge.py"))
            self.assertEqual(json.loads(out.getvalue())["ev"], event)

    def test_kernel_protocol(self):
        manager = MagicMock()
        kernel = manager.KernelManager.return_value
        kernel.kernel_spec.display_name = "Test"
        client = kernel.client.return_value
        client.execute.return_value = "request"
        client.get_iopub_msg.side_effect = queue.Empty
        client.get_stdin_msg.side_effect = queue.Empty
        client.get_shell_msg.side_effect = queue.Empty
        specs = MagicMock()
        specs.KernelSpecManager.return_value.get_all_specs.return_value = {
            "python3": {"spec": {"display_name": "Test", "language": "python"}}
        }
        modules = {"jupyter_client": MagicMock(), "jupyter_client.manager": manager,
                   "jupyter_client.kernelspec": specs}
        stdin = io.StringIO('invalid\n{"op":"execute","id":"a","code":"x"}\n{"op":"shutdown"}\n')
        out = io.StringIO()
        with patch.dict(sys.modules, modules), patch.object(sys, "stdin", stdin), \
                patch.object(sys, "argv", ["bridge.py", "Python3"]), contextlib.redirect_stdout(out):
            bridge = runpy.run_path(str(ASSETS / "jupyter/bridge.py"))
            client.execute.assert_called_once_with("x", store_history=True, allow_stdin=True)
            kernel.shutdown_kernel.assert_called_once_with(now=True)

            # Replay messages synchronously so their order is deterministic.
            handle = bridge["handle"]
            def message(kind, **content):
                return {"msg_type": kind, "parent_header": {"msg_id": "request"},
                        "content": content}

            def publish(kind, **content):
                bridge["on_iopub"](message(kind, **content))

            publish("execute_input", execution_count=7)
            bridge["on_stdin"](message("input_request", prompt="?"))
            handle({"op": "input_reply", "id": "stale", "value": "wrong"})
            handle({"op": "input_reply", "id": "a", "value": "right"})
            client.input.assert_called_once_with("right")
            for text in ("one", "two"):
                publish("stream", name="stdout", text=text)
            display = {"transient": {"display_id": "plot"}}
            publish("display_data", **display)
            publish("update_display_data", data={"text/plain": "changed"}, **display)
            publish("execute_result", execution_count=7)
            publish("clear_output")
            publish("update_display_data", **display)
            publish("error", ename="ValueError")
            publish("status", execution_state="idle")
            handle({"op": "forget", "ids": ["a"]})
            handle({"op": "execute", "id": "b"})
            handle({"op": "interrupt"})
            handle({"op": "restart"})
            kernel.interrupt_kernel.assert_called_once()
            kernel.restart_kernel.assert_called_once_with(now=False)
        events = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertEqual([e["index"] for e in events if e["ev"] == "update"], [1])
        self.assertEqual([(e["id"], e["status"], e["execution_count"])
                          for e in events if e["ev"] == "done"],
                         [("a", "error", 7), ("b", "error", None)])
        self.assertEqual(events[-1]["ev"], "ready")


if __name__ == "__main__":
    unittest.main()

# croft's Jupyter kernel bridge (#355).
#
# croft speaks JSON lines to this script on stdin/stdout; the script speaks
# the Jupyter wire protocol to one kernel through jupyter_client, which every
# ipykernel install already carries. Outputs are sent in nbformat v4 shape,
# so croft stores them in the notebook exactly as they arrive.
#
#   in:  {"op": "execute", "id": "<cell>", "code": "..."}
#        {"op": "input_reply", "id": "<cell>", "value": "..."}
#        {"op": "forget", "ids": ["<cell>", ...]}
#        {"op": "interrupt"} | {"op": "restart"} | {"op": "shutdown"}
#   out: {"ev": "ready", "kernel": "python3", "display": "Python 3 (ipykernel)"}
#        {"ev": "interpreter", "path": "/project/.venv/bin/python"}
#        {"ev": "needsipykernel"}
#        {"ev": "output", "id": "<cell>", "output": {...nbformat output...}}
#        {"ev": "clear", "id": "<cell>"}
#        {"ev": "update", "id": "<cell>", "index": 0, "output": {...}}
#        {"ev": "input", "id": "<cell>", "prompt": "...", "password": false}
#        {"ev": "done", "id": "<cell>", "execution_count": 3, "status": "ok"|"error"}
#        {"ev": "error", "message": "..."}
#        {"ev": "missing", "kernel": "<asked for>", "specs": [...]}
#        {"ev": "specs", "specs": [{"name", "display", "language"}, ...]}
#
# argv: kernel name (default "python3"), working directory. The name
# "--list" only reports the installed kernels. A notebook naming a kernel
# this machine does not have gets "missing" with the installed ones, so
# croft can ask which to use instead of failing (#1377).

import json
import os
import queue
import sys
import threading

out_lock = threading.Lock()


def emit(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()


name = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] else "python3"
cwd = sys.argv[2] if len(sys.argv) > 2 else None
# This Python is the notebook's, so the default kernel runs on it even when
# the installed `python3` kernelspec names another one. A spec that starts it
# through some other program is left alone.
own_python = "--own-python" in sys.argv[3:] and name.lower() == "python3"

try:
    from jupyter_client.manager import KernelManager

    if own_python:
        import ipykernel  # noqa: F401 - only whether this Python has it
except Exception as e:  # noqa: BLE001 - report any import failure
    if own_python and isinstance(e, ModuleNotFoundError) and e.name in ("ipykernel", "jupyter_client"):
        emit({"ev": "needsipykernel"})
    else:
        emit({"ev": "error", "message": f"Jupyter could not start on {sys.executable}: {e}"})
    sys.exit(1)


def installed_specs():
    try:
        from jupyter_client.kernelspec import KernelSpecManager

        found = KernelSpecManager().get_all_specs()
    except Exception:  # noqa: BLE001 - no list means no picker, not a crash
        return []
    out = []
    for spec_name, info in sorted(found.items()):
        spec = info.get("spec", {}) if isinstance(info, dict) else {}
        out.append(
            {
                "name": spec_name,
                "display": spec.get("display_name") or spec_name,
                "language": spec.get("language") or "",
            }
        )
    return out


if name == "--list":
    emit({"ev": "specs", "specs": installed_specs()})
    sys.exit(0)

specs = installed_specs()
# jupyter_client lowercases the requested name before lookup, so a
# notebook asking for "Python3" still launches the installed "python3".
if specs and name.lower() not in {s["name"].lower() for s in specs}:
    emit({"ev": "missing", "kernel": name, "specs": specs})
    sys.exit(1)

try:
    km = KernelManager(kernel_name=name)
    if own_python:
        # Pins this session only; the installed spec is not edited.
        argv = km.kernel_spec.argv
        own_python = "python" in os.path.basename(argv[0])
        if own_python:
            argv[0] = sys.executable
    km.start_kernel(cwd=cwd)
    kc = km.client()
    kc.start_channels()
    kc.wait_for_ready(timeout=60)
except Exception as e:  # noqa: BLE001
    emit({"ev": "error", "message": f"kernel {name!r} did not start: {e}"})
    sys.exit(1)


def ready():
    try:
        display = km.kernel_spec.display_name
    except Exception:  # noqa: BLE001
        display = name
    emit({"ev": "ready", "kernel": name, "display": display})
    if own_python:
        emit({"ev": "interpreter", "path": sys.executable})


# msg_id of an execute request -> [cell id, execution_count, status]. Only
# the kernel thread below touches it.
cells = {}
requests = queue.Queue()
# Updatable displays (#1475): cell id -> outputs it holds since its run began
# or was cleared, and display_id -> [(cell id, output index)] of each output
# a `display(..., display_id=...)` made, so an `update_display_data` from any
# cell can replace them in place. Consecutive `stream` events with the same
# `name` coalesce into one output entry on the croft side (#971), so
# `last_stream` tracks the trailing stream name per cell to keep `counts`
# aligned with croft's output list.
counts = {}
last_stream = {}
waiting_for_input = None
displays = {}


def forget_outputs(cell_ids):
    for cell_id in cell_ids:
        counts.pop(cell_id, None)
        last_stream.pop(cell_id, None)
    for display_id in list(displays):
        spots = [s for s in displays[display_id] if s[0] not in cell_ids]
        if spots:
            displays[display_id] = spots
        else:
            del displays[display_id]


def as_output(kind, c):
    if kind == "stream":
        return {"output_type": "stream", "name": c["name"], "text": c["text"]}
    if kind == "execute_result":
        return {
            "output_type": "execute_result",
            "execution_count": c.get("execution_count"),
            "data": c.get("data", {}),
            "metadata": c.get("metadata", {}),
        }
    if kind == "display_data":
        return {
            "output_type": "display_data",
            "data": c.get("data", {}),
            "metadata": c.get("metadata", {}),
        }
    if kind == "error":
        return {
            "output_type": "error",
            "ename": c.get("ename", ""),
            "evalue": c.get("evalue", ""),
            "traceback": c.get("traceback", []),
        }
    return None


def on_update(c):
    # Whichever cell sent it, it replaces the outputs that display made.
    display_id = c.get("transient", {}).get("display_id")
    out = {
        "output_type": "display_data",
        "data": c.get("data", {}),
        "metadata": c.get("metadata", {}),
    }
    for cell_id, index in displays.get(display_id, []):
        emit({"ev": "update", "id": cell_id, "index": index, "output": out})


def on_iopub(msg):
    global waiting_for_input
    kind = msg["msg_type"]
    c = msg["content"]
    if kind == "update_display_data":
        on_update(c)
        return
    parent = msg.get("parent_header", {}).get("msg_id")
    cell = cells.get(parent)
    if cell is None:
        return
    if kind == "execute_input":
        cell[1] = c.get("execution_count")
    elif kind == "clear_output":
        forget_outputs({cell[0]})
        emit({"ev": "clear", "id": cell[0]})
    elif kind == "status" and c.get("execution_state") == "idle":
        cells.pop(parent, None)
        if cell[0] == waiting_for_input:
            waiting_for_input = None
        emit({"ev": "done", "id": cell[0], "execution_count": cell[1], "status": cell[2]})
    else:
        out = as_output(kind, c)
        if out is not None:
            if kind == "error":
                cell[2] = "error"
            if kind == "stream":
                stream_name = c.get("name", "stdout")
                if last_stream.get(cell[0]) != stream_name:
                    counts[cell[0]] = counts.get(cell[0], 0) + 1
                    last_stream[cell[0]] = stream_name
            else:
                last_stream.pop(cell[0], None)
                index = counts.get(cell[0], 0)
                counts[cell[0]] = index + 1
                display_id = c.get("transient", {}).get("display_id")
                if display_id and kind in ("display_data", "execute_result"):
                    displays.setdefault(display_id, []).append((cell[0], index))
            emit({"ev": "output", "id": cell[0], "output": out})


def on_stdin(msg):
    global waiting_for_input
    if msg.get("msg_type") != "input_request":
        return
    parent = msg.get("parent_header", {}).get("msg_id")
    cell = cells.get(parent)
    if cell is None:
        return
    waiting_for_input = cell[0]
    c = msg.get("content", {})
    emit(
        {
            "ev": "input",
            "id": waiting_for_input,
            "prompt": c.get("prompt", ""),
            "password": bool(c.get("password", False)),
        }
    )


def settle_lost_cells():
    global waiting_for_input
    waiting_for_input = None
    # The old kernel never answers what it was running or had queued, so no
    # idle status will settle those cells: settle them here, as failed, or
    # they show In [*] for good.
    lost = list(cells.values())
    cells.clear()
    last_stream.clear()
    for cell in lost:
        emit({"ev": "done", "id": cell[0], "execution_count": cell[1], "status": "error"})


def handle(req):
    global waiting_for_input
    op = req.get("op")
    try:
        if op == "execute":
            msg_id = kc.execute(req.get("code", ""), store_history=True, allow_stdin=True)
            cells[msg_id] = [req.get("id", ""), None, "ok"]
        elif op == "input_reply":
            # A reply queued before an interrupt cannot answer a later cell.
            if waiting_for_input is not None and req.get("id") == waiting_for_input:
                kc.input(req.get("value", ""))
                waiting_for_input = None
        elif op == "forget":
            # croft dropped these runs' outputs (the cell ran again), so an
            # update has nothing of theirs left to replace.
            forget_outputs(set(req.get("ids", [])))
        elif op == "interrupt":
            waiting_for_input = None
            km.interrupt_kernel()
        elif op == "restart":
            try:
                km.restart_kernel(now=False)
                kc.wait_for_ready(timeout=60)
            finally:
                settle_lost_cells()
            ready()
    except Exception as e:  # noqa: BLE001 - keep serving after a failed op
        emit({"ev": "error", "message": f"{op}: {e}"})


def kernel_loop():
    # The one thread that talks to the kernel (#1477). zmq sockets are not
    # thread-safe, and `wait_for_ready` during a restart reads the shell and
    # iopub channels itself: with a second thread polling them, it lost the
    # reply or corrupted the frames, and the notebook hung at In [*].
    while True:
        try:
            req = requests.get_nowait()
        except queue.Empty:
            req = None
        if req is not None:
            if req.get("op") == "shutdown":
                return
            handle(req)
        # Only wait on iopub when nothing is queued: a Run All of many cells
        # behind a silent cell would otherwise pay the timeout per request,
        # holding back the rest and any Interrupt or Restart behind them.
        try:
            wait = 0 if not requests.empty() else 0.05
            on_iopub(kc.get_iopub_msg(timeout=wait))
        except queue.Empty:
            pass
        except Exception:  # noqa: BLE001 - channel closed on shutdown
            return
        # Poll stdin for `input_request` (`input()`, `getpass()`, `pdb`, #972).
        try:
            on_stdin(kc.get_stdin_msg(timeout=0))
        except queue.Empty:
            pass
        except Exception:  # noqa: BLE001
            return
        # Execute replies are not needed (iopub carries everything), but
        # they must be read or they pile up for the kernel's lifetime.
        try:
            kc.get_shell_msg(timeout=0)
        except queue.Empty:
            pass
        except Exception:  # noqa: BLE001
            return


worker = threading.Thread(target=kernel_loop, daemon=True)
worker.start()
ready()

for line in sys.stdin:
    try:
        req = json.loads(line)
    except ValueError:
        continue
    requests.put(req)
    if req.get("op") == "shutdown":
        break
else:
    requests.put({"op": "shutdown"})

worker.join(timeout=70)
try:
    kc.stop_channels()
    km.shutdown_kernel(now=True)
except Exception:  # noqa: BLE001
    pass

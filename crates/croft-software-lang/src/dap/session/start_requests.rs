//! The requests that start and end a session: `initialize`, each adapter family's
//! `launch` (debugpy, lldb-dap, delve and vscode-js-debug), `configurationDone` and
//! `disconnect`, and the adapter families themselves.

use super::*;

/// Build the `initialize` request body (sans `seq`, which the transport stamps).
///
/// `child_sessions` says whether the session can open a child session, and
/// so whether `supportsStartDebuggingRequest` is advertised. vscode-js-debug
/// only issues the `startDebugging` reverse request (the one that spawns the
/// child session that actually binds breakpoints) to a client that claims
/// support, and a js-debug session can open that child. debugpy also sends
/// it when offered, once per subprocess of the debuggee, and falls back to
/// its own `debugpyAttach` event when not; croft has no child path for
/// debugpy (or any other adapter), so those sessions must not claim one.
///
/// `terminal` is enabled only for a locally launched program that asked
/// for a terminal. In particular, never let an attach server start a process.
pub fn initialize_request(child_sessions: bool, terminal: bool) -> Value {
    json!({
        "type": "request",
        "command": "initialize",
        "arguments": {
            "adapterID": "debugpy",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "pathFormat": "path",
            "supportsRunInTerminalRequest": terminal,
            "supportsStartDebuggingRequest": child_sessions
        }
    })
}

/// The debug adapter family for a given source language. Selected from the
/// file extension by [`crate::dap::registry::adapter_for_extension`] (a
/// data-driven lookup over the `[[debug_adapters]]` manifests); drives which
/// adapter is spawned and the `launch` shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    /// debugpy (the adapter on croft's CPython 3.14+ venv), launches the `.py`
    /// source directly under the project's own interpreter.
    Debugpy,
    /// lldb-dap, launches a compiled binary (Rust / C / C++).
    LldbDap,
    /// vscode-js-debug (`dapDebugServer.js` over TCP), launches a `.js`/`.ts`
    /// program under Node. Multi-session: a parent bootstraps and a child binds
    /// breakpoints (see [`start_debugging_request`]).
    JsDebug,
    /// delve (`dlv dap` over TCP), launches a Go package or test (#264).
    /// Single-session: breakpoints bind in the one connection, like debugpy.
    Delve,
    /// netcoredbg (`netcoredbg --interpreter=vscode` over stdio), launches or
    /// attaches to a .NET / C# assembly (#2021).
    Netcoredbg,
}

/// The zero-config delve `launch` for the Go file at `file` (#264): the file's
/// package directory is the program, which delve builds itself. A `_test.go`
/// file runs in delve's `test` mode (the package's tests); anything else in
/// `debug` mode (the package's `main`).
pub fn delve_zero_config_request(file: &Path) -> Value {
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let is_test = file
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with("_test.go"));
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "mode": if is_test { "test" } else { "debug" },
            "program": dir.to_string_lossy(),
            "cwd": dir.to_string_lossy(),
            "stopOnEntry": false,
        }
    })
}

/// A delve `launch` request with `outputMode: "remote"` unless it names a
/// mode: delve then forwards the program's stdout and stderr as DAP `output`
/// events for the Debug Console, as vscode-go does. In delve's default
/// `local` mode they go to delve's own stdout and stderr, which croft
/// discards, so nothing the program printed was shown (#1205). An `attach`
/// is left alone: the process's output is not delve's to forward.
pub fn with_remote_output(mut request: Value) -> Value {
    if request["command"] == "launch"
        && let Some(args) = request.get_mut("arguments").and_then(Value::as_object_mut)
    {
        args.entry("outputMode").or_insert_with(|| json!("remote"));
    }
    request
}

/// delve's `test` mode for the package in `dir`, with `args` for the test
/// binary: `-test.run` scopes it to one test (#264).
pub fn delve_test_request(dir: &Path, args: &[String]) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "mode": "test",
            "program": dir.to_string_lossy(),
            "cwd": dir.to_string_lossy(),
            "args": args,
            "stopOnEntry": false,
        }
    })
}

/// Build the lldb-dap `launch` request for a compiled `program` binary. Unlike
/// debugpy there is no interpreter; lldb-dap loads the binary and its DWARF.
pub fn lldb_launch_request(program: &Path, stop_on_entry: bool) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "program": program.to_string_lossy(),
            "stopOnEntry": stop_on_entry,
        }
    })
}

/// Quote a filesystem path for an LLDB CLI command (`command script import`,
/// `command source`) so spaces or quotes in a toolchain path never split args (#998).
fn quote_lldb_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Build the LLDB `initCommands` that load rustc's bundled pretty-printers
/// from `sysroot` (`String`, `Vec`, `HashMap`, slices, etc., #998), as
/// rustc's own `rust-lldb` does: import `lldb_lookup.py`, then source
/// `lldb_commands` when the toolchain ships that file separately. Empty when
/// there is no `lldb_lookup.py`, since the commands only name its functions.
pub fn rust_lldb_init_commands_for_sysroot(sysroot: &Path) -> Vec<String> {
    let etc = sysroot.join("lib").join("rustlib").join("etc");
    let lookup = etc.join("lldb_lookup.py");
    if !lookup.is_file() {
        return Vec::new();
    }
    let mut cmds = vec![format!(
        "command script import {}",
        quote_lldb_path(&lookup)
    )];
    let commands = etc.join("lldb_commands");
    if commands.is_file() {
        cmds.push(format!(
            "command source -s 0 {}",
            quote_lldb_path(&commands)
        ));
    }
    cmds
}

/// How long asking `rustc` for its sysroot may take: rustup can first have
/// to install the toolchain a `rust-toolchain.toml` names. Past it the
/// launch goes ahead without the formatters.
const RUST_SYSROOT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Resolve the active `rustc` sysroot (honoring `rust-toolchain.toml` in `cwd`
/// when `cwd` exists on disk) and return its LLDB formatter `initCommands` (#998).
/// It waits on `rustc`, so it runs on a job, never in a UI turn.
pub fn rust_lldb_init_commands(cwd: Option<&Path>) -> Vec<String> {
    let mut cmd = crate::proc::command("rustc");
    cmd.args(["--print", "sysroot"]);
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let ran = crate::proc::Bounded {
        stdout: crate::proc::Keep::All { cap: 64 * 1024 },
        stderr: crate::proc::Keep::Nothing,
        apart: crate::proc::Apart::Session,
        limit: RUST_SYSROOT_LIMIT,
        retry_busy: true,
    }
    .run(&mut cmd);
    let Ok(ran) = ran else {
        return Vec::new();
    };
    if !ran.status.success() {
        return Vec::new();
    }
    let sysroot = ran.stdout.text().trim().to_string();
    if sysroot.is_empty() {
        return Vec::new();
    }
    rust_lldb_init_commands_for_sysroot(Path::new(&sysroot))
}

/// Whether an lldb-dap target is a Rust debuggee: a `.rs` source file, a
/// binary living under a directory containing `Cargo.toml`, or a launch `cwd`
/// containing `Cargo.toml` (#998).
pub fn is_rust_lldb_target(path: Option<&Path>, cwd: Option<&Path>) -> bool {
    if let Some(p) = path {
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("rs")) {
            return true;
        }
        let mut dir = p.parent();
        while let Some(d) = dir {
            if d.join("Cargo.toml").is_file() {
                return true;
            }
            dir = d.parent();
        }
    }
    cwd.is_some_and(|d| d.join("Cargo.toml").is_file())
}

/// Prepend `prepend` LLDB `initCommands` onto an lldb-dap `launch`/`attach`
/// request without clobbering user-supplied `initCommands` (#998). Any entry
/// whose formatter script/file is already named in the user's commands is
/// skipped so explicit user overrides win.
pub fn with_lldb_init_commands(mut request: Value, prepend: &[String]) -> Value {
    if prepend.is_empty() {
        return request;
    }
    let Some(args) = request.get_mut("arguments").and_then(Value::as_object_mut) else {
        return request;
    };
    let existing: Vec<String> = args
        .get("initCommands")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut merged: Vec<String> = Vec::with_capacity(prepend.len() + existing.len());
    for cmd in prepend {
        let already_covered = existing.iter().any(|e| {
            e == cmd
                || (cmd.contains("lldb_lookup.py") && e.contains("lldb_lookup.py"))
                || (cmd.contains("lldb_commands") && e.contains("lldb_commands"))
        });
        if !already_covered {
            merged.push(cmd.clone());
        }
    }
    merged.extend(existing);
    args.insert("initCommands".into(), json!(merged));
    request
}

/// Build the lldb-dap `launch` request for a cargo TEST binary: like
/// [`lldb_launch_request`] plus the debuggee argv — libtest's substring
/// filter, so only the picked test runs under the debugger.
pub fn lldb_test_launch_request(program: &Path, args: &[String]) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "program": program.to_string_lossy(),
            "args": args,
            "stopOnEntry": false,
        }
    })
}

/// Build the debugpy `launch` request that debugs one pytest test: launch the
/// `pytest` MODULE under the project's own interpreter (`python`, where pytest
/// is importable — the adapter injects debugpy into the debuggee, so the
/// project venv needs no debugpy) with `-k name` narrowing the run.
pub fn pytest_debug_launch_request(python: &Path, cwd: &Path, name: &str) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "request": "launch",
            "module": "pytest",
            "args": ["-v", "-k", name],
            "python": [python.to_string_lossy()],
            "cwd": cwd.to_string_lossy(),
            "console": "internalConsole",
            "stopOnEntry": false,
            // Only the user's code, as VS Code and debugpy default (#1519):
            // a step over a library call does not walk into the library.
            "justMyCode": true,
            // Croft does not attach a debug session to Python workers.
            // Let them run without waiting for an attach (#1390).
            "subProcess": false
        }
    })
}

/// Start the active Python file in its workspace folder. Omitting `cwd`
/// would let debugpy start in the script's own directory (#1407).
pub fn launch_request(
    program: &Path,
    interpreter: &Path,
    cwd: &Path,
    stop_on_entry: bool,
) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "request": "launch",
            "program": program.to_string_lossy(),
            "python": [interpreter.to_string_lossy()],
            "cwd": cwd.to_string_lossy(),
            "console": "internalConsole",
            "stopOnEntry": stop_on_entry,
            // See `pytest_debug_launch_request` (#1519, #1390).
            "justMyCode": true,
            "subProcess": false
        }
    })
}

/// Build the vscode-js-debug `launch` request for a Node program. The `pwa-node`
/// type is the canonical Node launcher (Zed normalises `node`/`node-terminal`
/// onto it too); `sourceMaps` lets TypeScript resolve to its `.ts` source. This
/// is sent on BOTH the parent connection and, with the adapter-provided child
/// configuration, the child connection that actually runs the program.
pub fn js_launch_request(program: &Path, cwd: &Path, stop_on_entry: bool) -> Value {
    json!({
        "type": "request",
        "command": "launch",
        "arguments": {
            "type": "pwa-node",
            "request": "launch",
            "program": program.to_string_lossy(),
            "cwd": cwd.to_string_lossy(),
            // js-debug resolves its `${workspaceFolder}` defaults (rootPath,
            // resolveSourceMapLocations) against this, as VS Code sends it
            // (#1414); `cwd` is the file's workspace root here.
            "__workspaceFolder": cwd.to_string_lossy(),
            "console": "internalConsole",
            "sourceMaps": true,
            "stopOnEntry": stop_on_entry
        }
    })
}

/// Build a `configurationDone` request body.
pub fn configuration_done_request() -> Value {
    json!({ "type": "request", "command": "configurationDone", "arguments": {} })
}

/// Whether a start request attaches to a running process rather than
/// launching one.
pub(super) fn is_attach(request: &Value) -> bool {
    request["command"] == "attach"
}

/// Whether a start request launches without debugging (`noDebug: true`, #1404).
pub(super) fn is_no_debug(request: &Value) -> bool {
    request["command"] == "launch"
        && request["arguments"].get("noDebug").and_then(Value::as_bool) == Some(true)
}

/// `disconnect`, ending the debuggee only when the session launched it.
pub(super) fn disconnect_request(attached: bool) -> Value {
    json!({
        "type": "request",
        "command": "disconnect",
        "arguments": { "terminateDebuggee": !attached }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_lldb_init_commands_loads_formatters_and_merges_with_user_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let sysroot = tmp.path().join("rust sysroot");
        let etc = sysroot.join("lib/rustlib/etc");
        std::fs::create_dir_all(&etc).unwrap();
        // Missing files -> empty; `lldb_commands` alone only names the
        // lookup's functions, so it is not loaded without them.
        assert!(rust_lldb_init_commands_for_sysroot(&sysroot).is_empty());
        std::fs::write(etc.join("lldb_commands"), "# cmds\n").unwrap();
        assert!(rust_lldb_init_commands_for_sysroot(&sysroot).is_empty());
        std::fs::remove_file(etc.join("lldb_commands")).unwrap();

        // A toolchain that ships only `lldb_lookup.py` still has it imported.
        std::fs::write(etc.join("lldb_lookup.py"), "# lookup\n").unwrap();
        let lookup_only = rust_lldb_init_commands_for_sysroot(&sysroot);
        assert_eq!(lookup_only.len(), 1, "{lookup_only:?}");
        assert!(lookup_only[0].starts_with("command script import \""));
        assert!(lookup_only[0].contains("lldb_lookup.py\""));

        std::fs::write(etc.join("lldb_commands"), "# cmds\n").unwrap();
        let cmds = rust_lldb_init_commands_for_sysroot(&sysroot);
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].starts_with("command script import \""));
        assert!(cmds[0].contains("rust sysroot"));
        assert!(cmds[0].contains("lldb_lookup.py\""));
        assert!(cmds[1].starts_with("command source -s 0 \""));
        assert!(cmds[1].contains("lldb_commands\""));

        // Preserves user initCommands after Rust formatters.
        let mut req = lldb_launch_request(Path::new("/tmp/app"), false);
        req["arguments"]["initCommands"] =
            json!(["settings set target.x86-disassembly-flavor intel"]);
        let merged = with_lldb_init_commands(req, &cmds);
        let init = merged["arguments"]["initCommands"].as_array().unwrap();
        assert_eq!(init.len(), 3);
        assert_eq!(init[0], cmds[0]);
        assert_eq!(init[1], cmds[1]);
        assert_eq!(init[2], "settings set target.x86-disassembly-flavor intel");

        // Does not duplicate when user already loads custom lldb_lookup.py.
        let mut custom = lldb_launch_request(Path::new("/tmp/app"), false);
        custom["arguments"]["initCommands"] =
            json!(["command script import /custom/lldb_lookup.py"]);
        let merged_custom = with_lldb_init_commands(custom, &cmds);
        let init_custom = merged_custom["arguments"]["initCommands"]
            .as_array()
            .unwrap();
        assert_eq!(init_custom.len(), 2);
        assert_eq!(init_custom[0], cmds[1]);
        assert_eq!(
            init_custom[1],
            "command script import /custom/lldb_lookup.py"
        );
    }

    /// The sysroot comes from the `rustc` that runs in the launch's folder,
    /// started through `proc` (so a test can stand one in), and a `rustc`
    /// that fails or names no sysroot loads nothing.
    #[test]
    fn rust_lldb_init_commands_asks_the_folders_rustc_for_its_sysroot() {
        let tmp = tempfile::tempdir().unwrap();
        let sysroot = tmp.path().join("toolchain");
        let etc = sysroot.join("lib/rustlib/etc");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(etc.join("lldb_lookup.py"), "# lookup\n").unwrap();
        std::fs::write(etc.join("lldb_commands"), "# cmds\n").unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        // The stand-in answers only in the project folder, as rustup picks
        // a toolchain by the folder it runs in.
        crate::proc::stand_in_script(
            tmp.path(),
            "rustc",
            &format!(
                "[ \"$1 $2\" = \"--print sysroot\" ] || exit 1\n\
                 [ \"$(pwd -P)\" = \"{}\" ] || exit 1\n\
                 echo '{}'\n",
                project.canonicalize().unwrap().display(),
                sysroot.display()
            ),
        );
        assert_eq!(
            rust_lldb_init_commands(Some(&project)),
            rust_lldb_init_commands_for_sysroot(&sysroot)
        );
        assert_eq!(rust_lldb_init_commands(Some(&project)).len(), 2);
        assert!(
            rust_lldb_init_commands(Some(tmp.path())).is_empty(),
            "a failing rustc loads nothing"
        );
    }

    #[test]
    fn is_rust_lldb_target_recognizes_rs_files_and_cargo_projects_only() {
        let tmp = tempfile::tempdir().unwrap();
        let crate_dir = tmp.path().join("crate");
        let bin = crate_dir.join("target/debug/app");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(crate_dir.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();

        assert!(is_rust_lldb_target(Some(Path::new("/tmp/main.rs")), None));
        assert!(is_rust_lldb_target(Some(&bin), None));
        assert!(is_rust_lldb_target(None, Some(&crate_dir)));
        assert!(!is_rust_lldb_target(
            Some(Path::new("/tmp/main.c")),
            Some(tmp.path())
        ));
    }
}

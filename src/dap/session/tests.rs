//! The debug session's own tests, moved out of session.rs (#2062).

use super::*;

/// #264: an adapter that refuses `launch` (delve rejecting a Go too old
/// for it, with its real payload) ends the session with the reason, on
/// the console and in `launch_error`, instead of leaving it Initializing.
#[cfg(unix)]
#[test]
fn a_refused_launch_ends_the_session_with_the_adapters_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = tmp.path().join("adapter.py");
    std::fs::write(
        &adapter,
        r#"import sys, json
def read():
    n = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line.strip() == b"":
            break
        if line.lower().startswith(b"content-length:"):
            n = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(n))
def send(m):
    b = json.dumps(m).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    sys.stdout.buffer.flush()
seq = 0
while True:
    req = read()
    seq += 1
    if req["command"] == "initialize":
        send({"seq": seq, "type": "response", "request_seq": req["seq"], "success": True, "command": "initialize", "body": {}})
    elif req["command"] == "launch":
        send({"seq": seq, "type": "response", "request_seq": req["seq"], "success": False, "command": "launch",
              "message": "Failed to launch /w",
              "body": {"error": {"id": 3000, "showUser": True,
                                 "format": "Failed to launch /w: Go version go1.24.7 is too old for this version of Delve (minimum supported version 1.25, suppress this error with --check-go-version=false)"}}})
    else:
        send({"seq": seq, "type": "response", "request_seq": req["seq"], "success": True, "command": req["command"]})
"#,
    )
    .unwrap();
    let launch =
        json!({"type": "request", "command": "launch", "arguments": {"request": "launch"}});
    let mut session = DapSession::launch_with(
        "python3",
        &[adapter.to_string_lossy().into_owned()],
        tmp.path(),
        launch,
        BTreeMap::new(),
    )
    .unwrap();
    let mut events = Vec::new();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the adapter's launch response",
        || {
            events.extend(session.poll());
            session.phase == SessionPhase::Terminated
        },
    );
    let reason = session.launch_error.clone().expect("the reason is kept");
    assert!(reason.contains("go1.24.7 is too old"), "{reason}");
    assert!(events.iter().any(|e| matches!(e, DapEvent::Terminated)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DapEvent::Output { category, text }
            if category == "stderr" && text.contains("minimum supported version 1.25"))),
        "{events:?}"
    );
    // Some lldb-dap builds still announce "initialized" after failing
    // to attach to the terminal launcher. This must stay a failed launch.
    events.clear();
    session.handle_message(
        json!({"type":"event", "event":"initialized"}),
        false,
        &mut events,
    );
    assert!(events.is_empty());
    assert_eq!(session.phase, SessionPhase::Terminated);
    // The short `message` is the fallback when there is no `format`.
    let bare = json!({"type": "response", "command": "attach", "success": false, "message": "no such process"});
    assert_eq!(launch_failure_reason(&bare), "no such process");
}

/// Builds Python, pytest, LLDB, Rust test, JS launch requests and
/// attach-aware disconnect payloads (#1414, #1519).
#[test]
fn start_requests_build_adapter_launch_test_and_disconnect_payloads() {
    let py = launch_request(Path::new("/w/app.py"), Path::new("/v/bin/python"), false);
    assert_eq!(py["command"], "launch");
    assert_eq!(py["arguments"]["program"], "/w/app.py");
    assert_eq!(py["arguments"]["python"][0], "/v/bin/python");
    assert_eq!(py["arguments"]["request"], "launch");
    assert_eq!(py["arguments"]["justMyCode"], true, "F5 on the active file");
    assert_eq!(py["arguments"]["subProcess"], false);

    let pytest = pytest_debug_launch_request(
        Path::new("/proj/.venv/bin/python"),
        Path::new("/proj"),
        "test_addition",
    );
    assert_eq!(pytest["command"], "launch");
    assert_eq!(pytest["arguments"]["module"], "pytest");
    assert!(pytest["arguments"].get("program").is_none());
    assert_eq!(
        pytest["arguments"]["args"],
        json!(["-v", "-k", "test_addition"])
    );
    assert_eq!(pytest["arguments"]["python"][0], "/proj/.venv/bin/python");
    assert_eq!(pytest["arguments"]["cwd"], "/proj");
    assert_eq!(pytest["arguments"]["justMyCode"], true, "Debug Test");
    assert_eq!(pytest["arguments"]["subProcess"], false);

    let lldb = lldb_launch_request(Path::new("/build/app"), false);
    assert_eq!(lldb["command"], "launch");
    assert_eq!(lldb["arguments"]["program"], "/build/app");
    assert!(lldb["arguments"].get("python").is_none());

    let lldb_test = lldb_test_launch_request(
        Path::new("/proj/target/debug/deps/croft-abc123"),
        &[String::from("my_case"), String::from("--nocapture")],
    );
    assert_eq!(lldb_test["command"], "launch");
    assert_eq!(
        lldb_test["arguments"]["program"],
        "/proj/target/debug/deps/croft-abc123"
    );
    assert_eq!(
        lldb_test["arguments"]["args"],
        json!(["my_case", "--nocapture"])
    );

    let js = js_launch_request(Path::new("/proj/app.ts"), Path::new("/proj"), false);
    assert_eq!(js["command"], "launch");
    assert_eq!(js["arguments"]["type"], "pwa-node");
    assert_eq!(js["arguments"]["request"], "launch");
    assert_eq!(js["arguments"]["program"], "/proj/app.ts");
    assert_eq!(js["arguments"]["cwd"], "/proj");
    assert_eq!(js["arguments"]["__workspaceFolder"], "/proj");
    assert_eq!(js["arguments"]["sourceMaps"], true);
    assert_eq!(js["arguments"]["console"], "internalConsole");

    let attach = json!({"type": "request", "command": "attach", "arguments": {"processId": 7}});
    let launch = json!({"type": "request", "command": "launch", "arguments": {}});
    assert!(is_attach(&attach));
    assert!(!is_attach(&launch));
    assert_eq!(
        disconnect_request(is_attach(&attach))["arguments"]["terminateDebuggee"],
        false
    );
    assert_eq!(
        disconnect_request(is_attach(&launch))["arguments"]["terminateDebuggee"],
        true
    );
}

/// Builds Delve zero-config/test requests (#264), applies `outputMode: "remote"`
/// unless overridden or attaching (#1205), and routes Delve build output into a
/// temp dir only when Delve compiles the binary (#1206).
#[test]
fn delve_start_request_output_mode_and_build_dir_flags() {
    let main = delve_zero_config_request(Path::new("/w/cmd/app/main.go"));
    assert_eq!(main["arguments"]["mode"], "debug");
    assert_eq!(main["arguments"]["program"], "/w/cmd/app");
    let test = delve_zero_config_request(Path::new("/w/pkg/util_test.go"));
    assert_eq!(test["arguments"]["mode"], "test");
    assert_eq!(test["arguments"]["program"], "/w/pkg");

    let zero_out = with_remote_output(delve_zero_config_request(Path::new("/w/main.go")));
    assert_eq!(zero_out["arguments"]["outputMode"], "remote");
    let test_out = with_remote_output(delve_test_request(Path::new("/w"), &[]));
    assert_eq!(test_out["arguments"]["outputMode"], "remote");

    let explicit_local = json!({"command": "launch", "arguments": {"outputMode": "local"}});
    assert_eq!(
        with_remote_output(explicit_local)["arguments"]["outputMode"],
        "local"
    );
    let attach = json!({"command": "attach", "arguments": {"processId": 7}});
    assert!(
        with_remote_output(attach)["arguments"]
            .get("outputMode")
            .is_none()
    );

    let dir = Path::new("/tmp/croft-dlv-x");
    for request in [
        delve_zero_config_request(Path::new("/w/main.go")),
        delve_zero_config_request(Path::new("/w/main_test.go")),
        json!({"command": "launch", "arguments": {"program": "/w"}}),
    ] {
        assert!(delve_builds(&request), "{request}");
        let out = with_build_output(request, dir);
        let bin = out["arguments"]["output"].as_str().unwrap();
        assert!(bin.starts_with("/tmp/croft-dlv-x/__debug_bin"), "{bin}");
    }

    for request in [
        json!({"command": "launch", "arguments": {"mode": "debug", "output": "./bin/app"}}),
        json!({"command": "launch", "arguments": {"mode": "exec", "program": "/w/app"}}),
        json!({"command": "launch", "arguments": {"mode": "core", "program": "/w/app"}}),
        json!({"command": "attach", "arguments": {"processId": 7}}),
    ] {
        assert!(!delve_builds(&request), "{request}");
    }
}

/// The build folder is private and goes away with the session, the
/// binary in it included; two sessions never share one.
#[test]
fn the_build_folder_is_removed_with_the_session() {
    let a = DebugBuildDir::create().unwrap();
    let b = DebugBuildDir::create().unwrap();
    assert_ne!(a.path(), b.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(a.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    let bin = a.path().join("__debug_bin");
    std::fs::write(&bin, "x").unwrap();
    let path = a.path().to_path_buf();
    drop(a);
    assert!(!path.exists());
    assert!(b.path().is_dir());
}

/// Classifies raw DAP events (ignoring responses and unknown events) and
/// filters `telemetry` output while keeping user-visible categories.
#[test]
fn classify_event_and_output_visibility() {
    for (msg, expected) in [
        (
            json!({"type": "event", "event": "stopped", "body": { "threadId": 1, "reason": "breakpoint" }}),
            Some(DapEvent::Stopped {
                thread_id: 1,
                reason: String::from("breakpoint"),
            }),
        ),
        (
            json!({"type": "event", "event": "initialized"}),
            Some(DapEvent::Initialized),
        ),
        (
            json!({"type": "event", "event": "terminated"}),
            Some(DapEvent::Terminated),
        ),
        (
            json!({"type": "event", "event": "exited"}),
            Some(DapEvent::Terminated),
        ),
        (
            json!({"type": "event", "event": "output", "body": { "category": "stdout", "output": "hello\n" }}),
            Some(DapEvent::Output {
                category: String::from("stdout"),
                text: String::from("hello\n"),
            }),
        ),
        (json!({"type": "response", "command": "initialize"}), None),
        (json!({"type": "event", "event": "module"}), None),
    ] {
        assert_eq!(classify_event(&msg), expected, "{msg}");
    }

    for (cat, visible) in [
        ("telemetry", false),
        ("stdout", true),
        ("stderr", true),
        ("console", true),
    ] {
        assert_eq!(output_is_user_visible(cat), visible, "{cat}");
    }
}

/// Exercises `initialize` capability advertisement, `startDebugging` reverse
/// request parsing, JS child request kind precedence, and reverse-request
/// responses (#1417).
#[test]
fn start_debugging_and_reverse_request_protocol() {
    assert_eq!(
        initialize_request(true, false)["arguments"]["supportsStartDebuggingRequest"],
        true
    );
    assert_eq!(
        initialize_request(false, true)["arguments"]["supportsStartDebuggingRequest"],
        false
    );

    let launch_rev = json!({
        "type": "request", "seq": 8, "command": "startDebugging",
        "arguments": {
            "request": "launch",
            "configuration": {
                "type": "pwa-node",
                "name": "target.js [60277]",
                "__pendingTargetId": "dd35f91abc4e878814ccfee3"
            }
        }
    });
    let parsed = start_debugging_request(&launch_rev).expect("must recognise startDebugging");
    assert_eq!(parsed.request_seq, 8);
    assert_eq!(parsed.request.as_deref(), Some("launch"));
    assert_eq!(
        parsed.config["__pendingTargetId"],
        "dd35f91abc4e878814ccfee3"
    );
    assert_eq!(parsed.config["type"], "pwa-node");

    let attach_rev = json!({
        "type": "request", "seq": 9, "command": "startDebugging",
        "arguments": {
            "request": "attach",
            "configuration": { "type": "pwa-node", "__pendingTargetId": "t" }
        }
    });
    assert_eq!(
        start_debugging_request(&attach_rev)
            .unwrap()
            .request
            .as_deref(),
        Some("attach")
    );

    let bare_rev = json!({
        "type": "request", "seq": 10, "command": "startDebugging",
        "arguments": { "configuration": { "type": "pwa-node" } }
    });
    assert_eq!(start_debugging_request(&bare_rev).unwrap().request, None);

    assert!(start_debugging_request(&json!({"type": "event", "event": "stopped"})).is_none());
    assert!(
        start_debugging_request(&json!({"type": "request", "seq": 1, "command": "runInTerminal"}))
            .is_none()
    );

    let bare_cfg = json!({ "type": "pwa-node", "__pendingTargetId": "x" });
    let attach_cfg = json!({ "type": "pwa-node", "request": "attach", "__pendingTargetId": "x" });
    assert_eq!(
        js_child_launch_request(&bare_cfg, None)["command"],
        "launch"
    );
    let attach_req = js_child_launch_request(&attach_cfg, None);
    assert_eq!(attach_req["command"], "attach");
    assert_eq!(attach_req["arguments"]["__pendingTargetId"], "x");
    assert_eq!(
        js_child_launch_request(&bare_cfg, Some("attach"))["command"],
        "attach"
    );
    assert_eq!(
        js_child_launch_request(&attach_cfg, Some("launch"))["command"],
        "attach"
    );

    let declined = reverse_request_response(42, "runInTerminal", false);
    assert_eq!(declined["type"], "response");
    assert_eq!(declined["request_seq"], 42);
    assert_eq!(declined["command"], "runInTerminal");
    assert_eq!(declined["success"], false);
    assert_eq!(declined["message"], "unsupported by croft");

    let ok = reverse_request_response(1, "startDebugging", true);
    assert_eq!(ok["success"], true);
    assert!(ok["message"].is_null());
}

/// DAP counts columns and replacement spans in UTF-16 units. Adapters use
/// either zero-based or one-based `start` independently of where the
/// replacement range ends, and omitted `start` replaces `length` units before
/// the caret.
#[test]
fn repl_completions_preserve_suffixes_utf16_and_adapter_insert_text() {
    let req = completions_request("a\n🙂.it + 1", 6, 17);
    assert_eq!(
        req["arguments"],
        json!({"frameId":17,"text":"a\n🙂.it + 1","line":2,"column":6})
    );
    for (zero_based, start) in [(true, 3), (false, 4)] {
        let items = parse_completions(
            &json!({"success":true,"body":{"targets":[
                {"label":"items(…)","text":"items()","start":start,"length":2,"selectionStart":6},
                {"label":""},{"type":"field"}
            ]}}),
            zero_based,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].apply("a\n🙂.it + 1", 6),
            Some(("a\n🙂.items() + 1".into(), 10))
        );
    }
    // Mid-identifier completion extending past the caret preserves surrounding text.
    for (zero_based, start) in [(true, 4), (false, 5)] {
        let items = parse_completions(
            &json!({"success":true,"body":{"targets":[
                {"label":"items","text":"items","start":start,"length":5}
            ]}}),
            zero_based,
        );
        assert_eq!(
            items[0].apply("sum(items)", 6),
            Some(("sum(items)".into(), 9))
        );
    }
    // Omitted start with non-zero length (e.g. lldb-dap) replaces the prefix before the caret.
    let prefix = parse_completions(
        &json!({"success":true,"body":{"targets":[{"label":"items","length":2}]}}),
        false,
    );
    assert_eq!(
        prefix[0].apply("sum(it)", 6),
        Some(("sum(items)".into(), 9))
    );
    let suffix = parse_completions(
        &json!({"success":true,"body":{"targets":[{"label":"ems","text":""}]}}),
        false,
    );
    assert_eq!(suffix[0].apply("it+1", 2), Some(("items+1".into(), 5)));
    let bad = parse_completions(
        &json!({"success":true,"body":{"targets":[{"label":"bad","start":2,"length":1}]}}),
        false,
    );
    assert_eq!(bad[0].apply("🙂", 1), None);
    assert!(
        parse_completions(
            &json!({"success":false,"body":{"targets":[{"label":"ignored"}]}}),
            false,
        )
        .is_empty()
    );
}

/// Builds control, exception-filter, stack-trace, evaluate, and step-in-target
/// messages and parses evaluate and step-in-target responses (#1543).
#[test]
fn control_evaluate_and_step_in_target_messages() {
    let exc =
        set_exception_breakpoints_request(&[String::from("uncaught"), String::from("raised")]);
    assert_eq!(exc["command"], "setExceptionBreakpoints");
    assert_eq!(exc["arguments"]["filters"], json!(["uncaught", "raised"]));

    let cont = thread_request("continue", 3);
    assert_eq!(cont["command"], "continue");
    assert_eq!(cont["arguments"]["threadId"], 3);

    let stack = stack_trace_request(5);
    assert_eq!(stack["command"], "stackTrace");
    assert_eq!(stack["arguments"]["threadId"], 5);
    assert_eq!(stack["arguments"]["startFrame"], 0);
    assert!(stack["arguments"].get("levels").is_none());

    let with_frame = evaluate_request("x + 1", Some(42), "repl");
    assert_eq!(with_frame["command"], "evaluate");
    assert_eq!(with_frame["arguments"]["expression"], "x + 1");
    assert_eq!(with_frame["arguments"]["frameId"], 42);
    assert_eq!(with_frame["arguments"]["context"], "repl");
    let no_frame = evaluate_request("len(xs)", None, "watch");
    assert!(no_frame["arguments"].get("frameId").is_none());

    assert_eq!(
        parse_evaluate_result(&json!({ "body": { "result": "3", "type": "int" } })).as_deref(),
        Some("3")
    );
    assert_eq!(parse_evaluate_result(&json!({"body": {}})), None);

    let targets_msg = json!({"type": "response", "command": "stepInTargets", "body": {"targets": [
        {"id": 4, "label": "f(x)"},
        {"label": "no id"},
        {"id": 5},
        {"id": 6, "label": "g()"}
    ]}});
    assert_eq!(
        parse_step_in_targets(&targets_msg),
        [(4, String::from("f(x)")), (6, String::from("g()"))]
    );
    assert!(parse_step_in_targets(&json!({"type": "response"})).is_empty());
    assert_eq!(
        step_in_target_request(1, 6)["arguments"],
        json!({"threadId": 1, "targetId": 6})
    );
}

/// #864: what an exception stop threw, on one line.
#[test]
fn exception_summary_names_the_type_and_message() {
    for (msg, expected) in [
        (
            json!({ "body": {
                "exceptionId": "ModuleNotFoundError",
                "description": "No module named 'requests'",
                "breakMode": "unhandled",
                "details": { "message": "No module named 'requests'", "stackTrace": "..." }
            }}),
            Some("ModuleNotFoundError: No module named 'requests'"),
        ),
        (
            json!({ "body": {
                "exceptionId": "ValueError       (note: full exception trace is shown but \
                                execution is paused at: _run_module_as_main)",
                "description": "boom 42"
            }}),
            Some("ValueError: boom 42"),
        ),
        (
            json!({ "body": {
                "exceptionId": "Error",
                "description": "Error: boom\n    at main (/w/app.js:3:9)"
            }}),
            Some("Error: boom"),
        ),
        (
            json!({ "body": {
                "exceptionId": "panic",
                "details": { "message": "index out of range" }
            }}),
            Some("panic: index out of range"),
        ),
        (
            json!({ "body": { "exceptionId": "KeyError", "description": "" } }),
            Some("KeyError"),
        ),
        (json!({ "body": {} }), None),
        (json!({ "success": false }), None),
    ] {
        assert_eq!(exception_summary(&msg).as_deref(), expected, "{msg}");
    }
}

/// Parses stack frames, scopes (including `expensive`; #1421), and variables
/// (including `evaluateName`; #1546), and selects inline locals from local
/// scopes before falling back to the first scope.
#[test]
fn inspection_parsing_and_inline_locals() {
    let frames = parse_stack_frames(&json!({
        "type": "response", "command": "stackTrace",
        "body": { "stackFrames": [
            { "id": 1000, "name": "isValid", "source": { "path": "/w/app.py" }, "line": 12 },
            { "id": 1001, "name": "<module>", "source": { "path": "/w/app.py" }, "line": 24 }
        ]}
    }));
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].id, 1000);
    assert_eq!(frames[0].name, "isValid");
    assert_eq!(frames[0].path, Some(PathBuf::from("/w/app.py")));
    assert_eq!(frames[0].line, 12);
    assert_eq!(frames[1].id, 1001);
    assert!(parse_stack_frames(&json!({"body": {}})).is_empty());
    assert!(parse_stack_frames(&json!({})).is_empty());

    let plain_scopes = parse_scopes(&json!({
        "body": { "scopes": [
            { "name": "Locals", "variablesReference": 7 },
            { "name": "Globals", "variablesReference": 8 }
        ]}
    }));
    assert_eq!(plain_scopes.len(), 2);
    assert_eq!(plain_scopes[0].name, "Locals");
    assert_eq!(plain_scopes[0].variables_ref, 7);
    assert!(!plain_scopes[0].expensive && !plain_scopes[1].expensive);

    let js_scopes = parse_scopes(&json!({
        "body": { "scopes": [
            { "name": "Local: work", "variablesReference": 7, "expensive": false },
            { "name": "Global", "variablesReference": 8, "expensive": true }
        ]}
    }));
    let exp_flags: Vec<bool> = js_scopes.iter().map(|s| s.expensive).collect();
    assert_eq!(exp_flags, [false, true]);

    let vars = parse_variables(&json!({
        "body": { "variables": [
            { "name": "x", "value": "1", "type": "int", "variablesReference": 0 },
            { "name": "obj", "value": "<Foo>", "type": "Foo", "variablesReference": 9 },
            { "name": "[0]", "value": "1", "variablesReference": 0, "evaluateName": "obj.items[0]" },
            { "name": "special variables", "value": "", "variablesReference": 3 }
        ]}
    }));
    assert_eq!(vars.len(), 4);
    assert_eq!(vars[0].name, "x");
    assert_eq!(vars[0].value, "1");
    assert_eq!(vars[0].type_name, "int");
    assert_eq!(vars[0].variables_ref, 0);
    assert_eq!(vars[1].variables_ref, 9);
    assert_eq!(vars[2].evaluate_name.as_deref(), Some("obj.items[0]"));
    assert_eq!(vars[3].evaluate_name, None, "no evaluateName, none made up");

    let var_map = BTreeMap::from([
        (
            1,
            vec![Variable {
                name: String::from("g"),
                value: String::from("0"),
                type_name: String::new(),
                variables_ref: 0,
                evaluate_name: None,
            }],
        ),
        (
            2,
            vec![Variable {
                name: String::from("x"),
                value: String::from("1"),
                type_name: String::new(),
                variables_ref: 0,
                evaluate_name: None,
            }],
        ),
    ]);
    let scopes = [
        Scope {
            name: String::from("Globals"),
            variables_ref: 1,
            expensive: false,
        },
        Scope {
            name: String::from("Locals"),
            variables_ref: 2,
            expensive: false,
        },
    ];
    assert_eq!(
        inline_locals(&scopes, &var_map),
        [(String::from("x"), String::from("1"))],
        "a Locals scope excludes globals"
    );
    let unnamed = [Scope {
        name: String::from("Registers"),
        variables_ref: 1,
        expensive: false,
    }];
    assert_eq!(
        inline_locals(&unnamed, &var_map),
        [(String::from("g"), String::from("0"))],
        "no local-named scope falls back to the first"
    );
}

/// Serializes plain, conditional, logpoint, and combined breakpoints and
/// confirms Run to Cursor overrides a logpoint on the target file only.
#[test]
fn set_breakpoints_request_and_run_to_cursor_override() {
    let req = set_breakpoints_request(
        Path::new("/a/b.py"),
        &[
            SourceBreakpoint::plain(2),
            SourceBreakpoint {
                line: 4,
                condition: None,
                log_message: Some(String::from("x is {x}")),
                hit_condition: None,
            },
            SourceBreakpoint {
                line: 7,
                condition: Some(String::from("i > 3")),
                log_message: None,
                hit_condition: None,
            },
            SourceBreakpoint {
                line: 9,
                condition: Some(String::from("n > 0")),
                log_message: Some(String::from("n={n}")),
                hit_condition: None,
            },
        ],
    );
    assert_eq!(req["command"], "setBreakpoints");
    assert_eq!(req["arguments"]["source"]["path"], "/a/b.py");
    let bps = req["arguments"]["breakpoints"].as_array().unwrap();
    assert_eq!(bps.len(), 4);
    assert_eq!(bps[0]["line"], 2);
    assert!(bps[0].get("condition").is_none() && bps[0].get("logMessage").is_none());
    assert_eq!(bps[1]["logMessage"], "x is {x}");
    assert!(bps[1].get("condition").is_none());
    assert_eq!(bps[2]["line"], 7);
    assert_eq!(bps[2]["condition"], "i > 3");
    assert!(bps[2].get("logMessage").is_none());
    assert_eq!(bps[3]["condition"], "n > 0");
    assert_eq!(bps[3]["logMessage"], "n={n}");

    let src = PathBuf::from("/w/app.py");
    let logpoint = SourceBreakpoint {
        line: 9,
        condition: None,
        log_message: Some(String::from("x")),
        hit_condition: None,
    };
    let target = (src.clone(), 9);
    assert_eq!(
        with_run_to(Some(&target), &src, std::slice::from_ref(&logpoint)),
        [SourceBreakpoint::plain(9)]
    );
    assert_eq!(
        with_run_to(
            Some(&target),
            Path::new("/w/other.py"),
            std::slice::from_ref(&logpoint)
        ),
        [logpoint]
    );
}

/// A debuggee we attach to cannot start commands on the client. A local
/// launch has to opt in, and its original cwd survives workspace switches.
#[test]
fn run_in_terminal_is_only_advertised_for_interactive_local_launches() {
    let cwd = Path::new("/project");
    let mut start = json!({"command":"launch","arguments":{"console":"internalConsole"}});
    assert!(terminal_launch_root(&start, cwd).is_none());
    for args in [
        json!({"console":"integratedTerminal"}),
        json!({"console":"externalTerminal"}),
        json!({"terminal":"integrated"}),
        json!({"runInTerminal":true}),
    ] {
        start["arguments"] = args;
        start["command"] = json!("launch");
        assert_eq!(terminal_launch_root(&start, cwd).as_deref(), Some(cwd));
        start["command"] = json!("attach");
        assert!(terminal_launch_root(&start, cwd).is_none());
    }
    for enabled in [true, false] {
        assert_eq!(
            initialize_request(false, enabled)["arguments"]["supportsRunInTerminalRequest"],
            enabled
        );
    }
}

/// #1032: validate direct argv, nullable environment changes and reply routing.
#[test]
fn run_in_terminal_request_parses_args_cwd_env_and_builds_response() {
    let msg = json!({
        "type": "request",
        "seq": 17,
        "command": "runInTerminal",
        "arguments": {
            "kind": "integrated",
            "title": "Python Debug Console",
            "cwd": "/work/proj",
            "args": ["/venv/bin/python", "ask.py"],
            "env": { "FOO": "bar", "UNSET_ME": null }
        }
    });
    let root = Path::new("/home/project");
    let req = run_in_terminal_request(&msg, false, root).expect("recognised");
    assert_eq!(req.request_seq, 17);
    assert!(!req.from_child);
    assert_eq!(req.title.as_deref(), Some("Python Debug Console"));
    assert_eq!(req.cwd, Path::new("/work/proj"));
    assert_eq!(req.args, vec!["/venv/bin/python", "ask.py"]);
    assert!(
        req.env
            .contains(&(String::from("FOO"), Some(String::from("bar"))))
    );
    assert!(req.env.contains(&(String::from("UNSET_ME"), None)));

    let mut child = msg.clone();
    child["arguments"]["kind"] = json!("external");
    child["arguments"]["cwd"] = json!("reports");
    child["arguments"]["args"] = json!(["tool", "two words", "$HOME", ""]);
    let parsed = run_in_terminal_request(&child, true, root).unwrap();
    assert!(parsed.from_child);
    assert_eq!(parsed.cwd, root.join("reports"));
    assert_eq!(parsed.args, ["tool", "two words", "$HOME", ""]);
    for (key, value) in [
        ("args", json!([])),
        ("args", json!([""])),
        ("args", json!(["tool", 1, "ignored"])),
        ("args", json!(["tool", "x\0y"])),
        ("env", json!({"FOO":false})),
        ("env", json!({"BAD=KEY":"1"})),
        ("argsCanBeInterpretedByShell", json!(true)),
        ("kind", json!("unknown")),
    ] {
        let mut bad = msg.clone();
        bad["arguments"][key] = value;
        assert!(
            run_in_terminal_request(&bad, false, root).is_none(),
            "{bad}"
        );
    }

    let ok = run_in_terminal_response(17, Ok(Some(4242)));
    assert_eq!(ok["type"], "response");
    assert_eq!(ok["request_seq"], 17);
    assert_eq!(ok["command"], "runInTerminal");
    assert_eq!(ok["success"], true);
    assert_eq!(ok["body"]["processId"], 4242);

    let err = run_in_terminal_response(17, Err("spawn failed"));
    assert_eq!(err["success"], false);
    assert_eq!(err["message"], "spawn failed");
}

/// Parses `setBreakpoints` responses and singular `breakpoint` events (skipping
/// `line: 0`), folds unverified sets, and applies per-line incremental updates.
#[test]
fn breakpoint_reports_parsing_folding_and_incremental_updates() {
    let resp = json!({
        "type": "response", "command": "setBreakpoints",
        "body": { "breakpoints": [
            { "verified": true, "line": 3, "source": { "path": "/a.py" } },
            { "verified": false, "line": 7, "source": { "path": "/a.py" } },
        ]}
    });
    let reports = breakpoint_reports(&resp);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].line, 7);
    assert!(!reports[1].verified);

    let event = json!({
        "type": "event", "event": "breakpoint",
        "body": { "reason": "changed",
            "breakpoint": { "verified": true, "line": 5, "source": { "path": "/b.py" } } }
    });
    let ev_reports = breakpoint_reports(&event);
    assert_eq!(ev_reports.len(), 1);
    assert_eq!(ev_reports[0].path, PathBuf::from("/b.py"));

    let unresolved = json!({
        "type": "response", "command": "setBreakpoints",
        "body": { "breakpoints": [
            { "verified": true, "line": 0, "source": { "path": "/c.py" } } ]}
    });
    assert!(breakpoint_reports(&unresolved).is_empty());

    let p = PathBuf::from("/a.py");
    let report = |line, verified| BreakpointReport {
        path: p.clone(),
        line,
        verified,
    };

    let mut folded = BTreeMap::new();
    assert!(fold_breakpoint_reports(
        &mut folded,
        &[report(3, true), report(7, false)]
    ));
    assert_eq!(folded[&p], [7].into_iter().collect());
    assert!(fold_breakpoint_reports(&mut folded, &[report(7, true)]));
    assert!(!folded.contains_key(&p));
    assert!(!fold_breakpoint_reports(&mut folded, &[]));

    let mut inc = BTreeMap::new();
    fold_breakpoint_reports(&mut inc, &[report(3, false), report(7, false)]);
    assert!(update_breakpoint_lines(&mut inc, &[report(3, true)]));
    assert_eq!(inc[&p], [7].into_iter().collect());
    assert!(update_breakpoint_lines(&mut inc, &[report(9, false)]));
    assert_eq!(inc[&p], [7, 9].into_iter().collect());
    assert!(!update_breakpoint_lines(&mut inc, &[report(9, false)]));
    update_breakpoint_lines(&mut inc, &[report(7, true), report(9, true)]);
    assert!(!inc.contains_key(&p), "an empty set is dropped");
    assert!(!update_breakpoint_lines(&mut inc, &[report(1, true)]));
    assert!(inc.is_empty());
}

/// A fake debug adapter (#611): logs every request it receives, one
/// JSON object per line, to the path in argv[1]; advertises function and
/// data breakpoints; stops once on configurationDone and again on each
/// continue; answers dataBreakpointInfo with a data id.
const FAKE_DAP: &str = r#"
import json, sys
log = open(sys.argv[1], "a")
seq = [1000]
def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {}})
def stopped():
    send({"type": "event", "event": "stopped", "body": {"reason": "breakpoint", "threadId": 1}})
while True:
    req = read()
    if req is None:
        break
    log.write(json.dumps({"command": req["command"], "arguments": req.get("arguments")}) + "\n")
    log.flush()
    c = req["command"]
    if c == "initialize":
        reply(req, {"supportsFunctionBreakpoints": True, "supportsDataBreakpoints": True,
                    "supportsHitConditionalBreakpoints": True})
        send({"type": "event", "event": "initialized"})
    elif c == "configurationDone":
        reply(req)
        stopped()
    elif c == "continue":
        reply(req)
        stopped()
    elif c == "dataBreakpointInfo":
        reply(req, {"dataId": "var:" + req["arguments"]["name"], "description": "x"})
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#;

fn python3_missing() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
}

fn requests(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn poll_until(session: &mut DapSession, log: &Path, done: impl Fn(&[Value]) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        session.poll();
        if done(&requests(log)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out; requests so far: {:?}", requests(log));
}

/// The fake adapter, answering `initialize` with `filters` (a Python
/// literal) as its `exceptionBreakpointFilters`, or with none when
/// `filters` is empty; polled until it has had `configurationDone`.
fn exception_filter_session(filters: &str) -> Option<(DapSession, tempfile::TempDir, PathBuf)> {
    if python3_missing() {
        return None;
    }
    let caps = if filters.is_empty() {
        String::from("{}")
    } else {
        format!("{{\"exceptionBreakpointFilters\": {filters}}}")
    };
    let script = FAKE_DAP.replace(
        r#"reply(req, {"supportsFunctionBreakpoints": True, "supportsDataBreakpoints": True,
                    "supportsHitConditionalBreakpoints": True})"#,
        &format!("reply(req, {caps})"),
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let mut session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    poll_until(&mut session, &log, |r| {
        r.iter().any(|q| q["command"] == "configurationDone")
    });
    Some((session, tmp, log))
}

/// Every `setExceptionBreakpoints` filter list the adapter got, in order.
fn sent_exception_filters(log: &Path) -> Vec<Value> {
    requests(log)
        .into_iter()
        .filter(|q| q["command"] == "setExceptionBreakpoints")
        .map(|q| q["arguments"]["filters"].clone())
        .collect()
}

/// Negotiates exception breakpoint filters and toggles raised exceptions for
/// js-debug (`all`), lldb-dap (`cpp_throw`, `objc_throw`, default `rust_panic`),
/// Delve (no filters), and debugpy (`raised`) (#1426).
#[test]
fn exception_filter_negotiation_and_raised_toggle_across_adapters() {
    if python3_missing() {
        return;
    }
    {
        let (mut js, _tmp, log) = exception_filter_session(
            r#"[{"filter": "all", "label": "Caught Exceptions", "default": False},
                {"filter": "uncaught", "label": "Uncaught Exceptions", "default": False}]"#,
        )
        .unwrap();
        assert_eq!(
            js.raised_exception_filters(),
            Some(vec![String::from("all")])
        );
        assert_eq!(js.toggle_raised_exceptions(), Some(true));
        poll_until(&mut js, &log, |_| sent_exception_filters(&log).len() >= 2);
        assert_eq!(js.toggle_raised_exceptions(), Some(false));
        poll_until(&mut js, &log, |_| sent_exception_filters(&log).len() >= 3);
        assert_eq!(
            sent_exception_filters(&log),
            [
                json!(["uncaught"]),
                json!(["uncaught", "all"]),
                json!(["uncaught"])
            ]
        );
    }
    {
        let (mut lldb_rust, _tmp, log) = exception_filter_session(
            r#"[{"filter": "cpp_catch", "label": "C++ Catch", "default": False},
                {"filter": "cpp_throw", "label": "C++ Throw", "default": False},
                {"filter": "rust_panic", "label": "Rust Panic", "default": True}]"#,
        )
        .unwrap();
        assert_eq!(
            lldb_rust.raised_exception_filters(),
            Some(vec![String::from("cpp_throw")])
        );
        assert_eq!(lldb_rust.toggle_raised_exceptions(), Some(true));
        poll_until(&mut lldb_rust, &log, |_| {
            sent_exception_filters(&log).len() >= 2
        });
        assert_eq!(
            sent_exception_filters(&log),
            [json!(["rust_panic"]), json!(["rust_panic", "cpp_throw"])]
        );
    }
    {
        let (mut lldb_objc, _tmp, log) = exception_filter_session(
            r#"[{"filter": "cpp_catch", "label": "C++ Catch", "default": False},
                {"filter": "cpp_throw", "label": "C++ Throw", "default": False},
                {"filter": "objc_catch", "label": "Objective-C Catch", "default": False},
                {"filter": "objc_throw", "label": "Objective-C Throw", "default": False}]"#,
        )
        .unwrap();
        assert_eq!(lldb_objc.toggle_raised_exceptions(), Some(true));
        poll_until(&mut lldb_objc, &log, |_| {
            sent_exception_filters(&log).len() >= 2
        });
        assert_eq!(lldb_objc.toggle_raised_exceptions(), Some(false));
        poll_until(&mut lldb_objc, &log, |_| {
            sent_exception_filters(&log).len() >= 3
        });
        assert_eq!(
            sent_exception_filters(&log),
            [json!([]), json!(["cpp_throw", "objc_throw"]), json!([])]
        );
    }
    {
        let (mut delve, _tmp, log) = exception_filter_session("").unwrap();
        assert_eq!(delve.raised_exception_filters(), None);
        assert_eq!(delve.toggle_raised_exceptions(), None);
        delve.poll();
        std::thread::sleep(std::time::Duration::from_millis(200));
        delve.poll();
        assert_eq!(sent_exception_filters(&log), [json!(["uncaught"])]);
    }
    {
        let (debugpy, _tmp, _log) = exception_filter_session(
            r#"[{"filter": "raised", "label": "Raised Exceptions", "default": False},
                {"filter": "uncaught", "label": "Uncaught Exceptions", "default": True},
                {"filter": "userUnhandled", "label": "User Uncaught Exceptions", "default": False}]"#,
        )
        .unwrap();
        assert_eq!(
            debugpy.raised_exception_filters(),
            Some(vec![String::from("raised")])
        );
        assert_eq!(debugpy.exception_filters, ["uncaught"]);
    }
}

/// #1421 against a fake adapter whose Global scope is `expensive`: a
/// stop fetches only the Local scope; opening Global fetches it, and it
/// stays open (and fetched) at the next stop until it is closed.
#[test]
fn an_expensive_scope_is_fetched_only_once_opened() {
    if python3_missing() {
        return;
    }
    let script = FAKE_DAP.replace(
        "    elif c == \"disconnect\":",
        r#"    elif c == "stackTrace":
        reply(req, {"stackFrames": [{"id": 5, "name": "work", "line": 4,
                    "source": {"path": "/w/big.js"}}]})
    elif c == "scopes":
        reply(req, {"scopes": [
            {"name": "Local: work", "variablesReference": 10, "expensive": False},
            {"name": "Global", "variablesReference": 20, "expensive": True}]})
    elif c == "variables":
        ref = req["arguments"]["variablesReference"]
        reply(req, {"variables": [{"name": "v%d" % ref, "value": "1", "variablesReference": 0}]})
    elif c == "disconnect":"#,
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let mut session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    let fetched = |log: &Path| -> Vec<i64> {
        requests(log)
            .iter()
            .filter(|q| q["command"] == "variables")
            .filter_map(|q| q["arguments"]["variablesReference"].as_i64())
            .collect()
    };
    let scopes_asked = |log: &Path| {
        requests(log)
            .iter()
            .filter(|q| q["command"] == "scopes")
            .count()
    };
    poll_until(&mut session, &log, |_| fetched(&log).len() == 1);
    // Let any late request land before asserting it never went out.
    for _ in 0..20 {
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fetched(&log), [10], "only the Local scope");
    let global = session
        .scopes
        .iter()
        .position(|s| s.name == "Global")
        .unwrap();
    assert!(session.scopes[global].expensive);
    assert!(!session.scope_open(global));

    session.toggle_expensive_scope(global);
    poll_until(&mut session, &log, |_| fetched(&log) == [10, 20]);
    assert!(session.scope_open(global));

    // The next stop fetches both: Global stays open.
    session.continue_execution();
    poll_until(&mut session, &log, |_| fetched(&log).len() == 4);
    assert_eq!(fetched(&log), [10, 20, 10, 20]);

    // Closed again, the stop after that skips it.
    session.toggle_expensive_scope(global);
    session.continue_execution();
    poll_until(&mut session, &log, |_| {
        scopes_asked(&log) == 3 && fetched(&log).len() == 5
    });
    for _ in 0..20 {
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fetched(&log), [10, 20, 10, 20, 10]);
}

/// #264 against a fake adapter with two goroutines: a stop lists both,
/// selecting the other shows its own stack, and an attached session's
/// disconnect leaves the process running.
#[test]
fn goroutines_list_and_select_and_an_attach_disconnects_softly() {
    if python3_missing() {
        return;
    }
    let script = FAKE_DAP.replace(
        "    elif c == \"disconnect\":",
        r#"    elif c == "threads":
        reply(req, {"threads": [{"id": 1, "name": "main"}, {"id": 7, "name": "worker"}]})
    elif c == "stackTrace":
        tid = req["arguments"]["threadId"]
        name = "main.run" if tid == 1 else "main.work"
        reply(req, {"stackFrames": [{"id": tid * 100, "name": name, "line": tid,
                    "source": {"path": "/w/main.go"}}]})
    elif c == "disconnect":"#,
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let mut session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "attach", "arguments": {"processId": 77}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (session.threads.len() < 2 || session.stack_frames.is_empty())
        && std::time::Instant::now() < deadline
    {
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        session.threads,
        [(1, String::from("main")), (7, String::from("worker"))]
    );
    assert_eq!(session.stack_frames[0].name, "main.run");

    session.select_thread(7);
    assert_eq!(session.stopped_thread, Some(7));
    while session.stack_frames.is_empty() && std::time::Instant::now() < deadline {
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        session.stack_frames[0].name, "main.work",
        "the goroutine's own stack"
    );

    session.disconnect();
    poll_until(&mut session, &log, |r| {
        r.iter().any(|q| q["command"] == "disconnect")
    });
    let disc = requests(&log)
        .into_iter()
        .find(|q| q["command"] == "disconnect")
        .unwrap();
    assert_eq!(
        disc["arguments"]["terminateDebuggee"], false,
        "croft did not start it"
    );
}

/// #611 end to end against a fake adapter: function breakpoints and hit
/// counts go out on `initialized`, Run to Cursor adds a one-stop
/// breakpoint and withdraws it at the next stop, and Break When Value
/// Changes turns a variable into a data breakpoint.
#[test]
fn breakpoint_kinds_reach_the_adapter() {
    if python3_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("fake_dap.py");
    std::fs::write(&script, FAKE_DAP).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let src = tmp.path().join("app.py");
    let mut bps = BTreeMap::new();
    bps.insert(
        src.clone(),
        vec![SourceBreakpoint {
            line: 3,
            condition: None,
            log_message: None,
            hit_condition: Some(String::from("5")),
        }],
    );
    let mut session = DapSession::launch_with(
        "python3",
        &[script.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        bps,
    )
    .expect("fake adapter spawns");
    session.set_function_breakpoints(vec![String::from("main")]);
    poll_until(&mut session, &log, |r| {
        r.iter().any(|q| q["command"] == "configurationDone")
    });
    let reqs = requests(&log);
    let fbp = reqs
        .iter()
        .find(|q| q["command"] == "setFunctionBreakpoints")
        .expect("sent");
    assert_eq!(fbp["arguments"]["breakpoints"][0]["name"], "main");
    let sbp = reqs
        .iter()
        .find(|q| q["command"] == "setBreakpoints")
        .expect("sent");
    assert_eq!(sbp["arguments"]["breakpoints"][0]["hitCondition"], "5");
    assert!(session.supports("supportsDataBreakpoints"));
    assert!(!session.supports("supportsStepBack"));

    // Run to Cursor: line 9 joins the file's set, then continue.
    while session.stopped_thread.is_none() {
        session.poll();
    }
    session.run_to_cursor(&src, 9);
    poll_until(&mut session, &log, |r| {
        r.iter()
            .filter(|q| q["command"] == "setBreakpoints")
            .count()
            >= 3
    });
    let sets: Vec<Value> = requests(&log)
        .into_iter()
        .filter(|q| q["command"] == "setBreakpoints")
        .collect();
    let lines = |q: &Value| -> Vec<u64> {
        q["arguments"]["breakpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["line"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(lines(&sets[1]), [3, 9], "the one-stop breakpoint is added");
    assert_eq!(lines(&sets[2]), [3], "and withdrawn at the stop");

    // Break When Value Changes.
    session.break_on_change(42, "total");
    poll_until(&mut session, &log, |r| {
        r.iter().any(|q| q["command"] == "setDataBreakpoints")
    });
    let dbp = requests(&log)
        .into_iter()
        .find(|q| q["command"] == "setDataBreakpoints")
        .unwrap();
    assert_eq!(dbp["arguments"]["breakpoints"][0]["dataId"], "var:total");
    assert_eq!(
        session.data_breakpoints,
        [(String::from("var:total"), String::from("total"))]
    );
    session.disconnect();
}

/// Run FAKE_DAP to one stop for `reason`, its `initialize` advertising
/// `supportsExceptionInfoRequest` or not, then disconnect. Returns every
/// request the adapter saw and every `ExceptionInfo` the session raised.
fn one_stop_then_disconnect(
    reason: &str,
    supports_exception_info: bool,
) -> (Vec<Value>, Vec<String>) {
    let mut script = FAKE_DAP
        .replace(
            r#""reason": "breakpoint""#,
            &format!(r#""reason": "{reason}""#),
        )
        .replace(
            "    elif c == \"disconnect\":",
            r#"    elif c == "exceptionInfo":
        reply(req, {"exceptionId": "ModuleNotFoundError",
                    "description": "No module named 'requests'", "breakMode": "unhandled"})
    elif c == "disconnect":"#,
        );
    if supports_exception_info {
        script = script.replace(
            r#""supportsHitConditionalBreakpoints": True"#,
            r#""supportsHitConditionalBreakpoints": True, "supportsExceptionInfoRequest": True"#,
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let mut session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    fn drain(session: &mut DapSession, summaries: &mut Vec<String>) {
        for ev in session.poll() {
            if let DapEvent::ExceptionInfo { summary } = ev {
                summaries.push(summary);
            }
        }
    }
    let mut summaries = Vec::new();
    let expect_info = reason == "exception" && supports_exception_info;
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the fake adapter to stop",
        || {
            drain(&mut session, &mut summaries);
            if expect_info {
                !summaries.is_empty()
            } else {
                requests(&log).iter().any(|q| q["command"] == "threads")
            }
        },
    );
    // Anything the stop sent is logged before the disconnect that follows.
    session.disconnect();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the fake adapter to log the disconnect",
        || {
            drain(&mut session, &mut summaries);
            requests(&log).iter().any(|q| q["command"] == "disconnect")
        },
    );
    (requests(&log), summaries)
}

/// Requests `exceptionInfo` and surfaces `DapEvent::ExceptionInfo` only when
/// stopping for an exception on an adapter that advertises support (#864).
#[test]
fn exception_info_is_requested_only_for_supported_exception_stops() {
    if python3_missing() {
        return;
    }
    let (reqs, summaries) = one_stop_then_disconnect("exception", true);
    let asked = reqs
        .iter()
        .find(|q| q["command"] == "exceptionInfo")
        .expect("exceptionInfo was requested");
    assert_eq!(asked["arguments"]["threadId"], 1);
    assert_eq!(
        summaries,
        ["ModuleNotFoundError: No module named 'requests'"]
    );

    let (bp_reqs, bp_summaries) = one_stop_then_disconnect("breakpoint", true);
    assert!(
        !bp_reqs.iter().any(|q| q["command"] == "exceptionInfo"),
        "{bp_reqs:?}"
    );
    assert!(bp_summaries.is_empty(), "{bp_summaries:?}");

    let (unsup_reqs, unsup_summaries) = one_stop_then_disconnect("exception", false);
    assert!(
        unsup_reqs.iter().any(|q| q["command"] == "stackTrace"),
        "the stop was handled: {unsup_reqs:?}"
    );
    assert!(
        !unsup_reqs.iter().any(|q| q["command"] == "exceptionInfo"),
        "{unsup_reqs:?}"
    );
    assert!(unsup_summaries.is_empty(), "{unsup_summaries:?}");
}

/// FAKE_DAP stopping on an exception and advertising `exceptionInfo`,
/// with `arms` (Python `elif` arms) in place of its `continue` arm: they
/// decide when each held `exceptionInfo` request is answered, through
/// `answer(req, name, text)`, and send `marker()`, an output line after
/// which every earlier reply has been read.
fn held_exception_info_session(arms: &str) -> (tempfile::TempDir, PathBuf, DapSession) {
    let script = FAKE_DAP
        .replace(r#""reason": "breakpoint""#, r#""reason": "exception""#)
        .replace(
            r#""supportsHitConditionalBreakpoints": True"#,
            r#""supportsHitConditionalBreakpoints": True, "supportsExceptionInfoRequest": True"#,
        )
        .replace(
            "def stopped():",
            r#"held = []
def answer(req, name, text):
    reply(req, {"exceptionId": name, "description": text})
def marker():
    send({"type": "event", "event": "output", "body": {"category": "stdout", "output": "MARKER\n"}})
def stopped():"#,
        )
        .replace(
            "    elif c == \"continue\":\n        reply(req)\n        stopped()\n",
            arms,
        );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = tmp.path().join("requests.jsonl");
    let session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        tmp.path(),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    (tmp, log, session)
}

/// Poll `session` to its exception stop, with the `exceptionInfo` request
/// sent, run `then`, and poll to the fake's marker. Returns every
/// `ExceptionInfo` the session raised after `then`, in order.
fn exception_info_after(
    session: &mut DapSession,
    log: &Path,
    then: impl FnOnce(&mut DapSession),
) -> Vec<String> {
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "an exception stop that asks what was thrown",
        || {
            session.poll();
            session.stopped_thread.is_some()
                && requests(log)
                    .iter()
                    .any(|q| q["command"] == "exceptionInfo")
        },
    );
    then(session);
    let mut summaries = Vec::new();
    let mut marked = false;
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the fake adapter's marker",
        || {
            for ev in session.poll() {
                match ev {
                    DapEvent::ExceptionInfo { summary } => summaries.push(summary),
                    DapEvent::Output { text, .. } if text.contains("MARKER") => marked = true,
                    _ => {}
                }
            }
            marked
        },
    );
    summaries
}

/// #864: an `exceptionInfo` reply that arrives after the program moved
/// on describes a stop that is over, and is dropped: after Continue,
/// after a Step, and after the session was ended. The adapter holds the
/// reply until that request, so the order is fixed.
#[test]
fn an_exception_reply_that_arrives_after_the_stop_ended_is_dropped() {
    if python3_missing() {
        return;
    }
    let arms = r#"    elif c == "exceptionInfo":
        held.append(req)
    elif c in ("continue", "next", "disconnect"):
        reply(req)
        for h in held:
            answer(h, "KeyError", "'x'")
        marker()
"#;
    type Move = fn(&mut DapSession);
    let moves: [(&str, Move); 3] = [
        ("continue", DapSession::continue_execution),
        ("step", |s| s.step("next")),
        ("disconnect", DapSession::disconnect),
    ];
    let late: Vec<(&str, Vec<String>)> = moves
        .into_iter()
        .map(|(name, then)| {
            let (_tmp, log, mut session) = held_exception_info_session(arms);
            let late = exception_info_after(&mut session, &log, then);
            session.disconnect();
            (name, late)
        })
        .filter(|(_, late)| !late.is_empty())
        .collect();
    assert!(late.is_empty(), "reported after the stop ended: {late:?}");
}

/// #864 guard: a reply for an older stop that lands after a newer
/// exception stop's own does not overwrite it; the newer stop keeps its
/// summary.
#[test]
fn an_older_stops_exception_reply_does_not_overwrite_the_newer_ones() {
    if python3_missing() {
        return;
    }
    let arms = r#"    elif c == "exceptionInfo":
        held.append(req)
        if len(held) == 2:
            answer(held[1], "ValueError", "new")
            answer(held[0], "KeyError", "'old'")
            marker()
    elif c == "continue":
        reply(req)
        stopped()
"#;
    let (_tmp, log, mut session) = held_exception_info_session(arms);
    let seen = exception_info_after(&mut session, &log, DapSession::continue_execution);
    session.disconnect();
    assert_eq!(seen, ["ValueError: new"]);
}

/// Write a customized fake DAP script into `dir`, launch it, and poll until
/// it pauses with at least one stack frame.
fn launch_fake_dap_paused(dir: &std::path::Path, script: &str) -> (PathBuf, DapSession) {
    let path = dir.join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    let log = dir.join("requests.jsonl");
    let mut session = DapSession::launch_with(
        "python3",
        &[path.display().to_string(), log.display().to_string()],
        dir,
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("fake adapter spawns");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(session.stopped_thread.is_some() && !session.stack_frames.is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the fake never paused"
        );
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    (log, session)
}

/// A fake adapter paused at frame 7 of thread 1 on a line with three
/// calls (#1543), advertising `supportsStepInTargetsRequest` or not.
fn step_in_targets_session(supported: bool) -> (tempfile::TempDir, PathBuf, DapSession) {
    let mut script = FAKE_DAP.replace(
        "    elif c == \"dataBreakpointInfo\":",
        r#"    elif c == "stackTrace":
        reply(req, {"stackFrames": [{"id": 7, "name": "<module>", "line": 13, "column": 1, "source": {"path": "/tmp/app.py"}}], "totalFrames": 1})
    elif c == "stepInTargets":
        reply(req, {"targets": [{"id": 1, "label": "load('data.csv')"}, {"id": 2, "label": "scale(2)"}, {"id": 3, "label": "transform(...)"}]})
    elif c == "dataBreakpointInfo":"#,
    );
    if supported {
        script = script.replace(
            r#""supportsHitConditionalBreakpoints": True"#,
            r#""supportsHitConditionalBreakpoints": True, "supportsStepInTargetsRequest": True"#,
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let (log, session) = launch_fake_dap_paused(tmp.path(), &script);
    (tmp, log, session)
}

/// Exercises Step Into Target across `NoFrame`, supported target listing and
/// `stepIn` by `targetId`, and `Unsupported` adapters (#1543).
#[test]
fn step_into_target_handles_supported_no_frame_and_unsupported_adapters() {
    if python3_missing() {
        return;
    }
    let (_tmp, log, mut session) = step_in_targets_session(true);
    let saved_frames = std::mem::take(&mut session.stack_frames);
    let saved_frame = session.selected_frame.take();
    assert_eq!(session.request_step_in_targets(), StepInTargetsAsk::NoFrame);
    assert!(
        !requests(&log)
            .iter()
            .any(|q| q["command"] == "stepInTargets" || q["command"] == "stepIn"),
        "{:?}",
        requests(&log)
    );
    session.stack_frames = saved_frames;
    session.selected_frame = saved_frame;

    assert_eq!(session.request_step_in_targets(), StepInTargetsAsk::Sent);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let targets = loop {
        assert!(std::time::Instant::now() < deadline, "no StepInTargets");
        if let Some(DapEvent::StepInTargets { targets, .. }) = session
            .poll()
            .into_iter()
            .find(|e| matches!(e, DapEvent::StepInTargets { .. }))
        {
            break targets;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(
        targets,
        [
            (1, String::from("load('data.csv')")),
            (2, String::from("scale(2)")),
            (3, String::from("transform(...)")),
        ]
    );
    let asked = requests(&log);
    let ask = asked
        .iter()
        .find(|q| q["command"] == "stepInTargets")
        .expect("stepInTargets sent");
    assert_eq!(ask["arguments"]["frameId"], 7, "for the paused frame");
    session.step_in_target(2);
    poll_until(&mut session, &log, |qs| {
        qs.iter().any(|q| {
            q["command"] == "stepIn"
                && q["arguments"]["targetId"] == 2
                && q["arguments"]["threadId"] == 1
        })
    });
    session.disconnect();

    let (_tmp2, log2, mut unsup) = step_in_targets_session(false);
    assert_eq!(
        unsup.request_step_in_targets(),
        StepInTargetsAsk::Unsupported
    );
    unsup.step("next");
    poll_until(&mut unsup, &log2, |qs| {
        qs.iter().any(|q| q["command"] == "next")
    });
    assert!(
        !requests(&log2)
            .iter()
            .any(|q| q["command"] == "stepInTargets"),
        "{:?}",
        requests(&log2)
    );
    unsup.disconnect();
}

/// Accept the one client a test's stand-in DAP server expects, within a
/// load-scaled budget (#1417). A client that never connects (a routing
/// regression sending the session somewhere else) then fails the test
/// with a message, where a blocking `accept` would hang the server
/// thread, and the test's `join` on it, forever.
fn accept_within(listener: &std::net::TcpListener) -> std::net::TcpStream {
    let budget = crate::test_budget::spawn_budget(std::time::Duration::from_secs(2));
    let started = std::time::Instant::now();
    listener.set_nonblocking(true).unwrap();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .unwrap();
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && started.elapsed() < budget => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => {
                panic!("no client connected to the stand-in DAP server in {budget:?}: {e}")
            }
        }
    }
}

/// The next `Content-Length`-framed DAP message on `reader`, or `None`
/// once the client hangs up or goes quiet past the read timeout.
fn read_dap_message(reader: &mut impl std::io::BufRead) -> Option<Value> {
    let mut len = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        if let Some(v) = line.trim().strip_prefix("Content-Length:") {
            len = v.trim().parse().ok()?;
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// The first `n` DAP messages a client sends to a socket listening on a
/// free port (#1417): a stand-in for `debugpy --listen`.
pub(crate) fn listening_adapter(n: usize) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(accept_within(&listener));
        std::iter::from_fn(|| read_dap_message(&mut reader))
            .take(n)
            .collect()
    });
    (port, handle)
}

/// The first `n` DAP messages a client sends to a socket listening on a
/// free port (#1418): a stand-in for `dlv --headless --listen`.
pub(crate) fn headless_delve(n: usize) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
    listening_adapter(n)
}

/// Connects `attach_tcp` and `attach_delve_server` directly to a listening
/// adapter socket without spawning a local adapter (#1417, #1418).
#[test]
fn direct_tcp_attach_talks_to_debugpy_and_headless_delve() {
    let (port, server) = listening_adapter(2);
    let attach = json!({
        "type": "request", "command": "attach",
        "arguments": { "request": "attach", "connect": { "host": "127.0.0.1", "port": port } }
    });
    let session =
        DapSession::attach_tcp("127.0.0.1", port, attach, BTreeMap::new()).expect("connects");
    let got = server.join().unwrap();
    let commands: Vec<_> = got.iter().map(|m| m["command"].as_str().unwrap()).collect();
    assert_eq!(commands, ["initialize", "attach"]);
    assert_eq!(got[1]["arguments"]["connect"]["port"], port);
    assert!(session.attached);
    drop(session);

    let (dlv_port, dlv_server) = headless_delve(2);
    let dlv_attach = json!({"type": "request", "command": "attach",
        "arguments": {"mode": "remote"}});
    let dlv_session =
        DapSession::attach_delve_server("127.0.0.1", dlv_port, dlv_attach, BTreeMap::new())
            .expect("connects");
    let dlv_got = dlv_server.join().unwrap();
    assert_eq!(dlv_got[0]["command"], "initialize");
    assert_eq!(dlv_got[1]["command"], "attach");
    assert_eq!(dlv_got[1]["arguments"]["mode"], "remote");
    assert!(dlv_session.attached);
}

/// #1417: a session with no child path (anything but js-debug, here a
/// direct debugpy attach) offers no `startDebugging`, and declines one
/// an adapter sends anyway. debugpy asks for one per subprocess of the
/// program when offered; acknowledging it promised a subprocess session,
/// with its breakpoints, that never opened.
#[test]
fn a_session_without_a_child_path_declines_start_debugging() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let stream = accept_within(&listener);
        let mut writer = stream.try_clone().unwrap();
        let mut reader = std::io::BufReader::new(stream);
        let init = read_dap_message(&mut reader);
        let _attach = read_dap_message(&mut reader);
        let ask = json!({"type": "request", "seq": 5, "command": "startDebugging",
            "arguments": {"request": "attach",
                "configuration": {"name": "Subprocess 4242", "subProcessId": 4242}}});
        writer
            .write_all(&crate::dap::transport::encode(&ask))
            .unwrap();
        let first = read_dap_message(&mut reader);
        // #1032: even a valid terminal request from the attach endpoint
        // must never turn into a local command.
        let terminal = json!({"type": "request", "seq":6,"command":"runInTerminal",
            "arguments":{"kind":"integrated","cwd":"/","args":["echo","hello"]}});
        writer
            .write_all(&crate::dap::transport::encode(&terminal))
            .unwrap();
        (init, first, read_dap_message(&mut reader))
    });
    let attach = json!({"type": "request", "command": "attach",
        "arguments": {"connect": {"host": "127.0.0.1", "port": port}}});
    let mut session =
        DapSession::attach_tcp("127.0.0.1", port, attach, BTreeMap::new()).expect("connects");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "croft's reply to the startDebugging request",
        || {
            session.poll();
            server.is_finished()
        },
    );
    let (init, reply, terminal) = server.join().unwrap();
    let init = init.expect("croft's initialize");
    assert_eq!(init["arguments"]["supportsRunInTerminalRequest"], false);
    let terminal = terminal.expect("croft declines the terminal request");
    assert_eq!(terminal["command"], "runInTerminal");
    assert_eq!(terminal["request_seq"], 6);
    assert_eq!(terminal["success"], false);
    assert_eq!(init["arguments"]["supportsStartDebuggingRequest"], false);
    let reply = reply.expect("croft answers the reverse request");
    assert_eq!(reply["type"], "response");
    assert_eq!(reply["command"], "startDebugging");
    assert_eq!(reply["request_seq"], 5);
    assert_eq!(reply["success"], false);
    assert!(session.child.is_none());
}

/// #1397: a pytest Debug Test launch requests `["uncaught", "userUnhandled"]`
/// so debugpy stops at failing user assertions, auto-continues pytest's
/// trailing `SystemExit` inside `pytest/__main__.py` without surfacing a pause,
/// and still surfaces real exception stops in user test code.
#[test]
fn pytest_debug_test_uses_user_unhandled_and_skips_pytest_system_exit() {
    if python3_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let script_path = tmp.path().join("fake_pytest_dap.py");
    let log = tmp.path().join("requests.jsonl");
    let script = r#"
import json, sys

log_path = sys.argv[1]
mode = sys.argv[2]
seq = 0

def send(obj):
    global seq
    seq += 1
    obj["seq"] = seq
    data = json.dumps(obj).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
    sys.stdout.buffer.flush()

def reply(req, body=None):
    msg = {"type": "response", "request_seq": req["seq"], "command": req["command"], "success": True}
    if body is not None:
        msg["body"] = body
    send(msg)

while True:
    hdr = b""
    while b"\r\n\r\n" not in hdr:
        ch = sys.stdin.buffer.read(1)
        if not ch:
            sys.exit(0)
        hdr += ch
    length = 0
    for line in hdr.decode().splitlines():
        if line.lower().startswith("content-length:"):
            length = int(line.split(":", 1)[1].strip())
    req = json.loads(sys.stdin.buffer.read(length))
    with open(log_path, "a") as f:
        f.write(json.dumps(req) + "\n")
    cmd = req["command"]
    if cmd == "initialize":
        reply(req, {
            "supportsExceptionInfoRequest": True,
            "exceptionBreakpointFilters": [
                {"filter": "raised", "label": "Raised Exceptions", "default": False},
                {"filter": "uncaught", "label": "Uncaught Exceptions", "default": False},
                {"filter": "userUnhandled", "label": "User Uncaught Exceptions", "default": False},
            ],
        })
        send({"type": "event", "event": "initialized"})
    elif cmd == "configurationDone":
        reply(req)
        if mode == "pytest_exit":
            send({"type": "event", "event": "stopped", "body": {"reason": "exception", "threadId": 1, "description": "SystemExit", "text": "SystemExit: 1"}})
        else:
            send({"type": "event", "event": "stopped", "body": {"reason": "exception", "threadId": 1, "description": "AssertionError", "text": "assert None == 'test'"}})
    elif cmd == "stackTrace":
        if mode == "pytest_exit":
            reply(req, {"stackFrames": [
                {"id": 1, "name": "<module>", "line": 9, "column": 1, "source": {"path": "/venv/lib/python3.11/site-packages/pytest/__main__.py"}},
                {"id": 2, "name": "_run_code", "line": 88, "column": 1, "source": {"path": "/usr/lib/python3.11/runpy.py"}},
            ]})
        else:
            reply(req, {"stackFrames": [
                {"id": 1, "name": "test_mode", "line": 6, "column": 1, "source": {"path": "/proj/test_mode.py"}},
            ]})
    elif cmd == "exceptionInfo":
        if mode == "pytest_exit":
            reply(req, {"exceptionId": "SystemExit", "description": "1"})
        else:
            reply(req, {"exceptionId": "AssertionError", "description": "assert None == 'test'"})
    elif cmd == "threads":
        reply(req, {"threads": [{"id": 1, "name": "MainThread"}]})
    elif cmd == "continue":
        reply(req, {"allThreadsContinued": True})
        send({"type": "event", "event": "terminated"})
    else:
        reply(req)
"#;
    std::fs::write(&script_path, script).unwrap();

    // 1) Trailing SystemExit in pytest/__main__.py: userUnhandled requested,
    //    no Stopped event surfaced, continue sent automatically.
    let mut session = DapSession::launch_with(
        "python3",
        &[
            script_path.display().to_string(),
            log.display().to_string(),
            String::from("pytest_exit"),
        ],
        tmp.path(),
        pytest_debug_launch_request(Path::new("/venv/bin/python"), tmp.path(), "test_mode"),
        BTreeMap::new(),
    )
    .expect("fake pytest dap spawns");
    let mut seen_events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        seen_events.extend(session.poll());
        if requests(&log).iter().any(|q| q["command"] == "continue")
            && seen_events
                .iter()
                .any(|e| matches!(e, DapEvent::Terminated))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        sent_exception_filters(&log),
        [json!(["uncaught", "userUnhandled"])],
        "pytest debug test must enable userUnhandled"
    );
    assert!(
        requests(&log).iter().any(|q| q["command"] == "continue"),
        "pytest SystemExit in __main__.py must be auto-continued"
    );
    assert!(
        !seen_events
            .iter()
            .any(|e| matches!(e, DapEvent::Stopped { .. })),
        "pytest SystemExit must not surface a Stopped pause: {seen_events:?}"
    );

    // 2) Failing user assertion in test_mode.py: surfaces Stopped + ExceptionInfo
    //    at test_mode.py:6 and does NOT auto-continue.
    let log2 = tmp.path().join("requests2.jsonl");
    let mut session2 = DapSession::launch_with(
        "python3",
        &[
            script_path.display().to_string(),
            log2.display().to_string(),
            String::from("user_assert"),
        ],
        tmp.path(),
        pytest_debug_launch_request(Path::new("/venv/bin/python"), tmp.path(), "test_mode"),
        BTreeMap::new(),
    )
    .expect("fake pytest dap spawns");
    let mut seen2 = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        seen2.extend(session2.poll());
        if seen2
            .iter()
            .any(|e| matches!(e, DapEvent::ExceptionInfo { .. }))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        seen2
            .iter()
            .any(|e| matches!(e, DapEvent::Stopped { reason, .. } if reason == "exception")),
        "user assertion must surface Stopped: {seen2:?}"
    );
    assert!(
        seen2
            .iter()
            .any(|e| matches!(e, DapEvent::ExceptionInfo { summary } if summary.contains("AssertionError"))),
        "user assertion must surface ExceptionInfo: {seen2:?}"
    );
    assert_eq!(
        session2.current_location,
        Some((PathBuf::from("/proj/test_mode.py"), 6))
    );
    assert!(
        !requests(&log2).iter().any(|q| q["command"] == "continue"),
        "user assertion must remain paused"
    );
}

/// A Go program in its own module under a temp dir, for the delve
/// end-to-end tests: `(dir, canonical main.go)`.
fn go_program(src: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("go.mod"), "module t\n\ngo 1.21\n").unwrap();
    let main = tmp.path().join("main.go");
    std::fs::write(&main, src).unwrap();
    let main = main.canonicalize().unwrap();
    (tmp, main)
}

fn test_dlv() -> PathBuf {
    std::env::var_os("CROFT_TEST_DLV")
        .map(PathBuf::from)
        .or_else(|| crate::dap::install::dlv_program().ok())
        .expect("dlv")
}

/// Poll `s` until `done` holds or 90 s pass, keeping every output line.
fn poll_delve_until(
    s: &mut DapSession,
    output: &mut Vec<String>,
    done: impl Fn(&DapSession) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while !done(s) && std::time::Instant::now() < deadline {
        for ev in s.poll() {
            if let DapEvent::Output { text, .. } = ev {
                output.push(text);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// End to end against a real delve: what the program prints to stdout
/// and stderr reaches the session as `output` events (#1205). Needs Go
/// and `dlv`; run it with `--ignored`.
#[test]
#[ignore]
fn delve_shows_the_program_output() {
    let (_tmp, main) = go_program(
        "package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc main() {\n\tfmt.Println(\"starting up\")\n\tfmt.Fprintln(os.Stderr, \"warning: done\")\n}\n",
    );
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        BTreeMap::new(),
    )
    .expect("delve starts");
    let mut output = Vec::new();
    poll_delve_until(&mut s, &mut output, |s| s.phase == SessionPhase::Terminated);
    let output = output.concat();
    assert!(output.contains("starting up"), "stdout missing: {output:?}");
    assert!(
        output.contains("warning: done"),
        "stderr missing: {output:?}"
    );
}

/// End to end against a real delve: a breakpoint in a small Go program
/// binds, the program stops there, and the stop is reported at that line.
/// Needs Go and `dlv` (CROFT_TEST_DLV, or the usual discovery), so it is
/// ignored by default; run it with `--ignored`.
#[test]
#[ignore]
fn delve_stops_at_a_breakpoint_in_a_real_go_program() {
    let (_tmp, main) = go_program(
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tx := 41\n\tx++\n\tfmt.Println(x)\n}\n",
    );
    let mut bps = BTreeMap::new();
    bps.insert(main.clone(), vec![SourceBreakpoint::plain(7)]);
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        bps,
    )
    .expect("delve starts");
    let mut output = Vec::new();
    poll_delve_until(&mut s, &mut output, |s| s.phase == SessionPhase::Stopped);
    assert_eq!(s.phase, SessionPhase::Stopped, "delve never stopped");
    poll_delve_until(&mut s, &mut output, |s| s.current_location.is_some());
    let (file, line) = s.current_location.clone().expect("a stop location");
    assert_eq!(line, 7);
    assert_eq!(file.canonicalize().unwrap(), main);
    s.disconnect();
}

/// #264, against a real delve: whatever Go is installed, a launch never
/// sits in Initializing. A Go that delve supports stops at the
/// breakpoint; one too old for it (delve 1.27 wants 1.25+) ends the
/// session at once with delve's own reason. Needs Go and `dlv`.
#[test]
#[ignore]
fn delve_either_stops_or_says_why_it_cannot_start() {
    let (_tmp, main) = go_program(
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tx := 41\n\tx++\n\tfmt.Println(x)\n}\n",
    );
    let mut bps = BTreeMap::new();
    bps.insert(main.clone(), vec![SourceBreakpoint::plain(7)]);
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        bps,
    )
    .expect("delve starts");
    let mut output = Vec::new();
    poll_delve_until(&mut s, &mut output, |s| {
        matches!(s.phase, SessionPhase::Stopped | SessionPhase::Terminated)
    });
    match s.phase {
        SessionPhase::Stopped => {}
        SessionPhase::Terminated => {
            let why = s.launch_error.clone().expect("a refused launch says why");
            assert!(why.contains("too old"), "{why}");
            eprintln!("delve refused, as expected for this Go: {why}");
        }
        other => panic!("still {other:?} after 90 s"),
    }
    s.disconnect();
}

/// Debug-a-test for Go (#264): delve's test mode scoped with
/// `-test.run` stops in the chosen test, never at a breakpoint in a
/// sibling test that runs first when unscoped. Needs Go and `dlv`, so
/// it is ignored by default; run it with `--ignored`.
#[test]
#[ignore]
fn delve_test_mode_runs_only_the_chosen_test() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("go.mod"), "module t\n\ngo 1.21\n").unwrap();
    let file = tmp.path().join("a_test.go");
    std::fs::write(
        &file,
        "package t\n\nimport \"testing\"\n\n\
         func TestA(t *testing.T) {\n\tt.Log(\"a\")\n}\n\n\
         func TestB(t *testing.T) {\n\tt.Log(\"b\")\n}\n",
    )
    .unwrap();
    let file = file.canonicalize().unwrap();
    let dir = file.parent().unwrap().to_path_buf();
    let mut bps = BTreeMap::new();
    bps.insert(
        file.clone(),
        vec![SourceBreakpoint::plain(6), SourceBreakpoint::plain(10)],
    );
    let request = delve_test_request(&dir, &crate::testing::gotest::test_binary_args(".::TestB"));
    let mut s = DapSession::launch_delve(&test_dlv(), &dir, request, bps).expect("delve starts");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while s.current_location.is_none() && std::time::Instant::now() < deadline {
        s.poll();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (at, line) = s.current_location.clone().expect("a stop location");
    assert_eq!(line, 10, "stopped in TestB, not TestA");
    assert_eq!(at.canonicalize().unwrap(), file);
    s.disconnect();
}

/// #264 against a real delve: a conditional breakpoint stops only when
/// its condition holds, and a logpoint prints its interpolated message
/// on every pass without stopping. Needs Go and `dlv`, so it is ignored
/// by default; run it with `--ignored`.
#[test]
#[ignore]
fn delve_honours_conditions_and_logpoints() {
    let (_tmp, main) = go_program(
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\ttotal := 0\n\
         \tfor i := 0; i < 10; i++ {\n\t\ttotal += i\n\t\tfmt.Println(total)\n\t}\n}\n",
    );
    let mut bps = BTreeMap::new();
    bps.insert(
        main.clone(),
        vec![
            SourceBreakpoint {
                line: 8,
                condition: None,
                log_message: Some(String::from("tick {i}")),
                hit_condition: None,
            },
            SourceBreakpoint {
                line: 9,
                condition: Some(String::from("i == 6")),
                log_message: None,
                hit_condition: None,
            },
        ],
    );
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        bps,
    )
    .expect("delve starts");
    let mut output = Vec::new();
    poll_delve_until(&mut s, &mut output, |s| s.lookup_local("i").is_some());
    let (_, line) = s.current_location.clone().expect("a stop location");
    assert_eq!(line, 9, "stopped on the conditional line, not the logpoint");
    assert_eq!(
        s.lookup_local("i").map(|v| v.value.clone()).as_deref(),
        Some("6"),
        "the condition held at the stop"
    );
    let text = output.concat();
    for i in 0..=6 {
        assert!(
            text.contains(&format!("tick {i}")),
            "logpoint {i}: {text:?}"
        );
    }
    assert!(
        !text.contains("tick 7"),
        "nothing ran past the stop: {text:?}"
    );
    s.disconnect();
}

/// #264 against a real delve: at a stop the thread list is the program's
/// goroutines, and selecting a parked one loads its own stack. Needs Go
/// and `dlv`, so it is ignored by default; run it with `--ignored`.
#[test]
#[ignore]
fn delve_lists_goroutines_and_shows_one_s_stack() {
    let (_tmp, main) = go_program(
        "package main\n\nimport (\n\t\"fmt\"\n\t\"time\"\n)\n\n\
         func worker(c chan int) {\n\tv := <-c\n\tfmt.Println(v)\n}\n\n\
         func main() {\n\tc := make(chan int)\n\tgo worker(c)\n\
         \ttime.Sleep(200 * time.Millisecond)\n\tc <- 1\n\
         \ttime.Sleep(100 * time.Millisecond)\n}\n",
    );
    let mut bps = BTreeMap::new();
    bps.insert(main.clone(), vec![SourceBreakpoint::plain(17)]);
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        bps,
    )
    .expect("delve starts");
    let mut output = Vec::new();
    poll_delve_until(&mut s, &mut output, |s| {
        s.current_location.is_some() && s.threads.len() > 1
    });
    let (_, line) = s.current_location.clone().expect("a stop location");
    assert_eq!(line, 17);
    let worker = s
        .threads
        .iter()
        .find(|(_, name)| name.contains("main.worker"))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("the worker goroutine is listed: {:?}", s.threads));
    assert!(
        s.threads.iter().any(|(_, name)| name.contains("main.main")),
        "{:?}",
        s.threads
    );
    s.select_thread(worker);
    poll_delve_until(&mut s, &mut output, |s| {
        s.stack_frames
            .iter()
            .any(|f| f.name.contains("main.worker"))
    });
    let frame = s
        .stack_frames
        .iter()
        .find(|f| f.name.contains("main.worker"))
        .unwrap_or_else(|| panic!("the worker's own stack: {:?}", s.stack_frames));
    assert_eq!(frame.line, 9, "parked on its channel receive");
    assert!(
        // `main.main.gowrap1` is the `go` statement's wrapper, part of the
        // worker's stack; `main.main` itself is the other goroutine's.
        s.stack_frames.iter().all(|f| f.name != "main.main"),
        "the stack is the worker's, not main's: {:?}",
        s.stack_frames
    );
    s.disconnect();
}

/// #264 against a real delve, the first criterion's parity checks:
/// slice, map and struct locals expand to their elements, the debug
/// console evaluates Go, and step in / out / over move where Go does.
/// Needs Go and `dlv`, so it is ignored by default.
#[test]
#[ignore]
fn delve_expands_evaluates_and_steps() {
    let (_tmp, main) = go_program(
        "package main\n\nimport \"fmt\"\n\ntype point struct{ X, Y int }\n\n\
         func double(n int) int {\n\treturn n * 2\n}\n\n\
         func main() {\n\txs := []int{1, 2, 3}\n\tm := map[string]int{\"a\": 1}\n\
         \tp := point{X: 4, Y: 5}\n\td := double(p.X)\n\tfmt.Println(xs, m, p, d)\n}\n",
    );
    let mut bps = BTreeMap::new();
    bps.insert(main.clone(), vec![SourceBreakpoint::plain(15)]);
    let mut s = DapSession::launch_delve(
        &test_dlv(),
        main.parent().unwrap(),
        delve_zero_config_request(&main),
        bps,
    )
    .expect("delve starts");
    let mut out = Vec::new();
    poll_delve_until(&mut s, &mut out, |s| s.lookup_local("p").is_some());
    assert_eq!(s.current_location.clone().map(|l| l.1), Some(15));

    // Each composite local expands to its own children.
    let children = |s: &mut DapSession, out: &mut Vec<String>, name: &str| {
        let r = s.lookup_local(name).expect(name).variables_ref;
        assert!(r > 0, "{name} is expandable");
        s.expand_variable(r);
        poll_delve_until(s, out, |s| s.variables.contains_key(&r));
        s.variables[&r]
            .iter()
            .map(|v| (v.name.clone(), v.value.clone()))
            .collect::<Vec<_>>()
    };
    let xs = children(&mut s, &mut out, "xs");
    assert_eq!(
        xs.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3"],
        "{xs:?}"
    );
    let m = children(&mut s, &mut out, "m");
    assert!(m.iter().any(|(k, v)| k.contains("a") && v == "1"), "{m:?}");
    let p = children(&mut s, &mut out, "p");
    assert!(p.contains(&("X".into(), "4".into())), "{p:?}");
    assert!(p.contains(&("Y".into(), "5".into())), "{p:?}");

    // The debug console evaluates a Go expression in the stopped frame.
    s.evaluate("p.X + len(xs)", "repl");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut result = None;
    while result.is_none() && std::time::Instant::now() < deadline {
        for ev in s.poll() {
            if let DapEvent::Evaluated {
                result: r, success, ..
            } = ev
            {
                result = Some((r, success));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(result, Some((String::from("7"), true)));

    // Step in lands in `double`, step out returns to the call, step over
    // finishes the assignment.
    let step = |s: &mut DapSession, out: &mut Vec<String>, cmd: &str| {
        s.step(cmd);
        poll_delve_until(s, out, |s| {
            s.phase == SessionPhase::Running || s.current_location.is_none()
        });
        poll_delve_until(s, out, |s| s.current_location.is_some());
        s.current_location.clone().map(|l| l.1)
    };
    // Delve's unoptimised build stops on the `func` line first.
    let into = step(&mut s, &mut out, "stepIn");
    assert!(matches!(into, Some(7) | Some(8)), "into double: {into:?}");
    poll_delve_until(&mut s, &mut out, |s| !s.stack_frames.is_empty());
    assert_eq!(
        s.stack_frames.first().map(|f| f.name.as_str()),
        Some("main.double")
    );
    let back = step(&mut s, &mut out, "stepOut");
    assert!(
        matches!(back, Some(15) | Some(16)),
        "back in main: {back:?}"
    );
    if back == Some(15) {
        assert_eq!(step(&mut s, &mut out, "next"), Some(16));
    }
    poll_delve_until(&mut s, &mut out, |s| s.lookup_local("d").is_some());
    assert_eq!(
        s.lookup_local("d").map(|v| v.value.clone()).as_deref(),
        Some("8")
    );
    s.disconnect();
}

/// #1405: `evaluate` responses preserve `body.variablesReference` so structured
/// Watch and Debug Console results can expand into children, while leaf values
/// and failed evaluations carry `variables_ref: 0`.
#[test]
fn evaluate_response_preserves_variables_reference() {
    let structured = json!({
        "type": "response",
        "command": "evaluate",
        "request_seq": 10,
        "success": true,
        "body": {
            "result": "[{'name': 'ann'}]",
            "variablesReference": 7
        }
    });
    assert_eq!(parse_evaluate_variables_ref(&structured), 7);

    let leaf = json!({
        "type": "response",
        "command": "evaluate",
        "request_seq": 11,
        "success": true,
        "body": {
            "result": "42",
            "variablesReference": 0
        }
    });
    assert_eq!(parse_evaluate_variables_ref(&leaf), 0);

    let failed = json!({
        "type": "response",
        "command": "evaluate",
        "request_seq": 12,
        "success": false,
        "message": "NameError",
        "body": { "variablesReference": 99 }
    });
    let mut session = DapSession::launch_with(
        "sh",
        &[String::from("-c"), String::from("sleep 10")],
        Path::new("."),
        json!({"type": "request", "command": "launch", "arguments": {}}),
        BTreeMap::new(),
    )
    .expect("sh spawns");
    session.selected_frame = Some(10);
    session.pending_evals.insert(
        10,
        (
            String::from("watch"),
            String::from("data[\"users\"]"),
            session.inspection,
        ),
    );
    session.pending_evals.insert(
        11,
        (String::from("watch"), String::from("n"), session.inspection),
    );
    session.pending_evals.insert(
        12,
        (
            String::from("watch"),
            String::from("missing"),
            session.inspection,
        ),
    );
    let mut out = Vec::new();
    session.handle_message(structured, false, &mut out);
    session.handle_message(leaf, false, &mut out);
    session.handle_message(failed, false, &mut out);
    session.pending_evals.insert(
        13,
        (
            String::from("repl"),
            String::from("orders"),
            session.inspection,
        ),
    );
    session.load_frame(10);
    session.handle_message(
        json!({
            "type":"response", "command":"evaluate", "success":true,
            "request_seq":13, "body":{"result":"[1]", "variablesReference": 7}
        }),
        false,
        &mut out,
    );
    session.disconnect();
    assert_eq!(
        out,
        vec![
            DapEvent::Evaluated {
                context: String::from("watch"),
                expression: String::from("data[\"users\"]"),
                result: String::from("[{'name': 'ann'}]"),
                success: true,
                variables_ref: 7,
            },
            DapEvent::Evaluated {
                context: String::from("watch"),
                expression: String::from("n"),
                result: String::from("42"),
                success: true,
                variables_ref: 0,
            },
            DapEvent::Evaluated {
                context: String::from("watch"),
                expression: String::from("missing"),
                result: String::from("NameError"),
                success: false,
                variables_ref: 0,
            },
            DapEvent::Evaluated {
                context: String::from("repl"),
                expression: String::from("orders"),
                result: String::from("[1]"),
                success: true,
                variables_ref: 0,
            },
        ]
    );
}

/// Fake adapter advertising `supportsGotoTargetsRequest` (or not) and answering
/// `gotoTargets` / `goto` with a `stopped` (`reason: "goto"`) event at line 7
/// (#1403).
pub(crate) fn goto_targets_session(
    supported: bool,
    empty_targets: bool,
) -> (tempfile::TempDir, PathBuf, PathBuf, DapSession) {
    let targets_json = if empty_targets {
        "[]"
    } else {
        r#"[{"id": 42, "label": "line 7", "line": 7}, {"id": 43, "label": "other"}]"#
    };
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("app.py");
    std::fs::write(&src, "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\nf = 6\ng = 7\n").unwrap();
    let src_s = src.display().to_string().replace('\\', "\\\\");
    let handler = format!(
        r#"    elif c == "stackTrace":
        cur_line = globals().get("_goto_line", 1)
        reply(req, {{"stackFrames": [{{"id": 7, "name": "<module>", "line": cur_line, "column": 1, "source": {{"path": "{src_s}"}}}}], "totalFrames": 1}})
    elif c == "gotoTargets":
        line = req["arguments"]["line"]
        targets = [] if line == 5 else ([{{"id": 43}}] if line == 6 else {targets_json})
        reply(req, {{"targets": targets}})
    elif c == "goto":
        if req["arguments"]["targetId"] == 43:
            send({{"type":"response","request_seq":req["seq"],"command":c,"success":False,"message":"invalid jump"}})
        else:
            reply(req)
            globals()["_goto_line"] = 7
            send({{"type": "event", "event": "stopped", "body": {{"reason": "goto", "threadId": 1}}}})
    elif c == "dataBreakpointInfo":"#
    );
    let mut script = FAKE_DAP.replace("    elif c == \"dataBreakpointInfo\":", &handler);
    if supported {
        script = script.replace(
            r#""supportsHitConditionalBreakpoints": True"#,
            r#""supportsHitConditionalBreakpoints": True, "supportsGotoTargetsRequest": True"#,
        );
    }
    let (log, session) = launch_fake_dap_paused(tmp.path(), &script);
    (tmp, src, log, session)
}

/// #1403: Jump to Cursor sends `gotoTargets` with `{source.path, line: 7}`,
/// then sends `goto` with the first target's `id` and the stopped thread, and
/// the resulting `stopped` (`reason: "goto"`) refreshes `current_location`.
#[test]
fn jump_to_cursor_sends_goto_targets_then_goto_and_moves_location() {
    if python3_missing() {
        return;
    }
    let (_tmp, src, log, mut session) = goto_targets_session(true, false);
    assert_eq!(session.current_location, Some((src.clone(), 1)));
    assert_eq!(session.request_goto_targets(&src, 7), GotoTargetsAsk::Sent);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut saw_goto_stop = false;
    while session.current_location != Some((src.clone(), 7)) || !saw_goto_stop {
        assert!(
            std::time::Instant::now() < deadline,
            "never jumped to line 7: loc={:?}",
            session.current_location
        );
        for ev in session.poll() {
            if matches!(ev, DapEvent::Stopped { ref reason, .. } if reason == "goto") {
                saw_goto_stop = true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let asked = requests(&log);
    let gt = asked
        .iter()
        .find(|q| q["command"] == "gotoTargets")
        .expect("gotoTargets sent");
    assert_eq!(gt["arguments"]["source"]["path"], src.display().to_string());
    assert_eq!(gt["arguments"]["line"], 7);
    let go = asked
        .iter()
        .find(|q| q["command"] == "goto")
        .expect("goto sent");
    assert_eq!(go["arguments"]["threadId"], 1);
    assert_eq!(go["arguments"]["targetId"], 42);
    session.disconnect();
}

/// A fresh inspection can reuse a frame id. A delayed target from a
/// previous inspection must never move execution at this stop.
#[test]
fn jump_to_cursor_ignores_stale_target_after_reselecting_a_frame() {
    if python3_missing() {
        return;
    }
    let (_tmp, src, log, mut session) = goto_targets_session(true, false);
    session.goto_targets_pending = Some((9000, 7));
    session.load_frame(7);
    session.handle_message(
        json!({"type":"response","command":"gotoTargets","request_seq":9000,
        "success":true,"body":{"targets":[{"id":42}]}}),
        false,
        &mut Vec::new(),
    );
    assert!(!session.goto_in_flight());
    session.capabilities = Value::Null;
    assert_eq!(
        session.request_goto_targets(&src, 7),
        GotoTargetsAsk::Unsupported
    );
    session.disconnect();
    assert!(
        requests(&log)
            .iter()
            .all(|r| r["command"] != "goto" && r["command"] != "gotoTargets")
    );
}

/// #1403: Jump to Cursor retires pending `stepInTargets` lookups, blocks
/// overlapping Step Into Target / Run to Cursor / second jumps until the jump
/// settles, and preserves sent `goto` refusal tracking across frame switches.
#[test]
fn jump_to_cursor_coordinates_step_in_targets_frame_switches_and_run_to_cursor() {
    if python3_missing() {
        return;
    }
    let (_tmp, src, _log, mut session) = goto_targets_session(true, false);
    session.capabilities = json!({
        "supportsGotoTargetsRequest": true,
        "supportsStepInTargetsRequest": true,
    });

    // Pending stepInTargets is retired when a jump is requested, and a new
    // stepInTargets request is refused while gotoTargets is pending.
    let orig_inspection = session.inspection;
    session.step_in_targets_pending = Some((8100, orig_inspection));
    assert_eq!(session.request_goto_targets(&src, 7), GotoTargetsAsk::Sent);
    assert!(session.step_in_targets_pending.is_none());
    assert_eq!(
        session.request_step_in_targets(),
        StepInTargetsAsk::JumpInProgress
    );
    let mut events = Vec::new();
    session.handle_message(
        json!({"type":"response","command":"stepInTargets","request_seq":8100,
            "success":true,"body":{"targets":[{"id":1,"label":"f()"}]}}),
        false,
        &mut events,
    );
    assert!(events.is_empty(), "retired stepInTargets must be ignored");

    // Once `goto` is sent, switching frames preserves ownership of it:
    // overlapping jumps and Run to Cursor stay blocked, and refusal still fires.
    session.goto_targets_pending = None;
    session.goto_state = GotoState::AwaitingResponse { seq: 8200, line: 6 };
    session.load_frame(7);
    assert_eq!(
        session.request_goto_targets(&src, 7),
        GotoTargetsAsk::InProgress
    );
    assert_eq!(
        session.request_step_in_targets(),
        StepInTargetsAsk::JumpInProgress
    );
    session.run_to_cursor(&src, 4);
    assert!(session.run_to.is_none(), "run_to must not arm during goto");
    session.handle_message(
        json!({"type":"response","command":"goto","request_seq":8200,
            "success":false,"message":"invalid"}),
        false,
        &mut events,
    );
    assert!(
        matches!(events.as_slice(), [DapEvent::GotoRejected { line: 6 }]),
        "frame switch must not drop goto refusal: {events:?}"
    );
    assert!(!session.goto_in_flight());

    // A successful `goto` response keeps guarding until the resulting `stopped`
    // event reconciles the new pause, and a stale stepInTargets reply after
    // that stop is ignored.
    session.goto_state = GotoState::AwaitingResponse { seq: 8201, line: 7 };
    events.clear();
    session.handle_message(
        json!({"type":"response","command":"goto","request_seq":8201,"success":true}),
        false,
        &mut events,
    );
    assert_eq!(session.goto_state, GotoState::AwaitingStop);
    assert_eq!(
        session.request_goto_targets(&src, 7),
        GotoTargetsAsk::InProgress
    );
    session.run_to_cursor(&src, 4);
    assert!(
        session.run_to.is_none(),
        "run_to must not arm while awaiting goto stop"
    );
    session.step_in_targets_pending = Some((8300, orig_inspection));
    session.handle_message(
        json!({"type":"event","event":"stopped","body":{"reason":"goto","threadId":1}}),
        false,
        &mut events,
    );
    assert_eq!(session.goto_state, GotoState::Idle);
    assert!(session.step_in_targets_pending.is_none());
    events.clear();
    session.handle_message(
        json!({"type":"response","command":"stepInTargets","request_seq":8300,
            "success":true,"body":{"targets":[]}}),
        false,
        &mut events,
    );
    assert!(events.is_empty(), "post-stop stepInTargets must be ignored");
    session.disconnect();
}

/// #1403 negative: without `supportsGotoTargetsRequest`, Jump to Cursor
/// reports `Unsupported` and sends nothing.
#[test]
fn jump_to_cursor_without_capability_sends_nothing() {
    if python3_missing() {
        return;
    }
    let (_tmp, src, log, mut session) = goto_targets_session(false, false);
    assert_eq!(
        session.request_goto_targets(&src, 7),
        GotoTargetsAsk::Unsupported
    );
    session.step("next");
    poll_until(&mut session, &log, |qs| {
        qs.iter().any(|q| q["command"] == "next")
    });
    assert!(
        !requests(&log)
            .iter()
            .any(|q| q["command"] == "gotoTargets" || q["command"] == "goto"),
        "{:?}",
        requests(&log)
    );
    session.disconnect();
}

/// #1404: a `noDebug: true` session skips every breakpoint request — neither
/// `setBreakpoints`, `setFunctionBreakpoints`, `setExceptionBreakpoints`, nor
/// mid-session updates or `run_to_cursor` are sent, while `configurationDone`
/// still completes the handshake.
#[test]
fn no_debug_session_skips_all_breakpoint_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("requests.log");
    let init_ev = r#"{"seq":1,"type":"event","event":"initialized"}"#;
    let script = format!(
        "printf 'Content-Length: %d\\r\\n\\r\\n%s' {} '{}'; cat > '{}'",
        init_ev.len(),
        init_ev,
        log.display()
    );
    let mut bps = BTreeMap::new();
    bps.insert(PathBuf::from("/app.py"), vec![SourceBreakpoint::plain(5)]);
    let launch = json!({
        "type": "request",
        "command": "launch",
        "arguments": { "program": "/app.py", "noDebug": true }
    });
    let mut session =
        DapSession::launch_with("sh", &[String::from("-c"), script], tmp.path(), launch, bps)
            .expect("sh spawns");
    assert!(session.no_debug);
    session.set_function_breakpoints(vec![String::from("main")]);
    session.set_exception_filters(vec![String::from("uncaught")]);

    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "noDebug session reaches Running after initialized",
        || {
            session.poll();
            session.phase == SessionPhase::Running
        },
    );
    // Mid-session breakpoint / exception / run-to-cursor calls must stay silent.
    session.update_breakpoints(Path::new("/app.py"), &[SourceBreakpoint::plain(9)]);
    session.set_function_breakpoints(vec![String::from("helper")]);
    session.set_exception_filters(vec![String::from("raised")]);
    session.run_to_cursor(Path::new("/app.py"), 12);
    session.disconnect();
    drop(session);

    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "requests log flushed",
        || {
            std::fs::read_to_string(&log)
                .map(|s| s.contains("disconnect"))
                .unwrap_or(false)
        },
    );
    let wire = std::fs::read_to_string(&log).unwrap();
    assert!(wire.contains("\"command\":\"launch\""), "{wire}");
    assert!(wire.contains("\"noDebug\":true"), "{wire}");
    assert!(wire.contains("\"command\":\"configurationDone\""), "{wire}");
    assert!(
        !wire.contains("setBreakpoints"),
        "noDebug session must never send setBreakpoints: {wire}"
    );
    assert!(!wire.contains("setDataBreakpoints"), "{wire}");
    assert!(!wire.contains("continue"), "{wire}");
    assert!(
        !wire.contains("setFunctionBreakpoints"),
        "noDebug session must never send setFunctionBreakpoints: {wire}"
    );
    assert!(
        !wire.contains("setExceptionBreakpoints"),
        "noDebug session must never send setExceptionBreakpoints: {wire}"
    );
}

/// #1403: when `gotoTargets` returns no targets, `DapEvent::GotoRejected` is
/// emitted and no `goto` request is sent.
#[test]
fn jump_to_cursor_with_no_targets_emits_rejected_and_skips_goto() {
    if python3_missing() {
        return;
    }
    let (_tmp, src, log, mut session) = goto_targets_session(true, true);
    assert_eq!(session.request_goto_targets(&src, 7), GotoTargetsAsk::Sent);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut rejected = false;
    while !rejected {
        assert!(std::time::Instant::now() < deadline, "no GotoRejected");
        for ev in session.poll() {
            if matches!(ev, DapEvent::GotoRejected { line: 7 }) {
                rejected = true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !requests(&log).iter().any(|q| q["command"] == "goto"),
        "no goto when targets empty"
    );
    session.disconnect();
}

/// End to end against a real delve: stopping a session at a breakpoint,
/// or letting the program run to its end, leaves no `__debug_bin` in the
/// package folder (#1206). Needs Go and `dlv`; run it with `--ignored`.
#[test]
#[ignore]
fn delve_leaves_no_debug_binary_in_the_package() {
    let (tmp, main) = go_program(
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tx := 41\n\tx++\n\tfmt.Println(x)\n}\n",
    );
    let leftovers = || {
        std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("__debug_bin"))
            .collect::<Vec<_>>()
    };
    for stop_at_breakpoint in [true, false] {
        let mut bps = BTreeMap::new();
        if stop_at_breakpoint {
            bps.insert(main.clone(), vec![SourceBreakpoint::plain(7)]);
        }
        let mut s = DapSession::launch_delve(
            &test_dlv(),
            main.parent().unwrap(),
            delve_zero_config_request(&main),
            bps,
        )
        .expect("delve starts");
        let want = if stop_at_breakpoint {
            SessionPhase::Stopped
        } else {
            SessionPhase::Terminated
        };
        let mut output = Vec::new();
        poll_delve_until(&mut s, &mut output, |s| s.phase == want);
        assert_eq!(s.phase, want);
        s.disconnect();
        drop(s);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(leftovers().is_empty(), "left behind: {:?}", leftovers());
    }
}

/// #1390: a Python worker must run independently of its parent's debug
/// session. A breakpoint in the worker must not strand the parent in
/// join(). Bound both waits so a regression also cleans up the children.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy on CPython 3.14)"]
fn launches_debugpy_with_multiprocessing_and_subprocess() {
    let python = crate::dap::install::ensure_debug_venv().expect("provision debug venv");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let script = root.join("work.py");
    std::fs::write(
        &script,
        r#"import multiprocessing as mp
import subprocess, sys

def work(n):
    print("child computed", n*n, flush=True)

if __name__ == "__main__":
    child = mp.get_context("spawn").Process(target=work, args=(7,))
    child.start()
    child.join(12)
    if child.is_alive():
        child.kill()
        child.join()
    assert child.exitcode == 0
    result = subprocess.run([sys.executable, "-c", "print(6*7)"],
                            capture_output=True, text=True, check=True, timeout=12)
    print("parent got", result.stdout.strip(), flush=True)
"#,
    )
    .unwrap();
    let mut session = DapSession::launch(
        &python.to_string_lossy(),
        &["-m".into(), "debugpy.adapter".into()],
        &root,
        &script,
        &python,
        BTreeMap::from([(script.clone(), vec![SourceBreakpoint::plain(5)])]),
        false,
    )
    .unwrap();
    let mut output = String::new();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(15),
        "the parent and both Python children to finish",
        || {
            for event in session.poll() {
                if let DapEvent::Output { text, .. } = event {
                    output.push_str(&text);
                }
            }
            matches!(
                session.phase,
                SessionPhase::Terminated | SessionPhase::Stopped
            )
        },
    );
    let phase = session.phase;
    session.disconnect();
    assert_eq!(phase, SessionPhase::Terminated, "{output}");
    assert!(output.contains("child computed 49"), "{output}");
    assert!(output.contains("parent got 42"), "{output}");
}

/// #1404: exercise the configured working directory, environment file and
/// arguments through a real adapter, with a breakpoint on the print line.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy on CPython 3.14)"]
fn launches_debugpy_without_debugging() {
    use crate::dap::configs::{SubstCtx, debugpy_request, parse_launch_json, resolve};
    let python = crate::dap::install::ensure_debug_venv().expect("provision debug venv");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let script = root.join("work.py");
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::write(root.join("data/count"), "49").unwrap();
    std::fs::write(root.join(".env"), "MODE=dev\n").unwrap();
    std::fs::write(
        &script,
        "import os, sys\nprint(os.environ['MODE'], sys.argv[1], open('count').read())\n",
    )
    .unwrap();
    let mut cfg = parse_launch_json(
        r#"[{"name":"Work","type":"debugpy","program":"${workspaceFolder}/work.py",
             "cwd":"data","envFile":".env","args":["two words"],"stopOnEntry":true}]"#,
        ".vscode/launch.json",
    )
    .remove(0);
    cfg.no_debug = true;
    let rc = resolve(
        &cfg,
        &SubstCtx {
            workspace_folder: root.clone(),
            file: Some(script.clone()),
            inputs: Default::default(),
            folders: Vec::new(),
        },
    )
    .unwrap();
    let mut session = DapSession::launch_with(
        &python.to_string_lossy(),
        &["-m".into(), "debugpy.adapter".into()],
        &root,
        debugpy_request(&rc, &python),
        BTreeMap::from([(script, vec![SourceBreakpoint::plain(2)])]),
    )
    .unwrap();
    let mut output = String::new();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "debugpy exits without stopping",
        || {
            for event in session.poll() {
                match event {
                    DapEvent::Stopped { .. } => panic!("noDebug launch stopped"),
                    DapEvent::Output { text, .. } => output.push_str(&text),
                    _ => {}
                }
            }
            session.phase == SessionPhase::Terminated
        },
    );
    assert!(output.contains("dev two words 49"), "{output}");
    session.disconnect();
}

/// End-to-end against a real debugpy adapter: launch a script with a
/// breakpoint and confirm the session reaches `Stopped` at that line.
/// Ignored by default — needs `~/.croft/debug-venv` (uv + debugpy on 3.14);
/// run with `cargo test --bin croft -- --ignored launches_debugpy`.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy on CPython 3.14)"]
fn launches_debugpy_and_stops_at_breakpoint() {
    use std::io::Write;
    let py = crate::dap::install::ensure_debug_venv().expect("provision debug venv");
    let mut f = tempfile::Builder::new().suffix(".py").tempfile().unwrap();
    writeln!(f, "x = 1\ny = 2\nz = x + y\nprint(z)").unwrap();
    // Canonicalize so our breakpoint path matches debugpy's (macOS resolves
    // /var -> /private/var; an unresolved path would never bind).
    let path = f.path().canonicalize().unwrap();

    let mut bps = BTreeMap::new();
    bps.insert(path.clone(), vec![SourceBreakpoint::plain(3)]); // break on `z = x + y`
    let mut sess = DapSession::launch(
        &py.to_string_lossy(),
        &["-m".to_string(), "debugpy.adapter".to_string()],
        path.parent().unwrap(),
        &path,
        &py,
        bps,
        false,
    )
    .unwrap();

    let mut stopped = false;
    for _ in 0..100 {
        for ev in sess.poll() {
            if matches!(ev, DapEvent::Stopped { .. }) {
                stopped = true;
            }
        }
        if sess.current_location.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    sess.disconnect();

    assert!(stopped, "expected a `stopped` event from debugpy");
    let (_loc, line) = sess.current_location.clone().expect("a paused location");
    assert_eq!(line, 3, "should pause on the breakpoint line");
}

/// End-to-end against the real vscode-js-debug server: launch a Node script
/// with a breakpoint and confirm the multi-session handshake (parent ->
/// `startDebugging` -> child) reaches `Stopped` at that line. Ignored by
/// default — needs `node` + `~/.croft/js-debug`; run with
/// `cargo test --bin croft -- --ignored launches_js_debug`.
#[test]
#[ignore = "requires node + ~/.croft/js-debug (vscode-js-debug server)"]
fn launches_js_debug_and_stops_at_breakpoint() {
    use std::io::Write;
    let node = crate::dap::install::node_program().expect("node on PATH");
    let server = crate::dap::install::ensure_js_debug().expect("provision js-debug");
    let mut f = tempfile::Builder::new().suffix(".js").tempfile().unwrap();
    writeln!(
        f,
        "const a = 1;\nconst b = 2;\nconst c = a + b;\nconsole.log(c);"
    )
    .unwrap();
    let path = f.path().canonicalize().unwrap();

    let mut bps = BTreeMap::new();
    bps.insert(path.clone(), vec![SourceBreakpoint::plain(3)]); // break on `const c = a + b`
    let mut sess =
        DapSession::launch_js(&node, &server, path.parent().unwrap(), &path, bps, false).unwrap();

    let mut stopped = false;
    for _ in 0..200 {
        for ev in sess.poll() {
            if matches!(ev, DapEvent::Stopped { .. }) {
                stopped = true;
            }
        }
        if sess.current_location.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    sess.disconnect();

    assert!(
        stopped,
        "expected a `stopped` event from js-debug's child session"
    );
    let (_loc, line) = sess.current_location.clone().expect("a paused location");
    assert_eq!(line, 3, "should pause on the breakpoint line");
}

/// End-to-end: at a breakpoint, the inspection chain (stackTrace -> scopes ->
/// variables) populates the call stack and the locals. Break on line 3 of
/// `x=1; y=2; z=x+y; print(z)`, where `x` and `y` are already bound.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy on CPython 3.14)"]
fn inspection_chain_populates_stack_and_locals() {
    use std::io::Write;
    let py = crate::dap::install::ensure_debug_venv().expect("provision debug venv");
    let mut f = tempfile::Builder::new().suffix(".py").tempfile().unwrap();
    writeln!(f, "x = 1\ny = 2\nz = x + y\nprint(z)").unwrap();
    let path = f.path().canonicalize().unwrap();
    let mut bps = BTreeMap::new();
    bps.insert(path.clone(), vec![SourceBreakpoint::plain(3)]);
    let mut sess = DapSession::launch(
        &py.to_string_lossy(),
        &["-m".to_string(), "debugpy.adapter".to_string()],
        path.parent().unwrap(),
        &path,
        &py,
        bps,
        false,
    )
    .unwrap();

    // Poll until the variables for some scope have arrived (the chain runs
    // across several polls: stackTrace -> scopes -> variables).
    let mut have_locals = false;
    for _ in 0..200 {
        sess.poll();
        let names: Vec<&str> = sess
            .variables
            .values()
            .flatten()
            .map(|v| v.name.as_str())
            .collect();
        if names.contains(&"x") && names.contains(&"y") {
            have_locals = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let frames = sess.stack_frames.clone();
    let xy: Vec<(String, String)> = sess
        .variables
        .values()
        .flatten()
        .filter(|v| v.name == "x" || v.name == "y")
        .map(|v| (v.name.clone(), v.value.clone()))
        .collect();
    sess.disconnect();

    assert!(
        !frames.is_empty(),
        "call stack must be populated at the stop"
    );
    assert!(have_locals, "locals x and y must arrive via the chain");
    assert!(xy.contains(&("x".to_string(), "1".to_string())));
    assert!(xy.contains(&("y".to_string(), "2".to_string())));
    // Hover-to-evaluate lookup resolves a loaded local by name.
    let x = sess.lookup_local("x").expect("lookup_local should find x");
    assert_eq!(x.value, "1");
    assert!(sess.lookup_local("nonexistent").is_none());
}

/// End-to-end through croft's shared session machinery with a SECOND adapter
/// (lldb-dap), proving `launch_with` is adapter-agnostic: compile a tiny C
/// program, launch it under lldb-dap, and confirm the session progresses to
/// termination. (Breakpoint binding needs a permitted macOS `debugserver`,
/// so this asserts the launch/run/teardown flow, not a stop.)
#[test]
#[ignore = "requires lldb-dap (Xcode Command Line Tools) + cc"]
fn lldb_dap_session_launches_via_shared_machinery() {
    use std::io::Write;
    let adapter = "/Library/Developer/CommandLineTools/usr/bin/lldb-dap";
    if !std::path::Path::new(adapter).is_file() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("m.c");
    let mut f = std::fs::File::create(&src).unwrap();
    writeln!(f, "#include <stdio.h>\nint main(){{\n  int x=41;\n  x++;\n  printf(\"%d\\n\", x);\n  return 0;\n}}").unwrap();
    let bin = dir.path().join("m.dbg");
    let ok = std::process::Command::new("cc")
        .args([
            "-g",
            "-O0",
            src.to_str().unwrap(),
            "-o",
            bin.to_str().unwrap(),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(ok, "cc must compile the test program");

    let mut sess = DapSession::launch_with(
        adapter,
        &[],
        dir.path(),
        lldb_launch_request(&bin, false),
        BTreeMap::new(),
    )
    .unwrap();

    let mut terminated = false;
    for _ in 0..200 {
        for ev in sess.poll() {
            if matches!(ev, DapEvent::Terminated) {
                terminated = true;
            }
        }
        if terminated {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    sess.disconnect();
    assert!(
        terminated,
        "lldb-dap session must launch and run to completion via launch_with"
    );
}

/// Regression: a breakpoint set via a NON-canonical (symlinked) path must
/// still bind, and debugpy must echo back the SAME path we launched with
/// (not the canonical `realpath`). This is why croft does NOT canonicalize:
/// debugpy keys breakpoints and reports `stackTrace` source paths by the
/// path it was launched with, so `current_location` matches the editor's
/// open path and the gutter triangle renders. Canonicalizing the launch path
/// would make debugpy report the canonical path and break that match.
/// (macOS `/tmp` is itself a symlink to `/private/tmp`, exercising the
/// `/var`-style case too.)
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy on CPython 3.14)"]
fn binds_breakpoint_set_via_symlinked_path() {
    use std::io::Write;
    let py = crate::dap::install::ensure_debug_venv().expect("provision debug venv");
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let mut f = std::fs::File::create(real.join("m.py")).unwrap();
    writeln!(f, "a = 1\nb = 2\nc = a + b\nprint(c)").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // Open the file through the symlinked directory: NOT canonical.
    let via_link = link.join("m.py");
    assert_ne!(
        via_link,
        via_link.canonicalize().unwrap(),
        "test setup: path must be non-canonical"
    );

    let mut bps = BTreeMap::new();
    bps.insert(via_link.clone(), vec![SourceBreakpoint::plain(3)]);
    let mut sess = DapSession::launch(
        &py.to_string_lossy(),
        &["-m".to_string(), "debugpy.adapter".to_string()],
        &link,
        &via_link,
        &py,
        bps,
        false,
    )
    .unwrap();

    let mut stopped = false;
    for _ in 0..100 {
        for ev in sess.poll() {
            if matches!(ev, DapEvent::Stopped { .. }) {
                stopped = true;
            }
        }
        if sess.current_location.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    sess.disconnect();
    assert!(
        stopped,
        "breakpoint via symlinked path must still bind+stop"
    );
    let (loc, line) = sess.current_location.clone().expect("a paused location");
    assert_eq!(line, 3);
    // debugpy echoes the launched (symlinked) path, NOT the canonical one.
    assert_eq!(loc, via_link, "debugpy must report the path as launched");
}

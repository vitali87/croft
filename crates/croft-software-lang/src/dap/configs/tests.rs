//! The launch configurations' own tests, moved out of configs.rs (#2062).

use super::*;

fn ctx() -> SubstCtx {
    SubstCtx {
        workspace_folder: PathBuf::from("/work/proj"),
        file: Some(PathBuf::from("/work/proj/src/main.py")),
        ..Default::default()
    }
}

fn config(json_text: &str) -> DebugConfig {
    parse_launch_json(json_text, ".vscode/launch.json")
        .into_iter()
        .next()
        .expect("one config")
}

/// Parses VS Code objects, bare arrays, JSONC, defaults, invalid-entry skipping,
/// and `.croft` over `.vscode` discovery precedence.
#[test]
fn parses_and_discovers_launch_json_configs() {
    let vscode = r#"{
  // launch.json allows comments
  "version": "0.2.0",
  "configurations": [
    { "name": "Run API", "type": "python", "request": "launch", "program": "api.py", },
  ],
}"#;
    let cfgs = parse_launch_json(vscode, ".vscode/launch.json");
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].name, "Run API");
    assert_eq!(cfgs[0].request, RequestKind::Launch);

    let bare = r#"[ { "name": "A", "type": "lldb", "request": "attach", "pid": 1 } ]"#;
    let cfgs = parse_launch_json(bare, ".croft/launch.json");
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].request, RequestKind::Attach);

    let skipped = r#"{ "configurations": [
        { "type": "python", "program": "a.py" },
        { "name": "no type" },
        { "name": "ok", "type": "node", "program": "s.js" }
    ]}"#;
    let cfgs = parse_launch_json(skipped, ".vscode/launch.json");
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].name, "ok");
    assert_eq!(cfgs[0].request, RequestKind::Launch);

    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"[ { "name": "Serve", "type": "python", "program": "croft.py" } ]"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Serve", "type": "python", "program": "vscode.py" },
            { "name": "Worker", "type": "node", "program": "w.js" }
        ]}"#,
    )
    .unwrap();
    let cfgs = discover_configs(tmp.path());
    assert_eq!(cfgs.len(), 2);
    assert_eq!(cfgs[0].name, "Serve");
    assert_eq!(cfgs[0].source, ".croft/launch.json");
    assert_eq!(cfgs[0].raw["program"], "croft.py");
    assert_eq!(cfgs[1].name, "Worker");
}

/// Maps all supported adapter and browser types (#1410) and rejects unknown
/// types with a diagnostic listing supported adapters.
#[test]
fn maps_adapter_families_browser_types_and_rejects_unknown_types() {
    use AdapterKind::*;
    for (t, adapter, browser) in [
        ("python", Some(Debugpy), None),
        ("debugpy", Some(Debugpy), None),
        ("lldb", Some(LldbDap), None),
        ("cppdbg", Some(LldbDap), None),
        ("node", Some(JsDebug), None),
        ("pwa-node", Some(JsDebug), None),
        ("node-terminal", Some(JsDebug), None),
        ("go", Some(Delve), None),
        ("chrome", Some(JsDebug), Some("pwa-chrome")),
        ("pwa-chrome", Some(JsDebug), Some("pwa-chrome")),
        ("msedge", Some(JsDebug), Some("pwa-msedge")),
        ("pwa-msedge", Some(JsDebug), Some("pwa-msedge")),
        ("firefox", None, None),
    ] {
        assert_eq!(adapter_for_type(t), adapter, "adapter_for_type({t})");
        assert_eq!(browser_type(t), browser, "browser_type({t})");
    }

    let java_err = resolve(
        &config(r#"[{ "name": "J", "type": "java", "program": "Main.java" }]"#),
        &ctx(),
    )
    .unwrap_err();
    assert!(java_err.contains("unsupported type \"java\""), "{java_err}");
    assert!(
        java_err.contains("go"),
        "the supported list names go: {java_err}"
    );

    let ff_err = resolve(
        &config(r#"[{ "name": "F", "type": "firefox", "url": "http://localhost" }]"#),
        &ctx(),
    )
    .unwrap_err();
    assert!(ff_err.contains("unsupported type \"firefox\""), "{ff_err}");
}

/// Resolves mapped fields, relative/absolute `cwd`, verbatim extra passthrough,
/// and `${command:pickProcess}` (#250).
#[test]
fn resolve_maps_fields_cwd_and_pick_process() {
    let cfg = config(
        r#"[{
            "name": "API",
            "type": "python",
            "request": "launch",
            "program": "${workspaceFolder}/api.py",
            "args": ["--port", 8080],
            "env": { "MODE": "dev", "RETRIES": 3 },
            "cwd": "${workspaceFolder}",
            "preLaunchTask": "build",
            "postDebugTask": "cleanup",
            "stopOnEntry": true,
            "justMyCode": true,
            "subProcess": "${workspaceFolderBasename}"
        }]"#,
    );
    let rc = resolve(&cfg, &ctx()).unwrap();
    assert_eq!(rc.program.as_deref(), Some("/work/proj/api.py"));
    assert_eq!(rc.args, ["--port", "8080"]);
    assert_eq!(rc.env["MODE"], "dev");
    assert_eq!(rc.env["RETRIES"], "3");
    assert_eq!(rc.cwd.as_deref(), Some(Path::new("/work/proj")));
    assert_eq!(rc.pre_launch_task.as_deref(), Some("build"));
    assert_eq!(rc.post_debug_task.as_deref(), Some("cleanup"));
    assert!(!rc.extra.contains_key("postDebugTask"));
    assert!(rc.stop_on_entry);
    assert_eq!(rc.extra["justMyCode"], json!(true));
    assert_eq!(rc.extra["subProcess"], json!("proj"));
    assert!(!rc.extra.contains_key("program"));

    for (raw_cwd, expected) in [("backend", "/work/proj/backend"), ("/srv/app", "/srv/app")] {
        let text = format!(
            r#"[{{ "name": "R", "type": "python", "program": "a.py", "cwd": "{raw_cwd}" }}]"#
        );
        let rc = resolve(&config(&text), &ctx()).unwrap();
        assert_eq!(rc.cwd.as_deref(), Some(Path::new(expected)), "{raw_cwd}");
    }

    let pick = resolve(
        &config(
            r#"[{ "name": "Attach", "type": "lldb", "request": "attach",
                  "processId": "${command:pickProcess}" }]"#,
        ),
        &ctx(),
    )
    .expect("pickProcess resolves");
    assert!(pick.pick_process);
    assert_eq!(pick.process_id, None);
    assert!(!pick.extra.contains_key("processId"));

    let literal = resolve(
        &config(
            r#"[{ "name": "Attach", "type": "lldb", "request": "attach", "processId": 4242 }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert!(!literal.pick_process);
    assert_eq!(literal.process_id, Some(4242));
}

/// Substitutes workspace, file, env, and named multi-root folder variables
/// (#1425) and errors loudly on unknown, unset, or unavailable variables.
#[test]
fn substitutes_workspace_file_env_and_named_folder_variables() {
    let c = ctx();
    for (input, expected) in [
        ("${workspaceFolder}/bin", "/work/proj/bin"),
        ("${workspaceFolderBasename}", "proj"),
        ("${file}", "/work/proj/src/main.py"),
        ("${fileBasename}", "main.py"),
        ("${fileBasenameNoExtension}", "main"),
        ("${fileDirname}", "/work/proj/src"),
        ("${fileExtname}", ".py"),
        ("a ${fileBasename} b ${fileBasename}", "a main.py b main.py"),
        ("plain", "plain"),
        ("odd ${file", "odd ${file"),
    ] {
        assert_eq!(substitute(input, &c).unwrap(), expected, "{input}");
    }

    // SAFETY: test-only env mutation, name is unique to this test.
    unsafe { std::env::set_var("CROFT_TEST_SUBST_VAR", "xyz") };
    assert_eq!(
        substitute("${env:CROFT_TEST_SUBST_VAR}", &c).unwrap(),
        "xyz"
    );
    let err = substitute("${env:CROFT_TEST_UNSET_VAR}", &c).unwrap_err();
    assert!(err.contains("CROFT_TEST_UNSET_VAR"), "{err}");
    let err = substitute("${command:pickProcess}", &c).unwrap_err();
    assert!(err.contains("command:pickProcess"), "{err}");

    let no_file = SubstCtx {
        workspace_folder: PathBuf::from("/w"),
        ..Default::default()
    };
    assert!(substitute("${fileBasename}", &no_file).is_err());
    for name in ["${relativeFile}", "${lineNumber}", "${selectedText}"] {
        assert!(substitute(name, &no_file).is_err());
    }

    let roots = [PathBuf::from("/multi/api"), PathBuf::from("/multi/web")];
    let named = SubstCtx {
        workspace_folder: roots[0].clone(),
        folders: workspace_folders(roots.iter().map(PathBuf::as_path)),
        ..Default::default()
    };
    assert_eq!(
        substitute("${workspaceFolder:web}/main.py", &named).unwrap(),
        "/multi/web/main.py"
    );
    assert_eq!(
        substitute("${workspaceFolder}", &named).unwrap(),
        "/multi/api"
    );
    assert_eq!(
        substitute("${workspaceFolder:docs}/x", &named).unwrap_err(),
        "${workspaceFolder:docs}: no workspace folder is named \"docs\""
    );
}

/// #967: predefined variables `${relativeFile}`, `${relativeFileDirname}`,
/// `${fileWorkspaceFolder}`, `${fileDirnameBasename}`, `${lineNumber}`,
/// `${selectedText}`, `${userHome}`, and `${/}` all resolve from `SubstCtx`.
#[test]
fn predefined_variables_expand_relative_file_line_selection_home_and_slash() {
    let c = SubstCtx {
        workspace_folder: PathBuf::from("/work/proj"),
        file: Some(PathBuf::from("/work/proj/src/pkg/main.py")),
        folders: vec![
            (String::from("proj"), PathBuf::from("/work/proj")),
            (String::from("pkg"), PathBuf::from("/work/proj/src/pkg")),
        ],
        line_number: Some(17),
        selected_text: Some(String::from("foo_bar")),
        ..Default::default()
    };
    assert_eq!(
        substitute("${fileWorkspaceFolder}", &c).unwrap(),
        "/work/proj/src/pkg"
    );
    assert_eq!(substitute("${relativeFile}", &c).unwrap(), "main.py");
    assert_eq!(substitute("${relativeFileDirname}", &c).unwrap(), ".");
    assert_eq!(substitute("${fileDirnameBasename}", &c).unwrap(), "pkg");
    assert_eq!(substitute("${lineNumber}", &c).unwrap(), "17");
    assert_eq!(substitute("${selectedText}", &c).unwrap(), "foo_bar");
    assert_eq!(
        substitute("${/}", &c).unwrap(),
        std::path::MAIN_SEPARATOR_STR
    );
    let single = SubstCtx {
        workspace_folder: PathBuf::from("/work/proj"),
        file: Some(PathBuf::from("/work/proj/src/pkg/main.py")),
        ..Default::default()
    };
    assert_eq!(
        substitute("${relativeFile}", &single).unwrap(),
        format!(
            "src{}pkg{}main.py",
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        )
    );
    assert_eq!(
        substitute("${relativeFileDirname}", &single).unwrap(),
        format!("src{}pkg", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(substitute("${selectedText}", &single).unwrap(), "");
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
        && !home.is_empty()
    {
        assert_eq!(substitute("${userHome}", &single).unwrap(), home);
    }
}

/// Parses `.env` files (comments, `export`, quotes, escapes, multiline values,
/// `${VAR}` expansion; #1389) and merges `envFile` underneath explicit `env`.
#[test]
fn env_file_parsing_expansion_and_config_merge() {
    let basic =
        parse_env_file("# a comment\n\nexport A=1\nB = spaced \nC='sq'\nnot a pair\nBAD KEY=x\n");
    assert_eq!(basic["A"], "1");
    assert_eq!(basic["B"], "spaced");
    assert_eq!(basic["C"], "sq");
    assert!(!basic.contains_key("not a pair"));
    assert!(!basic.contains_key("BAD KEY"));

    let process = |name: &str| (name == "HOME").then(|| String::from("/home/u"));
    let expanded = parse_env_file_in(
        "A=/x\nB=${A}/src\nP=${HOME}/data\nC=${MISSING}x\nD=${MISSING:-fallback}\n\
         E=\"${A}:\\t\"\nF='${A}'\nG=${A\n",
        process,
    );
    for (key, expected, msg) in [
        ("B", "/x/src", "earlier file var"),
        ("P", "/home/u/data", "process env var"),
        ("C", "x", "missing expands empty"),
        ("D", "fallback", "default fallback"),
        ("E", "/x:\t", "double quotes expand and unescape"),
        ("F", "${A}", "single quotes are literal"),
        ("G", "${A", "an unterminated reference stays"),
    ] {
        assert_eq!(expanded[key], expected, "{key}: {msg}");
    }

    let complex = parse_env_file_in(
        "PORT=8000 # dev port\nHASH=a#b\nBLANK= # nothing\n\
         GREETING=\"hello\\nworld\" # greeting\n\
         QUOTE=\"say \\\"hi\\\"\"\n\
         KEY=\"-----BEGIN-----\nabc\n-----END-----\"\nAFTER=1\n\
         LITERAL='a # b'\nRAW='a\\nb'\nOPEN=\"never closed\n",
        |_| None,
    );
    for (key, expected) in [
        ("PORT", "8000"),
        ("HASH", "a#b"),
        ("BLANK", ""),
        ("GREETING", "hello\nworld"),
        ("QUOTE", "say \"hi\""),
        ("KEY", "-----BEGIN-----\nabc\n-----END-----"),
        ("AFTER", "1"),
        ("LITERAL", "a # b"),
        ("RAW", "a\\nb"),
        ("OPEN", "\"never closed"),
    ] {
        assert_eq!(complex[key], expected, "{key}");
    }

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".env"),
        "# comment\nexport FROM_FILE=1\nSHARED=file\nQUOTED=\"a b\"\n",
    )
    .unwrap();
    let cfg = config(
        r#"[{
            "name": "E", "type": "python", "program": "a.py",
            "envFile": "${workspaceFolder}/.env",
            "env": { "SHARED": "config" }
        }]"#,
    );
    let c = SubstCtx {
        workspace_folder: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let rc = resolve(&cfg, &c).unwrap();
    assert_eq!(rc.env["FROM_FILE"], "1");
    assert_eq!(rc.env["QUOTED"], "a b");
    assert_eq!(rc.env["SHARED"], "config", "explicit env wins per key");

    let missing = config(
        r#"[{ "name": "E", "type": "python", "program": "a.py", "envFile": "/nope/.env" }]"#,
    );
    let err = resolve(&missing, &c).unwrap_err();
    assert!(err.contains("/nope/.env"), "{err}");
}

/// Resolves Go/Delve launch modes (default, explicit, `auto` per active file;
/// #264, #1395), local attach, and headless remote attach addressing (#1418).
#[test]
fn delve_config_modes_and_remote_attach() {
    let launch = resolve(
        &config(r#"[{ "name": "G", "type": "go", "request": "launch", "program": "./cmd/app" }]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(launch.kind, AdapterKind::Delve);
    let req = delve_request(&launch);
    assert_eq!(req["command"], "launch");
    assert_eq!(req["arguments"]["mode"], "debug");
    assert_eq!(req["arguments"]["program"], "./cmd/app");

    let test = resolve(
        &config(r#"[{ "name": "T", "type": "go", "request": "launch", "mode": "test", "program": "." }]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(delve_request(&test)["arguments"]["mode"], "test");

    let attach = resolve(
        &config(r#"[{ "name": "A", "type": "go", "request": "attach", "processId": 77 }]"#),
        &ctx(),
    )
    .unwrap();
    let req = delve_request(&attach);
    assert_eq!(req["command"], "attach");
    assert_eq!(req["arguments"]["mode"], "local");
    assert_eq!(req["arguments"]["processId"], 77);
    assert!(req["arguments"].get("stopOnEntry").is_none());

    for (mode, program, active, want_mode, want_program) in [
        (
            "auto",
            "/w/cmd/app",
            "/w/cmd/app/main.go",
            "debug",
            "/w/cmd/app",
        ),
        (
            "auto",
            "/w/pkg/foo_test.go",
            "/w/cmd/app/main.go",
            "test",
            "/w/pkg",
        ),
        (
            "auto",
            "${fileDirname}",
            "/w/pkg/foo_test.go",
            "test",
            "/w/pkg",
        ),
        ("auto", "${fileDirname}", "/w/pkg/foo.go", "debug", "/w/pkg"),
        (
            "exec",
            "/w/bin/app",
            "/w/pkg/foo_test.go",
            "exec",
            "/w/bin/app",
        ),
    ] {
        let cfg = format!(
            r#"[{{ "name": "L", "type": "go", "request": "launch",
                   "mode": "{mode}", "program": "{program}" }}]"#
        );
        let c = SubstCtx {
            file: Some(PathBuf::from(active)),
            ..ctx()
        };
        let req = delve_request(&resolve(&config(&cfg), &c).unwrap());
        assert_eq!(
            req["arguments"]["mode"], want_mode,
            "{mode} {program} ({active})"
        );
        assert_eq!(
            req["arguments"]["program"], want_program,
            "{mode} {program} ({active})"
        );
    }

    let remote = resolve(
        &config(
            r#"[{ "name": "Connect to server", "type": "go", "request": "attach",
                  "mode": "remote", "port": 2345, "host": "10.0.0.5",
                  "substitutePath": [{ "from": "${workspaceFolder}", "to": "/app" }] }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert_eq!(
        delve_remote_address(&remote),
        Some((String::from("10.0.0.5"), 2345))
    );
    let req = delve_request(&remote);
    assert_eq!(req["command"], "attach");
    assert_eq!(req["arguments"]["mode"], "remote");
    assert_eq!(req["arguments"]["substitutePath"][0]["from"], "/work/proj");
    assert!(req["arguments"].get("processId").is_none());

    let local_host = resolve(
        &config(r#"[{ "name": "C", "type": "go", "request": "attach", "mode": "remote", "port": 2345 }]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(
        delve_remote_address(&local_host),
        Some((String::from("127.0.0.1"), 2345))
    );

    for text in [
        r#"[{ "name": "A", "type": "go", "request": "attach", "mode": "remote" }]"#,
        r#"[{ "name": "A", "type": "go", "request": "attach", "processId": 77, "port": 2345 }]"#,
        r#"[{ "name": "A", "type": "go", "request": "launch", "mode": "remote", "port": 2345, "program": "." }]"#,
    ] {
        let rc = resolve(&config(text), &ctx()).unwrap();
        assert_eq!(delve_remote_address(&rc), None, "{text}");
    }
}

/// CodeLLDB's terminal setting maps to lldb-dap, preserving a native
/// runInTerminal value when both are provided (#1032).
#[test]
fn lldb_terminal_setting_requests_a_pty_for_a_launch() {
    let mut rc = resolve(
        &config(r#"[{"name":"CLI","type":"lldb","program":"/work/cli","terminal":"integrated"}]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(lldb_request(&rc)["arguments"]["runInTerminal"], true);
    let mut request = lldb_request(&rc);
    request["arguments"]["preRunCommands"] =
        json!(["settings set target.x86-disassembly-flavor intel"]);
    lldb_terminal_io(&mut request, Path::new("/dev/ttys052")).unwrap();
    assert_eq!(request["arguments"]["runInTerminal"], false);
    assert!(request["arguments"].get("terminal").is_none());
    assert_eq!(
        request["arguments"]["preRunCommands"],
        json!([
            "settings set target.x86-disassembly-flavor intel",
            "settings set target.input-path /dev/ttys052",
            "settings set target.output-path /dev/ttys052",
            "settings set target.error-path /dev/ttys052"
        ])
    );
    assert!(lldb_terminal_io(&mut request, Path::new("/dev/tty\nquit")).is_err());
    request["arguments"]["preRunCommands"] = json!(42);
    assert!(lldb_terminal_io(&mut request, Path::new("/dev/ttys052")).is_err());
    rc.extra.insert("runInTerminal".into(), json!(false));
    assert_eq!(lldb_request(&rc)["arguments"]["runInTerminal"], false);
}

/// Builds debugpy launch requests: `justMyCode` default/override (#1519),
/// explicit and default consoles, module launch, and `python`/`pythonPath` (#864).
#[test]
fn debugpy_launch_request_options_and_interpreter_selection() {
    let default_req = debugpy_request(
        &resolve(
            &config(r#"[{ "name": "API", "type": "python", "program": "/p/api.py" }]"#),
            &ctx(),
        )
        .unwrap(),
        Path::new("/venv/bin/python"),
    );
    assert_eq!(default_req["arguments"]["justMyCode"], true);
    assert_eq!(default_req["arguments"]["subProcess"], false);

    let lib_req = debugpy_request(
        &resolve(
            &config(
                r#"[{ "name": "API", "type": "python", "program": "/p/api.py", "justMyCode": false, "subProcess": true }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
        Path::new("/venv/bin/python"),
    );
    assert_eq!(lib_req["arguments"]["justMyCode"], false);
    assert_eq!(lib_req["arguments"]["subProcess"], true);

    let full = debugpy_request(
        &resolve(
            &config(
                r#"[{
                    "name": "API", "type": "python", "program": "/p/api.py",
                    "args": ["--serve"], "env": { "MODE": "dev" },
                    "console": "integratedTerminal"
                }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
        Path::new("/venv/bin/python"),
    );
    assert_eq!(full["command"], "launch");
    assert_eq!(full["arguments"]["program"], "/p/api.py");
    assert_eq!(full["arguments"]["args"][0], "--serve");
    assert_eq!(full["arguments"]["env"]["MODE"], "dev");
    assert_eq!(full["arguments"]["python"][0], "/venv/bin/python");
    assert_eq!(full["arguments"]["console"], "integratedTerminal");

    let module_req = debugpy_request(
        &resolve(
            &config(
                r#"[{ "name": "T", "type": "python", "module": "pytest", "args": ["-k", "x"] }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
        Path::new("/venv/bin/python"),
    );
    assert_eq!(module_req["arguments"]["module"], "pytest");
    assert_eq!(module_req["arguments"]["console"], "internalConsole");
    assert!(module_req["arguments"].get("program").is_none());

    let own_py = debugpy_request(
        &resolve(
            &config(
                r#"[{ "name": "P", "type": "python", "program": "a.py", "python": "/opt/py/bin/python" }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
        Path::new("/proj/.venv/bin/python"),
    );
    assert_eq!(own_py["arguments"]["python"], "/opt/py/bin/python");

    let legacy_py = debugpy_request(
        &resolve(
            &config(
                r#"[{ "name": "L", "type": "python", "program": "a.py", "pythonPath": "/opt/py/bin/python" }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
        Path::new("/proj/.venv/bin/python"),
    );
    assert!(legacy_py["arguments"].get("python").is_none());
    assert_eq!(legacy_py["arguments"]["pythonPath"], "/opt/py/bin/python");
}

/// Builds debugpy attach `connect` payloads and extracts direct-attach
/// addresses for `connect`/`host`+`port` while keeping `listen`/launch/pid local (#1417).
#[test]
fn debugpy_attach_connect_address_and_negative_cases() {
    let attach_req = debugpy_request(
        &resolve(
            &config(r#"[{ "name": "A", "type": "python", "request": "attach", "port": 5678 }]"#),
            &ctx(),
        )
        .unwrap(),
        Path::new("/venv/bin/python"),
    );
    assert_eq!(attach_req["command"], "attach");
    assert!(attach_req["arguments"].get("subProcess").is_none());
    assert_eq!(attach_req["arguments"]["connect"]["port"], 5678);
    assert_eq!(attach_req["arguments"]["connect"]["host"], "127.0.0.1");

    let attach_address = |cfg: &str| {
        let rc = resolve(&config(cfg), &ctx()).unwrap();
        debugpy_connect_address(&debugpy_request(&rc, Path::new("python3")))
    };
    for (cfg, expected) in [
        (
            r#"[{ "name": "R", "type": "debugpy", "request": "attach",
                  "connect": { "host": "127.0.0.1", "port": 5679 } }]"#,
            Some((String::from("127.0.0.1"), 5679)),
        ),
        (
            r#"[{ "name": "R", "type": "debugpy", "request": "attach",
                  "connect": { "host": "box", "port": "5680" } }]"#,
            Some((String::from("box"), 5680)),
        ),
        (
            r#"[{ "name": "R", "type": "python", "request": "attach",
                  "host": "10.0.0.5", "port": 5678 }]"#,
            Some((String::from("10.0.0.5"), 5678)),
        ),
        (
            r#"[{ "name": "R", "type": "debugpy", "request": "attach", "connect": { "port": 5678 } }]"#,
            Some((String::from("127.0.0.1"), 5678)),
        ),
        (
            r#"[{ "name": "L", "type": "debugpy", "request": "attach", "listen": { "host": "0.0.0.0", "port": 5678 } }]"#,
            None,
        ),
        (
            r#"[{ "name": "P", "type": "debugpy", "request": "launch", "program": "a.py", "connect": { "port": 5678 } }]"#,
            None,
        ),
        (
            r#"[{ "name": "I", "type": "debugpy", "request": "attach", "processId": 4242 }]"#,
            None,
        ),
        (
            r#"[{ "name": "B", "type": "debugpy", "request": "attach", "connect": { "port": 70000 } }]"#,
            None,
        ),
    ] {
        assert_eq!(attach_address(cfg), expected, "{cfg}");
    }
}

/// Discovers `purpose: "debug-test"` Python configs and overlays them onto
/// croft's pytest launch request (#1398).
#[test]
fn debug_test_config_discovery_and_pytest_overlay() {
    let debug_tests = r#"[
        { "name": "Run", "type": "debugpy", "request": "launch", "program": "${file}" },
        { "name": "Debug Tests", "type": "debugpy", "request": "launch",
          "purpose": ["debug-test"], "console": "integratedTerminal",
          "env": { "APP_MODE": "test" }, "justMyCode": false,
          "args": ["--maxfail=1"], "cwd": "${workspaceFolder}/tests",
          "subProcess": true }
    ]"#;
    let cfgs = parse_launch_json(debug_tests, ".vscode/launch.json");
    let found = debug_test_config(&cfgs).expect("finds debug-test config");
    assert_eq!(found.name, "Debug Tests");
    assert!(!is_debug_test_config(&cfgs[0]));
    assert!(is_debug_test_config(&config(
        r#"[{ "name": "T", "type": "python", "purpose": "debug-test" }]"#
    )));

    let non_matching = parse_launch_json(
        r#"[
            { "name": "A", "type": "debugpy", "purpose": ["debug-in-terminal"] },
            { "name": "B", "type": "node", "purpose": ["debug-test"], "program": "x.js" },
            { "name": "C", "type": "debugpy" }
        ]"#,
        ".vscode/launch.json",
    );
    assert!(debug_test_config(&non_matching).is_none());

    let base = crate::dap::session::pytest_debug_launch_request(
        Path::new("/venv/bin/python"),
        Path::new("/work/proj"),
        "test_mode",
    );
    let rc = resolve(found, &ctx()).unwrap();
    let req = with_debug_test_config(base.clone(), &rc);
    let a = &req["arguments"];
    assert_eq!(a["env"]["APP_MODE"], "test");
    assert_eq!(a["cwd"], "/work/proj/tests");
    assert_eq!(a["justMyCode"], false);
    assert_eq!(a["subProcess"], true);
    assert_eq!(a["args"], json!(["-v", "-k", "test_mode", "--maxfail=1"]));
    assert_eq!(a["module"], "pytest");
    assert_eq!(a["console"], "integratedTerminal");
    assert_eq!(a["python"], json!(["/venv/bin/python"]));
    assert!(a.get("purpose").is_none(), "{a}");

    let empty = resolve(
        &config(r#"[{ "name": "T", "type": "debugpy", "purpose": ["debug-test"] }]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(with_debug_test_config(base.clone(), &empty), base);
    assert_eq!(base["arguments"]["subProcess"], false);
}

/// Builds LLDB launch/attach requests (KV env, string pid, program/`waitFor`,
/// `attachCommands`; #1419) and parses `ps` output excluding croft's own pid.
#[test]
fn lldb_launch_attach_targets_and_ps_parsing() {
    let launch_rc = resolve(
        &config(
            r#"[{
                "name": "Bin", "type": "lldb", "program": "/t/debug/app",
                "args": ["--flag"], "env": { "RUST_LOG": "debug" }
            }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    let req = lldb_request(&launch_rc);
    assert_eq!(req["command"], "launch");
    assert_eq!(req["arguments"]["program"], "/t/debug/app");
    assert_eq!(req["arguments"]["env"][0], "RUST_LOG=debug");

    let pid_rc = resolve(
        &config(r#"[{ "name": "At", "type": "lldb", "request": "attach", "processId": "4242" }]"#),
        &ctx(),
    )
    .unwrap();
    assert_eq!(
        pid_rc.process_id,
        Some(4242),
        "numeric string processId parses"
    );
    let req = lldb_request(&pid_rc);
    assert_eq!(req["command"], "attach");
    assert_eq!(req["arguments"]["pid"], 4242);
    assert!(req["arguments"].get("stopOnEntry").is_none());

    let by_name = resolve(
        &config(
            r#"[{ "name": "By name", "type": "lldb", "request": "attach",
                  "program": "${workspaceFolder}/app", "waitFor": true }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert!(lldb_attach_has_target(&by_name));
    let req = lldb_request(&by_name);
    assert_eq!(req["command"], "attach");
    assert_eq!(req["arguments"]["program"], "/work/proj/app");
    assert_eq!(req["arguments"]["waitFor"], true);
    assert!(req["arguments"].get("pid").is_none());
    assert!(req["arguments"].get("stopOnEntry").is_none());

    let gdbserver = resolve(
        &config(
            r#"[{ "name": "gdbserver", "type": "lldb", "request": "attach",
                  "program": "${workspaceFolder}/app",
                  "attachCommands": ["target create ${workspaceFolder}/app", "gdb-remote localhost:1234"] }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert!(lldb_attach_has_target(&gdbserver));
    let req = lldb_request(&gdbserver);
    assert_eq!(
        req["arguments"]["attachCommands"],
        json!(["target create /work/proj/app", "gdb-remote localhost:1234"])
    );
    assert!(req["arguments"].get("pid").is_none());

    let cmds_only = resolve(
        &config(
            r#"[{ "name": "Remote", "type": "lldb", "request": "attach",
                  "attachCommands": ["gdb-remote 10.0.0.2:3333"] }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert!(lldb_attach_has_target(&cmds_only));

    for text in [
        r#"[{ "name": "A", "type": "lldb", "request": "attach" }]"#,
        r#"[{ "name": "A", "type": "lldb", "request": "attach", "attachCommands": [] }]"#,
        r#"[{ "name": "A", "type": "lldb", "request": "attach", "program": "  " }]"#,
    ] {
        let rc = resolve(&config(text), &ctx()).unwrap();
        assert!(!lldb_attach_has_target(&rc), "{text}");
    }

    let out = "  101 /usr/bin/zsh\n  202 server\n\n  303 croft\n bad line\n  404 \n";
    assert_eq!(
        parse_ps_processes(out, 303),
        [
            (101, String::from("/usr/bin/zsh")),
            (202, String::from("server")),
        ]
    );
}

/// Translates `cppdbg` spellings (`environment`, `stopAtEntry`), respects
/// explicit `env` precedence, reports ignored gdb-only keys, and leaves plain
/// `lldb` configs untouched (#1394).
#[test]
fn cppdbg_mappings_overrides_and_ignored_keys() {
    let cppdbg = r#"[{
        "name": "(gdb) Launch", "type": "cppdbg", "request": "launch",
        "program": "${workspaceFolder}/app", "args": ["one"],
        "stopAtEntry": true, "cwd": "${workspaceFolder}",
        "environment": [{ "name": "GREETING", "value": "hi" }, { "name": "N", "value": 3 }],
        "externalConsole": false, "MIMode": "gdb",
        "setupCommands": [{ "text": "-enable-pretty-printing" }]
    }]"#;
    let cfg = config(cppdbg);
    let rc = resolve(&cfg, &ctx()).unwrap();
    let req = lldb_request(&rc);
    let a = &req["arguments"];
    assert_eq!(a["env"], json!(["GREETING=hi", "N=3"]));
    assert_eq!(a["stopOnEntry"], true);
    assert_eq!(a["args"], json!(["one"]));
    assert!(a.get("environment").is_none(), "{a}");
    assert!(a.get("stopAtEntry").is_none(), "{a}");
    assert_eq!(
        ignored_cppdbg_keys(&cfg),
        ["MIMode", "setupCommands", "externalConsole"]
    );
    assert_eq!(
        rc.ignored_keys,
        ["MIMode", "setupCommands", "externalConsole"]
    );

    let override_cfg = config(
        r#"[{ "name": "C", "type": "cppdbg", "program": "/a",
              "environment": [{ "name": "A", "value": "1" }, { "name": "B", "value": "x" }],
              "env": { "A": "2" } }]"#,
    );
    let req = lldb_request(&resolve(&override_cfg, &ctx()).unwrap());
    assert_eq!(req["arguments"]["env"], json!(["A=2", "B=x"]));

    let lldb_cfg = config(
        r#"[{ "name": "L", "type": "lldb", "program": "/a", "MIMode": "gdb",
              "environment": [{ "name": "A", "value": "1" }], "stopAtEntry": true }]"#,
    );
    let lldb_rc = resolve(&lldb_cfg, &ctx()).unwrap();
    assert!(lldb_rc.env.is_empty());
    assert!(!lldb_rc.stop_on_entry);
    assert!(ignored_cppdbg_keys(&lldb_cfg).is_empty());

    let bare_cppdbg = resolve(
        &config(r#"[{ "name": "C", "type": "cppdbg", "program": "/a" }]"#),
        &ctx(),
    )
    .unwrap();
    assert!(bare_cppdbg.env.is_empty());
    assert!(!bare_cppdbg.stop_on_entry);
}

/// Parses CodeLLDB `cargo` blocks, builds cargo args, picks matching bin/test
/// artifacts, strips `cargo` from lldb requests, and refuses ambiguous or
/// invalid specs (#1392).
#[test]
fn cargo_spec_build_args_and_artifact_filtering() {
    let cargo_json = concat!(
        r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"rc","src_path":"/w/src/lib.rs"},"profile":{"test":false},"executable":null}"#,
        "\n",
        r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"rc","src_path":"/w/src/main.rs"},"profile":{"test":false},"executable":"/w/target/debug/rc"}"#,
        "\n",
        r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"rc","src_path":"/w/src/lib.rs"},"profile":{"test":true},"executable":"/w/target/debug/deps/rc-1a2b"}"#,
        "\n",
        r#"{"reason":"build-finished","success":true}"#,
        "\n"
    );
    let cargo_cfg = |cargo: &str| {
        let text = format!(
            r#"[{{ "name": "Debug executable 'rc'", "type": "lldb", "request": "launch", "cargo": {cargo}, "args": [] }}]"#
        );
        resolve(&config(&text), &ctx()).unwrap()
    };

    let mut rc = cargo_cfg(
        r#"{ "args": ["build", "--bin=rc", "--package=rc"], "filter": { "name": "rc", "kind": "bin" },
             "env": { "RUSTFLAGS": "-g" }, "cwd": "sub" }"#,
    );
    assert!(rc.program.is_none());
    let spec = cargo_spec(&rc).expect("a cargo block").unwrap();
    assert_eq!(
        cargo_build_args(&spec),
        ["build", "--bin=rc", "--package=rc", "--message-format=json"]
    );
    assert_eq!(spec.env.get("RUSTFLAGS").map(String::as_str), Some("-g"));
    assert_eq!(spec.cwd, Some(PathBuf::from("sub")));
    assert_eq!(
        cargo_artifact(cargo_json, &spec).unwrap(),
        PathBuf::from("/w/target/debug/rc")
    );

    let lib_tests = cargo_spec(&cargo_cfg(
        r#"{ "args": ["test", "--lib"], "filter": { "kind": "lib" } }"#,
    ))
    .unwrap()
    .unwrap();
    assert_eq!(
        cargo_build_args(&lib_tests),
        ["test", "--no-run", "--lib", "--message-format=json"]
    );
    assert_eq!(
        cargo_artifact(cargo_json, &lib_tests).unwrap(),
        PathBuf::from("/w/target/debug/deps/rc-1a2b")
    );

    rc.program = Some(String::from("/w/target/debug/rc"));
    let req = lldb_request(&rc);
    assert!(req["arguments"].get("cargo").is_none(), "{req}");
    assert_eq!(req["arguments"]["program"], "/w/target/debug/rc");

    let spec_of = |cargo: &str| cargo_spec(&cargo_cfg(cargo)).unwrap();
    let none = spec_of(r#"{ "args": ["build"], "filter": { "name": "nope" } }"#).unwrap();
    let err = cargo_artifact(cargo_json, &none).unwrap_err();
    assert!(
        err.contains("no executable matching name \"nope\""),
        "{err}"
    );
    let both = spec_of(r#"{ "args": ["build"] }"#).unwrap();
    let err = cargo_artifact(cargo_json, &both).unwrap_err();
    assert!(
        err.contains("2 executables matching no filter") && err.contains("rc, rc-1a2b"),
        "{err}"
    );
    assert!(spec_of(r#"{ "filter": { "name": "rc" } }"#).is_err());
    assert!(spec_of(r#"{ "args": [] }"#).is_err());

    let plain = config(r#"[{ "name": "P", "type": "lldb", "program": "/bin/true" }]"#);
    assert!(cargo_spec(&resolve(&plain, &ctx()).unwrap()).is_none());
}

/// #1392 end to end: cargo really builds a crate and the bin is picked;
/// a crate that does not compile is an error carrying cargo's message.
#[test]
fn cargo_builds_the_program_or_says_why_not() {
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path();
    std::fs::create_dir_all(w.join("src")).unwrap();
    std::fs::write(
        w.join("Cargo.toml"),
        "[package]\nname = \"rc\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(w.join("src/main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
    let spec = CargoSpec {
        args: vec![
            String::from("build"),
            String::from("--bin=rc"),
            String::from("--offline"),
        ],
        name: Some(String::from("rc")),
        kind: Some(String::from("bin")),
        // Its own target dir: the suite's is locked by the outer cargo.
        env: BTreeMap::from([(
            String::from("CARGO_TARGET_DIR"),
            w.join("target").to_string_lossy().into_owned(),
        )]),
        cwd: None,
    };
    let exe = build_cargo_program(&spec, w).unwrap();
    assert!(exe.is_file(), "{}", exe.display());
    assert_eq!(exe.file_name().unwrap(), "rc");
    std::fs::write(w.join("src/main.rs"), "fn main() { let x: u8 = \"no\"; }\n").unwrap();
    let err = build_cargo_program(&spec, w).unwrap_err();
    assert!(
        err.starts_with("cargo build --bin=rc --offline failed: ")
            && err.contains("mismatched types"),
        "{err}"
    );
}

/// Builds `pwa-node` launch/attach requests and stamps `__workspaceFolder`
/// unless the config supplies its own (#1414).
#[test]
fn js_node_requests_and_workspace_folder() {
    let launch_rc = resolve(
        &config(
            r#"[{ "name": "S", "type": "node", "program": "/p/server.js", "sourceMaps": false }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    let req = js_request(&launch_rc);
    assert_eq!(req["command"], "launch");
    assert_eq!(req["arguments"]["type"], "pwa-node");
    assert_eq!(
        req["arguments"]["sourceMaps"], false,
        "user value respected"
    );
    assert_eq!(req["arguments"]["console"], "internalConsole");
    for terminal in ["integratedTerminal", "externalTerminal"] {
        let mut cli = launch_rc.clone();
        cli.extra.insert("console".into(), json!(terminal));
        assert_eq!(js_request(&cli)["arguments"]["console"], terminal);
    }

    let attach_rc = resolve(
        &config(r#"[{ "name": "A", "type": "node", "request": "attach", "port": 9229 }]"#),
        &ctx(),
    )
    .unwrap();
    let req = js_request(&attach_rc);
    assert_eq!(req["command"], "attach");
    assert_eq!(req["arguments"]["port"], 9229);
    assert_eq!(req["arguments"]["address"], "127.0.0.1");

    let root = Path::new("/work/proj");
    for text in [
        r#"[{ "name": "L", "type": "node", "program": "${workspaceFolder}/dist/main.js", "outFiles": ["${workspaceFolder}/dist/**/*.js"] }]"#,
        r#"[{ "name": "A", "type": "node", "request": "attach", "port": 9229 }]"#,
    ] {
        let rc = resolve(&config(text), &ctx()).unwrap();
        let req = with_workspace_folder(js_request(&rc), root);
        assert_eq!(
            req["arguments"]["__workspaceFolder"], "/work/proj",
            "{text}"
        );
    }

    let custom_rc = resolve(
        &config(r#"[{ "name": "W", "type": "node", "program": "a.js", "__workspaceFolder": "/elsewhere" }]"#),
        &ctx(),
    )
    .unwrap();
    let req = with_workspace_folder(js_request(&custom_rc), root);
    assert_eq!(
        req["arguments"]["__workspaceFolder"], "/elsewhere",
        "the config's own value wins"
    );

    let bare = json!({ "type": "request", "command": "launch" });
    assert_eq!(with_workspace_folder(bare.clone(), root), bare);
}

/// Resolves Node `runtimeExecutable` launches, `node-terminal` command
/// splitting/shell fallback, and empty-target negatives (#1391).
#[test]
fn js_node_runtime_and_terminal_commands() {
    let npm = resolve(
        &config(
            r#"[{ "name": "npm start", "type": "node", "request": "launch",
                  "runtimeExecutable": "npm", "runtimeArgs": ["run", "start"],
                  "cwd": "${workspaceFolder}" }]"#,
        ),
        &ctx(),
    )
    .unwrap();
    assert!(js_launch_has_target(&npm));
    let req = js_request(&npm);
    assert_eq!(req["arguments"]["type"], "pwa-node");
    assert_eq!(req["arguments"]["runtimeExecutable"], "npm");
    assert_eq!(req["arguments"]["runtimeArgs"], json!(["run", "start"]));
    assert!(req["arguments"].get("program").is_none());

    for (command, want_exe, want_args) in [
        (
            "npm run dev -- --port 3001",
            "npm",
            json!(["run", "dev", "--", "--port", "3001"]),
        ),
        ("node 'my app.js'", "node", json!(["my app.js"])),
        (
            "npm run build && npm start",
            "sh",
            json!(["-c", "npm run build && npm start"]),
        ),
        (
            "NODE_ENV=production npm start",
            "sh",
            json!(["-c", "NODE_ENV=production npm start"]),
        ),
        (
            "node --max-old-space-size=4096 app.js",
            "node",
            json!(["--max-old-space-size=4096", "app.js"]),
        ),
    ] {
        let text = format!(
            r#"[{{ "name": "dev", "type": "node-terminal", "request": "launch", "command": {} }}]"#,
            json!(command)
        );
        let rc = resolve(&config(&text), &ctx()).unwrap();
        assert!(js_launch_has_target(&rc), "{command}");
        let req = js_request(&rc);
        assert_eq!(req["arguments"]["type"], "pwa-node", "{command}");
        assert_eq!(req["arguments"]["runtimeExecutable"], want_exe, "{command}");
        assert_eq!(req["arguments"]["runtimeArgs"], want_args, "{command}");
        assert!(req["arguments"].get("command").is_none(), "{command}");
    }

    let one = |text: &str| resolve(&config(text), &ctx()).unwrap();
    let plain_cmd = one(r#"[{ "name": "n", "type": "node", "command": "npm start" }]"#);
    assert!(
        !js_launch_has_target(&plain_cmd),
        "only node-terminal reads command"
    );
    assert_eq!(plain_cmd.extra["command"], "npm start");

    let explicit = one(
        r#"[{ "name": "t", "type": "node-terminal", "command": "npm start",
              "runtimeExecutable": "yarn", "runtimeArgs": ["dev"] }]"#,
    );
    assert_eq!(explicit.extra["runtimeExecutable"], "yarn");
    assert_eq!(explicit.extra["runtimeArgs"], json!(["dev"]));
    assert!(!explicit.extra.contains_key("command"));

    for text in [
        r#"[{ "name": "n", "type": "node", "request": "launch" }]"#,
        r#"[{ "name": "t", "type": "node-terminal", "command": "  " }]"#,
        r#"[{ "name": "n", "type": "node", "request": "launch", "runtimeExecutable": null, "runtimeArgs": [] }]"#,
        r#"[{ "name": "n", "type": "node", "runtimeExecutable": "" }]"#,
    ] {
        assert!(!js_launch_has_target(&one(text)), "{text}");
    }
}

/// Validates JS/browser requirements and builds Chrome/Edge launch, default
/// `webRoot`, attach port 9222, and headless flag requests (#1410).
#[test]
fn js_browser_requests_validation_and_headless_flag() {
    for (text, expected_err) in [
        (
            r#"[{ "name": "C", "type": "chrome", "url": "http://localhost:3000" }]"#,
            None,
        ),
        (
            r#"[{ "name": "C", "type": "msedge", "request": "attach" }]"#,
            None,
        ),
        (
            r#"[{ "name": "N", "type": "node" }]"#,
            Some("a node launch needs a \"program\", a \"runtimeExecutable\" or a \"command\""),
        ),
        (
            r#"[{ "name": "N", "type": "node", "request": "attach" }]"#,
            Some("a node attach needs a \"port\""),
        ),
    ] {
        let rc = resolve(&config(text), &ctx()).unwrap();
        assert_eq!(js_config_error(&rc), expected_err, "{text}");
    }

    let chrome = js_request(
        &resolve(
            &config(
                r#"[{ "name": "C", "type": "chrome", "request": "launch",
                      "url": "http://localhost:5173", "webRoot": "${workspaceFolder}/web",
                      "runtimeExecutable": "/usr/bin/chromium", "userDataDir": false }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
    );
    let a = &chrome["arguments"];
    assert_eq!(chrome["command"], "launch");
    assert_eq!(a["type"], "pwa-chrome");
    assert_eq!(a["url"], "http://localhost:5173");
    assert_eq!(a["webRoot"], "/work/proj/web");
    assert_eq!(a["runtimeExecutable"], "/usr/bin/chromium");
    assert_eq!(a["userDataDir"], false);
    assert!(a.get("console").is_none(), "{a}");
    assert!(a.get("program").is_none(), "{a}");

    let edge = js_request(
        &resolve(
            &config(
                r#"[{ "name": "E", "type": "msedge", "file": "${workspaceFolder}/index.html" }]"#,
            ),
            &ctx(),
        )
        .unwrap(),
    );
    assert_eq!(edge["arguments"]["type"], "pwa-msedge");
    assert_eq!(edge["arguments"]["webRoot"], "/work/proj");
    assert_eq!(edge["arguments"]["file"], "/work/proj/index.html");

    let node = js_request(
        &resolve(
            &config(r#"[{ "name": "N", "type": "node", "program": "/p/a.js" }]"#),
            &ctx(),
        )
        .unwrap(),
    );
    assert!(node["arguments"].get("webRoot").is_none());

    let default_attach = js_request(
        &resolve(
            &config(r#"[{ "name": "A", "type": "chrome", "request": "attach" }]"#),
            &ctx(),
        )
        .unwrap(),
    );
    assert_eq!(default_attach["command"], "attach");
    assert_eq!(default_attach["arguments"]["type"], "pwa-chrome");
    assert_eq!(default_attach["arguments"]["port"], 9222);

    let custom_attach = js_request(
        &resolve(
            &config(r#"[{ "name": "A", "type": "msedge", "request": "attach", "port": 9333 }]"#),
            &ctx(),
        )
        .unwrap(),
    );
    assert_eq!(custom_attach["arguments"]["port"], 9333);

    for (raw, want_args) in [
        (
            r#"[{ "name": "C", "type": "chrome", "url": "http://x", "runtimeArgs": ["--incognito"] }]"#,
            json!(["--incognito", "--headless=new"]),
        ),
        (
            r#"[{ "name": "C", "type": "chrome", "runtimeArgs": ["--headless"] }]"#,
            json!(["--headless"]),
        ),
        (
            r#"[{ "name": "C", "type": "chrome", "runtimeArgs": null }]"#,
            json!(["--headless=new"]),
        ),
    ] {
        let req = with_headless_browser(js_request(&resolve(&config(raw), &ctx()).unwrap()));
        assert_eq!(req["arguments"]["runtimeArgs"], want_args, "{raw}");
    }
}

/// Parses compound entries (bare strings and `{folder, name}` objects), drops
/// empty or partially malformed compounds whole, preserves compound member
/// order, and errors on missing members (#250).
#[test]
fn compound_parsing_filtering_and_resolution_order() {
    let text = r#"{
        "configurations": [
            { "name": "Client", "type": "node", "program": "c.js" },
            { "name": "Server", "type": "node", "program": "s.js" }
        ],
        "compounds": [
            { "name": "Full Stack", "configurations": ["Server", "Client"] },
            { "name": "Mixed", "configurations": ["Server", { "folder": "web", "name": "Client" }] },
            { "name": "Missing", "configurations": ["Server", "Ghost"] },
            { "name": "Partial", "configurations": ["Server", 7, "Client"] },
            { "name": "Empty", "configurations": [] },
            { "name": "Unusable", "configurations": [7, true] }
        ]
    }"#;
    let cfgs = parse_launch_json(text, ".vscode/launch.json");
    assert_eq!(cfgs.len(), 2, "precondition: both configurations parsed");

    let compounds = parse_compounds(text, ".vscode/launch.json");
    let names: Vec<&str> = compounds.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["Full Stack", "Mixed", "Missing"],
        "empty, all-unusable, and partially malformed compounds are dropped whole"
    );
    assert_eq!(compounds[0].configurations, ["Server", "Client"]);
    assert_eq!(compounds[1].configurations, ["Server", "Client"]);

    let members = resolve_compound(&compounds[0], &cfgs, &[]).unwrap();
    let member_names: Vec<&str> = members.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        member_names,
        ["Server", "Client"],
        "compound order wins over the order in `configurations`"
    );

    let err = resolve_compound(&compounds[2], &cfgs, &[])
        .expect_err("a missing member is an error, not a shorter list");
    assert!(err.contains("Ghost"), "{err}");
}

/// Discovers compounds with `.croft` precedence while binding each compound's
/// members to its own file's configurations via `discover_configs_all` (#250).
#[test]
fn compound_discovery_prefers_croft_and_binds_own_file_configs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".croft")).unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".croft/launch.json"),
        r#"{ "configurations": [
                { "name": "Server", "type": "python", "request": "launch", "program": "croft.py" }
             ],
             "compounds": [
                { "name": "Both", "configurations": ["Server"] }
             ] }"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"{ "configurations": [
                { "name": "Server", "type": "node", "request": "launch", "program": "vscode.js" },
                { "name": "B", "type": "lldb", "request": "launch" }
             ],
             "compounds": [
                { "name": "Both", "configurations": ["B"] },
                { "name": "VsCompound", "configurations": ["Server"] }
             ] }"#,
    )
    .unwrap();

    let found = discover_compounds(root);
    let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Both", "VsCompound"]);
    assert_eq!(
        found[0].configurations,
        ["Server"],
        ".croft wins duplicate name"
    );
    assert_eq!(found[1].source, ".vscode/launch.json");

    let all_configs = discover_configs_all(root);
    assert_eq!(
        all_configs.iter().filter(|c| c.name == "Server").count(),
        2,
        "discover_configs_all keeps both same-named Servers"
    );
    assert_eq!(
        discover_configs(root)
            .iter()
            .filter(|c| c.name == "Server")
            .count(),
        1,
        "discover_configs deduplicates for the picker"
    );

    let members = resolve_compound(&found[1], &all_configs, &[]).expect("resolves");
    assert_eq!(members[0].source, ".vscode/launch.json");
    assert_eq!(members[0].type_name, "node");
}

/// #1425: a multi-root workspace, `api` and `web`, each with its own
/// launch.json.
fn multi_root() -> (tempfile::TempDir, Vec<(String, PathBuf)>) {
    let tmp = tempfile::tempdir().unwrap();
    for (folder, text) in [
        (
            "api",
            r#"{ "configurations": [
                    { "name": "Run api", "type": "debugpy", "request": "launch", "program": "${workspaceFolder}/main.py" }
                ],
                "compounds": [
                    { "name": "API + web", "configurations": ["Run api", { "folder": "web", "name": "Run web" }] },
                    { "name": "Nowhere", "configurations": [{ "folder": "docs", "name": "Run web" }] },
                    { "name": "Missing", "configurations": [{ "folder": "web", "name": "Run api" }] }
                ] }"#,
        ),
        (
            "web",
            r#"{ "configurations": [
                    { "name": "Run web", "type": "debugpy", "request": "launch", "program": "${workspaceFolder}/main.py" }
                ] }"#,
        ),
    ] {
        std::fs::create_dir_all(tmp.path().join(folder).join(".vscode")).unwrap();
        std::fs::write(tmp.path().join(folder).join(".vscode/launch.json"), text).unwrap();
    }
    let roots = [tmp.path().join("api"), tmp.path().join("web")];
    let folders = workspace_folders(roots.iter().map(PathBuf::as_path));
    (tmp, folders)
}

/// #1425: folder precedence is local. A workspace config wins a bare
/// reference in that same file, and duplicate bare names are ambiguous.
#[test]
fn workspace_launch_entries_scope_overrides_and_compound_members() {
    let tmp = tempfile::tempdir().unwrap();
    let api = tmp.path().join("api");
    let web = tmp.path().join("web");
    for root in [&api, &web] {
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{"configurations":[
            {"name":"Local","type":"debugpy","program":"main.py"},
            {"name":"Common","type":"node","program":"app.js"}
        ]}"#,
        )
        .unwrap();
    }
    std::fs::create_dir_all(api.join(".croft")).unwrap();
    std::fs::write(
        api.join(".croft/launch.json"),
        r#"[{"name":"Local","type":"lldb","program":"bin"}]"#,
    )
    .unwrap();
    let launch = json!({
        "configurations":[{"name":"Common","type":"debugpy","program":"${workspaceFolder:Frontend}/worker.py"}],
        "compounds":[
            {"name":"Pair","configurations":["Common",{"folder":"Frontend","name":"Local"}]},
            {"name":"Ambiguous","configurations":["Local"]}
        ]
    });
    let (configs, compounds) = launch_entries(
        [api.as_path(), web.as_path()].into_iter(),
        Some((&api, &launch)),
    );
    assert_eq!(configs.len(), 5);
    assert_eq!(configs[0].type_name, "lldb");
    let mut folders = vec![
        ("API".into(), api.clone()),
        ("Frontend".into(), web.clone()),
    ];
    let members = resolve_compound(&compounds[0], &configs, &folders).unwrap();
    assert_eq!(members[0].source, WORKSPACE_LAUNCH);
    assert_eq!(members[0].root.as_ref(), Some(&api));
    assert_eq!(members[1].root.as_ref(), Some(&web));
    assert_eq!(members[1].type_name, "debugpy");
    assert!(
        resolve_compound(&compounds[1], &configs, &folders)
            .unwrap_err()
            .contains("several folders")
    );
    folders.push(("Frontend".into(), api.clone()));
    assert!(
        resolve_compound(&compounds[0], &configs, &folders)
            .unwrap_err()
            .contains("Frontend")
    );
    let mut ambiguous = ctx();
    ambiguous.folders = folders;
    assert!(
        substitute("${workspaceFolder:Frontend}", &ambiguous)
            .unwrap_err()
            .contains("several workspace folders")
    );
}

/// Resolves multi-root compound folder members in their own workspace folder
/// and refuses missing folders, missing configs, or non-string folders (#1425).
#[test]
fn multi_root_compound_folder_members_resolve_or_error() {
    let (tmp, folders) = multi_root();
    let api = tmp.path().join("api");
    let web = tmp.path().join("web");
    let compounds = discover_compounds(&api);
    let all = discover_configs_all(&api);

    assert_eq!(compounds[0].folders, [None, Some(String::from("web"))]);
    let members = resolve_compound(&compounds[0], &all, &folders).unwrap();
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Run api", "Run web"]);
    assert_eq!(members[0].root, None);
    assert_eq!(members[1].root.as_deref(), Some(web.as_path()));

    let ctx = SubstCtx {
        workspace_folder: members[1].root.clone().unwrap(),
        folders: folders.clone(),
        ..Default::default()
    };
    let rc = resolve(&members[1], &ctx).unwrap();
    assert_eq!(rc.root.as_deref(), Some(web.as_path()));
    assert_eq!(
        rc.program.as_deref(),
        Some(web.join("main.py").to_string_lossy().as_ref())
    );
    assert_eq!(
        rc.cwd.as_deref(),
        Some(web.as_path()),
        "a foreign member with no cwd runs in its own folder"
    );

    assert_eq!(
        resolve_compound(&compounds[1], &all, &folders).unwrap_err(),
        "compound \"Nowhere\" names folder \"docs\", which is not a folder of this workspace"
    );
    assert_eq!(
        resolve_compound(&compounds[2], &all, &folders).unwrap_err(),
        "compound \"Missing\" names configuration \"Run api\" in folder \"web\", which no launch.json there declares"
    );

    let bad = parse_compounds(
        r#"{ "compounds": [{ "name": "Bad", "configurations": [{ "folder": 3, "name": "x" }] }] }"#,
        ".vscode/launch.json",
    );
    assert!(bad.is_empty());
}

/// Honours compound `stopAll` (#567), `preLaunchTask`, and `presentation`
/// fields (#318), tolerates no-op/default/null values, and records only
/// unreadable values as unsupported.
#[test]
fn compound_keys_and_presentation_parsing_and_refusals() {
    let text = r#"{
        "compounds": [
            { "name": "OneFalse", "configurations": ["A"], "stopAll": false },
            { "name": "OneTrue", "configurations": ["A"], "stopAll": true },
            { "name": "TwoTrue", "configurations": ["A", "B"], "stopAll": true },
            { "name": "TwoFalse", "configurations": ["A", "B"], "stopAll": false },
            { "name": "TwoAbsent", "configurations": ["A", "B"] },
            { "name": "TwoQuoted", "configurations": ["A", "B"], "stopAll": "true" },
            { "name": "Builds", "configurations": ["A"], "preLaunchTask": "build" },
            { "name": "NulledTask", "configurations": ["A"], "preLaunchTask": null },
            { "name": "EmptyTask", "configurations": ["A"], "preLaunchTask": "" },
            { "name": "BoolTask", "configurations": ["A"], "preLaunchTask": true },
            { "name": "Hid", "configurations": ["A"], "presentation": { "hidden": true } },
            { "name": "Shown", "configurations": ["A"], "presentation": { "hidden": false } },
            { "name": "Grouped", "configurations": ["A"], "presentation": { "group": "g" } },
            { "name": "Ordered", "configurations": ["A"], "presentation": { "order": 2 } },
            { "name": "Fractional", "configurations": ["A"], "presentation": { "order": 1.5 } },
            { "name": "Both", "configurations": ["A"], "presentation": { "hidden": true, "order": 1 } },
            { "name": "EmptyPres", "configurations": ["A"], "presentation": {} },
            { "name": "NulledKeys", "configurations": ["A"], "presentation": { "group": null, "order": null } },
            { "name": "FalsePres", "configurations": ["A"], "presentation": false },
            { "name": "EmptyStrPres", "configurations": ["A"], "presentation": "" },
            { "name": "NullPres", "configurations": ["A"], "presentation": null },
            { "name": "NumPres", "configurations": ["A"], "presentation": 7 },
            { "name": "StrPres", "configurations": ["A"], "presentation": "grouped" },
            { "name": "TruePres", "configurations": ["A"], "presentation": true },
            { "name": "QuotedHidden", "configurations": ["A"], "presentation": { "hidden": "true" } },
            { "name": "QuotedOrder", "configurations": ["A"], "presentation": { "order": "1" } },
            { "name": "NumGroup", "configurations": ["A"], "presentation": { "group": 7 } }
        ]
    }"#;
    let cs = parse_compounds(text, ".vscode/launch.json");
    assert_eq!(cs.len(), 27, "precondition: every compound parsed");
    let by = |n: &str| {
        cs.iter()
            .find(|c| c.name == n)
            .unwrap_or_else(|| panic!("{n} parsed"))
    };

    // stopAll semantics (#567)
    assert!(by("TwoTrue").stop_all);
    assert!(!by("TwoFalse").stop_all && !by("TwoAbsent").stop_all);

    // preLaunchTask capture (#318)
    assert_eq!(by("Builds").pre_launch_task.as_deref(), Some("build"));
    assert_eq!(by("NulledTask").pre_launch_task, None);
    assert_eq!(by("EmptyTask").pre_launch_task, None);
    assert_eq!(by("Ordered").pre_launch_task, None);

    // presentation values (#318)
    assert!(by("Hid").hidden() && by("Both").hidden());
    assert!(!by("Shown").hidden() && !by("EmptyPres").hidden() && !by("QuotedHidden").hidden());
    assert_eq!(
        by("Grouped")
            .presentation
            .as_ref()
            .and_then(|p| p.group.as_deref()),
        Some("g")
    );
    assert_eq!(
        by("Ordered").presentation.as_ref().and_then(|p| p.order),
        Some(2.0)
    );
    assert_eq!(
        by("Fractional").presentation.as_ref().and_then(|p| p.order),
        Some(1.5)
    );

    // Honoured or no-op entries record no unsupported keys
    for ok_name in [
        "OneFalse",
        "OneTrue",
        "TwoTrue",
        "TwoFalse",
        "TwoAbsent",
        "Builds",
        "NulledTask",
        "EmptyTask",
        "Hid",
        "Shown",
        "Grouped",
        "Ordered",
        "Fractional",
        "Both",
        "EmptyPres",
        "NulledKeys",
        "FalsePres",
        "EmptyStrPres",
        "NullPres",
    ] {
        assert!(
            by(ok_name).unsupported_keys.is_empty(),
            "{ok_name}: {:?}",
            by(ok_name).unsupported_keys
        );
    }

    // Unreadable / malformed values are refused under their key name
    for (bad_name, key) in [
        ("TwoQuoted", "stopAll"),
        ("BoolTask", "preLaunchTask"),
        ("NumPres", "presentation"),
        ("StrPres", "presentation"),
        ("TruePres", "presentation"),
        ("QuotedHidden", "presentation.hidden"),
        ("QuotedOrder", "presentation.order"),
        ("NumGroup", "presentation.group"),
    ] {
        assert_eq!(by(bad_name).unsupported_keys, [key], "{bad_name}");
    }
}

/// Parses `presentation` on configurations and sorts picker rows according to
/// VS Code's `getVisibleAndSorted` rules, including empty blocks and file-order
/// stability (#318).
#[test]
fn presentation_parsing_on_configs_and_picker_sorting() {
    let cfgs = parse_launch_json(
        r#"{ "configurations": [
            { "name": "Bare", "type": "node", "program": "a.js" },
            { "name": "EmptyBlock", "type": "node", "program": "b.js", "presentation": {} },
            { "name": "OnlyShown", "type": "node", "program": "c.js", "presentation": { "hidden": false } },
            { "name": "Grouped", "type": "node", "program": "d.js", "presentation": { "group": "servers", "order": 3 } },
            { "name": "Hid", "type": "node", "program": "e.js", "presentation": { "hidden": true } }
        ] }"#,
        ".vscode/launch.json",
    );
    let by = |n: &str| cfgs.iter().find(|c| c.name == n).expect("parsed");
    assert_eq!(by("Bare").presentation, None);
    assert_eq!(by("EmptyBlock").presentation, Some(Presentation::default()));
    assert_eq!(by("OnlyShown").presentation, Some(Presentation::default()));
    assert_eq!(
        by("Grouped").presentation,
        Some(Presentation {
            hidden: false,
            group: Some(String::from("servers")),
            order: Some(3.0),
        })
    );
    assert!(by("Hid").presentation.as_ref().is_some_and(|p| p.hidden));

    let empty_vs_bare: Vec<String> = visible_and_sorted(
        cfgs.iter()
            .filter(|c| matches!(c.name.as_str(), "Bare" | "EmptyBlock" | "OnlyShown"))
            .cloned()
            .collect(),
        |c| c.presentation.as_ref(),
    )
    .into_iter()
    .map(|c| c.name)
    .collect();
    assert_eq!(
        empty_vs_bare,
        ["EmptyBlock", "OnlyShown", "Bare"],
        "declared empty blocks sort ahead of bare entries in file order"
    );

    let p = |group: Option<&str>, order: Option<f64>| {
        Some(Presentation {
            hidden: false,
            group: group.map(str::to_string),
            order,
        })
    };
    let items: Vec<(&str, Option<Presentation>)> = vec![
        ("plain-first", None),
        ("b-group", p(Some("b"), None)),
        ("no-group-ord-2", p(None, Some(2.0))),
        (
            "hidden",
            Some(Presentation {
                hidden: true,
                group: None,
                order: None,
            }),
        ),
        ("a-group-ord-9", p(Some("a"), Some(9.0))),
        ("plain-second", None),
        ("a-group-ord-1", p(Some("a"), Some(1.0))),
        ("a-group-no-ord", p(Some("a"), None)),
        ("no-group-ord-1", p(None, Some(1.0))),
    ];
    let sorted: Vec<&str> = visible_and_sorted(items, |(_, pr)| pr.as_ref())
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        sorted,
        [
            "a-group-ord-1",
            "a-group-ord-9",
            "a-group-no-ord",
            "b-group",
            "no-group-ord-1",
            "no-group-ord-2",
            "plain-first",
            "plain-second",
        ],
        "hidden is dropped, and every other rule is VS Code's"
    );

    let bare_items: Vec<(&str, Option<Presentation>)> = vec![("z", None), ("a", None), ("m", None)];
    let bare_only: Vec<&str> = visible_and_sorted(bare_items, |(_, pr)| pr.as_ref())
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        bare_only,
        ["z", "a", "m"],
        "workspaces with no presentation keep file order"
    );
}

/// Validates `ConfigDraft` prompt order, field parsing/errors, and JSON
/// round-trips for both launch and per-adapter attach configurations (#250).
#[test]
fn config_draft_fields_validation_and_serialization() {
    use DraftField::*;
    let fields = |d: &ConfigDraft| {
        let mut out = Vec::new();
        let mut at = d.next_field(None);
        while let Some(f) = at {
            out.push(f);
            at = d.next_field(Some(f));
        }
        out
    };
    assert_eq!(
        fields(&ConfigDraft::new("python", RequestKind::Launch)),
        [Name, Program, Args, Cwd, Env, PreLaunchTask]
    );
    for t in ["python", "node"] {
        assert_eq!(
            fields(&ConfigDraft::new(t, RequestKind::Attach)),
            [Name, Port]
        );
    }
    for t in ["lldb", "go"] {
        assert_eq!(
            fields(&ConfigDraft::new(t, RequestKind::Attach)),
            [Name, ProcessId]
        );
    }
    for (t, _) in DRAFT_TYPES {
        assert!(adapter_for_type(t).is_some(), "{t}");
    }

    let mut d = ConfigDraft::new("python", RequestKind::Launch);
    assert_eq!(d.prompt(Name).2, "Launch Python");
    assert_eq!(d.prompt(Program).2, "${file}");
    d.set(Name, "Serve").unwrap();
    d.set(Program, "${workspaceFolder}/api.py").unwrap();
    d.set(Args, r#"--port 8000 "a b" 'c d'"#).unwrap();
    assert_eq!(d.args, ["--port", "8000", "a b", "c d"]);
    assert!(d.set(Args, r#"--x "open"#).is_err());
    d.set(Cwd, "").unwrap();
    d.set(Env, "DEBUG=1; URL=http://x?a=b").unwrap();
    assert!(d.set(Env, "NOEQUALS").is_err());
    d.set(PreLaunchTask, "build").unwrap();
    let cfgs = parse_launch_json(
        &json!({ "configurations": [d.to_json()] }).to_string(),
        ".croft/launch.json",
    );
    let raw = d.to_json();
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].name, "Serve");
    assert_eq!(cfgs[0].request, RequestKind::Launch);
    assert_eq!(raw["args"], json!(["--port", "8000", "a b", "c d"]));
    assert_eq!(raw["env"], json!({ "DEBUG": "1", "URL": "http://x?a=b" }));
    assert_eq!(raw["preLaunchTask"], json!("build"));
    assert!(raw.get("cwd").is_none(), "a blank field is left out");

    let attach = |t: &str, field: DraftField, value: &str| {
        let mut d = ConfigDraft::new(t, RequestKind::Attach);
        d.set(Name, "A").unwrap();
        d.set(field, value).unwrap();
        d.to_json()
    };
    assert_eq!(attach("python", Port, "5678")["port"], json!(5678));
    assert_eq!(attach("node", Port, "9229")["port"], json!(9229));
    assert_eq!(attach("lldb", ProcessId, "42")["processId"], json!(42));
    let go = attach("go", ProcessId, "7");
    assert_eq!(
        (go["processId"].clone(), go["mode"].clone()),
        (json!(7), json!("local"))
    );

    let resolved = |t: &str, field: DraftField, value: &str| {
        let text = json!({ "configurations": [attach(t, field, value)] }).to_string();
        resolve(&config(&text), &ctx()).unwrap()
    };
    assert_eq!(
        debugpy_request(
            &resolved("python", Port, "5678"),
            Path::new("/usr/bin/python3")
        )["arguments"]["connect"]["port"],
        5678
    );
    assert_eq!(
        lldb_request(&resolved("lldb", ProcessId, "42"))["arguments"]["pid"],
        42
    );
    assert_eq!(
        delve_request(&resolved("go", ProcessId, "7"))["arguments"]["processId"],
        7
    );

    let mut bad = ConfigDraft::new("node", RequestKind::Attach);
    assert!(bad.set(Port, "0").is_err());
    assert!(bad.set(Port, "70000").is_err());
    assert!(bad.set(ProcessId, "pid").is_err());
}

/// #250: the entry goes into `.croft/launch.json`, created when absent
/// and added to when present; a duplicate name and a file whose
/// comments rewriting would lose are refused, the file untouched.
#[test]
fn a_draft_is_added_to_croft_launch_json() {
    let tmp = tempfile::tempdir().unwrap();
    let mut d = ConfigDraft::new("node", RequestKind::Launch);
    d.set(DraftField::Name, "Web").unwrap();
    d.set(DraftField::Program, "${workspaceFolder}/index.js")
        .unwrap();
    let path = add_to_croft_launch_json(tmp.path(), &d).unwrap();
    assert_eq!(path, tmp.path().join(".croft/launch.json"));
    let mut d2 = d.clone();
    d2.name = String::from("Web 2");
    add_to_croft_launch_json(tmp.path(), &d2).unwrap();
    let names: Vec<String> = discover_configs(tmp.path())
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["Web", "Web 2"]);
    let err = add_to_croft_launch_json(tmp.path(), &d).unwrap_err();
    assert!(err.contains("already has"), "{err}");
    // A bare list is added to as a list.
    let bare = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(bare.path().join(".croft")).unwrap();
    std::fs::write(bare.path().join(".croft/launch.json"), "[]").unwrap();
    add_to_croft_launch_json(bare.path(), &d).unwrap();
    assert_eq!(discover_configs(bare.path()).len(), 1);
    // Comments would be lost: refused, and the file is as it was.
    let jsonc = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(jsonc.path().join(".croft")).unwrap();
    let text = "{ // mine\n \"configurations\": [] }";
    std::fs::write(jsonc.path().join(".croft/launch.json"), text).unwrap();
    let err = add_to_croft_launch_json(jsonc.path(), &d).unwrap_err();
    assert!(err.contains("by hand") && err.contains("\"Web\""), "{err}");
    // Written aside and renamed: nothing is left beside the file.
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path().join(".croft"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, [std::ffi::OsString::from("launch.json")]);
    assert_eq!(
        std::fs::read_to_string(jsonc.path().join(".croft/launch.json")).unwrap(),
        text
    );
}

/// #250: `.croft` is workspace content, so a symlink there or at the
/// file is refused rather than followed, and its target is untouched.
#[cfg(unix)]
#[test]
fn adding_a_configuration_refuses_a_symlinked_croft_launch_json() {
    let mut d = ConfigDraft::new("node", RequestKind::Launch);
    d.set(DraftField::Name, "Web").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("victim.json");
    std::fs::write(&target, "[]").unwrap();
    let file_link = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(file_link.path().join(".croft")).unwrap();
    std::os::unix::fs::symlink(&target, file_link.path().join(".croft/launch.json")).unwrap();
    let err = add_to_croft_launch_json(file_link.path(), &d).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
    let dir_link = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir_link.path().join(".croft")).unwrap();
    let err = add_to_croft_launch_json(dir_link.path(), &d).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "[]");
    assert!(!elsewhere.path().join("launch.json").exists());

    // A link planted at the temp file's name is not written through: the
    // real file keeps what it had until the new one replaces it whole.
    let planted = tempfile::tempdir().unwrap();
    let dir = planted.path().join(".croft");
    std::fs::create_dir_all(&dir).unwrap();
    let mut first = ConfigDraft::new("node", RequestKind::Launch);
    first.set(DraftField::Name, "First").unwrap();
    add_to_croft_launch_json(planted.path(), &first).unwrap();
    let before = std::fs::read_to_string(dir.join("launch.json")).unwrap();
    let bait = elsewhere.path().join("bait.json");
    std::fs::write(&bait, "bait").unwrap();
    std::os::unix::fs::symlink(&bait, temp_candidate(&dir, 0)).unwrap();
    add_to_croft_launch_json(planted.path(), &d).unwrap();
    assert_eq!(
        std::fs::read_to_string(&bait).unwrap(),
        "bait",
        "the link is not followed"
    );
    let names: Vec<String> = discover_configs(planted.path())
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["First", "Web"], "and the file is whole: {before}");
}

/// Parses `inputs` (`pickString`, `promptString`, `command`), orders unique
/// `${input:id}` refs, substitutes answers, and refuses unknown or unanswered
/// inputs (#1424).
#[test]
fn input_variables_parsing_prompting_resolution_and_errors() {
    let text = r#"{ "configurations": [
        { "name": "Run", "type": "python", "program": "app.py",
          "args": ["--env", "${input:envName}", "--user", "${input:userName}"],
          "env": { "ENV": "${input:envName}" } }
    ],
    "inputs": [
        { "id": "envName", "type": "pickString", "description": "Environment",
          "options": ["dev", { "label": "Staging", "value": "stg" }], "default": "dev" },
        { "id": "userName", "type": "promptString", "default": "alice", "password": true },
        { "id": "branch", "type": "command", "command": "git.branch" }
    ]}"#;
    let cfg = config(text);
    assert_eq!(cfg.input_refs(), ["envName", "userName"]);
    let ask = inputs_to_ask(&cfg.input_refs(), &BTreeMap::new(), &cfg.inputs).unwrap();
    assert_eq!(ask.len(), 2);
    assert_eq!(ask[0].description, "Environment");
    assert_eq!(ask[0].default.as_deref(), Some("dev"));
    assert_eq!(
        ask[0].kind,
        InputKind::Pick {
            options: vec![
                (String::from("dev"), String::from("dev")),
                (String::from("Staging"), String::from("stg")),
            ]
        }
    );
    assert_eq!(ask[1].description, "userName", "no description: the id");
    assert_eq!(ask[1].kind, InputKind::Prompt { password: true });
    assert_eq!(
        cfg.inputs[2].kind,
        InputKind::Command {
            command: String::from("git.branch")
        }
    );

    let mut c = ctx();
    c.inputs
        .insert(String::from("envName"), String::from("stg"));
    c.inputs
        .insert(String::from("userName"), String::from("bob"));
    let rc = resolve(&cfg, &c).unwrap();
    assert_eq!(rc.args, ["--env", "stg", "--user", "bob"]);
    assert_eq!(rc.env.get("ENV").map(String::as_str), Some("stg"));

    let answered = BTreeMap::from([(String::from("envName"), String::from("x"))]);
    let ask = inputs_to_ask(&cfg.input_refs(), &answered, &cfg.inputs).unwrap();
    assert_eq!(ask.len(), 1, "an answered input is not asked again");
    assert_eq!(ask[0].id, "userName");

    let bad = config(
        r#"{ "configurations": [
            { "name": "Run", "type": "python", "program": "app.py",
              "args": ["${input:nope}", "$input:plain", "${inputs:x}"] }
        ],
        "inputs": [
            { "type": "promptString" },
            { "id": "odd", "type": "colorPicker" },
            { "id": "empty", "type": "pickString", "options": [] },
            { "id": "nope2", "type": "promptString" }
        ]}"#,
    );
    assert!(
        bad.inputs.len() == 1 && bad.inputs[0].id == "nope2",
        "{:?}",
        bad.inputs
    );
    assert_eq!(bad.input_refs(), ["nope"]);
    let err = inputs_to_ask(&bad.input_refs(), &BTreeMap::new(), &bad.inputs).unwrap_err();
    assert!(
        err.contains("${input:nope}") && err.contains("\"nope\""),
        "{err}"
    );
    let err = resolve(&bad, &ctx()).unwrap_err();
    assert!(err.contains("${input:nope}: no answer"), "{err}");

    let none = config(r#"[{ "name": "Plain", "type": "python", "program": "a.py" }]"#);
    assert!(none.input_refs().is_empty() && none.inputs.is_empty());
}

/// #998: an lldb config debugs Rust, so its launch loads rustc's LLDB
/// formatters, when CodeLLDB's `cargo` block builds it or its program sits
/// in a Cargo project; a plain C program does not. The request itself keeps
/// only the config's own `initCommands`: the launch adds the formatters once
/// a job has asked `rustc` for them, off the UI thread.
#[test]
fn an_lldb_config_debugs_rust_for_cargo_builds_and_cargo_projects_only() {
    let cfg = config(
        r#"[{
            "name": "Cargo Bin",
            "type": "lldb",
            "cargo": { "args": ["build"] },
            "initCommands": ["settings set target.x86-disassembly-flavor intel"]
        }]"#,
    );
    let mut rc = resolve(&cfg, &ctx()).unwrap();
    rc.program = Some(String::from("/w/target/debug/rc"));
    assert!(lldb_debugs_rust(&rc));
    let req = lldb_request(&rc);
    assert_eq!(
        req["arguments"]["initCommands"],
        json!(["settings set target.x86-disassembly-flavor intel"])
    );
    assert!(req["arguments"].get("cargo").is_none(), "{req}");

    let tmp = tempfile::tempdir().unwrap();
    let crate_dir = tmp.path().join("app");
    std::fs::create_dir_all(crate_dir.join("target/debug")).unwrap();
    std::fs::write(crate_dir.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let built = crate_dir.join("target/debug/app");
    let cfg = config(&format!(
        r#"[{{ "name": "Built", "type": "lldb", "program": {} }}]"#,
        json!(built.to_string_lossy())
    ));
    assert!(lldb_debugs_rust(&resolve(&cfg, &ctx()).unwrap()));

    let cfg = config(r#"[{ "name": "C Bin", "type": "lldb", "program": "/t/debug/c_app" }]"#);
    let plain = resolve(&cfg, &ctx()).unwrap();
    assert!(!lldb_debugs_rust(&plain));
    assert!(
        lldb_request(&plain)["arguments"]
            .get("initCommands")
            .is_none(),
        "a non-Rust target gets no Rust formatters"
    );
}

/// #1404: Run Without Debugging sets `noDebug: true`, clears `stopOnEntry`,
/// preserves `args` and `env` across every adapter family, and propagates
/// through compounds.
#[test]
fn run_without_debugging_sets_no_debug_and_clears_stop_on_entry() {
    let mut py = config(
        r#"[{
            "name": "App (dev)",
            "type": "debugpy",
            "request": "launch",
            "program": "${workspaceFolder}/app.py",
            "args": ["--port", "8000"],
            "env": { "APP_MODE": "dev" },
            "stopOnEntry": true
        }]"#,
    );
    py.no_debug = true;
    let rc = resolve(&py, &ctx()).unwrap();
    assert!(rc.no_debug);
    assert!(!rc.stop_on_entry);
    let req = debugpy_request(&rc, Path::new("/usr/bin/python3"));
    assert_eq!(req["command"], "launch");
    assert_eq!(req["arguments"]["noDebug"], true);
    assert_eq!(req["arguments"]["stopOnEntry"], false);
    assert_eq!(req["arguments"]["args"], json!(["--port", "8000"]));
    assert_eq!(req["arguments"]["env"]["APP_MODE"], "dev");

    // Works across lldb, delve and js-debug too.
    for (type_name, prog) in [
        ("lldb", "${workspaceFolder}/app"),
        ("go", "${workspaceFolder}"),
        ("node", "${workspaceFolder}/index.js"),
        ("coreclr", "/app.dll"),
    ] {
        let mut cfg = config(&format!(
            r#"[{{ "name": "Run {type_name}", "type": "{type_name}", "request": "launch", "program": "{prog}", "stopOnEntry": true }}]"#
        ));
        cfg.no_debug = true;
        let rc = resolve(&cfg, &ctx()).unwrap();
        let req = match rc.kind {
            AdapterKind::LldbDap => lldb_request(&rc),
            AdapterKind::Delve => delve_request(&rc),
            AdapterKind::JsDebug => js_request(&rc),
            AdapterKind::Netcoredbg => netcoredbg_request(&rc),
            AdapterKind::Debugpy => unreachable!(),
        };
        assert_eq!(req["arguments"]["noDebug"], true, "type {type_name}");
        let stop = if rc.kind == AdapterKind::Netcoredbg {
            "stopAtEntry"
        } else {
            "stopOnEntry"
        };
        assert_eq!(req["arguments"][stop], false, "type {type_name}");
    }

    // Normal debugging does not inject `noDebug`.
    let normal = config(r#"[{ "name": "Normal", "type": "debugpy", "program": "/a.py" }]"#);
    let normal_rc = resolve(&normal, &ctx()).unwrap();
    assert!(!normal_rc.no_debug);
    let normal_req = debugpy_request(&normal_rc, Path::new("/usr/bin/python3"));
    assert!(normal_req["arguments"].get("noDebug").is_none());

    // Compound propagation.
    let body = r#"{
        "configurations": [
            { "name": "API", "type": "debugpy", "program": "/api.py" },
            { "name": "Web", "type": "node", "program": "/web.js" }
        ],
        "compounds": [
            { "name": "Full Stack", "configurations": ["API", "Web"] }
        ]
    }"#;
    let cfgs = parse_launch_json(body, ".vscode/launch.json");
    let mut compound = parse_compounds(body, ".vscode/launch.json").remove(0);
    compound.no_debug = true;
    let members = resolve_compound(&compound, &cfgs, &[]).unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.no_debug));
    let mut mixed = cfgs;
    mixed[1].request = RequestKind::Attach;
    let error = resolve_compound(&compound, &mixed, &[]).unwrap_err();
    assert!(error.contains("Web") && error.contains("attach"), "{error}");
    compound.no_debug = false;
    assert!(resolve_compound(&compound, &mixed, &[]).is_ok());
}

//! The language-server manager's own tests, moved out of manager.rs (#2062).

use super::*;
use lsp_types::{
    LanguageString, Location, LocationLink, MarkupContent, SemanticTokensLegend,
    SemanticTokensOptions,
};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Shared test helpers and stub-server fixtures
// ---------------------------------------------------------------------------

fn def_range(line: u32, ch: u32) -> lsp_types::Range {
    let p = lsp_types::Position {
        line,
        character: ch,
    };
    lsp_types::Range { start: p, end: p }
}

fn semantic_caps(range: Option<bool>) -> ServerCapabilities {
    ServerCapabilities {
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: vec![SemanticTokenType::PARAMETER],
                    token_modifiers: vec![],
                },
                range,
                full: Some(SemanticTokensFullOptions::Bool(true)),
                work_done_progress_options: Default::default(),
            },
        )),
        ..Default::default()
    }
}

/// A nested `documentSymbol` reply from JSON.
fn nested_reply(json: serde_json::Value) -> DocumentSymbolResponse {
    DocumentSymbolResponse::Nested(serde_json::from_value(json).unwrap())
}

fn doc_symbol(name: &str, line: u32, children: serde_json::Value) -> serde_json::Value {
    let pos = serde_json::json!({"line": line, "character": 2});
    let range = serde_json::json!({"start": pos, "end": pos});
    serde_json::json!({
        "name": name, "kind": 5, "range": range, "selectionRange": range,
        "children": children,
    })
}

/// Every yes-or-no answer in a [`ServerSupport`], by name, so a table test
/// can say which one is wrong.
fn support_flags(s: &ServerSupport) -> Vec<(&'static str, bool)> {
    vec![
        ("completion", s.supports_completion),
        ("signature help", s.supports_signature_help),
        ("workspace diagnostics", s.supports_workspace_diagnostics),
        ("document diagnostics", s.supports_document_diagnostics),
        ("hover", s.supports_hover),
        ("definition", s.supports_definition),
        ("document symbol", s.supports_document_symbol),
        ("declaration", s.supports_declaration),
        ("type definition", s.supports_type_definition),
        ("implementation", s.supports_implementation),
        ("references", s.supports_references),
        ("document highlight", s.supports_document_highlight),
        ("linked editing", s.supports_linked_editing),
        ("inline completion", s.supports_inline_completion),
        ("selection range", s.supports_selection_range),
        ("call hierarchy", s.supports_call_hierarchy),
        ("type hierarchy", s.supports_type_hierarchy),
        ("workspace symbols", s.supports_workspace_symbols),
        ("rename", s.supports_rename),
        ("prepare rename", s.supports_prepare_rename),
        ("formatting", s.supports_formatting),
        ("range formatting", s.supports_range_formatting),
        ("code action", s.supports_code_action),
        ("semantic tokens range", s.semantic_supports_range),
        ("inlay hints", s.supports_inlay_hints),
        ("document link", s.supports_document_link),
        ("code lens", s.supports_code_lens),
        ("code lens resolve", s.code_lens_resolve),
        ("folding range", s.supports_folding_range),
        ("document color", s.supports_document_color),
    ]
}

fn support_of(caps: serde_json::Value, type_hierarchy: bool) -> ServerSupport {
    let caps: ServerCapabilities = serde_json::from_value(caps).expect("capabilities");
    server_support(&caps, type_hierarchy)
}

/// The `python3` the stub server runs under, if there is one.
fn python_for_stub_server() -> Option<std::path::PathBuf> {
    crate::proc::find::on_path("python3")
}

fn any_python_completion_server_on_path() -> bool {
    is_on_path("basedpyright-langserver") || is_on_path("pyright-langserver") || is_on_path("ty")
}

fn drain_blocking<T>(mut poll: impl FnMut() -> Option<T>, timeout: Duration) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(r) = poll() {
            return Some(r);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stub_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Build a fresh [`WorkerState`] rooted at `root` with `registry`.
fn test_worker(root: &Path, registry: ServerRegistry) -> WorkerState {
    let (diagnostics_tx, _diag_rx) = std_mpsc::channel();
    let (progress_tx, _prog_rx) = std_mpsc::channel();
    WorkerState {
        workspace_root: root.to_path_buf(),
        eslint: Default::default(),
        settings: Default::default(),
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support: Arc::new(StdMutex::new(LangCapabilitySupport::default())),
        semantic_refresh: Arc::new(AtomicBool::new(false)),
        inlay_refresh: Arc::new(AtomicBool::new(false)),
        diagnostic_refresh: Arc::new(AtomicBool::new(false)),
        workspace_report_tx: std_mpsc::channel().0,
        diagnostics_tx,
        progress_tx,
        restarts: ServerRestarts::default(),
        in_flight_decorations: HashMap::new(),
    }
}

/// Spawn one stub [`LspClient`] with default client capabilities and discarded
/// notification channels.
async fn spawn_stub_client(config: &ServerConfig, root: &Path) -> LspClient {
    let (diag_tx, _diag_rx) = std_mpsc::channel();
    let (prog_tx, _prog_rx) = std_mpsc::channel();
    LspClient::spawn(
        config,
        root,
        build_client_capabilities(),
        None,
        None,
        &[],
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        diag_tx,
        prog_tx,
    )
    .await
    .expect("the stub server handshakes")
}

/// Build a [`WorkerState`] with one Python stub server whose `body` runs after
/// [`PY_LSP_IO`].
fn python_stub_worker(python: &Path, root: &Path, name: &'static str, body: &str) -> WorkerState {
    let registry = python_stub_registry(python, root, name, body);
    test_worker(root, registry)
}

/// Minimal LSP server loop that answers `initialize` and appends every
/// incoming method name to the log file given as argv[1]. Prepended with
/// `prefix` (e.g. `CAPABILITIES = ...` or pid logging) and [`PY_LSP_IO`].
fn recorder_script(prefix: &str) -> String {
    format!(
        r#"{prefix}{PY_LSP_IO}
log = open(sys.argv[1], "a")
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if method == "textDocument/didOpen" and globals().get("LOG_LANGUAGE_ID"):
        log.write(method + " " + msg["params"]["textDocument"]["languageId"] + "\n")
    elif method == "textDocument/didSave":
        log.write(method + " " + json.dumps(msg["params"].get("text")) + "\n")
    else:
        log.write(method + "\n")
    log.flush()
    if "id" in msg:
        if method == "initialize":
            capabilities = globals().get("CAPABILITIES", {{}})
            send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": capabilities}}}})
        else:
            send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
    if method == "exit":
        break
"#
    )
}

// ---------------------------------------------------------------------------
// Language resolution, project roots, and binary / rustup discovery
// ---------------------------------------------------------------------------

/// #1574: the server follows `files_associations`: a `.tpl` associated
/// with HTML gets the HTML server, and a file associated with a
/// language that has no server gets none, not its extension's.
#[test]
fn an_associated_file_gets_its_associations_server() {
    let tmp = tempfile::tempdir().unwrap();
    let map = [
        ("*.tpl", "html"),
        ("*.rs", "plaintext"),
        ("*.py", "klingon"),
    ]
    .iter()
    .map(|(g, id)| (g.to_string(), id.to_string()))
    .collect();
    crate::highlight::set_file_associations(tmp.path(), &map);
    assert_eq!(
        path_to_language(&tmp.path().join("card.tpl")),
        crate::ext_manifest::languages::resolve("html")
    );
    assert!(crate::ext_manifest::languages::resolve("html").is_some());
    assert_eq!(path_to_language(&tmp.path().join("main.rs")), None);
    assert_eq!(
        path_to_language(&tmp.path().join("lib.py")),
        crate::ext_manifest::languages::resolve("python"),
        "an unknown association id keeps its extension's server"
    );
    assert!(crate::ext_manifest::languages::resolve("python").is_some());
    assert_eq!(
        path_to_language(&tmp.path().join("main.go")),
        crate::ext_manifest::languages::resolve("go"),
        "an unassociated file keeps its extension's server"
    );
}

/// A settings push can trigger an immediate pull. The latter must see
/// that same snapshot, including after a layer is removed.
#[test]
fn per_server_configuration_live_reload_and_yaml_style_missing_sections() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let registry=python_stub_worker(&python,&root,"configured",r#"
import pathlib
out = open(pathlib.Path(__file__).with_suffix(".log"), "a")
counter = 0
while (m := read_msg()) is not None:
    method = m.get("method")
    params = m.get("params", {})
    if method == "initialize":
        caps = params["capabilities"]["workspace"]
        assert caps["configuration"] and caps["didChangeConfiguration"]["dynamicRegistration"]
        send({"jsonrpc":"2.0","id":m["id"],"result":{"capabilities":{}}})
    elif method == "initialized":
        send({"jsonrpc":"2.0","id":100,"method":"client/registerCapability","params":{"registrations":[{"id":"cfg","method":"workspace/didChangeConfiguration"}]}})
    elif method == "workspace/didChangeConfiguration":
        counter += 1
        print(json.dumps(["push",params["settings"]]),file=out,flush=True)
        items = [{"section":s} for s in ["yaml","http","[yaml]","editor","files","test.nested"]] + [{}]
        send({"jsonrpc":"2.0","id":100+counter,"method":"workspace/configuration","params":{"items":items}})
    elif method is None:
        assert "error" not in m
        if m["id"] != 100:
            print(json.dumps(["pull",m["result"]]),file=out,flush=True)
    elif method == "exit":
        break
    elif "id" in m:
        send({"jsonrpc":"2.0","id":m["id"],"result":None})
"#).registry;
    let manager = LspManager::new(root.clone()).unwrap();
    manager
        .cmd_tx
        .send(Cmd::ReplaceRegistry { registry })
        .unwrap();
    let log = root.join("configured.log");
    let config = |s: serde_json::Value| {
        let values = Arc::new(std::collections::BTreeMap::from([("configured".into(), s)]));
        manager.configure(&values);
        manager.configure(&values);
    };
    let check = |n: usize, expected: serde_json::Value| {
        let lines = drain_blocking(
            || {
                let text = std::fs::read_to_string(&log).ok()?;
                let lines: Vec<serde_json::Value> = text
                    .lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect();
                (lines.len() >= n * 2).then_some(lines)
            },
            Duration::from_secs(8),
        )
        .expect("the server received its push and pull reply");
        assert_eq!(lines[n * 2 - 2], serde_json::json!(["push", expected]));
        assert_eq!(
            lines[n * 2 - 1],
            serde_json::json!([
                "pull",
                [
                    null,
                    null,
                    null,
                    null,
                    null,
                    expected["test"]["nested"],
                    expected
                ]
            ])
        );
    };
    let first = serde_json::json!({"test":{"nested":1}});
    config(first.clone());
    manager.open_doc(root.join("m.py"), "x=1\n".into());
    check(1, first);
    let next = serde_json::json!({"test":{"nested":false}});
    config(next.clone());
    check(2, next);
    manager.configure(&Default::default());
    check(3, serde_json::json!({}));
}

/// #1532, #1084: CSS preprocessors resolve to `scss`/`less` (never `.sass`),
/// and JSON-with-comments files open as `jsonc` while plain JSON stays `json`.
#[test]
fn path_to_language_resolves_css_preprocessors_and_jsonc() {
    assert_eq!(
        path_to_language(Path::new("src/app.scss")).map(|l| l.lsp_id()),
        Some("scss")
    );
    assert_eq!(
        path_to_language(Path::new("src/theme.less")).map(|l| l.lsp_id()),
        Some("less")
    );
    assert_eq!(path_to_language(Path::new("old.sass")), None);
    assert_eq!(
        path_to_language(Path::new("plain.css")),
        Some(Language::CSS)
    );

    let jsonc = Language::from_lsp_id("jsonc").expect("jsonc is a language");
    for path in [
        "/repo/tsconfig.json",
        "/repo/.vscode/launch.json",
        "/repo/.babelrc",
        "/repo/notes.jsonc",
    ] {
        let lang = path_to_language(Path::new(path));
        assert_eq!(lang, Some(jsonc), "{path}");
        assert_eq!(lang.unwrap().lsp_id(), "jsonc");
    }
    let keybindings = crate::paths::config_dir().join("keybindings.json");
    assert_eq!(path_to_language(&keybindings), Some(jsonc));
    assert_eq!(
        path_to_language(Path::new("/repo/package.json")),
        Some(Language::JSON)
    );
}

/// #1470: every syntax-only file family has a usable server mapping even
/// when the computer running this test has none of those tools installed.
#[test]
fn path_language_servers_match_the_syntax_names_and_report_missing_tools() {
    let registry = ServerRegistry::with_defaults();
    for (files, id, command, args) in [
        (&["Main.java"][..], "java", "jdtls", &[][..]),
        (
            &[
                "task.rb",
                "lib.gemspec",
                "Gemfile",
                "Rakefile",
                "Vagrantfile",
            ],
            "ruby",
            "ruby-lsp",
            &[],
        ),
        (&["Demo.cs", "script.csx"], "csharp", "csharp-ls", &[]),
        (&["orders.sql"], "sql", "sqls", &[]),
        (
            &[
                "Dockerfile",
                "Containerfile",
                "Dockerfile.dev",
                "build.dockerfile",
            ],
            "dockerfile",
            "docker-langserver",
            &["--stdio"],
        ),
        (
            &[
                "Makefile",
                "makefile",
                "GNUmakefile",
                "rules.mk",
                "more.mak",
            ],
            "makefile",
            "make-ls",
            &[],
        ),
    ] {
        let lang = Language(id);
        for file in files {
            assert_eq!(path_to_language(Path::new(file)), Some(lang), "{file}");
        }
        let servers = registry.for_language(lang);
        assert_eq!(servers.len(), 1, "{id}");
        assert_eq!(servers[0].command, command);
        assert_eq!(servers[0].args, args);
        assert!(servers[0].provision.is_none());
        let note = missing_servers_note(lang, servers, |_| None).unwrap();
        assert!(note.contains(command) && note.contains("PATH"), "{note}");
    }
    let disabled = std::collections::BTreeSet::from([String::from("lsp-ruby")]);
    let filtered = ServerRegistry::with_user_extensions_filtered(&[], &disabled);
    assert!(filtered.for_language(Language("ruby")).is_empty());
    assert_eq!(filtered.for_language(Language("java"))[0].command, "jdtls");
}

/// #1470: prewarming and per-file rooting agree on named project files.
#[test]
fn project_root_suffix_markers_respect_the_owning_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let service = root.join("web");
    let src = service.join("src");
    std::fs::create_dir_all(src.join("fake.csproj")).unwrap();
    let lang = Language("csharp");
    let file = src.join("Page.cs");
    std::fs::write(root.join("App.sln"), "").unwrap();
    assert!(crate::ext_manifest::languages::languages_evident_in(root).contains(&lang));
    assert!(!crate::ext_manifest::languages::languages_evident_in(&src).contains(&lang));
    assert_eq!(project_root_within(&file, lang, root), root);
    assert_eq!(project_root_within(&file, lang, &service), service);
    for marker in ["Web.csproj", "Web.slnx"] {
        let manifest = service.join(marker);
        std::fs::write(&manifest, "").unwrap();
        assert!(crate::ext_manifest::languages::languages_evident_in(&service).contains(&lang));
        assert_eq!(project_root_within(&file, lang, root), service);
        std::fs::remove_file(manifest).unwrap();
    }
    for (id, marker) in [
        ("java", "build.gradle.kts"),
        ("ruby", "Gemfile"),
        ("makefile", "GNUmakefile"),
    ] {
        std::fs::write(service.join(marker), "").unwrap();
        assert_eq!(project_root_within(&file, Language(id), root), service);
    }
}

/// `project_root_within` picks the nearest matching language manifest, falls
/// back to workspace root when none exists, and ignores manifests of other
/// languages.
#[test]
fn project_root_within_picks_nearest_matching_manifest_or_workspace_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Monorepo Python sub-project with its own pyproject.toml.
    let svc = root.join("app").join("svc");
    std::fs::create_dir_all(svc.join("src/pkg")).unwrap();
    std::fs::write(svc.join("pyproject.toml"), b"[project]\n").unwrap();
    assert_eq!(
        project_root_within(&svc.join("src/pkg/mod.py"), Language::PYTHON, root),
        svc,
        "nearest matching manifest anchors the sub-project"
    );

    // Loose file with no manifest anywhere up the tree falls back to root.
    let loose = root.join("a/b/loose.py");
    std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
    assert_eq!(
        project_root_within(&loose, Language::PYTHON, root),
        root,
        "no manifest falls back to workspace root"
    );

    // Cargo.toml anchors Rust, not Python.
    let sub = root.join("sub");
    std::fs::create_dir_all(sub.join("src")).unwrap();
    std::fs::write(sub.join("Cargo.toml"), b"[package]\n").unwrap();
    assert_eq!(
        project_root_within(&sub.join("script.py"), Language::PYTHON, root),
        root,
        "Cargo.toml must not anchor a Python file"
    );
    assert_eq!(
        project_root_within(&sub.join("src/main.rs"), Language::RUST, root),
        sub,
        "Cargo.toml anchors a Rust file"
    );
}

/// #930: `resolve_config` skips commands missing from PATH while keeping
/// present ones, and `missing_servers_note` names the missing command and
/// required build tool only when no server can be installed.
#[test]
fn resolve_config_and_missing_server_notes() {
    use crate::lsp::install::Provision;

    let absent = ServerConfig {
        name: "fake",
        command: "definitely-not-a-real-binary-zzzqqq".into(),
        args: vec![],
        language: Language::GO,
        initialization_options: None,
        provision: None,
    };
    assert!(
        resolve_config(&absent, false).is_none(),
        "a server whose command isn't on PATH must be skipped"
    );
    let present = ServerConfig {
        name: "shell",
        command: "sh".into(),
        args: vec![],
        language: Language::BASH,
        initialization_options: None,
        provision: None,
    };
    assert!(
        resolve_config(&present, false).is_some(),
        "a server whose command is on PATH must resolve"
    );

    let nothing_missing = |_: &Provision| None;
    assert_eq!(
        missing_servers_note(
            Language::LUA,
            &[ServerConfig::lua_language_server()],
            nothing_missing
        )
        .as_deref(),
        Some(
            "Lua: no language server, so no diagnostics or completion (lua-language-server isn't on PATH)"
        )
    );
    assert_eq!(
        missing_servers_note(Language::GO, &[ServerConfig::gopls()], |_: &Provision| {
            Some("go")
        })
        .as_deref(),
        Some(
            "Go: no language server, so no diagnostics or completion (gopls isn't on PATH, and installing it needs go)"
        )
    );
    // An install that can run reports its own progress, so no note.
    assert_eq!(
        missing_servers_note(Language::GO, &[ServerConfig::gopls()], nothing_missing),
        None
    );
    let python = [ServerConfig::ty(), ServerConfig::basedpyright()];
    assert_eq!(
        missing_servers_note(Language::PYTHON, &python, nothing_missing),
        None
    );
    assert_eq!(
        missing_servers_note(Language::LUA, &[], nothing_missing),
        None
    );
}

/// #930: opening a file whose language has no server on PATH used to be
/// silent apart from lsp.log. It is now said once in OUTPUT › Server
/// Provisioning, not again for another file or another project root.
#[test]
fn a_language_left_without_a_server_is_reported_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let lang = Language("issue930-no-server");
    let mut registry = ServerRegistry::new();
    registry.register(
        lang,
        ServerConfig {
            name: "issue930-server",
            command: "issue930-not-a-real-server".into(),
            args: vec![],
            language: lang,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = test_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.ensure_clients(lang, &root));
    handle.block_on(state.ensure_clients(lang, &root));
    handle.block_on(state.ensure_clients(lang, &root.join("other")));
    let notes: Vec<String> = crate::output::snapshot(crate::output::CHANNEL_PROVISION)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.text.contains("issue930-not-a-real-server"))
        .map(|l| l.text)
        .collect();
    assert_eq!(
        notes,
        [
            "issue930-no-server: no language server, so no diagnostics or completion (issue930-not-a-real-server isn't on PATH)"
        ],
        "the missing server must be reported exactly once"
    );
}

#[cfg(unix)]
#[test]
fn resolve_path_only_pins_a_fallback_dir_binary_to_its_absolute_path() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let bin = dir.join("rust-analyzer");
    std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = ServerConfig {
        name: "rust-analyzer",
        command: "rust-analyzer".into(),
        args: vec![],
        language: Language::RUST,
        initialization_options: None,
        provision: None,
    };

    // Not on PATH, but present in a fallback dir: must resolve to the
    // ABSOLUTE binary path (so a GUI-launched croft with a stripped PATH
    // still spawns it) and prepend that dir to the child's PATH.
    let (resolved, extra) = resolve_path_only(&cfg, false, std::slice::from_ref(&dir))
        .expect("a binary in a fallback dir must resolve");
    assert_eq!(resolved.command, bin.to_string_lossy());
    assert_eq!(extra, std::slice::from_ref(&dir));

    // Already on PATH: spawn the bare command, no extra PATH entries.
    let (resolved, extra) = resolve_path_only(&cfg, true, std::slice::from_ref(&dir))
        .expect("an on-PATH server must resolve");
    assert_eq!(resolved.command, "rust-analyzer");
    assert!(extra.is_empty());

    // Neither on PATH nor in any fallback dir: skip.
    assert!(
        resolve_path_only(&cfg, false, &[]).is_none(),
        "a server missing everywhere must be skipped"
    );
}

/// A stand-in rustup in `dir/bin` with a `rust-analyzer` proxy linked to
/// it, returned as (rustup, proxy). Like the real one, it finds
/// `rust-analyzer` only for a project whose `rust-toolchain.toml` pins a
/// toolchain carrying it, names `stable` the active toolchain elsewhere,
/// and cannot name one where the pinned toolchain is not installed.
#[cfg(unix)]
fn fake_rustup(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let rustup = bin.join("rustup");
    let script = r#"#!/bin/sh
case "$1" in
which)
  [ "$RUSTUP_AUTO_INSTALL" = 0 ] || touch installed-a-toolchain
  if [ -f rust-toolchain.toml ]; then echo "$PWD/$2"; exit 0; fi
  echo "error: not a file" >&2
  exit 1 ;;
show)
  [ -f not-installed ] && exit 1
  echo "stable-ARCH-unknown-linux-gnu (default)" ;;
esac
"#;
    std::fs::write(&rustup, script.replace("ARCH", std::env::consts::ARCH)).unwrap();
    std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
    let proxy = bin.join("rust-analyzer");
    std::os::unix::fs::symlink("rustup", &proxy).unwrap();
    // Wait out "Text file busy" once: a test forking while the script
    // was open for writing holds it until that child execs.
    crate::proc::output_retrying_busy(std::process::Command::new(&rustup).arg("-V"))
        .expect("the stand-in rustup runs");
    (rustup, proxy)
}

#[cfg(unix)]
#[test]
fn a_rustup_proxy_is_told_apart_from_a_program_of_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let (rustup, proxy) = fake_rustup(tmp.path());
    let hard = tmp.path().join("bin/cargo-fmt");
    std::fs::hard_link(&rustup, &hard).unwrap();
    let elsewhere = tmp.path().join("rust-analyzer");
    std::os::unix::fs::symlink(&proxy, &elsewhere).unwrap();
    for (link, how) in [
        (proxy, "symlink"),
        (hard, "hard link"),
        (elsewhere, "link to a proxy"),
    ] {
        let found = rustup_behind(&link).unwrap_or_else(|| panic!("a {how} to rustup is a proxy"));
        assert_eq!(
            (found.file_name(), file_id(&found)),
            (rustup.file_name(), file_id(&rustup))
        );
    }
    let own = tmp.path().join("bin/clangd");
    std::fs::copy(&rustup, &own).unwrap();
    assert_eq!(
        rustup_behind(&own),
        None,
        "a binary of its own is never questioned"
    );
}

/// #927: rustup has a `rust-analyzer` proxy for every toolchain, so
/// whether it can start one is a question about the toolchain the project
/// selects, asked from its root. Where it cannot, croft must not spawn it.
#[cfg(unix)]
#[test]
fn a_rustup_proxy_without_the_component_is_not_the_server_croft_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let (rustup, proxy) = fake_rustup(tmp.path());
    let project = |name: &str, file: Option<&str>| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        if let Some(file) = file {
            std::fs::write(dir.join(file), "").unwrap();
        }
        dir
    };
    let default = project("default", None);
    let pinned = project("pinned", Some("rust-toolchain.toml"));
    let uninstalled = project("uninstalled", Some("not-installed"));
    let name = "croft-test-927-rust-analyzer";
    let config = ServerConfig {
        name,
        command: proxy.to_string_lossy().into_owned(),
        args: vec![],
        language: Language::RUST,
        initialization_options: None,
        // No download for any platform, so croft's copy never lands here.
        provision: Some(crate::lsp::install::Provision::Binary {
            targets: &[],
            bin: "rust-analyzer",
            archive: crate::lsp::install::ArchiveKind::Gz,
            bin_path: None,
            termux_pkg: None,
            sha256: &[],
        }),
    };
    let rt = stub_runtime();
    let kept = rt.block_on(resolve_for_root(&config, &pinned, false));
    assert_eq!(
        kept.map(|(c, _)| c.command),
        Some(config.command.clone()),
        "a toolchain that has rust-analyzer keeps rustup's proxy, matching the user's compiler"
    );
    assert!(
        rt.block_on(resolve_for_root(&config, &default, false))
            .is_none(),
        "a proxy that can only print 'Unknown binary' must give way to croft's copy"
    );
    assert_eq!(
        crate::lsp::install::failure_status(name, "download failed".into()),
        "download failed; run: rustup component add rust-analyzer --toolchain stable",
        "if croft's copy cannot be had either, the status line says how to get rustup's, \
             for the toolchain the project selects whatever directory it is typed in"
    );
    assert_eq!(
        rt.block_on(rustup_lacks(&rustup, "rust-analyzer", &default)),
        Some(RustupLack {
            why: String::from("rustup's 'stable' toolchain has no rust-analyzer"),
            fix: String::from("rustup component add rust-analyzer --toolchain stable"),
        }),
    );
    // Ages a verdict past its recheck, as 30 s would.
    let backdate = |dir: &Path| {
        if let Ok(mut verdicts) = RUSTUP_VERDICTS.lock()
            && let Some((asked, _)) = verdicts.get_mut(&(name, dir.to_path_buf()))
            && let Some(due) = asked.checked_sub(RUSTUP_RECHECK)
        {
            *asked = due;
        }
    };
    // The user runs that command. A fresh verdict still holds; once it is
    // due a recheck, rustup's own server is the one croft starts, with no
    // restart.
    std::fs::write(default.join("rust-toolchain.toml"), "").unwrap();
    assert!(
        rt.block_on(resolve_for_root(&config, &default, false))
            .is_none()
    );
    backdate(&default);
    assert_eq!(
        rt.block_on(resolve_for_root(&config, &default, false))
            .map(|(c, _)| c.command),
        Some(config.command.clone()),
        "the component added since is found when the verdict is asked again"
    );
    assert_eq!(
        rt.block_on(rustup_lacks(&rustup, "rust-analyzer", &uninstalled)),
        None,
        "a toolchain that is not installed yet is the proxy's to install"
    );
    // A rustup that could not say (here the toolchain was not installed
    // yet) keeps the proxy, and is asked again too: the toolchain it
    // installed has no rust-analyzer.
    assert!(
        rt.block_on(resolve_for_root(&config, &uninstalled, false))
            .is_some()
    );
    std::fs::remove_file(uninstalled.join("not-installed")).unwrap();
    backdate(&uninstalled);
    assert!(
        rt.block_on(resolve_for_root(&config, &uninstalled, false))
            .is_none(),
        "an open question is asked again, and the proxy gives way"
    );
    assert!(
        [default, pinned, uninstalled]
            .iter()
            .all(|dir| !dir.join("installed-a-toolchain").exists()),
        "asking must never install a toolchain"
    );
}

// ---------------------------------------------------------------------------
// Client & server capabilities
// ---------------------------------------------------------------------------

/// `build_client_capabilities` declares the window, workspace, and textDocument
/// flags servers gate features on (#533, #854, #908, #1284, #1522, #1540,
/// #1599).
#[test]
fn client_capabilities_advertise_required_protocol_features() {
    let caps = build_client_capabilities();
    assert_eq!(
        caps.text_document
            .as_ref()
            .and_then(|d| d.hover.as_ref())
            .and_then(|h| h.content_format.as_deref()),
        Some(&[MarkupKind::Markdown, MarkupKind::PlainText][..])
    );

    // window: workDoneProgress, showDocument, showMessage.messageActionItem (#1599)
    let window = caps.window.expect("window capabilities must be set");
    assert_eq!(window.work_done_progress, Some(true));
    assert_eq!(
        window.show_document.map(|d| d.support),
        Some(true),
        "window.showDocument"
    );
    assert!(
        window
            .show_message
            .and_then(|m| m.message_action_item)
            .is_some(),
        "window.showMessage.messageActionItem"
    );

    // workspace: workspaceFolders, diagnostic refresh (#533), watched files (#908)
    let ws = caps.workspace.expect("workspace capabilities must be set");
    assert_eq!(
        ws.workspace_folders,
        Some(true),
        "workspaceFolders gates folder-aware server features"
    );
    assert_eq!(
        ws.diagnostic
            .as_ref()
            .expect("workspace.diagnostic must be declared")
            .refresh_support,
        Some(true),
        "refreshSupport lets a server request a diagnostic re-pull"
    );
    let watched = ws
        .did_change_watched_files
        .expect("workspace.didChangeWatchedFiles must be declared");
    assert_eq!(watched.dynamic_registration, Some(true));
    assert_eq!(watched.relative_pattern_support, Some(true));

    // textDocument: goto linkSupport (#1284), synchronization didSave (#854),
    // pull diagnostics (#533), publishDiagnostics tags/links (#1522, #1540),
    // codeAction literal + resolve support.
    let td = caps
        .text_document
        .expect("text document capabilities must be set");
    for (name, goto) in [
        ("definition", td.definition),
        ("declaration", td.declaration),
        ("typeDefinition", td.type_definition),
        ("implementation", td.implementation),
    ] {
        let goto = goto.unwrap_or_else(|| panic!("{name} capability must be declared"));
        assert_eq!(goto.link_support, Some(true), "{name}.linkSupport");
        assert_eq!(goto.dynamic_registration, Some(false), "{name}");
    }

    let sync = td
        .synchronization
        .expect("textDocument.synchronization must be declared");
    assert_eq!(sync.did_save, Some(true));
    assert_eq!(
        sync.dynamic_registration,
        Some(false),
        "dynamic registration would move rust-analyzer's didSave to registerCapability"
    );

    assert!(
        td.diagnostic.is_some(),
        "textDocument.diagnostic gates diagnosticProvider"
    );
    let publish = td
        .publish_diagnostics
        .expect("publishDiagnostics must be declared");
    assert_eq!(
        publish.tag_support.map(|t| t.value_set),
        Some(vec![
            lsp_types::DiagnosticTag::UNNECESSARY,
            lsp_types::DiagnosticTag::DEPRECATED,
        ])
    );
    assert_eq!(publish.code_description_support, Some(true));

    let ca = td
        .code_action
        .expect("code action client capability must be declared");
    let kinds = ca
        .code_action_literal_support
        .expect("codeActionLiteralSupport must be declared")
        .code_action_kind
        .value_set;
    assert!(kinds.iter().any(|k| k == "source.organizeImports"));
    assert!(kinds.iter().any(|k| k == "quickfix"));
    let resolves = ca
        .resolve_support
        .expect("resolveSupport must be declared so deferred edits resolve")
        .properties;
    assert!(resolves.iter().any(|p| p == "edit"));
    assert_eq!(ca.data_support, Some(true));
}

/// #2062: `server_support` maps empty capabilities to all-off, every advertised
/// provider to its own flag/metadata, and bare `false` providers to unsupported.
#[test]
fn server_support_maps_empty_enabled_and_false_capabilities() {
    // Empty server advertises nothing -> everything off.
    let empty = support_of(serde_json::json!({}), false);
    for (name, on) in support_flags(&empty) {
        assert!(!on, "empty: {name} must be off");
    }
    assert_eq!(empty.completion_triggers, "");
    assert_eq!(empty.diagnostic_identifier, None);
    assert_eq!(empty.save_notify, SaveNotify::Never);
    assert_eq!(empty.on_type_triggers, None);
    assert!(empty.semantic_legend.is_none());
    assert!(empty.server_commands.is_empty());
    assert!(empty.will_rename.is_none() && empty.did_rename.is_none());

    // Every advertised provider turns on its own flag and metadata.
    let rs_files = serde_json::json!({"filters": [{"pattern": {"glob": "**/*.rs"}}]});
    let full = support_of(
        serde_json::json!({
            "completionProvider": {"triggerCharacters": [".", "->", ":"]},
            "signatureHelpProvider": {"triggerCharacters": ["("]},
            "diagnosticProvider": {
                "identifier": "lint",
                "interFileDependencies": false,
                "workspaceDiagnostics": true
            },
            "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": true}},
            "hoverProvider": true,
            "definitionProvider": true,
            "documentSymbolProvider": true,
            "declarationProvider": true,
            "typeDefinitionProvider": true,
            "implementationProvider": true,
            "referencesProvider": true,
            "documentHighlightProvider": true,
            "linkedEditingRangeProvider": true,
            "inlineCompletionProvider": true,
            "selectionRangeProvider": true,
            "callHierarchyProvider": true,
            "workspaceSymbolProvider": true,
            "renameProvider": {"prepareProvider": true},
            "documentFormattingProvider": true,
            "documentOnTypeFormattingProvider": {
                "firstTriggerCharacter": "}",
                "moreTriggerCharacter": [";", ")"]
            },
            "documentRangeFormattingProvider": true,
            "codeActionProvider": true,
            "semanticTokensProvider": {
                "legend": {"tokenTypes": ["function", "variable"], "tokenModifiers": []},
                "full": true,
                "range": true
            },
            "inlayHintProvider": true,
            "documentLinkProvider": {},
            "codeLensProvider": {"resolveProvider": true},
            "executeCommandProvider": {"commands": ["croft.fix"]},
            "foldingRangeProvider": true,
            "colorProvider": true,
            "workspace": {"fileOperations": {"willRename": rs_files, "didRename": rs_files}}
        }),
        true,
    );
    for (name, on) in support_flags(&full) {
        assert!(on, "full: {name} must be on");
    }
    assert_eq!(full.completion_triggers, ".:");
    assert_eq!(full.diagnostic_identifier.as_deref(), Some("lint"));
    assert_eq!(full.save_notify, SaveNotify::WithText);
    assert_eq!(full.on_type_triggers.as_deref(), Some("};)"));
    assert_eq!(
        full.semantic_legend.as_deref().map(Vec::as_slice),
        Some(["function".to_string(), "variable".to_string()].as_slice())
    );
    assert_eq!(full.server_commands.as_slice(), ["croft.fix"]);
    assert!(full.will_rename.is_some() && full.did_rename.is_some());

    // Bare `false` providers stay unsupported (vtsls `declarationProvider: false`).
    let disabled = support_of(
        serde_json::json!({
            "hoverProvider": false,
            "definitionProvider": false,
            "documentSymbolProvider": false,
            "declarationProvider": false,
            "typeDefinitionProvider": false,
            "implementationProvider": false,
            "referencesProvider": false,
            "documentHighlightProvider": false,
            "linkedEditingRangeProvider": false,
            "inlineCompletionProvider": false,
            "selectionRangeProvider": false,
            "callHierarchyProvider": false,
            "workspaceSymbolProvider": false,
            "renameProvider": false,
            "documentFormattingProvider": false,
            "documentRangeFormattingProvider": false,
            "codeActionProvider": false,
            "inlayHintProvider": false,
            "foldingRangeProvider": false,
            "colorProvider": false
        }),
        false,
    );
    for (name, on) in support_flags(&disabled) {
        assert!(!on, "false: {name} must be off");
    }
}

/// Capability predicates handle options objects, registration-options shapes,
/// and inner boolean flags (`workspaceDiagnostics`, `prepareProvider`,
/// `semanticTokens.range`, #533).
#[test]
fn capability_predicates_handle_options_and_inner_flags() {
    use lsp_types::{
        CodeActionOptions, CodeActionProviderCapability as CA, ColorProviderCapability as Color,
        ColorProviderOptions, FoldingProviderOptions, FoldingRangeProviderCapability as Fold,
        LinkedEditingRangeOptions, LinkedEditingRangeServerCapabilities as Linked, RenameOptions,
        SelectionRangeOptions, SelectionRangeProviderCapability as Sel,
        StaticTextDocumentColorProviderOptions,
    };

    // one_of_supported
    assert!(!one_of_supported(&None::<OneOf<bool, ()>>));
    assert!(!one_of_supported(&Some(OneOf::<bool, ()>::Left(false))));
    assert!(one_of_supported(&Some(OneOf::<bool, ()>::Left(true))));
    assert!(one_of_supported(&Some(OneOf::<bool, ()>::Right(()))));

    // code_action_supported
    assert!(!code_action_supported(&None));
    assert!(!code_action_supported(&Some(CA::Simple(false))));
    assert!(code_action_supported(&Some(CA::Simple(true))));
    assert!(code_action_supported(&Some(CA::Options(
        CodeActionOptions::default()
    ))));

    // workspace_diagnostics_supported reads the inner flag on both Options and
    // RegistrationOptions (#533).
    let diag_opts = |workspace: bool| lsp_types::DiagnosticOptions {
        identifier: None,
        inter_file_dependencies: false,
        workspace_diagnostics: workspace,
        work_done_progress_options: Default::default(),
    };
    let diag_reg = |workspace: bool| lsp_types::DiagnosticRegistrationOptions {
        text_document_registration_options: Default::default(),
        diagnostic_options: diag_opts(workspace),
        static_registration_options: Default::default(),
    };
    assert!(!workspace_diagnostics_supported(&None));
    assert!(!workspace_diagnostics_supported(&Some(
        DiagnosticServerCapabilities::Options(diag_opts(false))
    )));
    assert!(workspace_diagnostics_supported(&Some(
        DiagnosticServerCapabilities::Options(diag_opts(true))
    )));
    assert!(!workspace_diagnostics_supported(&Some(
        DiagnosticServerCapabilities::RegistrationOptions(diag_reg(false))
    )));
    assert!(workspace_diagnostics_supported(&Some(
        DiagnosticServerCapabilities::RegistrationOptions(diag_reg(true))
    )));

    // semantic_tokens_range_supported
    assert!(semantic_tokens_range_supported(&semantic_caps(Some(true))));
    assert!(!semantic_tokens_range_supported(&semantic_caps(None)));
    assert!(!semantic_tokens_range_supported(&semantic_caps(Some(
        false
    ))));
    assert!(!semantic_tokens_range_supported(
        &ServerCapabilities::default()
    ));

    // prepare_rename_supported requires Options with prepare_provider == Some(true)
    assert!(!prepare_rename_supported(&None));
    assert!(!prepare_rename_supported(&Some(OneOf::Left(true))));
    assert!(!prepare_rename_supported(&Some(OneOf::Right(
        RenameOptions {
            prepare_provider: None,
            work_done_progress_options: Default::default(),
        }
    ))));
    assert!(prepare_rename_supported(&Some(OneOf::Right(
        RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        }
    ))));

    // linked_editing_supported
    assert!(!linked_editing_supported(&None));
    assert!(!linked_editing_supported(&Some(Linked::Simple(false))));
    assert!(linked_editing_supported(&Some(Linked::Simple(true))));
    assert!(linked_editing_supported(&Some(Linked::Options(
        LinkedEditingRangeOptions::default()
    ))));

    // folding_range_supported
    assert!(!folding_range_supported(&None));
    assert!(!folding_range_supported(&Some(Fold::Simple(false))));
    assert!(folding_range_supported(&Some(Fold::Simple(true))));
    assert!(folding_range_supported(&Some(Fold::FoldingProvider(
        FoldingProviderOptions {}
    ))));
    assert!(folding_range_supported(&Some(Fold::Options(
        StaticTextDocumentColorProviderOptions {
            document_selector: None,
            id: None,
        }
    ))));

    // selection_range_supported
    assert!(!selection_range_supported(&None));
    assert!(!selection_range_supported(&Some(Sel::Simple(false))));
    assert!(selection_range_supported(&Some(Sel::Simple(true))));
    assert!(selection_range_supported(&Some(Sel::Options(
        SelectionRangeOptions {
            work_done_progress_options: Default::default(),
        }
    ))));

    // color_provider_supported
    assert!(!color_provider_supported(&None));
    assert!(!color_provider_supported(&Some(Color::Simple(false))));
    assert!(color_provider_supported(&Some(Color::Simple(true))));
    assert!(color_provider_supported(&Some(Color::ColorProvider(
        ColorProviderOptions {}
    ))));
}

/// #854: every shape `textDocumentSync` can take, read the way the spec
/// (and, for the pre-`save` kind number, VS Code) reads it.
#[test]
fn save_notify_reads_every_text_document_sync_shape() {
    use lsp_types::{
        SaveOptions, TextDocumentSyncCapability as Sync, TextDocumentSyncKind,
        TextDocumentSyncOptions, TextDocumentSyncSaveOptions as Save,
    };
    let options = |save: Option<Save>| {
        Some(Sync::Options(TextDocumentSyncOptions {
            open_close: Some(true),
            change: Some(TextDocumentSyncKind::INCREMENTAL),
            save,
            ..Default::default()
        }))
    };
    let with = |include_text| Some(Save::SaveOptions(SaveOptions { include_text }));
    let cases = [
        ("absent sync", None, SaveNotify::Never),
        ("options without save", options(None), SaveNotify::Never),
        (
            "save: false",
            options(Some(Save::Supported(false))),
            SaveNotify::Never,
        ),
        (
            "save: true",
            options(Some(Save::Supported(true))),
            SaveNotify::WithoutText,
        ),
        ("save: {}", options(with(None)), SaveNotify::WithoutText),
        (
            "includeText: false",
            options(with(Some(false))),
            SaveNotify::WithoutText,
        ),
        (
            "includeText: true",
            options(with(Some(true))),
            SaveNotify::WithText,
        ),
        (
            "legacy Kind::FULL",
            Some(Sync::Kind(TextDocumentSyncKind::FULL)),
            SaveNotify::WithoutText,
        ),
        (
            "legacy Kind::NONE",
            Some(Sync::Kind(TextDocumentSyncKind::NONE)),
            SaveNotify::Never,
        ),
    ];
    for (label, sync, expected) in cases {
        assert_eq!(save_notify_of(&sync), expected, "{label}");
    }
}

// ---------------------------------------------------------------------------
// Pure response normalisation and data helpers
// ---------------------------------------------------------------------------

/// #1528: honour both ways servers mark obsolete items and default the
/// key to the label only when the server omits sortText.
#[test]
fn completion_ranking_metadata_survives_normalisation() {
    let convert = |raw| into_item(serde_json::from_value(raw).unwrap());
    let item = convert(serde_json::json!({
        "label":"trim_left", "sortText":"7fffffff", "tags":[1], "preselect":true
    }));
    assert!(item.preselect && item.deprecated);
    assert_eq!(item.sort_text.as_deref(), Some("7fffffff"));
    let legacy = convert(serde_json::json!({"label":"trim_right", "deprecated":true}));
    assert!(legacy.deprecated && !legacy.preselect);
    assert_eq!(legacy.sort_text.as_deref(), Some("trim_right"));
    let caps = build_client_capabilities()
        .text_document
        .unwrap()
        .completion
        .unwrap()
        .completion_item
        .unwrap();
    assert_eq!(
        caps.tag_support.unwrap().value_set,
        [lsp_types::CompletionItemTag::DEPRECATED]
    );
}

/// #1527: completion items keep documentation and `labelDetails`
/// signature/description, trim blank qualifiers, and leave both `None` on a
/// bare item.
#[test]
fn completion_item_preserves_documentation_and_label_details() {
    let cases = [
        (
            "markdown doc and detail",
            serde_json::json!({
                "label": "trim",
                "detail": "fn(&self) -> &str",
                "documentation": { "kind": "markdown", "value": "Returns a string slice." }
            }),
            Some("fn(&self) -> &str"),
            Some("Returns a string slice."),
        ),
        (
            "string doc with labelDetails signature and description",
            serde_json::json!({
                "label": "dumps",
                "labelDetails": { "detail": "(obj, ...)", "description": "def dumps(obj) -> str" },
                "documentation": "Serialize obj to a JSON formatted str."
            }),
            Some("(obj, ...) def dumps(obj) -> str"),
            Some("Serialize obj to a JSON formatted str."),
        ),
        (
            "labelDetails trims blank description",
            serde_json::json!({
                "label": "dumps",
                "labelDetails": { "detail": "(obj, ...)", "description": "  " }
            }),
            Some("(obj, ...)"),
            None,
        ),
        (
            "bare item has neither",
            serde_json::json!({ "label": "x" }),
            None,
            None,
        ),
    ];
    for (label, raw, expected_detail, expected_doc) in cases {
        let item: lsp_types::CompletionItem = serde_json::from_value(raw).unwrap();
        let ours = into_item(item);
        assert_eq!(ours.detail.as_deref(), expected_detail, "{label} detail");
        assert_eq!(
            ours.documentation.as_ref().map(|d| d.value.as_str()),
            expected_doc,
            "{label} doc"
        );
    }
}

/// #928: an item from a server that resolves lazily is kept whole,
/// `data` and all, to send back on accept, and croft lets servers defer
/// imports to that resolve. An item that already carries its imports,
/// or one from a server that does not resolve, needs no round trip.
#[test]
fn a_lazily_resolved_completion_item_is_kept_for_resolve() {
    let lazy = serde_json::json!({ "label": "total", "data": { "entryNames": ["total"] } });
    let item = serde_json::from_value(lazy.clone()).unwrap();
    let kept = listed_item(item, "vtsls", true)
        .resolve
        .expect("kept for resolve");
    assert_eq!(serde_json::to_value(&kept.item).unwrap(), lazy);
    assert_eq!(kept.server, "vtsls", "the item remembers who listed it");
    let item = serde_json::from_value(lazy).unwrap();
    assert!(into_item(item).resolve.is_none());
    let at = serde_json::json!({ "line": 1, "character": 0 });
    let edit = serde_json::json!({ "range": { "start": at, "end": at }, "newText": "x" });
    let eager = serde_json::json!({ "label": "Session", "additionalTextEdits": [edit] });
    let eager = serde_json::from_value(eager).unwrap();
    assert!(listed_item(eager, "vtsls", true).resolve.is_none());
    let resolvable = build_client_capabilities()
        .text_document
        .and_then(|td| td.completion)
        .and_then(|c| c.completion_item)
        .and_then(|i| i.resolve_support)
        .expect("completionItem.resolveSupport is declared")
        .properties;
    assert_eq!(resolvable, ["additionalTextEdits"]);
}

/// #607: the first inline completion with text is taken, a snippet as
/// its plain text, and one whose range spans lines is skipped.
#[test]
fn the_first_usable_inline_completion_is_read_as_plain_text() {
    let item = |text: &str, lines: (u32, u32), snippet: bool| {
        serde_json::from_value::<lsp_types::InlineCompletionItem>(serde_json::json!({
            "insertText": text,
            "range": {
                "start": {"line": lines.0, "character": 0},
                "end": {"line": lines.1, "character": 3},
            },
            "insertTextFormat": if snippet { 2 } else { 1 },
        }))
        .unwrap()
    };
    let answer = lsp_types::InlineCompletionResponse::List(lsp_types::InlineCompletionList {
        items: vec![
            item("  ", (4, 4), false),
            item("two lines", (4, 5), false),
            item("foo(${1:x})$0", (4, 4), true),
        ],
    });
    assert_eq!(
        first_inline_item(answer),
        Some(InlineItem {
            text: String::from("foo(x)"),
            range: Some((4, 0, 4, 3)),
        })
    );
    let bare = serde_json::from_value(serde_json::json!([{"insertText": "bar"}])).unwrap();
    assert_eq!(
        first_inline_item(bare),
        Some(InlineItem {
            text: String::from("bar"),
            range: None,
        })
    );
}

/// `def_location`, `def_locations`, and `reference_locations` map scalar,
/// array, empty, and `LocationLink` responses, preferring
/// `target_selection_range` on links (#1284).
#[test]
fn goto_and_reference_locations_map_all_wire_shapes() {
    let uri = |p: &str| Url::from_file_path(p).unwrap();

    // Scalar
    let scalar = GotoDefinitionResponse::Scalar(Location {
        uri: uri("/tmp/foo.rs"),
        range: def_range(3, 5),
    });
    assert_eq!(
        def_location(&scalar),
        Some((PathBuf::from("/tmp/foo.rs"), 3, 5))
    );
    assert_eq!(
        def_locations(&scalar),
        [(PathBuf::from("/tmp/foo.rs"), 3, 5)]
    );

    // Array (multi-line plain Location jumps to its start; def_locations keeps all)
    let array = GotoDefinitionResponse::Array(vec![
        Location {
            uri: uri("/tmp/a.rs"),
            range: lsp_types::Range::new(Position::new(7, 0), Position::new(11, 10)),
        },
        Location {
            uri: uri("/tmp/b.rs"),
            range: def_range(9, 9),
        },
    ]);
    assert_eq!(
        def_location(&array),
        Some((PathBuf::from("/tmp/a.rs"), 7, 0))
    );
    assert_eq!(
        def_locations(&array),
        [
            (PathBuf::from("/tmp/a.rs"), 7, 0),
            (PathBuf::from("/tmp/b.rs"), 9, 9),
        ]
    );
    assert_eq!(def_location(&GotoDefinitionResponse::Array(vec![])), None);

    // Links land on target_selection_range rather than target_range (#1284)
    let links = GotoDefinitionResponse::Link(vec![
        LocationLink {
            origin_selection_range: None,
            target_uri: uri("/tmp/c.rs"),
            target_range: lsp_types::Range::new(Position::new(7, 0), Position::new(11, 10)),
            target_selection_range: lsp_types::Range::new(
                Position::new(10, 2),
                Position::new(10, 7),
            ),
        },
        LocationLink {
            origin_selection_range: None,
            target_uri: uri("/tmp/d.rs"),
            target_range: def_range(20, 0),
            target_selection_range: def_range(22, 2),
        },
    ]);
    assert_eq!(
        def_location(&links),
        Some((PathBuf::from("/tmp/c.rs"), 10, 2))
    );
    assert_eq!(
        def_locations(&links),
        [
            (PathBuf::from("/tmp/c.rs"), 10, 2),
            (PathBuf::from("/tmp/d.rs"), 22, 2),
        ]
    );

    // References preserve order and handle empty slices
    let refs = [
        Location {
            uri: uri("/tmp/a.rs"),
            range: def_range(2, 4),
        },
        Location {
            uri: uri("/tmp/b.rs"),
            range: def_range(7, 1),
        },
        Location {
            uri: uri("/tmp/a.rs"),
            range: def_range(11, 0),
        },
    ];
    assert_eq!(
        reference_locations(&refs),
        [
            (PathBuf::from("/tmp/a.rs"), 2, 4),
            (PathBuf::from("/tmp/b.rs"), 7, 1),
            (PathBuf::from("/tmp/a.rs"), 11, 0),
        ]
    );
    assert!(reference_locations(&[]).is_empty());
}

/// `hover_text` extracts markup, scalar strings, and joined non-blank arrays,
/// returning `None` for blank or empty content.
#[test]
fn hover_text_normalises_all_contents_variants() {
    let cases = [
        (
            "plain markup",
            HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: "fn foo(x: i32) -> i32".into(),
            }),
            Some("fn foo(x: i32) -> i32"),
        ),
        (
            "scalar language string",
            HoverContents::Scalar(MarkedString::LanguageString(LanguageString {
                language: "rust".into(),
                value: "fn foo()".into(),
            })),
            Some("```rust\nfn foo()\n```"),
        ),
        (
            "literal embedded fence",
            HoverContents::Scalar(MarkedString::LanguageString(LanguageString {
                language: "md".into(),
                value: "```".into(),
            })),
            Some("````md\n```\n````"),
        ),
        (
            "scalar plain string",
            HoverContents::Scalar(MarkedString::String("just text".into())),
            Some("just text"),
        ),
        (
            "array joins entries and skips blanks",
            HoverContents::Array(vec![
                MarkedString::String("line one".into()),
                MarkedString::String("   ".into()),
                MarkedString::LanguageString(LanguageString {
                    language: "rust".into(),
                    value: "line two".into(),
                }),
            ]),
            Some("line one\n\n```rust\nline two\n```"),
        ),
        (
            "blank markup is None",
            HoverContents::Markup(MarkupContent {
                kind: MarkupKind::PlainText,
                value: "   ".into(),
            }),
            None,
        ),
        ("empty array is None", HoverContents::Array(vec![]), None),
    ];
    for (label, contents, expected) in cases {
        assert_eq!(
            hover_text(&contents).as_ref().map(|m| m.value.as_str()),
            expected,
            "{label}"
        );
    }
}

/// `workspace_symbol_items` maps both flat `SymbolInformation` and nested
/// `WorkspaceSymbol` responses, including range-less bare URIs.
#[test]
fn workspace_symbol_items_maps_flat_and_nested_responses() {
    use lsp_types::{
        SymbolInformation, SymbolKind, Url, WorkspaceLocation, WorkspaceSymbol,
        WorkspaceSymbolResponse,
    };

    #[allow(deprecated)]
    let flat = WorkspaceSymbolResponse::Flat(vec![SymbolInformation {
        name: "main".into(),
        kind: SymbolKind::FUNCTION,
        tags: None,
        deprecated: None,
        location: Location {
            uri: Url::from_file_path("/w/src/main.rs").unwrap(),
            range: lsp_types::Range {
                start: Position {
                    line: 4,
                    character: 3,
                },
                end: Position {
                    line: 4,
                    character: 7,
                },
            },
        },
        container_name: Some("app".into()),
    }]);
    assert_eq!(
        workspace_symbol_items(flat),
        [WorkspaceSymbolItem {
            name: "main".into(),
            kind: OutlineKind::Function,
            path: PathBuf::from("/w/src/main.rs"),
            line: 4,
            character: 3,
            container: Some("app".into()),
        }]
    );

    let nested = WorkspaceSymbolResponse::Nested(vec![
        WorkspaceSymbol {
            name: "Config".into(),
            kind: SymbolKind::STRUCT,
            tags: None,
            container_name: None,
            location: OneOf::Left(Location {
                uri: Url::from_file_path("/w/src/config.rs").unwrap(),
                range: lsp_types::Range {
                    start: Position {
                        line: 9,
                        character: 0,
                    },
                    end: Position {
                        line: 9,
                        character: 6,
                    },
                },
            }),
            data: None,
        },
        WorkspaceSymbol {
            name: "helper".into(),
            kind: SymbolKind::FUNCTION,
            tags: None,
            container_name: None,
            location: OneOf::Right(WorkspaceLocation {
                uri: Url::from_file_path("/w/src/lib.rs").unwrap(),
            }),
            data: None,
        },
    ]);
    let items = workspace_symbol_items(nested);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].kind, OutlineKind::Struct);
    assert_eq!(items[0].line, 9);
    assert_eq!(
        items[1].path,
        PathBuf::from("/w/src/lib.rs"),
        "a range-less nested location still yields a jump target"
    );
    assert_eq!(items[1].line, 0, "bare-URI locations land on line 0");
}

/// #1220: `flatten_symbols` sorts every nested level by file position
/// (breaking same-line ties by character), keeps children under their own
/// parent, and sorts flat `SymbolInformation` replies by position.
#[test]
fn flatten_symbols_orders_nested_and_flat_replies_by_position() {
    let mut reply = nested_reply(serde_json::json!([
        doc_symbol(
            "Cart",
            11,
            serde_json::json!([
                doc_symbol("add", 13, serde_json::json!([])),
                doc_symbol("items", 12, serde_json::json!([])),
                doc_symbol("total", 16, serde_json::json!([])),
            ])
        ),
        doc_symbol("handler", 6, serde_json::json!([])),
        doc_symbol(
            "Item",
            0,
            serde_json::json!([
                doc_symbol("cents", 0, serde_json::json!([])),
                doc_symbol("id", 0, serde_json::json!([])),
            ])
        ),
        doc_symbol("sum", 2, serde_json::json!([])),
    ]));
    // `cents` is declared after `id` on the same line.
    if let DocumentSymbolResponse::Nested(syms) = &mut reply {
        let item = syms.iter_mut().find(|s| s.name == "Item").unwrap();
        let fields = item.children.as_mut().unwrap();
        fields[0].selection_range.start.character = 30;
        fields[1].selection_range.start.character = 17;
    }
    let names: Vec<(String, u16)> = flatten_symbols(reply)
        .into_iter()
        .map(|s| (s.name, s.depth))
        .collect();
    let expected: Vec<(String, u16)> = [
        ("Item", 0),
        ("id", 1),
        ("cents", 1),
        ("sum", 0),
        ("handler", 0),
        ("Cart", 0),
        ("items", 1),
        ("add", 1),
        ("total", 1),
    ]
    .iter()
    .map(|(n, d)| (n.to_string(), *d))
    .collect();
    assert_eq!(names, expected);

    // A child declared after the next sibling's line stays under its parent.
    let ordered = nested_reply(serde_json::json!([
        doc_symbol(
            "first",
            1,
            serde_json::json!([doc_symbol("late_child", 9, serde_json::json!([]))])
        ),
        doc_symbol("second", 4, serde_json::json!([])),
    ]));
    let ordered_names: Vec<(String, u16)> = flatten_symbols(ordered)
        .into_iter()
        .map(|s| (s.name, s.depth))
        .collect();
    assert_eq!(
        ordered_names,
        [
            ("first".to_string(), 0),
            ("late_child".to_string(), 1),
            ("second".to_string(), 0),
        ]
    );

    // Flat SymbolInformation replies still sort by position.
    let pos = |line: u32| {
        serde_json::json!({"start": {"line": line, "character": 0},
                           "end": {"line": line, "character": 1}})
    };
    let flat: Vec<lsp_types::SymbolInformation> = serde_json::from_value(serde_json::json!([
        {"name": "b", "kind": 12, "location": {"uri": "file:///x.py", "range": pos(5)}},
        {"name": "a", "kind": 12, "location": {"uri": "file:///x.py", "range": pos(2)}},
    ]))
    .unwrap();
    let flat_names: Vec<String> = flatten_symbols(DocumentSymbolResponse::Flat(flat))
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(flat_names, ["a", "b"]);
}

/// #1531: only the answering server gets the selected overload on a
/// retrigger, and its UTF-16 range still selects a non-BMP parameter.
#[test]
fn signature_help_keeps_docs_and_retriggers_the_selected_overload() {
    let help: lsp_types::SignatureHelp = serde_json::from_value(serde_json::json!({
        "signatures":[{"label":"foo()"}, {
            "label":"foo(𝑥, y)",
            "parameters":[{"label":[4,6]}, {"label":[8,9], "documentation":"`literal`"}],
            "activeParameter":1,
            "documentation":{"kind":"markdown","value":"**docs**"}
        }, {
            "label":"echo(echo, echo)",
            "parameters":[{"label":"echo"}, {"label":"echo"}],
            "activeParameter":1
        }], "activeSignature":0, "activeParameter":0
    }))
    .unwrap();
    let (sigs, _) = normalise_signature_help(help.clone());
    assert_eq!(sigs[1].active_param, Some((7, 8)));
    assert_eq!(sigs[2].active_param, Some((11, 15)));
    assert_eq!(
        sigs[1].parameter_doc.as_ref().unwrap().kind,
        MarkupKind::PlainText
    );
    assert_eq!(
        sigs[1].documentation.as_ref().unwrap().kind,
        MarkupKind::Markdown
    );
    let source = SignatureSource {
        server: "ty".into(),
        help: Arc::new(help),
    };
    assert!(source.context("other", 1).is_none());
    let context = source.context("ty", 1).unwrap();
    assert!(context.is_retrigger);
    let previous = context.active_signature_help.unwrap();
    assert_eq!(previous.active_signature, Some(1));
    assert_eq!(previous.active_parameter, Some(1));
}

/// `normalise_signature_help` resolves both `LabelOffsets` and `Simple`
/// parameter labels to character ranges in the signature label.
#[test]
fn normalise_signature_help_resolves_offset_and_simple_labels() {
    use lsp_types::{ParameterInformation, ParameterLabel, SignatureHelp, SignatureInformation};

    let offsets = SignatureHelp {
        signatures: vec![SignatureInformation {
            label: "foo(a: i32, b: i32)".to_string(),
            documentation: None,
            parameters: Some(vec![
                ParameterInformation {
                    label: ParameterLabel::LabelOffsets([4, 10]),
                    documentation: None,
                },
                ParameterInformation {
                    label: ParameterLabel::LabelOffsets([12, 18]),
                    documentation: None,
                },
            ]),
            active_parameter: None,
        }],
        active_signature: Some(0),
        active_parameter: Some(1),
    };
    let (sigs, active) = normalise_signature_help(offsets);
    assert_eq!(active, 0);
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].active_param, Some((12, 18)));

    let simple = SignatureHelp {
        signatures: vec![SignatureInformation {
            label: "foo(a, b)".to_string(),
            documentation: None,
            parameters: Some(vec![ParameterInformation {
                label: ParameterLabel::Simple("a".to_string()),
                documentation: None,
            }]),
            active_parameter: None,
        }],
        active_signature: None,
        active_parameter: Some(0),
    };
    let (sigs, _) = normalise_signature_help(simple);
    assert_eq!(sigs[0].active_param, Some((4, 5)));
}

/// Incoming call sites jump to `from_ranges` when present (falling back to the
/// caller's selection range), while outgoing sites target the callee's
/// definition selection range.
#[test]
fn call_hierarchy_sites_map_incoming_and_outgoing_ranges() {
    use lsp_types::{
        CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, Position, Range,
        SymbolKind,
    };
    let item =
        |name: &str, path: &str, line: u32, sel_start: u32, sel_end: u32| CallHierarchyItem {
            name: name.to_string(),
            kind: SymbolKind::FUNCTION,
            tags: None,
            detail: None,
            uri: Url::from_file_path(path).unwrap(),
            range: Range {
                start: Position { line, character: 0 },
                end: Position {
                    line: line + 5,
                    character: 0,
                },
            },
            selection_range: Range {
                start: Position {
                    line,
                    character: sel_start,
                },
                end: Position {
                    line,
                    character: sel_end,
                },
            },
            data: None,
        };

    let incoming = incoming_call_sites(vec![
        CallHierarchyIncomingCall {
            from: item("caller_a", "/proj/src/lib.rs", 10, 3, 8),
            from_ranges: vec![Range {
                start: Position {
                    line: 12,
                    character: 8,
                },
                end: Position {
                    line: 12,
                    character: 14,
                },
            }],
        },
        CallHierarchyIncomingCall {
            from: item("caller_b", "/proj/src/lib.rs", 30, 3, 8),
            from_ranges: Vec::new(),
        },
    ]);
    assert_eq!(incoming.len(), 2);
    assert_eq!(incoming[0].name, "caller_a");
    assert_eq!((incoming[0].line, incoming[0].character), (12, 8));
    assert_eq!((incoming[1].line, incoming[1].character), (30, 3));

    let outgoing = outgoing_call_sites(vec![CallHierarchyOutgoingCall {
        to: item("helper", "/proj/src/util.rs", 4, 7, 13),
        from_ranges: Vec::new(),
    }]);
    assert_eq!(outgoing[0].name, "helper");
    assert!(outgoing[0].path.ends_with("src/util.rs"));
    assert_eq!((outgoing[0].line, outgoing[0].character), (4, 7));
}

/// `document_end` computes the last line and UTF-16 column length, and
/// `rows_end` clamps viewports taller than the document to `document_end`.
#[test]
fn document_end_and_rows_end_handle_utf16_and_clamping() {
    assert_eq!(document_end(""), Position::new(0, 0));
    assert_eq!(document_end("x = 1\n"), Position::new(1, 0));
    assert_eq!(document_end("a\nbc"), Position::new(1, 2));
    assert_eq!(document_end("a\n\n"), Position::new(2, 0));
    // UTF-16 units, not bytes or chars: `é` is one, `😀` is two.
    assert_eq!(document_end("x\né😀"), Position::new(1, 3));

    let text = "a\nb\nc\n";
    assert_eq!(rows_end(text, 0), Position::new(0, 0));
    assert_eq!(rows_end(text, 2), Position::new(2, 0));
    assert_eq!(rows_end(text, 3), Position::new(3, 0));
    assert_eq!(rows_end(text, 19), Position::new(3, 0));
    assert_eq!(rows_end("a\nbc", 19), Position::new(1, 2));
}

/// Pure decoration normalisers flatten inlay-hint parts/padding/newlines, drop
/// empty folding spans while mapping kinds, and scale document colors to 8-bit
/// channels.
#[test]
fn decoration_normalisers_map_inlay_hints_folding_ranges_and_colors() {
    // Inlay hints: LabelParts, padding, and newline sanitisation
    let parts = lsp_types::InlayHint {
        position: Position {
            line: 3,
            character: 14,
        },
        label: lsp_types::InlayHintLabel::LabelParts(vec![
            lsp_types::InlayHintLabelPart {
                value: ": ".into(),
                ..Default::default()
            },
            lsp_types::InlayHintLabelPart {
                value: "Vec<String>".into(),
                ..Default::default()
            },
        ]),
        kind: None,
        text_edits: None,
        tooltip: None,
        padding_left: None,
        padding_right: None,
        data: None,
    };
    let item = normalise_inlay_hint(parts);
    assert_eq!((item.line, item.character), (3, 14));
    assert_eq!(item.label, ": Vec<String>");

    let padded = lsp_types::InlayHint {
        position: Position {
            line: 0,
            character: 9,
        },
        label: lsp_types::InlayHintLabel::String("param:".into()),
        kind: None,
        text_edits: None,
        tooltip: None,
        padding_left: Some(true),
        padding_right: Some(true),
        data: None,
    };
    assert_eq!(normalise_inlay_hint(padded).label, " param: ");

    let multiline = lsp_types::InlayHint {
        position: Position {
            line: 0,
            character: 0,
        },
        label: lsp_types::InlayHintLabel::String("a\nb".into()),
        kind: None,
        text_edits: None,
        tooltip: None,
        padding_left: None,
        padding_right: None,
        data: None,
    };
    assert_eq!(
        normalise_inlay_hint(multiline).label,
        "a b",
        "a newline would corrupt the spliced row"
    );

    // Folding ranges: drop empty/inverted spans, map kinds
    let fold = |start, end, kind| lsp_types::FoldingRange {
        start_line: start,
        start_character: None,
        end_line: end,
        end_character: None,
        kind,
        collapsed_text: None,
    };
    assert_eq!(normalise_folding_range(fold(5, 5, None)), None);
    assert_eq!(normalise_folding_range(fold(5, 4, None)), None);
    let region = normalise_folding_range(fold(2, 9, Some(lsp_types::FoldingRangeKind::Region)))
        .expect("a real span survives");
    assert_eq!((region.start_line, region.end_line), (2, 9));
    assert_eq!(region.kind, FoldRangeKind::Region);
    assert_eq!(
        normalise_folding_range(fold(0, 1, None)).map(|g| g.kind),
        Some(FoldRangeKind::Other)
    );

    // Color channel scaling
    let ci = crate::lsp::client::WireColorInformation {
        range: lsp_types::Range {
            start: Position {
                line: 3,
                character: 7,
            },
            end: Position {
                line: 3,
                character: 14,
            },
        },
        color: crate::lsp::client::WireColor {
            red: 1.0,
            green: 0.5,
            blue: 0.0,
            alpha: 0.6,
        },
    };
    let color = color_item(&ci);
    assert_eq!((color.line, color.character), (3, 7));
    assert_eq!((color.red, color.green, color.blue), (255, 128, 0));
    assert_eq!(color.raw.3, 0.6);
}

/// `flatten_selection_chain` walks parents while dropping duplicate links, and
/// `occurrence_items` maps ranges and write vs read kinds.
#[test]
fn text_range_normalisers_flatten_selection_chains_and_map_occurrences() {
    use lsp_types::{DocumentHighlight, DocumentHighlightKind, Range};
    let range = |sl, sc, el, ec| Range {
        start: Position {
            line: sl,
            character: sc,
        },
        end: Position {
            line: el,
            character: ec,
        },
    };
    let chain = lsp_types::SelectionRange {
        range: range(1, 4, 1, 9),
        parent: Some(Box::new(lsp_types::SelectionRange {
            range: range(1, 4, 1, 9), // repeated link some servers emit
            parent: Some(Box::new(lsp_types::SelectionRange {
                range: range(0, 0, 3, 0),
                parent: None,
            })),
        })),
    };
    assert_eq!(
        flatten_selection_chain(&chain),
        [(1, 4, 1, 9), (0, 0, 3, 0)]
    );

    let hs = vec![
        DocumentHighlight {
            range: range(2, 4, 2, 9),
            kind: Some(DocumentHighlightKind::WRITE),
        },
        DocumentHighlight {
            range: range(5, 0, 5, 5),
            kind: None,
        },
    ];
    assert_eq!(
        occurrence_items(hs),
        [
            OccurrenceItem {
                start_line: 2,
                start_char: 4,
                end_line: 2,
                end_char: 9,
                write: true,
            },
            OccurrenceItem {
                start_line: 5,
                start_char: 0,
                end_line: 5,
                end_char: 5,
                write: false,
            },
        ],
        "WRITE maps to write=true; an absent kind defaults to a read tint"
    );
}

#[test]
fn only_errors_warnings_and_links_interrupt_the_user() {
    use lsp_types::MessageType as MT;
    assert!(message_is_shown(MT::ERROR, "Failed to load workspaces."));
    assert!(message_is_shown(MT::WARNING, "cargo check failed"));
    assert!(message_is_shown(
        MT::INFO,
        "Gopls: open your browser to https://go.dev/gopls"
    ));
    assert!(!message_is_shown(MT::INFO, "Indexing done"));
    assert!(!message_is_shown(MT::LOG, "https://example.com"));
}

/// #1523: a related location takes one line of the hover, whatever
/// line breaks its message holds.
#[test]
fn a_related_location_label_is_one_line() {
    let related = RelatedLocation {
        path: PathBuf::from("/w/src/a.ts"),
        line: 1,
        character: 2,
        message: "'foo'\ris\r\ndeclared\nhere.".into(),
    };
    assert_eq!(
        related.label(Path::new("/w")),
        "src/a.ts(2, 3): 'foo' is declared here."
    );
}

/// #1030, #1522: `to_lsp_diagnostic` preserves diagnostic tags, and
/// `code_action_diagnostics` hands each server its own wire diagnostics
/// unchanged alongside origin-less croft diagnostics.
#[test]
fn code_action_diagnostics_preserve_tags_and_per_server_origin() {
    let diag = |tags: DiagnosticTags| Diagnostic {
        start_line: 3,
        start_char: 4,
        end_line: 3,
        end_char: 7,
        severity: DiagnosticSeverity::Hint,
        message: "`tmp` is declared but its value is never read.".into(),
        tags,
        code: None,
        origin: None,
    };
    assert_eq!(
        to_lsp_diagnostic(&diag(DiagnosticTags {
            unnecessary: true,
            deprecated: false,
        }))
        .tags,
        Some(vec![lsp_types::DiagnosticTag::UNNECESSARY]),
        "the server matches \"Remove unused declaration\" against the tag"
    );
    assert_eq!(
        to_lsp_diagnostic(&diag(DiagnosticTags::default())).tags,
        None,
        "an untagged diagnostic sends no tags field"
    );

    let wire = |source: &str, code: &str| lsp_types::Diagnostic {
        range: def_range(0, 7),
        message: format!("{source} says {code}"),
        code: Some(lsp_types::NumberOrString::String(code.into())),
        source: Some(source.into()),
        data: Some(serde_json::json!({ "fix": code })),
        ..Default::default()
    };
    let ruff = crate::lsp::client::convert_diagnostic("ruff", &wire("Ruff", "F401"));
    let ty = crate::lsp::client::convert_diagnostic("ty", &wire("ty", "unresolved-import"));
    let ours = Diagnostic {
        origin: None,
        ..ruff.clone()
    };
    let all = [ruff, ty, ours.clone()];
    assert_eq!(
        code_action_diagnostics(&all, "ruff"),
        [wire("Ruff", "F401"), to_lsp_diagnostic(&ours)]
    );
    assert_eq!(
        code_action_diagnostics(&all, "ty"),
        [wire("ty", "unresolved-import"), to_lsp_diagnostic(&ours)]
    );
    assert_eq!(
        code_action_diagnostics(&all, "basedpyright"),
        [to_lsp_diagnostic(&ours)]
    );
}

/// `workspace_edits` reads `changes` maps, and `code_action_items` filters
/// disabled actions, preserves commands and inline edits, and flags data-only
/// actions for `codeAction/resolve`.
#[test]
fn code_action_items_normalise_edits_filter_disabled_and_flag_resolve() {
    use lsp_types::{CodeAction, CodeActionDisabled, CodeActionOrCommand, Command};
    let uri = Url::from_file_path("/tmp/foo.rs").unwrap();

    // Direct workspace_edits check on a changes map.
    let mut rename_changes = HashMap::new();
    rename_changes.insert(
        uri.clone(),
        vec![TextEdit {
            range: def_range(2, 4),
            new_text: "renamed".to_string(),
        }],
    );
    let out = workspace_edits(&WorkspaceEdit {
        changes: Some(rename_changes),
        document_changes: None,
        change_annotations: None,
    });
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, PathBuf::from("/tmp/foo.rs"));
    assert_eq!(out[0].1.len(), 1);
    assert_eq!(out[0].1[0].new_text, "renamed");
    assert_eq!(out[0].1[0].start, (2, 4));

    // Command, preferred inline CodeAction, disabled CodeAction, deferred resolve.
    let mut changes = HashMap::new();
    changes.insert(
        uri,
        vec![TextEdit {
            range: def_range(0, 0),
            new_text: "import os\n".to_string(),
        }],
    );
    let edit = WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    };
    let resp: CodeActionResponse = vec![
        CodeActionOrCommand::Command(Command {
            title: "Run fix".to_string(),
            command: "fix.run".to_string(),
            arguments: Some(vec![serde_json::json!(1)]),
        }),
        CodeActionOrCommand::CodeAction(CodeAction {
            title: "Add import 'os'".to_string(),
            edit: Some(edit),
            is_preferred: Some(true),
            ..Default::default()
        }),
        CodeActionOrCommand::CodeAction(CodeAction {
            title: "Disabled thing".to_string(),
            disabled: Some(CodeActionDisabled {
                reason: "nope".to_string(),
            }),
            ..Default::default()
        }),
        CodeActionOrCommand::CodeAction(CodeAction {
            title: "Import symbol".to_string(),
            data: Some(serde_json::json!({"id": 7})),
            ..Default::default()
        }),
    ];
    let items = code_action_items(&resp, "ruff", true);
    assert_eq!(items.len(), 3, "the disabled action must be filtered out");
    assert_eq!(items[0].title, "Run fix");
    assert_eq!(items[0].server, "ruff");
    assert!(items[0].edits.as_ref().unwrap().is_empty());
    assert_eq!(items[0].command.as_ref().unwrap().command, "fix.run");
    assert!(!items[0].needs_resolve);

    assert_eq!(items[1].title, "Add import 'os'");
    assert!(items[1].is_preferred);
    assert!(matches!(items[1].edits.as_deref().unwrap(),
        [WorkspaceEditOp::TextEdits { edits, .. }] if edits[0].new_text == "import os\n"));
    assert!(!items[1].needs_resolve);

    assert_eq!(items[2].title, "Import symbol");
    assert!(items[2].edits.as_ref().unwrap().is_empty());
    assert!(items[2].command.is_none());
    assert!(
        items[2].needs_resolve,
        "an action with data but no edit/command must be marked for resolve"
    );
}

#[test]
fn a_refactor_with_data_and_a_command_resolves_first_only_on_a_resolving_server() {
    let resp: CodeActionResponse = serde_json::from_value(serde_json::json!([{
        "title": "Move to a new file", "kind": "refactor.move",
        "data": {"cacheId": 2},
        "command": {"title": "Done", "command": "_typescript.didApplyRefactoring"}
    }]))
    .unwrap();
    let item = code_action_items(&resp, "vtsls", true).pop().unwrap();
    assert!(item.needs_resolve);
    let raw = item.resolve_action.unwrap();
    assert_eq!(raw["data"]["cacheId"], 2);
    assert_eq!(raw["command"]["command"], "_typescript.didApplyRefactoring");
    assert!(!code_action_items(&resp, "other", false)[0].needs_resolve);
}

/// #533: `DiagnosticResultIds` drops files when a report omits `result_id` and
/// replaces existing ids in place, and `apply_workspace_report` forwards `Full`
/// reports (including empty clears) while skipping `Unchanged` ones.
#[test]
fn workspace_diagnostic_report_and_result_id_cache_incrementality() {
    // Result-id cache transitions: cold -> recorded -> forgotten -> replaced.
    let mut cache = DiagnosticResultIds::default();
    assert!(cache.is_empty(), "cold to start");
    cache.record("file:///w/a.rs", Some("v1"));
    cache.record("file:///w/b.rs", Some("v1"));
    assert_eq!(cache.len(), 2);
    cache.record("file:///w/b.rs", None);
    assert_eq!(cache.len(), 1, "the file without an id is forgotten");
    let sent_uris: Vec<String> = cache
        .previous()
        .into_iter()
        .map(|p| p.uri.to_string())
        .collect();
    assert!(sent_uris.iter().any(|u| u.contains("a.rs")));
    assert!(!sent_uris.iter().any(|u| u.contains("b.rs")));
    cache.record("file:///w/a.rs", Some("v2"));
    assert_eq!(cache.len(), 1, "replacing an id does not add an entry");
    assert_eq!(
        cache.previous().first().map(|p| p.value.clone()),
        Some(String::from("v2"))
    );

    // End-to-end workspace report application.
    let (tx, rx) = std_mpsc::channel();
    let mut ids = DiagnosticResultIds::default();
    let uri = |p: &str| Url::from_file_path(p).expect("an absolute path");
    let wire = |message: &str| lsp_types::Diagnostic {
        range: def_range(3, 1),
        message: message.to_string(),
        ..Default::default()
    };
    let report = lsp_types::WorkspaceDiagnosticReport {
        items: vec![
            lsp_types::WorkspaceDocumentDiagnosticReport::Full(
                lsp_types::WorkspaceFullDocumentDiagnosticReport {
                    uri: uri("/ws/broken.toml"),
                    version: None,
                    full_document_diagnostic_report: lsp_types::FullDocumentDiagnosticReport {
                        result_id: Some("id-broken".into()),
                        items: vec![wire("unexpected key")],
                    },
                },
            ),
            lsp_types::WorkspaceDocumentDiagnosticReport::Unchanged(
                lsp_types::WorkspaceUnchangedDocumentDiagnosticReport {
                    uri: uri("/ws/steady.toml"),
                    version: None,
                    unchanged_document_diagnostic_report:
                        lsp_types::UnchangedDocumentDiagnosticReport {
                            result_id: "id-steady".into(),
                        },
                },
            ),
            lsp_types::WorkspaceDocumentDiagnosticReport::Full(
                lsp_types::WorkspaceFullDocumentDiagnosticReport {
                    uri: uri("/ws/fixed.toml"),
                    version: None,
                    full_document_diagnostic_report: lsp_types::FullDocumentDiagnosticReport {
                        result_id: None,
                        items: Vec::new(),
                    },
                },
            ),
        ],
    };
    let mut files = HashSet::from([PathBuf::from("/ws/fixed.toml")]);
    let forwarded = apply_workspace_report("taplo", report.into(), &mut ids, &mut files, &tx);
    assert_eq!(files, HashSet::from([PathBuf::from("/ws/broken.toml")]));
    assert_eq!(forwarded, 2, "both Full reports are the server's new word");

    let sent: Vec<DiagnosticsUpdate> = rx.try_iter().collect();
    let paths: Vec<&Path> = sent.iter().map(|u| u.path.as_path()).collect();
    assert_eq!(
        paths,
        [Path::new("/ws/broken.toml"), Path::new("/ws/fixed.toml")],
        "Unchanged is skipped; cleared Full report still forwards an empty batch"
    );
    assert_eq!(sent[0].server, "taplo");
    assert_eq!(sent[0].diagnostics.len(), 1);
    assert!(sent[1].diagnostics.is_empty());

    let mut previous: Vec<(String, String)> = ids
        .previous()
        .into_iter()
        .map(|p| (p.uri.to_string(), p.value))
        .collect();
    previous.sort();
    assert_eq!(
        previous,
        [
            (
                "file:///ws/broken.toml".to_string(),
                "id-broken".to_string()
            ),
            (
                "file:///ws/steady.toml".to_string(),
                "id-steady".to_string()
            ),
        ],
        "the id-less report must leave nothing behind for /ws/fixed.toml"
    );
}

/// #694: restarts are budgeted per (language, root), so a server that
/// dies on every start cannot respawn on every keystroke.
#[test]
fn server_restarts_are_budgeted_per_window() {
    let mut restarts = ServerRestarts::default();
    let key: ClientKey = (Language::PYTHON, PathBuf::from("/w"));
    let other: ClientKey = (Language::PYTHON, PathBuf::from("/other"));
    let t0 = Instant::now();
    for i in 0..MAX_RESTARTS {
        assert!(
            restarts.try_restart(&key, t0),
            "restart {i} is within budget"
        );
    }
    assert!(!restarts.try_restart(&key, t0), "one more is refused");
    assert!(restarts.gave_up.contains(&key));
    // The budget is per key: another root is unaffected.
    assert!(restarts.try_restart(&other, t0));
    // Attempts age out of the window.
    let mut fresh = ServerRestarts::default();
    for _ in 0..MAX_RESTARTS {
        fresh.try_restart(&key, t0);
    }
    assert!(fresh.try_restart(&key, t0 + RESTART_WINDOW + Duration::from_secs(1)));
}

// ---------------------------------------------------------------------------
// Unroutable request contracts, manager drains, and live server status
// ---------------------------------------------------------------------------

/// #254: unroutable worker requests for untracked documents honor their reply
/// contracts — formatting, range formatting, prepareRename, and selectionRange
/// answer `unsupported`, color presentations answer empty, and folding ranges
/// stay silent so the editor keeps its indentation fallback.
#[test]
fn unroutable_worker_requests_honor_their_reply_contracts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let mut state = test_worker(&root, ServerRegistry::new());
    let stray_py = root.join("stray.py");
    let stray_css = root.join("stray.css");

    let (fmt_tx, fmt_rx) = std_mpsc::channel();
    let (range_fmt_tx, range_fmt_rx) = std_mpsc::channel();
    let (prep_tx, prep_rx) = std_mpsc::channel();
    let (fold_tx, fold_rx) = std_mpsc::channel();
    let (sel_tx, sel_rx) = std_mpsc::channel();
    let (color_tx, color_rx) = std_mpsc::channel();

    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state
            .request_formatting(7, stray_py.clone(), 4, true, &fmt_tx)
            .await;
        state
            .request_range_formatting(11, stray_py.clone(), (0, 0), (2, 0), 4, true, &range_fmt_tx)
            .await;
        state
            .request_prepare_rename(21, stray_py.clone(), 0, 0, &prep_tx)
            .await;
        state
            .request_folding_ranges(stray_py.clone(), 3, &fold_tx)
            .await;
        state
            .request_selection_ranges(9, stray_py.clone(), vec![(0, 0)], &sel_tx)
            .await;
        state
            .request_color_presentations(
                31,
                stray_css,
                (1.0, 0.0, 0.0, 1.0),
                (0, 0),
                (0, 7),
                &color_tx,
            )
            .await;
    });

    let fmt = fmt_rx.try_recv().expect("formatting must answer");
    assert_eq!(
        (fmt.request_id, fmt.path, fmt.unsupported),
        (7, stray_py, true)
    );

    let range_fmt = range_fmt_rx
        .try_recv()
        .expect("range formatting must answer");
    assert_eq!((range_fmt.request_id, range_fmt.unsupported), (11, true));

    let prep = prep_rx.try_recv().expect("prepareRename must answer");
    assert_eq!(prep.request_id, 21);
    assert!(prep.unsupported && prep.error.is_none() && prep.target.is_none());

    assert!(
        fold_rx.try_recv().is_err(),
        "folding ranges must send nothing for an untracked document"
    );

    let sel = sel_rx.try_recv().expect("selectionRange must answer");
    assert_eq!(sel.request_id, 9);
    assert!(sel.unsupported && sel.chains.is_empty());

    let color = color_rx
        .try_recv()
        .expect("color presentations must answer");
    assert_eq!(color.request_id, 31);
    assert!(color.presentations.is_empty());
}

/// A rename for a file no server tracks (a tab opened by a relative
/// path, #1193) is answered with no edits instead of never, which left
/// "Renaming symbol" on the status bar forever.
#[test]
fn a_rename_for_an_untracked_file_is_answered_with_no_edits() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let mut manager = LspManager::new(root).expect("manager");
    let id = manager.request_rename(PathBuf::from("pkg/util.py"), 0, 4, "grand_total".into());
    let result = drain_blocking(|| manager.drain_rename(), Duration::from_secs(10))
        .expect("the rename is answered");
    assert_eq!(result.request_id, id);
    assert!(result.edits.is_none());
}

/// #2062: whole-document and as-you-type formatting share one reply type, so
/// only their names keep them apart in the reply bundles. Each reply reaches
/// its own drain and never the other's.
#[test]
fn each_formatting_reply_reaches_its_own_drain() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let manager = LspManager::new(tmp.path().to_path_buf()).expect("manager");
    let reply = |request_id| FormatResult {
        request_id,
        path: PathBuf::from("demo.rs"),
        edits: None,
        unsupported: false,
        server: None,
    };
    manager.reply_test_tx.formatting.send(reply(1)).unwrap();
    manager
        .reply_test_tx
        .on_type_formatting
        .send(reply(2))
        .unwrap();
    assert_eq!(manager.drain_formatting().map(|r| r.request_id), Some(1));
    assert_eq!(
        manager.drain_on_type_formatting().map(|r| r.request_id),
        Some(2)
    );
    assert!(manager.drain_formatting().is_none());
    assert!(manager.drain_on_type_formatting().is_none());
}

/// #694: a server whose process exits while the editor is idle drops out of
/// `running_servers()` immediately, without waiting for another LSP command.
#[test]
fn running_servers_omits_server_once_its_exit_flag_flips() {
    let dir = tempfile::tempdir().unwrap();
    let manager = LspManager::new(dir.path().to_path_buf()).unwrap();
    let alive_flag = Arc::new(AtomicBool::new(false));
    let crashing_flag = Arc::new(AtomicBool::new(false));
    {
        let mut support = manager.capability_support.lock().unwrap();
        support.running_servers.insert(
            (Language::RUST, dir.path().to_path_buf()),
            vec![
                RunningServerEntry {
                    name: "rust-analyzer".to_string(),
                    pid: Some(1001),
                    exited: alive_flag.clone(),
                },
                RunningServerEntry {
                    name: "ty".to_string(),
                    pid: Some(1002),
                    exited: crashing_flag.clone(),
                },
            ],
        );
    }

    assert_eq!(
        manager.running_servers(),
        [
            ("rust-analyzer".to_string(), Some(1001)),
            ("ty".to_string(), Some(1002)),
        ]
    );

    // Simulate the main-loop task observing EOF on `ty` while idle.
    crashing_flag.store(true, Ordering::Release);

    assert_eq!(
        manager.running_servers(),
        [("rust-analyzer".to_string(), Some(1001))]
    );
}

// ---------------------------------------------------------------------------
// Stub-server tests: workspace & document diagnostic pulls (#533, #866)
// ---------------------------------------------------------------------------

/// A stub language server that completes the LSP handshake, advertises
/// `workspaceDiagnostics`, and then NEVER answers a `workspace/diagnostic`
/// request — exactly what `ty` 0.0.73 does, and the shape that caused the
/// #533 regression. Everything else it answers normally.
///
/// Returns `(script, receipt)`: the stub appends one line to `receipt` for
/// every `workspace/diagnostic` request that reaches it.
fn mute_pull_server_script(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let path = dir.join("mute_pull_server.py");
    let receipt = dir.join("pull-received");
    std::fs::write(
        &path,
        format!(
            r#"{PY_LSP_IO}
while (msg := read_msg()) is not None:
    method = msg.get("method")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": {{
            "diagnosticProvider": {{
                "interFileDependencies": True,
                "workspaceDiagnostics": True,
            }},
            "definitionProvider": True,
        }}}}}})
    elif method == "workspace/diagnostic":
        with open(sys.argv[1], "a") as f:
            f.write("pull\n")
        import os
        if os.path.exists(sys.argv[1] + ".answer"):
            send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"items": []}}}})
    elif method == "shutdown":
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
    elif "id" in msg:
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
"#
        ),
    )
    .expect("write stub server");
    (path, receipt)
}

/// Spawn the mute workspace-pull stub and return `(client, receipt)`.
async fn spawn_mute_pull_client(python: &Path, root: &Path) -> (LspClient, PathBuf) {
    let (script, receipt) = mute_pull_server_script(root);
    let config = ServerConfig {
        name: "mute-pull",
        command: python.to_string_lossy().into_owned(),
        args: vec![
            script.to_string_lossy().into_owned(),
            receipt.to_string_lossy().into_owned(),
        ],
        language: Language::PYTHON,
        initialization_options: None,
        provision: None,
    };
    (spawn_stub_client(&config, root).await, receipt)
}

/// A `ManagedClient` wrapping `client`, advertising workspace diagnostics
/// and nothing else — the shape `workspace_pull_targets` filters over.
fn managed_client_for_pull_test(client: LspClient) -> ManagedClient {
    let support = ServerSupport {
        supports_workspace_diagnostics: true,
        ..server_support(&ServerCapabilities::default(), false)
    };
    ManagedClient::new(String::from("mute-pull"), client, support)
}

/// An empty response is the difference between a clean report and no
/// workspace report yet (#1013), even though it emits zero file updates.
#[test]
fn an_empty_workspace_pull_confirms_the_server_checked_unopened_files() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().unwrap();
    stub_runtime().block_on(async {
        let (client, receipt) = spawn_mute_pull_client(&python, &root).await;
        std::fs::write(format!("{}.answer", receipt.display()), "").unwrap();
        let managed = managed_client_for_pull_test(client);
        let (tx, rx) = std_mpsc::channel();
        let (report, reported) = std_mpsc::channel();
        spawn_workspace_pull(workspace_pull_targets([&managed].into_iter()), tx, report);
        tokio::time::timeout(Duration::from_secs(10), async {
            while reported.try_recv().is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the empty report reached the panel");
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn a_scope_restart_withdraws_workspace_problems_for_unopened_files_without_waiting_for_a_pull() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().unwrap();
    stub_runtime().block_on(async {
        let (client, _) = spawn_mute_pull_client(&python, &root).await;
        let managed = managed_client_for_pull_test(client);
        let path = root.join("broken.py");
        managed.workspace_files.lock().unwrap().insert(path.clone());
        // A pull holds this lock until the server replies or times out.
        let _in_flight = managed.diagnostic_result_ids.lock().await;
        let (tx, updates) = std_mpsc::channel();
        let (report, reported) = std_mpsc::channel();
        managed.withdraw_workspace_diagnostics(&tx, &report);
        let withdrawn = updates.try_recv().unwrap();
        assert_eq!(withdrawn.path, path);
        assert!(withdrawn.pulled && withdrawn.diagnostics.is_empty());
        assert_eq!(reported.try_recv(), Ok(false));
        assert!(workspace_pull_targets([&managed].into_iter()).is_empty());
    });
}

/// A pull already QUEUED when the server is retired must issue nothing
/// (#533).
///
/// `workspace_pull_targets` reads the retirement flag when it builds the
/// target list, so a second pull spawned before the first expires carries
/// a stale snapshot. It then waits the whole ceiling on the result-id lock
/// the first pull holds, and would wake and send exactly the un-reapable
/// request the retirement exists to prevent. Both targets are built up
/// front here, which is what makes the snapshot stale.
#[test]
fn a_pull_queued_before_retirement_issues_no_request() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");

    stub_runtime().block_on(async {
        let (client, receipt) = spawn_mute_pull_client(&python, &root).await;
        let managed = managed_client_for_pull_test(client);

        // Both target lists are built BEFORE either pull runs, so the
        // second carries a snapshot taken while the server was healthy.
        let first = workspace_pull_targets(std::iter::once(&managed));
        let second = workspace_pull_targets(std::iter::once(&managed));
        assert_eq!(second.len(), 1, "the second pull must start un-retired");

        let (tx, _rx) = std_mpsc::channel();
        let (report, reported) = std_mpsc::channel();
        spawn_workspace_pull_within(first, tx.clone(), report, Duration::from_millis(200));
        spawn_workspace_pull_within(
            second,
            tx,
            std_mpsc::channel().0,
            Duration::from_millis(200),
        );

        let retired = tokio::time::timeout(Duration::from_secs(30), async {
            while !managed.diagnostic_pull_stalled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(retired.is_ok(), "the first pull must retire the server");
        assert!(
            reported.try_recv().is_err(),
            "a timeout is not a workspace report"
        );

        // Give the queued second pull time to wake and (wrongly) send.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let pulls = std::fs::read_to_string(&receipt).unwrap_or_default();
        assert_eq!(
            pulls.lines().count(),
            1,
            "a pull queued before retirement must issue no request: each \
                 one leaves an entry in async-lsp's outgoing map that only a \
                 response can drain, and this server never answers"
        );
    });
}

/// #533: an expired workspace pull frees the result-id lock without altering
/// cached ids, retires the server, and causes subsequent `workspace_pull_targets`
/// refreshes to drop it so no second un-reapable request goes out.
#[test]
fn an_expired_workspace_pull_frees_ids_and_retires_the_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");

    stub_runtime().block_on(async {
        let (client, receipt) = spawn_mute_pull_client(&python, &root).await;
        let managed = managed_client_for_pull_test(client);

        // Seed the cache so leaving it untouched is falsifiable.
        managed
            .diagnostic_result_ids
            .lock()
            .await
            .record("file:///seeded.py", Some("id-seeded"));

        let first = workspace_pull_targets(std::iter::once(&managed));
        assert_eq!(
            first.len(),
            1,
            "a healthy server advertising the capability must be pulled"
        );

        let (tx, _rx) = std_mpsc::channel();
        let (report, reported) = std_mpsc::channel();
        spawn_workspace_pull_within(first, tx.clone(), report, Duration::from_millis(200));

        let retired = tokio::time::timeout(Duration::from_secs(30), async {
            while !managed.diagnostic_pull_stalled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(retired.is_ok(), "the expired pull must retire the server");

        let ids =
            tokio::time::timeout(Duration::from_secs(5), managed.diagnostic_result_ids.lock())
                .await
                .expect("an expired pull must release the result ids");
        assert_eq!(
            ids.len(),
            1,
            "an expired pull must leave the result-id cache untouched"
        );
        drop(ids);

        let after_first = std::fs::read_to_string(&receipt).unwrap_or_default();
        assert_eq!(
            after_first.lines().count(),
            1,
            "the first pull must actually reach the server"
        );

        // Refresh path: the retired server is dropped and never pulled again.
        assert!(
            workspace_pull_targets(std::iter::once(&managed)).is_empty(),
            "a retired server must be dropped from later pulls"
        );
        spawn_workspace_pull_within(
            workspace_pull_targets(std::iter::once(&managed)),
            tx,
            std_mpsc::channel().0,
            Duration::from_millis(200),
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        let after_second = std::fs::read_to_string(&receipt).unwrap_or_default();
        assert!(reported.try_recv().is_err());
        assert_eq!(
            after_second.lines().count(),
            1,
            "a retired server must receive no further pulls"
        );
    });
}

/// A server that accepts `workspace/diagnostic` and never answers it must
/// not wedge every later request to that client (#533 regression).
///
/// This drives the REAL [`spawn_workspace_pull`] against a real
/// [`LspClient`]. The pull previously held the client lock across the
/// unanswered await, and `open_doc` takes that same lock ON the worker
/// loop, so the loop stopped and Go to Definition did nothing at all from
/// 0.1.939 on. The assertion is that the client `Arc` is still lockable
/// while the pull is outstanding.
#[test]
fn a_hung_workspace_pull_leaves_the_client_lockable() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");

    stub_runtime().block_on(async {
        let (client, receipt) = spawn_mute_pull_client(&python, &root).await;

        // Precondition: the stub really does advertise the capability, so
        // `workspace_pull_targets` would select it in production.
        assert!(
            workspace_diagnostics_supported(&client.capabilities().diagnostic_provider),
            "the stub must advertise workspaceDiagnostics, or no pull is issued"
        );

        let client = Arc::new(TokioMutex::new(client));
        let (tx, _rx) = std_mpsc::channel();
        spawn_workspace_pull(
            vec![WorkspacePull {
                name: String::from("mute-pull"),
                client: client.clone(),
                identifier: None,
                result_ids: Arc::new(TokioMutex::new(DiagnosticResultIds::default())),
                workspace_files: Default::default(),
                stalled: Arc::new(AtomicBool::new(false)),
            }],
            tx,
            std_mpsc::channel().0,
        );

        // Wait for the request to actually REACH the stub.
        let arrived = tokio::time::timeout(Duration::from_secs(30), async {
            while !receipt.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            arrived.is_ok(),
            "the stub never received workspace/diagnostic, so this test \
                 would not exercise the lock at all"
        );

        // What `open_doc` does on the worker loop.
        let opened = tokio::time::timeout(Duration::from_secs(5), client.lock()).await;
        assert!(
            opened.is_ok(),
            "the workspace pull held the client across its unanswered \
                 await: open_doc — and every command behind it on the worker \
                 loop, Go to Definition included — blocks forever"
        );
    });
}

/// A stub language server that advertises `diagnosticProvider` without
/// workspace pulls, as rumdl and the VS Code JSON server do (#866). Each
/// `textDocument/diagnostic` it receives appends a line to `receipt`;
/// with `answer` it replies with one error, "stub problem", and without
/// it never replies.
fn document_pull_server_script(dir: &Path, answer: bool) -> (PathBuf, PathBuf) {
    let path = dir.join(format!("doc_pull_server_{answer}.py"));
    let receipt = dir.join(format!("doc-pulls-{answer}"));
    let reply = if answer {
        r#"send({"jsonrpc": "2.0", "id": msg["id"], "result": {"kind": "full", "items": [
                {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
                 "severity": 1, "message": "stub problem"}]}})"#
    } else {
        "pass"
    };
    std::fs::write(
        &path,
        format!(
            r#"{PY_LSP_IO}
while (msg := read_msg()) is not None:
    method = msg.get("method")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": {{
            "diagnosticProvider": {{"interFileDependencies": False, "workspaceDiagnostics": False}}
        }}}}}})
    elif method == "textDocument/diagnostic":
        with open(sys.argv[1], "a") as f:
            f.write("pull\n")
        {reply}
    elif "id" in msg:
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
"#
        ),
    )
    .expect("write stub server");
    (path, receipt)
}

/// Spawn the document-pull stub and wrap it as a client that answers
/// `textDocument/diagnostic`, the shape `document_pull_targets` keeps.
async fn document_pull_client(
    python: &Path,
    root: &Path,
    answer: bool,
) -> (ManagedClient, PathBuf) {
    let (script, receipt) = document_pull_server_script(root, answer);
    let config = ServerConfig {
        name: "doc-pull",
        command: python.to_string_lossy().into_owned(),
        args: vec![
            script.to_string_lossy().into_owned(),
            receipt.to_string_lossy().into_owned(),
        ],
        language: Language::MARKDOWN,
        initialization_options: None,
        provision: None,
    };
    let client = spawn_stub_client(&config, root).await;
    let support = ServerSupport {
        supports_document_diagnostics: true,
        ..server_support(&ServerCapabilities::default(), false)
    };
    (
        ManagedClient::new(String::from("doc-pull"), client, support),
        receipt,
    )
}

/// #866: document pulls forward reports under the server's name, drop an
/// earlier pull overtaken by a newer edit before sending it, and mark pulls
/// from before a close stale once the document reopens.
#[test]
fn document_pull_forwards_latest_report_and_drops_stale_pulls() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("a.md");
    let uri = Url::from_file_path(&file).expect("a file uri");
    let support: CapabilitySupport = Arc::default();

    stub_runtime().block_on(async {
        let (managed, receipt) = document_pull_client(&python, &root, true).await;
        let older = document_pull_targets(std::iter::once(&managed), &file, &uri, &support);
        let newer = document_pull_targets(std::iter::once(&managed), &file, &uri, &support);
        assert_eq!(newer.len(), 1, "a diagnosticProvider server is pulled");

        let (tx, rx) = std_mpsc::channel();
        let ceiling = Duration::from_secs(20);
        spawn_document_pulls_within(older, tx.clone(), Duration::ZERO, ceiling);
        spawn_document_pulls_within(newer, tx, Duration::ZERO, ceiling);

        let (first, second) = tokio::task::spawn_blocking(move || {
            let budget = crate::test_budget::spawn_budget(Duration::from_secs(5));
            let first = rx.recv_timeout(budget);
            // Room for a wrongly sent second answer to arrive too.
            let second = rx.recv_timeout(Duration::from_millis(500));
            (first, second)
        })
        .await
        .expect("the waiter");
        let update = first.expect("the newest pull is answered");
        assert!(second.is_err(), "and only it");
        assert_eq!(update.path, file);
        assert_eq!(update.server, "doc-pull");
        let messages: Vec<&str> = update
            .diagnostics
            .iter()
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(messages, ["stub problem"]);
        let pulls = std::fs::read_to_string(&receipt).unwrap_or_default();
        assert_eq!(
            pulls.lines().count(),
            1,
            "the overtaken pull never went out"
        );

        // Close clears the generation so an in-flight pull from before close is
        // stale once reopened.
        let before = document_pull_targets(std::iter::once(&managed), &file, &uri, &support);
        managed
            .document_pull_generations
            .lock()
            .unwrap()
            .remove(&file);
        let after = document_pull_targets(std::iter::once(&managed), &file, &uri, &support);
        assert!(after[0].is_current(), "the reopened document's pull");
        assert!(
            !before[0].is_current(),
            "the pull from before the close is stale"
        );
    });
}

/// #866: a server that lets a document pull go unanswered is retired
/// from document pulls, as one that stalls a workspace pull is (#533):
/// every unanswered request leaks an entry async-lsp can never drain. It
/// then reports on nothing: its pulled sets are withdrawn and it leaves
/// the file's reporters, so the built-in Markdown lint returns where it
/// stood down for rumdl (#851).
#[test]
fn an_unanswered_document_pull_retires_the_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("a.md");
    let uri = Url::from_file_path(&file).expect("a file uri");
    let support: CapabilitySupport = Arc::default();
    stub_runtime().block_on(async {
        let (managed, _receipt) = document_pull_client(&python, &root, false).await;
        // Opened with another server beside it (#851).
        support.lock().unwrap().document_servers.insert(
            file.clone(),
            vec![String::from("doc-pull"), String::from("other")],
        );
        support.lock().unwrap().document_clients.insert(
            file.clone(),
            vec![String::from("doc-pull"), String::from("other")],
        );
        let pulls = document_pull_targets(std::iter::once(&managed), &file, &uri, &support);
        let (tx, rx) = std_mpsc::channel();
        spawn_document_pulls_within(pulls, tx, Duration::ZERO, Duration::from_millis(200));
        let retired = tokio::time::timeout(Duration::from_secs(30), async {
            while !managed.document_pull_stalled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(retired.is_ok(), "the unanswered pull retires the server");
        assert!(
            document_pull_targets(std::iter::once(&managed), &file, &uri, &support).is_empty(),
            "and it is not asked again"
        );
        let withdrawn = tokio::task::spawn_blocking(move || {
            rx.recv_timeout(crate::test_budget::spawn_budget(Duration::from_secs(5)))
        })
        .await
        .expect("the waiter")
        .expect("its pulled set is withdrawn");
        assert_eq!(
            (withdrawn.path, withdrawn.server.as_str()),
            (file.clone(), "doc-pull")
        );
        assert!(withdrawn.diagnostics.is_empty());
        assert_eq!(
            support.lock().unwrap().document_servers[&file],
            ["other"],
            "it no longer counts as reporting on the file, and only it left"
        );
        assert_eq!(
            support.lock().unwrap().document_clients[&file],
            ["doc-pull", "other"],
            "but its client still runs, so it still serves the file (#1626)"
        );
    });
}

// ---------------------------------------------------------------------------
// Stub-server tests: prepareRename (#1677)
// ---------------------------------------------------------------------------

/// A stub server for prepareRename (#1677). `mode` decides its answer:
/// `mute` never answers (the bug), `range` answers a range with a
/// placeholder, `error` refuses with a message.
fn prepare_rename_server_script(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("prepare_rename_server.py");
    std::fs::write(
        &path,
        format!(
            r#"{PY_LSP_IO}
mode = sys.argv[1]
while (msg := read_msg()) is not None:
    method = msg.get("method")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": {{
            "renameProvider": {{"prepareProvider": True}},
        }}}}}})
    elif method == "textDocument/prepareRename":
        if mode == "range":
            send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{
                "range": {{"start": {{"line": 0, "character": 4}},
                          "end": {{"line": 0, "character": 9}}}},
                "placeholder": "total",
            }}}})
        elif mode == "error":
            send({{"jsonrpc": "2.0", "id": msg["id"], "error": {{
                "code": -32803, "message": "cannot rename a keyword",
            }}}})
    elif method == "shutdown":
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
    elif "id" in msg:
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
"#
        ),
    )
    .expect("write stub server");
    path
}

/// Run one prepareRename against the stub in `mode`, bounded by
/// `timeout`, and return the verdict and how long it took to arrive.
/// `None` when python3 is missing.
fn prepare_rename_against(
    mode: &str,
    timeout: Duration,
    stalled: Arc<AtomicBool>,
) -> Option<(PrepareRenameResult, Duration)> {
    let python = python_for_stub_server()?;
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let script = prepare_rename_server_script(&root);
    let file = root.join("calc.py");
    std::fs::write(&file, "def total(items):\n    return sum(items)\n").unwrap();
    let runtime = stub_runtime();
    let (tx, rx) = std_mpsc::channel();
    let started = runtime.block_on(async {
        let config = ServerConfig {
            name: "prepare-rename",
            command: python.to_string_lossy().into_owned(),
            args: vec![script.to_string_lossy().into_owned(), mode.to_string()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        };
        let client = spawn_stub_client(&config, &root).await;
        assert!(
            prepare_rename_supported(&client.capabilities().rename_provider),
            "the stub must advertise prepareProvider, or F2 never asks it"
        );
        let started = Instant::now();
        spawn_prepare_rename(
            PrepareRenameAsk {
                request_id: 7,
                server_name: String::from("prepare-rename"),
                client: Arc::new(TokioMutex::new(client)),
                uri: Url::from_file_path(&file).unwrap(),
                line: 0,
                character: 5,
                stalled,
            },
            timeout,
            &tx,
        );
        started
    });
    let reply = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("prepareRename must always answer");
    let took = started.elapsed();
    drop(runtime);
    Some((reply, took))
}

/// #1677: a server that never answers `prepareRename` falls back to
/// `unsupported` after the deadline and is retired so subsequent F2 requests
/// skip asking it and fall back immediately without waiting.
#[test]
fn prepare_rename_times_out_and_retires_stalled_server() {
    let deadline = Duration::from_millis(300);
    let stalled = Arc::new(AtomicBool::new(false));
    let Some((reply, took)) = prepare_rename_against("mute", deadline, stalled.clone()) else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    assert_eq!(reply.request_id, 7);
    assert!(
        reply.unsupported,
        "a timed-out prepare routes to the fallback prompt"
    );
    assert!(reply.error.is_none(), "a slow server is not a refusal");
    assert!(reply.target.is_none());
    assert!(
        took >= deadline,
        "the verdict must wait out the deadline, took {took:?}"
    );
    assert!(
        stalled.load(Ordering::Relaxed),
        "the expired request retires the server from prepareRename"
    );

    // Once retired, even an answering server is not asked and no deadline is waited out.
    let long = Duration::from_secs(20);
    let (retired_reply, retired_took) =
        prepare_rename_against("range", long, stalled).expect("python3 available");
    assert!(
        retired_reply.unsupported,
        "a retired server routes to the fallback"
    );
    assert!(
        retired_reply.target.is_none(),
        "the answering server was never asked"
    );
    assert!(
        retired_took < long,
        "no deadline is waited out, took {retired_took:?}"
    );
}

/// #1677 negative: an in-time `prepareRename` keeps the server's range and
/// placeholder, and a server refusal fails fast with its own message instead
/// of falling back.
#[test]
fn prepare_rename_preserves_in_time_range_and_server_refusal() {
    let deadline = Duration::from_secs(20);
    let Some((reply, _)) =
        prepare_rename_against("range", deadline, Arc::new(AtomicBool::new(false)))
    else {
        eprintln!("SKIPPED: no python3 on PATH");
        return;
    };
    assert!(!reply.unsupported);
    assert!(reply.error.is_none());
    assert_eq!(
        reply.target,
        Some(((0, 4, 0, 9), Some(String::from("total"))))
    );

    let (refusal, took) =
        prepare_rename_against("error", deadline, Arc::new(AtomicBool::new(false)))
            .expect("python3 available");
    assert!(
        !refusal.unsupported,
        "a refusal must not open the fallback prompt"
    );
    let error = refusal.error.unwrap_or_default();
    assert!(
        error.starts_with("cannot rename a keyword"),
        "the server's own reason is shown: {error}"
    );
    assert!(
        took < deadline,
        "a refusal answers at once, not at the deadline"
    );
}

// ---------------------------------------------------------------------------
// Stub-server tests: initialize params (#1517) and didSave routing (#37, #854)
// ---------------------------------------------------------------------------

/// The `initialize` params a language server is sent for a workspace at
/// `dir_name` under a temp dir, as JSON, with that workspace's path.
fn initialize_params_for_workspace(python: &Path, dir_name: &str) -> (serde_json::Value, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize")
        .join(dir_name);
    std::fs::create_dir_all(&root).expect("workspace");
    let script = tmp.path().join("fake_lsp.py");
    let params = tmp.path().join("initialize.json");
    std::fs::write(
        &script,
        format!(
            r#"{PY_LSP_IO}
while (msg := read_msg()) is not None:
    if msg.get("method") == "exit":
        break
    if msg.get("method") == "initialize":
        open(sys.argv[1], "w").write(json.dumps(msg["params"]))
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": {{}}}}}})
    elif "id" in msg:
        send({{"jsonrpc": "2.0", "id": msg["id"], "result": None}})
"#
        ),
    )
    .expect("write fake server");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-initialize",
            command: python.display().to_string(),
            args: vec![script.display().to_string(), params.display().to_string()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = test_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    let py = root.join("main.py");
    std::fs::write(&py, "x = 1\n").expect("write py");
    runtime
        .handle()
        .clone()
        .block_on(state.open_doc(py, String::from("x = 1\n")));
    crate::test_budget::await_spawned(
        Duration::from_secs(5),
        "the fake server to receive initialize",
        || params.is_file(),
    );
    runtime.handle().clone().block_on(state.shutdown_all());
    let json = std::fs::read_to_string(&params).expect("initialize params");
    (serde_json::from_str(&json).expect("json"), root)
}

/// #1517: `initialize` sends `rootUri` matching `workspaceFolders[0].uri`
/// (including percent-encoding for spaces) and plain `rootPath` for older
/// servers.
#[test]
fn initialize_sets_root_uri_and_root_path_including_escaped_paths() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };

    let (params, root) = initialize_params_for_workspace(&python, "lp");
    let folder = &params["workspaceFolders"][0]["uri"];
    assert!(
        folder.is_string(),
        "workspaceFolders is still sent: {params}"
    );
    assert_eq!(
        &params["rootUri"], folder,
        "rootUri is the workspace folder"
    );
    assert_eq!(params["rootPath"], root.display().to_string());

    let (escaped, escaped_root) = initialize_params_for_workspace(&python, "my lua project");
    let uri = escaped["rootUri"].as_str().expect("rootUri is set");
    assert!(
        uri.starts_with("file:///") && uri.ends_with("my%20lua%20project"),
        "{uri}"
    );
    assert_eq!(&escaped["rootUri"], &escaped["workspaceFolders"][0]["uri"]);
    assert_eq!(escaped["rootPath"], escaped_root.display().to_string());
}

/// #1066: a file reopened, as a Language Mode switch does, starts past every
/// version its last document used, so a late edit for one of those never
/// passes as current.
#[test]
fn a_reopened_document_never_reuses_a_wire_version() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1\n").expect("write demo");
    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("CAPABILITIES = {}\n")).expect("write fake server");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-recorder",
            command: python.display().to_string(),
            args: vec![
                script.display().to_string(),
                root.join("methods.log").display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = test_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state.open_doc(file.clone(), String::from("x = 1\n")).await;
        state
            .change_doc(file.clone(), String::from("x = 2\n"))
            .await;
        let left = state.docs[&file].version;
        state.close_doc(file.clone()).await;
        state.open_doc(file.clone(), String::from("x = 2\n")).await;
        assert!(state.docs[&file].version > left);
        state.shutdown_all().await;
    });
}

/// #1066: a file whose picked server did not start keeps that choice. A later
/// edit never opens it on the server its name suggests, and reaches the picked
/// one once that runs.
#[test]
fn a_picked_language_survives_a_server_that_did_not_start() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1\n").expect("write demo");
    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("CAPABILITIES = {}\n")).expect("write fake server");
    let server = |name: &'static str, language: Language, command: String| ServerConfig {
        name,
        command,
        args: vec![
            script.display().to_string(),
            root.join(format!("{name}.log")).display().to_string(),
        ],
        language,
        initialization_options: None,
        provision: None,
    };
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        server(
            "fake-python",
            Language::PYTHON,
            python.display().to_string(),
        ),
    );
    registry.register(
        Language::BASH,
        server(
            "fake-bash",
            Language::BASH,
            root.join("gone").display().to_string(),
        ),
    );
    let mut state = test_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        let other = root.join("other.py");
        state.open_doc(other, String::from("y = 1\n")).await;
        state
            .open_doc_with_language(file.clone(), String::from("x = 1\n"), Some(Language::BASH))
            .await;
        assert!(!state.docs.contains_key(&file));
        state
            .change_doc(file.clone(), String::from("x = 2\n"))
            .await;
        assert!(!state.docs.contains_key(&file), "opened on another server");

        state.registry.register(
            Language::BASH,
            server("fake-bash", Language::BASH, python.display().to_string()),
        );
        state
            .open_doc_with_language(root.join("run.sh"), String::new(), None)
            .await;
        state
            .change_doc(file.clone(), String::from("x = 3\n"))
            .await;
        let doc = &state.docs[&file];
        assert_eq!(doc.language, Language::BASH);
        assert!(doc.language_by_hand);
        state.shutdown_all().await;
    });
}

/// #1066: a script whose server went down and did not take it back is offered
/// again on any later edit, though a change to one body line says nothing of
/// the `#!` line its language came from. Restarting its servers finds them too.
#[test]
fn an_edit_below_the_shebang_brings_a_dropped_script_back() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("deploy");
    let text = "#!/usr/bin/env python3\nx = 1\n";
    std::fs::write(&file, text).expect("write script");
    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("CAPABILITIES = {}\n")).expect("write fake server");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-recorder",
            command: python.display().to_string(),
            args: vec![
                script.display().to_string(),
                root.join("methods.log").display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = test_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state.open_doc(file.clone(), String::from(text)).await;
        assert_eq!(state.docs[&file].language, Language::PYTHON);
        state.docs.remove(&file);
        assert!(!state.restarts.restarted.swap(false, Ordering::Relaxed));
        state
            .change_doc_line_with_seq(file.clone(), 1, String::from("x = 2"), Some(2), 0)
            .await;
        assert!(state.restarts.restarted.swap(false, Ordering::Relaxed));

        state.restart_servers_for(&file).await;
        assert!(state.restarts.restarted.swap(false, Ordering::Relaxed));

        // Its opening line gone, it is no script any more.
        state
            .change_doc_line_with_seq(file.clone(), 0, String::from("notes"), Some(3), 0)
            .await;
        assert!(!state.restarts.restarted.load(Ordering::Relaxed));
        state.shutdown_all().await;
    });
}

/// Open, save and close one document against several recorder servers, each
/// advertising its own `capabilities` (a Python literal), in order; returns
/// one method log per server once every server has seen `didClose` (#854).
fn saves_seen_by_each(python: &Path, capabilities: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1\n").expect("write demo");
    let mut registry = ServerRegistry::new();
    let mut logs = Vec::new();
    for (i, caps) in capabilities.iter().enumerate() {
        let script = root.join(format!("fake_lsp_{i}.py"));
        std::fs::write(
            &script,
            recorder_script(&format!("CAPABILITIES = {caps}\n")),
        )
        .expect("write fake server");
        let log = root.join(format!("methods_{i}.log"));
        registry.register(
            Language::PYTHON,
            ServerConfig {
                // Named apart, so no server stands in for another.
                name: Box::leak(format!("fake-recorder-{i}").into_boxed_str()),
                command: python.display().to_string(),
                args: vec![script.display().to_string(), log.display().to_string()],
                language: Language::PYTHON,
                initialization_options: None,
                provision: None,
            },
        );
        logs.push(log);
    }
    let mut state = test_worker(&root, registry);

    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state.open_doc(file.clone(), String::from("x = 1\n")).await;
        state.save_doc(file.clone(), String::from("x = 2\n")).await;
        state.close_doc(file.clone()).await;
    });

    // Up to three python3 servers start, initialize and see the document
    // open, save and close.
    crate::test_budget::await_spawned(
        Duration::from_secs(5),
        "every fake server to receive didClose",
        || {
            logs.iter().all(|log| {
                std::fs::read_to_string(log)
                    .unwrap_or_default()
                    .contains("textDocument/didClose")
            })
        },
    );
    runtime.handle().clone().block_on(state.shutdown_all());
    logs.iter()
        .map(|log| {
            let methods = std::fs::read_to_string(log).unwrap_or_default();
            assert!(
                methods.contains("textDocument/didOpen"),
                "sanity: the fake server must have received didOpen; got: {methods:?}"
            );
            methods
        })
        .collect()
}

/// #37, #854: `save_doc` routes `textDocument/didSave` by each server's own
/// `textDocumentSync` capability: with text when `includeText: true` (for
/// every server requesting it), bare for `save: {}`, `includeText: false`, or
/// legacy numeric sync kinds, and skipped when `save` is omitted.
#[test]
fn save_doc_routes_did_save_by_server_sync_capability() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let saves = |log: &str| -> Vec<String> {
        log.lines()
            .filter(|l| l.starts_with("textDocument/didSave"))
            .map(str::to_string)
            .collect()
    };

    // Mixed capabilities on one document: with text, bare save, omitted save (ruff shape).
    let mixed = saves_seen_by_each(
        &python,
        &[
            r#"{"textDocumentSync": {"openClose": True, "change": 1, "save": {"includeText": True}}}"#,
            r#"{"textDocumentSync": {"openClose": True, "change": 2, "save": {}}}"#,
            r#"{"textDocumentSync": {"change": 2, "openClose": True, "willSave": False, "willSaveWaitUntil": False}}"#,
        ],
    );
    assert_eq!(saves(&mixed[0]), [r#"textDocument/didSave "x = 2\n""#]);
    assert_eq!(saves(&mixed[1]), ["textDocument/didSave null"]);
    assert!(saves(&mixed[2]).is_empty(), "{:?}", mixed[2]);

    // Multiple servers asking for text all receive it (first clones, last
    // takes), while `includeText: false` receives a bare save.
    let multi = saves_seen_by_each(
        &python,
        &[
            r#"{"textDocumentSync": {"openClose": True, "change": 1, "save": {"includeText": True}}}"#,
            r#"{"textDocumentSync": {"openClose": True, "change": 2, "save": {"includeText": False}}}"#,
            r#"{"textDocumentSync": {"openClose": True, "change": 1, "save": {"includeText": True}}}"#,
        ],
    );
    assert_eq!(saves(&multi[0]), [r#"textDocument/didSave "x = 2\n""#]);
    assert_eq!(saves(&multi[1]), ["textDocument/didSave null"]);
    assert_eq!(saves(&multi[2]), [r#"textDocument/didSave "x = 2\n""#]);

    // Pre-`save` numeric sync kind still receives a bare save.
    let legacy = saves_seen_by_each(&python, &[r#"{"textDocumentSync": 2}"#]);
    assert_eq!(saves(&legacy[0]), ["textDocument/didSave null"]);
}

// ---------------------------------------------------------------------------
// Stub-server wire round-trip tests (inlay hints, completions, highlights,
// call/type hierarchy)
// ---------------------------------------------------------------------------

/// #1490: a server as strict as rust-analyzer about range end offsets accepts
/// `document_end` with or without a trailing newline, and rejects a range one
/// line past the end.
#[test]
fn strict_inlay_hint_server_accepts_document_end_and_rejects_past_end() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let with_nl_text = "def main():\n    v = 40 + 2\n    print(v)\n";
    let no_nl_text = "def main():\n    v = 40 + 2\n    print(v)";
    let with_nl = root.join("with_nl.py");
    let no_nl = root.join("no_nl.py");
    std::fs::write(&with_nl, with_nl_text).expect("write with_nl");
    std::fs::write(&no_nl, no_nl_text).expect("write no_nl");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-strict",
        r#"
docs = {}
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    params = msg.get("params") or {}
    if method == "textDocument/didOpen":
        doc = params["textDocument"]
        docs[doc["uri"]] = doc["text"]
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"capabilities": {"inlayHintProvider": True}}})
        elif method == "textDocument/inlayHint":
            lines = docs.get(params["textDocument"]["uri"], "").split("\n")
            end = params["range"]["end"]
            line, col = end["line"], end["character"]
            in_range = line < len(lines) and col <= len(lines[line].encode("utf-16-le")) // 2
            if in_range:
                send({"jsonrpc": "2.0", "id": msg["id"], "result": [
                    {"position": {"line": 1, "character": 9}, "label": ": u32"},
                ]})
            else:
                send({"jsonrpc": "2.0", "id": msg["id"], "error": {
                    "code": -32603,
                    "message": "Invalid offset LineCol { line: %d, col: %d }" % (line, col)}})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );

    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(async {
        state
            .open_doc(with_nl.clone(), with_nl_text.to_string())
            .await;
        state.open_doc(no_nl.clone(), no_nl_text.to_string()).await;
    });

    let ask = |state: &mut WorkerState, path: &Path, end: Position, seq: u64| {
        handle.block_on(state.request_inlay_hints(path.to_path_buf(), end, seq, &tx));
        rx.recv_timeout(Duration::from_secs(30))
            .expect("an inlay-hint reply must reach the drain channel")
            .hints
    };

    let end = document_end(with_nl_text);
    assert_eq!(
        ask(&mut state, &with_nl, end, 1),
        [InlayHintItem {
            line: 1,
            character: 9,
            label: String::from(": u32"),
        }],
        "a range ending at the document's end must not be rejected"
    );
    assert_eq!(
        ask(&mut state, &no_nl, document_end(no_nl_text), 2).len(),
        1,
        "a document without a trailing newline must be accepted"
    );
    assert!(
        ask(&mut state, &with_nl, Position::new(end.line + 1, 0), 3).is_empty(),
        "negative: a range one line past the end is rejected by the strict server"
    );
    handle.block_on(state.shutdown_all());
}

/// The full worker wire path: capability gate, `textDocument/inlayHint`
/// request, label normalisation, and the seq-tagged reply on the drain
/// channel.
#[test]
fn request_inlay_hints_round_trips_through_a_hinting_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = f(1)\n").expect("write demo");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-inlay",
        r#"
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"capabilities": {"inlayHintProvider": True}}})
        elif method == "textDocument/inlayHint":
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [
                {"position": {"line": 0, "character": 5}, "label": ": int"},
                {"position": {"line": 0, "character": 9},
                 "label": [{"value": "n"}, {"value": ":"}],
                 "paddingRight": True},
            ]})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );

    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state
            .open_doc(file.clone(), String::from("x = f(1)\n"))
            .await;
        state
            .request_inlay_hints(file.clone(), document_end("x = f(1)\n"), 42, &tx)
            .await;
    });

    let update = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("an inlay-hint reply must reach the drain channel");
    assert_eq!(update.path, file);
    assert_eq!(update.seq, 42, "the reply must echo the request's seq");
    assert_eq!(
        update.hints,
        [
            InlayHintItem {
                line: 0,
                character: 5,
                label: String::from(": int"),
            },
            InlayHintItem {
                line: 0,
                character: 9,
                label: String::from("n: "),
            },
        ],
        "both label shapes must normalise, padding folded in"
    );
    runtime.handle().clone().block_on(state.shutdown_all());
}

/// #1529: an `isIncomplete` list reaches the app as such, and the
/// re-ask goes out as `TriggerForIncompleteCompletions` (3); a first
/// ask stays `Invoked` (1). #929: a trigger character goes as one (2),
/// and the server's one-character `triggerCharacters` are recorded for
/// its own project root, which another root's probe does not touch.
#[test]
fn an_incomplete_completion_list_is_reported_and_re_asked_with_kind_3() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "lo\n").expect("write demo");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-incomplete",
        r#"
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {
                "completionProvider": {"triggerCharacters": ["/", "->", "@"]}}}})
        elif method == "textDocument/completion":
            context = msg["params"].get("context", {})
            kind = context.get("triggerKind")
            typed = context.get("triggerCharacter") or ""
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {
                "isIncomplete": True,
                "items": [{"label": "kind%s%s" % (kind, typed)}]}})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );
    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state.open_doc(file.clone(), String::from("lo\n")).await;
        state
            .request_completion(1, file.clone(), 0, 2, CompletionTrigger::Invoked, &tx)
            .await;
    });
    let first = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("first reply");
    runtime.handle().clone().block_on(async {
        state
            .request_completion(2, file.clone(), 0, 2, CompletionTrigger::Incomplete, &tx)
            .await;
    });
    let again = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("second reply");
    runtime.handle().clone().block_on(async {
        let typed = CompletionTrigger::Character('/');
        state
            .request_completion(3, file.clone(), 0, 2, typed, &tx)
            .await;
    });
    let typed = rx.recv_timeout(Duration::from_secs(30)).expect("reply");
    assert_eq!(typed.items[0].label, "kind2/", "a trigger character");
    let support = state.capability_support.lock().unwrap();
    let doc_root = support.document_roots[&file].clone();
    let triggers = support
        .completion_triggers
        .get(&(Language::PYTHON, doc_root.clone()));
    assert_eq!(triggers.map(String::as_str), Some("/@"), "not `->`");
    drop(support);
    assert!(first.is_incomplete, "isIncomplete reaches the app");
    assert_eq!(first.items[0].label, "kind1", "a first ask is Invoked");
    assert_eq!(again.request_id, 2);
    assert_eq!(
        again.items[0].label, "kind3",
        "the re-ask is TriggerForIncompleteCompletions"
    );
    // Another project root of the language, whose probe finds no server
    // that completes, leaves this root's triggers as they were.
    state.registry = ServerRegistry::new();
    let other = root.join("other");
    runtime
        .handle()
        .clone()
        .block_on(state.ensure_clients(Language::PYTHON, &other));
    let support = state.capability_support.lock().unwrap();
    let kept = support
        .completion_triggers
        .get(&(Language::PYTHON, doc_root));
    assert_eq!(
        kept.map(String::as_str),
        Some("/@"),
        "kept for its own root"
    );
    drop(support);
    runtime.handle().clone().block_on(state.shutdown_all());
}

/// The full worker wire path for occurrences: capability gate,
/// `textDocument/documentHighlight` request, kind normalisation, and the
/// request-id-tagged reply on the drain channel.
#[test]
fn request_document_highlights_round_trips_through_a_highlighting_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1; x\n").expect("write demo");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-highlight",
        r#"
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"capabilities": {"documentHighlightProvider": True}}})
        elif method == "textDocument/documentHighlight":
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [
                {"range": {"start": {"line": 0, "character": 0},
                           "end": {"line": 0, "character": 1}},
                 "kind": 3},
                {"range": {"start": {"line": 0, "character": 4},
                           "end": {"line": 0, "character": 5}}},
            ]})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );

    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state
            .open_doc(file.clone(), String::from("x = 1; x\n"))
            .await;
        state
            .request_document_highlights(7, file.clone(), 0, 0, &tx)
            .await;
    });

    let result = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("a document-highlight reply must reach the drain channel");
    assert_eq!(result.request_id, 7, "the reply must echo the request id");
    assert_eq!(
        result.items,
        [
            OccurrenceItem {
                start_line: 0,
                start_char: 0,
                end_line: 0,
                end_char: 1,
                write: true,
            },
            OccurrenceItem {
                start_line: 0,
                start_char: 4,
                end_line: 0,
                end_char: 5,
                write: false,
            },
        ]
    );
    runtime.handle().clone().block_on(state.shutdown_all());
}

/// The full worker wire path for call hierarchy: capability gate, the
/// prepare + incomingCalls two-step, and the request-id-tagged reply.
#[test]
fn request_call_hierarchy_round_trips_through_a_supporting_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "def target_fn():\n    pass\n").expect("write demo");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-calls",
        r#"
ITEM = None
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"capabilities": {"callHierarchyProvider": True}}})
        elif method == "textDocument/prepareCallHierarchy":
            uri = msg["params"]["textDocument"]["uri"]
            ITEM = {"name": "target_fn", "kind": 12, "uri": uri,
                    "range": {"start": {"line": 0, "character": 0},
                              "end": {"line": 2, "character": 0}},
                    "selectionRange": {"start": {"line": 0, "character": 4},
                                       "end": {"line": 0, "character": 12}}}
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [ITEM]})
        elif method == "callHierarchy/incomingCalls":
            caller = dict(ITEM)
            caller["name"] = "the_caller"
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [
                {"from": caller,
                 "fromRanges": [{"start": {"line": 7, "character": 4},
                                 "end": {"line": 7, "character": 12}}]},
            ]})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );

    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state
            .open_doc(file.clone(), String::from("def target_fn():\n    pass\n"))
            .await;
        state
            .request_call_hierarchy(9, file.clone(), 0, 4, true, &tx)
            .await;
    });

    let result = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("a call-hierarchy reply must reach the drain channel");
    assert_eq!(result.request_id, 9);
    assert_eq!(result.kind, HierarchyKind::IncomingCalls);
    assert!(!result.unsupported);
    assert_eq!(result.sites.len(), 1);
    assert_eq!(result.sites[0].name, "the_caller");
    assert_eq!(
        (result.sites[0].line, result.sites[0].character),
        (7, 4),
        "the site is the call expression from fromRanges"
    );
    runtime.handle().clone().block_on(state.shutdown_all());
}

/// The worker wire path for type hierarchy (#613): the capability read
/// from the raw initialize result, prepare + supertypes, and the reply.
#[test]
fn request_type_hierarchy_round_trips_through_a_supporting_server() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "class Child(Base):\n    pass\n").expect("write demo");

    let mut state = python_stub_worker(
        &python,
        &root,
        "fake-types",
        r#"
def item(name, uri, line):
    r = {"start": {"line": line, "character": 6}, "end": {"line": line, "character": 6 + len(name)}}
    return {"name": name, "kind": 5, "uri": uri, "range": r, "selectionRange": r}

while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"capabilities": {"typeHierarchyProvider": True}}})
        elif method == "textDocument/prepareTypeHierarchy":
            uri = msg["params"]["textDocument"]["uri"]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [item("Child", uri, 0)]})
        elif method == "typeHierarchy/supertypes":
            uri = msg["params"]["item"]["uri"]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [item("Base", uri, 3)]})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#,
    );

    let (tx, rx) = std_mpsc::channel();
    let runtime = LspRuntime::new().expect("runtime");
    runtime.handle().clone().block_on(async {
        state
            .open_doc(file.clone(), String::from("class Child(Base):\n    pass\n"))
            .await;
        state
            .request_type_hierarchy(9, file.clone(), 0, 6, true, &tx)
            .await;
    });

    let result = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("a type-hierarchy reply must reach the drain channel");
    assert_eq!(result.request_id, 9);
    assert_eq!(result.kind, HierarchyKind::Supertypes);
    assert!(!result.unsupported);
    assert_eq!(result.sites.len(), 1);
    assert_eq!(result.sites[0].name, "Base");
    assert_eq!(
        (result.sites[0].line, result.sites[0].character),
        (3, 6),
        "the site is the supertype's name, from selectionRange"
    );
    runtime.handle().clone().block_on(state.shutdown_all());
}

// ---------------------------------------------------------------------------
// Unix stub-server tests: rust-analyzer routing, watched files, restarts,
// registry reload, and crash recovery (#694, #908, #1621, #1626, #1842)
// ---------------------------------------------------------------------------

/// A worker for `root` whose only Rust server is `name`, running `body` after
/// [`PY_LSP_IO`] and logging to `log`.
#[cfg(unix)]
fn worker_with_rust_stub(
    python: &Path,
    root: &Path,
    name: &'static str,
    log: &Path,
    body: &str,
) -> WorkerState {
    let script = root.join("fake_ra.py");
    std::fs::write(&script, format!("{PY_LSP_IO}\n{body}")).expect("write fake server");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::RUST,
        ServerConfig {
            name,
            command: python.display().to_string(),
            args: vec![script.display().to_string(), log.display().to_string()],
            language: Language::RUST,
            initialization_options: None,
            provision: None,
        },
    );
    test_worker(root, registry)
}

/// #1626: Expand Macro routes to `rust-analyzer` with document and caret and
/// returns its raw answer, never sending `rust-analyzer/` methods to another
/// Rust server or an unopened file.
#[cfg(unix)]
#[test]
fn rust_analyzer_requests_route_only_to_rust_analyzer() {
    use crate::lsp::rust_analyzer::RaRequest;
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let ra_body = r#"
log = open(sys.argv[1], "a")
while (msg := read_msg()) is not None:
    method = msg.get("method", "")
    log.write(method + " " + json.dumps(msg.get("params")) + "\n")
    log.flush()
    if "id" in msg:
        if method == "initialize":
            result = {"capabilities": {}}
        elif method == "rust-analyzer/expandMacro":
            result = {"name": "sq", "expansion": "(2 + 1) * (2 + 1)"}
        else:
            result = None
        send({"jsonrpc": "2.0", "id": msg["id"], "result": result})
    if method == "exit":
        break
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path().canonicalize().expect("canonicalize");
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    let (tx, rx) = std_mpsc::channel();

    // Positive: routes to rust-analyzer and returns its expansion.
    let ra_root = base.join("ra");
    std::fs::create_dir_all(&ra_root).unwrap();
    let ra_file = ra_root.join("main.rs");
    std::fs::write(&ra_file, "fn main() {}\n").expect("write main.rs");
    let ra_log = ra_root.join("methods.log");
    let mut ra_state = worker_with_rust_stub(&python, &ra_root, "rust-analyzer", &ra_log, ra_body);
    handle.block_on(ra_state.open_doc(ra_file.clone(), String::from("fn main() {}\n")));
    handle.block_on(ra_state.request_rust_analyzer(
        7,
        ra_file,
        RaRequest::ExpandMacro,
        (0, 3),
        &tx,
    ));
    let got = rx
        .recv_timeout(crate::test_budget::spawn_budget(Duration::from_secs(10)))
        .expect("an answer");
    assert_eq!(got.request_id, 7);
    assert_eq!(got.request, RaRequest::ExpandMacro);
    let value = got.outcome.expect("the stub answers");
    assert_eq!(
        crate::lsp::rust_analyzer::expansion(&value),
        Some((String::from("sq"), String::from("(2 + 1) * (2 + 1)")))
    );
    let sent = std::fs::read_to_string(&ra_log).unwrap_or_default();
    let line = sent
        .lines()
        .find(|l| l.starts_with("rust-analyzer/expandMacro "))
        .unwrap_or_else(|| panic!("the method was sent:\n{sent}"));
    assert!(
        line.contains("\"line\": 0") && line.contains("\"character\": 3"),
        "{line}"
    );
    handle.block_on(ra_state.shutdown_all());

    // Negative: another Rust server never receives rust-analyzer/ methods, and
    // an unopened file answers the same error.
    let other_root = base.join("other");
    std::fs::create_dir_all(&other_root).unwrap();
    let other_file = other_root.join("main.rs");
    std::fs::write(&other_file, "fn main() {}\n").expect("write main.rs");
    let other_log = other_root.join("methods.log");
    let mut other_state = worker_with_rust_stub(
        &python,
        &other_root,
        "other-rust-server",
        &other_log,
        ra_body,
    );
    handle.block_on(other_state.open_doc(other_file.clone(), String::from("fn main() {}\n")));
    handle.block_on(other_state.request_rust_analyzer(
        8,
        other_file,
        RaRequest::ExpandMacro,
        (0, 3),
        &tx,
    ));
    let got = rx.recv_timeout(Duration::from_secs(5)).expect("an answer");
    assert_eq!(
        got.outcome,
        Err(String::from("rust-analyzer is not running for this file"))
    );
    let sent = std::fs::read_to_string(&other_log).unwrap_or_default();
    assert!(!sent.contains("rust-analyzer/"), "{sent}");

    handle.block_on(other_state.request_rust_analyzer(
        9,
        other_root.join("other.rs"),
        RaRequest::ExpandMacro,
        (0, 0),
        &tx,
    ));
    let got = rx.recv_timeout(Duration::from_secs(5)).expect("an answer");
    assert!(got.outcome.is_err());
    handle.block_on(other_state.shutdown_all());
}

/// #908: a server that registered watchers hears about the files changed
/// on disk that they cover, a file that is gone as deleted, and nothing
/// about a document it has open, which reaches it through didChange.
#[cfg(unix)]
#[test]
fn disk_changes_reach_the_servers_watching_them() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let [open, lib, gone, notes] =
        ["main.rs", "lib.rs", "gone.rs", "notes.md"].map(|f| root.join(f));
    for f in [&open, &lib, &notes] {
        std::fs::write(f, "\n").expect("write file");
    }
    let log = root.join("methods.log");
    let mut state = worker_with_rust_stub(
        &python,
        &root,
        "rust-analyzer",
        &log,
        r#"
log = open(sys.argv[1], "a")
while (msg := read_msg()) is not None:
    method = msg.get("method")
    if method is None:
        log.write("reply " + json.dumps(msg.get("error")) + "\n")
    else:
        log.write(method + " " + json.dumps(msg.get("params")) + "\n")
    log.flush()
    if method == "initialized":
        watchers = [{"globPattern": "**/*.rs"}]
        registration = {"id": "rs", "method": "workspace/didChangeWatchedFiles",
                        "registerOptions": {"watchers": watchers}}
        send({"jsonrpc": "2.0", "id": "watch", "method": "client/registerCapability",
              "params": {"registrations": [registration]}})
    elif method and "id" in msg:
        result = {"capabilities": {}} if method == "initialize" else None
        send({"jsonrpc": "2.0", "id": msg["id"], "result": result})
    if method == "exit":
        break
"#,
    );
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(open.clone(), String::from("\n")));
    let sent = || std::fs::read_to_string(&log).unwrap_or_default();
    crate::test_budget::await_spawned(
        Duration::from_millis(500),
        "croft to accept the watcher registration",
        || sent().contains("reply null"),
    );
    let _in_runtime = handle.enter();
    let changed =
        [&open, &lib, &gone, &notes].map(|p| (p.clone(), lsp_types::FileChangeType::CHANGED));
    state.did_change_watched_files(changed.to_vec());
    let method = "workspace/didChangeWatchedFiles ";
    crate::test_budget::await_spawned(
        Duration::from_millis(500),
        "the watched-files notification",
        || sent().contains(method),
    );
    let log = sent();
    let line = log.lines().find_map(|l| l.strip_prefix(method));
    let uri = |p: &Path| Url::from_file_path(p).expect("uri").to_string();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(line.expect("sent")).expect("params"),
        serde_json::json!({ "changes": [
            { "uri": uri(&lib), "type": 2 },
            { "uri": uri(&gone), "type": 3 },
        ]})
    );
}

/// A worker whose python and go servers are fake recorders that log
/// their pid to `<root>/<lang>.pids` (#1621).
#[cfg(unix)]
fn two_language_worker(root: &Path, python: &Path) -> (WorkerState, Arc<AtomicBool>) {
    let script = root.join("fake_lsp.py");
    std::fs::write(
        &script,
        recorder_script("import os, sys\nopen(sys.argv[2], 'a').write(str(os.getpid()) + '\\n')\n"),
    )
    .expect("write fake server");
    let mut registry = ServerRegistry::new();
    for (lang, name, tag) in [
        (Language::PYTHON, "fake-python", "python"),
        (Language::GO, "fake-go", "go"),
    ] {
        registry.register(
            lang,
            ServerConfig {
                name,
                command: python.display().to_string(),
                args: vec![
                    script.display().to_string(),
                    root.join(format!("{tag}.log")).display().to_string(),
                    root.join(format!("{tag}.pids")).display().to_string(),
                ],
                language: lang,
                initialization_options: None,
                provision: None,
            },
        );
    }
    let restarted = Arc::new(AtomicBool::new(false));
    let mut state = test_worker(root, registry);
    state.restarts = ServerRestarts::reporting_to(restarted.clone());
    (state, restarted)
}

/// The pids a fake server of `tag` has logged under `root`, waiting up to
/// ten seconds for `n` of them.
#[cfg(unix)]
fn logged_pids(root: &Path, tag: &str, n: usize) -> Vec<i32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen: Vec<i32> = std::fs::read_to_string(root.join(format!("{tag}.pids")))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect();
        if seen.len() >= n || Instant::now() >= deadline {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether process `pid` is gone, waiting up to ten seconds for it.
#[cfg(unix)]
fn process_exits(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // SAFETY: signal 0 only asks whether the pid exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// #1373: Changing the selected workspace Python interpreter restarts the
/// Python language servers with the new `VIRTUAL_ENV`, without
/// restarting servers for other languages.
#[cfg(unix)]
#[test]
fn changing_python_interpreter_restarts_python_servers_with_new_virtual_env() {
    use std::os::unix::fs::PermissionsExt;

    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let env_a = root.join("env_a");
    let env_b = root.join("env_b");
    for env_dir in [&env_a, &env_b] {
        std::fs::create_dir_all(env_dir.join("bin")).unwrap();
        std::fs::write(env_dir.join("pyvenv.cfg"), "version = 3.11.0\n").unwrap();
        let py = env_dir.join("bin").join("python");
        std::fs::write(&py, "#!/bin/sh\necho 'Python 3.11.0'\n").unwrap();
        let mut perms = std::fs::metadata(&py).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&py, perms).unwrap();
    }
    let py_a = env_a.join("bin").join("python");
    let py_b = env_b.join("bin").join("python");

    let file = root.join("app.py");
    std::fs::write(&file, "x = 1\n").unwrap();
    let script = root.join("fake_py_lsp.py");
    let env_log = root.join("venv.log");
    std::fs::write(
        &script,
        recorder_script("import os, sys\nopen(sys.argv[2], 'a').write(os.environ.get('VIRTUAL_ENV', '') + '\\n')\n"),
    )
    .unwrap();
    let methods_log = root.join("methods.log");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-py-env",
            command: python.display().to_string(),
            args: vec![
                script.display().to_string(),
                methods_log.display().to_string(),
                env_log.display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );

    crate::python_env::set_workspace_explicit(&root, Some(py_a));
    let restarted = Arc::new(AtomicBool::new(false));
    let mut state = test_worker(&root, registry);
    state.restarts = ServerRestarts::reporting_to(restarted.clone());

    let read_lines = |n: usize| -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let lines: Vec<String> = std::fs::read_to_string(&env_log)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            if lines.len() >= n || Instant::now() >= deadline {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(file.clone(), String::from("x = 1\n")));
    let first = read_lines(1);
    assert_eq!(first, vec![env_a.display().to_string()]);

    // Switch the workspace interpreter to env_b and restart Python servers.
    crate::python_env::set_workspace_explicit(&root, Some(py_b));
    handle.block_on(state.restart_servers_for_language(Language::PYTHON));
    let both = read_lines(2);
    assert_eq!(
        both,
        vec![env_a.display().to_string(), env_b.display().to_string()],
        "restarted Python server must inherit the newly selected VIRTUAL_ENV"
    );
    assert!(
        restarted.load(Ordering::Relaxed),
        "restart signals the app to re-open Python documents"
    );

    crate::python_env::clear_workspace(&root);
}

/// #1621: "Restart for This File" does nothing for an unserved file, stops the
/// file's server and starts a new one (even one croft had given up on), and
/// leaves the servers of other languages running.
#[cfg(unix)]
#[test]
fn restarting_a_file_s_servers_leaves_other_languages_running() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let py = root.join("demo.py");
    let go = root.join("main.go");
    std::fs::write(&py, "x = 1\n").unwrap();
    std::fs::write(&go, "package main\n").unwrap();
    let (mut state, restarted) = two_language_worker(&root, &python);
    let (diag_tx, diag_rx) = std_mpsc::channel();
    state.diagnostics_tx = diag_tx;
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    handle.block_on(state.open_doc(go.clone(), String::from("package main\n")));
    let first_py = logged_pids(&root, "python", 1);
    let first_go = logged_pids(&root, "go", 1);
    assert_eq!((first_py.len(), first_go.len()), (1, 1));

    // Negative (#1621): a file no server serves restarts nothing.
    handle.block_on(state.restart_servers_for(&root.join("notes.txt")));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(logged_pids(&root, "python", 1), first_py);
    assert_eq!(logged_pids(&root, "go", 1), first_go);
    assert!(!restarted.load(Ordering::Relaxed));
    assert!(state.docs.contains_key(&py));

    // A key croft gave up on after a crash loop still restarts on request.
    let py_key: ClientKey = (Language::PYTHON, root.clone());
    state.restarts.gave_up.insert(py_key.clone());

    handle.block_on(state.restart_servers_for(&py));
    let py_pids = logged_pids(&root, "python", 2);
    assert_eq!(py_pids.len(), 2, "a new python server started");
    assert!(process_exits(py_pids[0]), "the old python server exited");
    assert!(
        restarted.load(Ordering::Relaxed),
        "the app re-opens its tabs"
    );
    assert!(!state.docs.contains_key(&py), "the new server never saw it");
    let withdrawn: Vec<DiagnosticsUpdate> = diag_rx.try_iter().collect();
    assert!(
        withdrawn
            .iter()
            .any(|u| u.path == py && u.server == "fake-python" && u.diagnostics.is_empty()),
        "the old server's diagnostics are withdrawn: {withdrawn:?}"
    );
    assert!(
        !withdrawn.iter().any(|u| u.path == go),
        "go keeps its diagnostics"
    );
    assert!(
        state.clients[&py_key]
            .iter()
            .all(|m| m.client.try_lock().is_ok_and(|c| !c.has_exited()))
    );
    assert!(!state.restarts.gave_up.contains(&py_key));

    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        logged_pids(&root, "go", 1),
        first_go,
        "go was not restarted"
    );
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_eq!(unsafe { libc::kill(first_go[0], 0) }, 0, "go still runs");
    assert!(state.docs.contains_key(&go), "go keeps its document");
}

/// #1621: a file whose document is not open restarts only the servers
/// of its own project root, not every root of its language.
#[cfg(unix)]
#[test]
fn restarting_for_an_unopened_file_restarts_only_its_root() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let (a, b) = (root.join("a"), root.join("b"));
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "").unwrap();
    }
    let (in_a, in_b) = (a.join("x.py"), b.join("y.py"));
    let (mut state, _restarted) = two_language_worker(&root, &python);
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(in_a.clone(), String::from("x = 1\n")));
    let first_a = logged_pids(&root, "python", 1);
    handle.block_on(state.open_doc(in_b.clone(), String::from("y = 1\n")));
    let both = logged_pids(&root, "python", 2);
    assert_eq!((first_a.len(), both.len()), (1, 2));
    let first_b = both[1];
    // As when its open failed: the worker holds no document for it.
    state.docs.remove(&in_a);

    handle.block_on(state.restart_servers_for(&in_a));
    let pids = logged_pids(&root, "python", 3);
    assert_eq!(pids.len(), 3, "root a's server started again");
    assert!(process_exits(first_a[0]), "root a's old server exited");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(logged_pids(&root, "python", 3).len(), 3);
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_eq!(unsafe { libc::kill(first_b, 0) }, 0, "root b still runs");
    assert!(state.docs.contains_key(&in_b), "root b keeps its document");
}

/// #1842: an extension added, removed or toggled mid-session hands the
/// worker a new registry. The servers of a language it changes stop, and
/// that language's next open starts what is registered now; a language
/// it leaves alone keeps its servers running. Each time the app is told
/// to re-open its tabs, since one the old registry served nothing for
/// was never opened here.
#[cfg(unix)]
#[test]
fn a_new_registry_restarts_only_the_languages_it_changes() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let py = root.join("demo.py");
    let go = root.join("main.go");
    std::fs::write(&py, "x = 1\n").unwrap();
    std::fs::write(&go, "package main\n").unwrap();
    let (mut state, restarted) = two_language_worker(&root, &python);
    let (diag_tx, diag_rx) = std_mpsc::channel();
    state.diagnostics_tx = diag_tx;
    let python_server = state.registry.for_language(Language::PYTHON)[0].clone();
    let go_server = state.registry.for_language(Language::GO)[0].clone();
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    handle.block_on(state.open_doc(go.clone(), String::from("package main\n")));
    let first_py = logged_pids(&root, "python", 1);
    let first_go = logged_pids(&root, "go", 1);
    assert_eq!((first_py.len(), first_go.len()), (1, 1));

    // Python's extension turned off: only go's server is registered.
    let mut go_only = ServerRegistry::new();
    go_only.register(Language::GO, go_server.clone());
    handle.block_on(state.replace_registry(go_only));
    assert!(process_exits(first_py[0]), "python's server stopped");
    assert!(
        restarted.swap(false, Ordering::Relaxed),
        "tabs go out again"
    );
    assert!(!state.docs.contains_key(&py));
    let withdrawn: Vec<DiagnosticsUpdate> = diag_rx.try_iter().collect();
    assert!(
        withdrawn
            .iter()
            .any(|u| u.path == py && u.server == "fake-python" && u.diagnostics.is_empty()),
        "its diagnostics are withdrawn: {withdrawn:?}"
    );
    assert!(!withdrawn.iter().any(|u| u.path == go), "go keeps its own");
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(logged_pids(&root, "python", 1), first_py, "none starts");
    assert!(!state.docs.contains_key(&py));

    // Turned back on: the next open starts it.
    let mut both = ServerRegistry::new();
    both.register(Language::PYTHON, python_server);
    both.register(Language::GO, go_server);
    handle.block_on(state.replace_registry(both));
    assert!(restarted.load(Ordering::Relaxed), "tabs go out again");
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    assert_eq!(logged_pids(&root, "python", 2).len(), 2, "python starts");
    assert!(state.docs.contains_key(&py));

    assert_eq!(logged_pids(&root, "go", 1), first_go, "go never restarted");
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_eq!(unsafe { libc::kill(first_go[0], 0) }, 0, "go still runs");
    assert!(state.docs.contains_key(&go), "go keeps its document");
    handle.block_on(state.shutdown_all());
}

/// #1842: an added extension that maps an open file to a language of its
/// own takes the file off its old language's servers, though their set
/// did not change, so the app's re-open reaches the new language as an
/// open rather than as a change to the old one.
#[cfg(unix)]
#[test]
fn a_file_an_added_extension_claims_leaves_its_old_servers() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let py = root.join("demo.py");
    std::fs::write(&py, "x = 1\n").unwrap();
    let (mut state, _restarted) = two_language_worker(&root, &python);
    let same = |state: &WorkerState| {
        let mut r = ServerRegistry::new();
        for lang in [Language::PYTHON, Language::GO] {
            r.register(lang, state.registry.for_language(lang)[0].clone());
        }
        r
    };
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    let first = logged_pids(&root, "python", 1);
    assert_eq!(first.len(), 1);

    // Choosing the same language explicitly pins this file, even if a
    // later extension claims the suffix. A shebang stays auto-detected.
    let pinned = root.join("manual.py");
    let script = root.join("run");
    handle.block_on(state.open_doc_with_language(
        pinned.clone(),
        String::from("x = 2\n"),
        Some(Language::PYTHON),
    ));
    handle.block_on(state.open_doc(script.clone(), String::from("#!/usr/bin/env python3\n")));

    // The worker runs on this thread here, so it reads this table.
    crate::ext_manifest::languages::reload_with_user_sources(&[
        "id = \"snake\"\nname = \"Snake\"\napi_version = 1\n\n[[languages]]\nid = \"snake\"\nextensions = [\"py\"]\n",
    ]);
    let registry = same(&state);
    handle.block_on(state.replace_registry(registry));
    assert!(!state.docs.contains_key(&py), "off python's servers");
    assert_eq!(state.docs[&pinned].language, Language::PYTHON);
    assert_eq!(state.docs[&script].language, Language::PYTHON);
    let log = root.join("python.log");
    crate::test_budget::await_spawned(Duration::from_secs(5), "the didClose", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("textDocument/didClose"))
    });
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_eq!(unsafe { libc::kill(first[0], 0) }, 0, "python still runs");
    handle.block_on(state.open_doc(py.clone(), String::from("x = 1\n")));
    assert!(!state.docs.contains_key(&py), "snake has no server");
    handle.block_on(state.shutdown_all());
}

/// #694: a language server the kernel kills (croft makes them its first
/// OOM victims) comes back on the next command, its documents are
/// forgotten, and the app is told to re-open its tabs.
#[cfg(unix)]
#[test]
fn a_killed_language_server_is_restarted() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1\n").expect("write demo");
    let script = root.join("fake_lsp.py");
    let pids = root.join("pids.log");
    std::fs::write(
        &script,
        recorder_script("import os, sys\nopen(sys.argv[2], 'a').write(str(os.getpid()) + '\\n')\n"),
    )
    .expect("write fake server");
    let log = root.join("methods.log");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-recorder",
            command: python.display().to_string(),
            args: vec![
                script.display().to_string(),
                log.display().to_string(),
                pids.display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let restarted = Arc::new(AtomicBool::new(false));
    let mut state = test_worker(&root, registry);
    state.restarts = ServerRestarts::reporting_to(restarted.clone());
    let key: ClientKey = (Language::PYTHON, root.clone());
    let started = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let seen: Vec<i32> = std::fs::read_to_string(&pids)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .collect();
            if seen.len() >= n || Instant::now() >= deadline {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(file.clone(), String::from("x = 1\n")));
    let first = started(1);
    assert_eq!(first.len(), 1, "the server must have started once");
    assert!(state.docs.contains_key(&file));

    // What the OOM killer does.
    // SAFETY: plain kill(2) on a pid this test's server wrote.
    unsafe {
        libc::kill(first[0], libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !state.clients[&key]
        .iter()
        .all(|m| m.client.try_lock().is_ok_and(|c| c.has_exited()))
    {
        assert!(
            Instant::now() < deadline,
            "the client never noticed the kill"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    handle.block_on(state.restart_dead_servers());
    let both = started(2);
    assert_eq!(both.len(), 2, "a new server must have been started");
    assert_ne!(both[0], both[1]);
    assert!(
        restarted.load(Ordering::Relaxed),
        "the app must be told to re-open its tabs"
    );
    assert!(
        !state.docs.contains_key(&file),
        "the new server never saw the old documents"
    );
    assert!(
        state.clients[&key]
            .iter()
            .all(|m| m.client.try_lock().is_ok_and(|c| !c.has_exited())),
        "the restarted client must be alive"
    );
    // A live server is left alone: no third start.
    restarted.store(false, Ordering::Relaxed);
    handle.block_on(state.restart_dead_servers());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(started(2).len(), 2);
    assert!(!restarted.load(Ordering::Relaxed));

    // The app re-sends every tab after a restart. The first open reaches
    // the new server as didOpen; a repeat is a change, not a second open.
    handle.block_on(state.open_doc(file.clone(), String::from("x = 1\n")));
    handle.block_on(state.open_doc(file.clone(), String::from("x = 2\n")));
    let deadline = Instant::now() + Duration::from_secs(10);
    let methods = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("textDocument/didChange") || Instant::now() >= deadline {
            break text;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // Both servers share the log; count only what the new one received.
    let new_server = methods.rsplit("initialize\n").next().unwrap_or_default();
    assert_eq!(
        new_server.matches("textDocument/didOpen").count(),
        1,
        "a document is opened once per server: {methods:?}"
    );
    assert!(new_server.contains("textDocument/didChange"), "{methods:?}");
    handle.block_on(state.shutdown_all());

    // A key that used up its restarts is not re-probed through an empty
    // client list either.
    state.restarts.gave_up.insert(key.clone());
    state.clients.insert(key.clone(), Vec::new());
    handle.block_on(state.ensure_clients(key.0, &key.1));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(started(2).len(), 2, "a given-up server must stay down");

    // An empty list that comes back (a restart whose spawn failed, then a
    // later re-probe that works) must tell the app too: it already sent
    // its tabs into the empty list, so the new server never saw them.
    state.restarts.gave_up.remove(&key);
    restarted.store(false, Ordering::Relaxed);
    handle.block_on(state.ensure_clients(key.0, &key.1));
    assert_eq!(started(3).len(), 3, "the empty list must be re-probed");
    assert!(
        restarted.load(Ordering::Relaxed),
        "a recovered empty list must make the app re-open its tabs"
    );
    handle.block_on(state.shutdown_all());

    // A restart that loses a server which ran before it is tried again as
    // a set, not left short a server until croft restarts. The flaky
    // server runs until its flag file exists, then fails at launch.
    let flag = root.join("flaky.off");
    let flaky = root.join("flaky_lsp.py");
    std::fs::write(
        &flaky,
        format!(
            "import os, sys\nif os.path.exists({:?}): sys.exit(1)\n{}",
            flag.display().to_string(),
            std::fs::read_to_string(&script).expect("read fake server")
        ),
    )
    .expect("write flaky server");
    state.registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-flaky",
            command: python.display().to_string(),
            args: vec![
                flaky.display().to_string(),
                log.display().to_string(),
                pids.display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let kill_one = |state: &WorkerState, pid: i32| {
        // SAFETY: plain kill(2) on a pid this test's server wrote.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !state.clients[&key]
            .iter()
            .any(|m| m.client.try_lock().is_ok_and(|c| c.has_exited()))
        {
            assert!(
                Instant::now() < deadline,
                "the client never noticed the kill"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    // A server that never came up is not one a restart lost: the others
    // are restarted once for their own crash, and then left alone.
    std::fs::write(&flag, "").expect("write flag");
    state.restarts.attempts.clear();
    state.clients.remove(&key);
    handle.block_on(state.ensure_clients(key.0, &key.1));
    let pid = *started(4).last().expect("recorder pid");
    assert_eq!(state.clients[&key].len(), 1, "only the recorder came up");
    kill_one(&state, pid);
    handle.block_on(state.restart_dead_servers());
    assert_eq!(started(5).len(), 5);
    assert!(
        !state.restarts.incomplete.contains_key(&key),
        "a server that never ran must not make the set incomplete"
    );
    handle.block_on(state.restart_dead_servers());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(started(0).len(), 5, "a live set is not restarted again");
    handle.block_on(state.shutdown_all());

    // Both run; one crashes and the flaky one does not come back.
    std::fs::remove_file(&flag).expect("remove flag");
    state.restarts.attempts.clear();
    state.clients.remove(&key);
    handle.block_on(state.ensure_clients(key.0, &key.1));
    let pid = *started(7).last().expect("server pid");
    assert_eq!(state.clients[&key].len(), 2, "both servers came up");
    assert!(!state.restarts.incomplete.contains_key(&key));
    std::fs::write(&flag, "").expect("write flag");
    kill_one(&state, pid);
    restarted.store(false, Ordering::Relaxed);
    handle.block_on(state.restart_dead_servers());
    assert_eq!(started(8).len(), 8);
    assert_eq!(state.clients[&key].len(), 1, "only the recorder came back");
    assert!(restarted.load(Ordering::Relaxed));
    assert!(state.restarts.incomplete.contains_key(&key));
    handle.block_on(state.restart_dead_servers());
    assert_eq!(started(9).len(), 9, "a short set must be restarted");
    assert!(
        state.restarts.incomplete.contains_key(&key),
        "a restart that comes back short again must stay marked"
    );

    // A restart that brought nothing back leaves an empty list, which
    // every request re-probes. Those re-probes spend the restart budget,
    // so the servers stop being launched once it is gone.
    state.restarts.incomplete.remove(&key);
    let (tx, status_rx) = std_mpsc::channel();
    state.progress_tx = tx;
    let before = started(0).len();
    for _ in 0..MAX_RESTARTS + 2 {
        state.clients.insert(key.clone(), Vec::new());
        handle.block_on(state.ensure_clients(key.0, &key.1));
    }
    let launched = started(0).len() - before;
    assert!(
        launched < MAX_RESTARTS + 2,
        "re-probes past the budget must not launch servers ({launched})"
    );
    assert!(state.restarts.gave_up.contains(&key));
    // Giving up reaches the status bar as an error, not only OUTPUT.
    let told: Vec<ServerUpdate> = status_rx.try_iter().collect();
    assert_eq!(told.len(), 1, "told once, then left alone: {told:?}");
    match &told[0].event {
        ServerEvent::Message { level, text } => {
            assert_eq!(*level, lsp_types::MessageType::ERROR);
            assert!(text.contains("leaving them off"), "{text}");
        }
        other => panic!("expected a message, got {other:?}"),
    }
    handle.block_on(state.shutdown_all());
}

// ---------------------------------------------------------------------------
// Real Python LSP integration tests (skipped when servers are absent on PATH)
// ---------------------------------------------------------------------------

#[test]
fn manager_open_change_close_pipe_via_ruff() {
    if !is_on_path("ruff") {
        eprintln!("SKIPPED: ruff not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("demo.py");
    std::fs::write(&file, "x = 1\n").expect("write demo");

    let manager = LspManager::new(root).expect("manager");
    manager.open_doc(file.clone(), String::from("x = 1\n"));
    std::thread::sleep(Duration::from_millis(800));
    manager.change_doc(file.clone(), String::from("x = 2\n"));
    std::thread::sleep(Duration::from_millis(800));
    manager.close_doc(file.clone());
    std::thread::sleep(Duration::from_millis(400));
    drop(manager);
}

/// End-to-end completion, hover, go-to-definition, and semantic tokens (full
/// and viewport range when `ty` is present) against a real Python LSP on PATH.
#[test]
fn manager_requests_against_python_lsp() {
    if !any_python_completion_server_on_path() {
        eprintln!("SKIPPED: no basedpyright/pyright/ty on PATH");
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");

    let demo = root.join("demo.py");
    let demo_text = String::from("def greet(value):\n    return value\n\ngreet('x')\n");
    std::fs::write(&demo, &demo_text).expect("write demo");

    let comp = root.join("comp.py");
    let comp_text = String::from("def f(input, num):\n    input_split = input.split()\n    inp\n");
    std::fs::write(&comp, &comp_text).expect("write comp");

    let mut manager = LspManager::new(root).expect("manager");
    manager.open_doc(demo.clone(), demo_text.clone());
    manager.open_doc(comp.clone(), comp_text);
    std::thread::sleep(Duration::from_millis(2500));

    // Completion
    let comp_id = manager.request_completion(comp.clone(), 2, 7, CompletionTrigger::Invoked);
    let comp_res = drain_blocking(|| manager.drain_completion(), Duration::from_secs(30))
        .expect("completion arrived");
    assert_eq!(comp_res.request_id, comp_id);
    assert_eq!(comp_res.path, comp);
    let labels: Vec<&str> = comp_res.items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.iter().any(|l| l.starts_with("input")),
        "expected at least one item starting with `input`, got: {labels:?}"
    );

    // Hover
    let hover_id = manager.request_hover(demo.clone(), 3, 0);
    let hover_res =
        drain_blocking(|| manager.drain_hover(), Duration::from_secs(30)).expect("hover arrived");
    assert_eq!(hover_res.request_id, hover_id);
    let hover = hover_res.text.expect("hover text for the greet call");
    assert!(
        hover.value.contains("greet"),
        "hover over the greet call should name the function, got: {hover:?}"
    );

    // Go to definition
    let def_id = manager.request_definition(demo.clone(), 3, 0);
    let def_res = drain_blocking(|| manager.drain_definition(), Duration::from_secs(30))
        .expect("definition arrived");
    assert_eq!(def_res.request_id, def_id);
    let (target_path, target_line, _col) = def_res.target.expect("definition target found");
    assert_eq!(target_path, demo, "greet is defined in the same file");
    assert_eq!(target_line, 0, "greet is defined on line 0");

    // Full semantic tokens (parameter color on `value` reference in body)
    manager.request_semantic_tokens(demo.clone(), 0);
    let update = drain_blocking(|| manager.drain_semantic_tokens(), Duration::from_secs(30))
        .expect("semantic tokens arrived");
    assert_eq!(update.path, demo);
    assert!(
        update.legend.iter().any(|t| t == "parameter"),
        "the server legend should include the `parameter` token type, got: {:?}",
        update.legend
    );
    assert!(!update.data.is_empty(), "expected a non-empty token batch");
    let line_starts = crate::highlight::compute_line_starts(demo_text.as_bytes());
    let spans = crate::highlight::decode_semantic_tokens(
        &update.data,
        &update.legend,
        demo_text.as_bytes(),
        &line_starts,
    );
    let body = "    return value";
    let col = body.find("value").expect("value in body");
    let hit = spans[1]
        .iter()
        .find(|s| s.range().contains(&col))
        .expect("a semantic span should cover the body `value`");
    assert_eq!(
        hit.style.fg,
        Some(ratatui::style::Color::Rgb(0xd0, 0x87, 0x70)),
        "the parameter referenced in the body must carry the parameter color"
    );

    // Viewport-range semantic tokens when range-capable `ty` is on PATH.
    if is_on_path("ty") {
        manager.request_semantic_tokens_range(demo.clone(), 0, rows_end(&demo_text, 2), 0);
        let range = drain_blocking(|| manager.drain_semantic_tokens(), Duration::from_secs(30))
            .expect("range semantic tokens arrived");
        assert_eq!(range.path, demo);
        assert!(
            !range.is_full,
            "a range reply must be flagged is_full=false so it cannot clobber the full batch"
        );
        assert!(
            !range.data.is_empty(),
            "the viewport range must carry tokens for the visible function"
        );
    }
}

/// #1119: when a second server for a language (e.g. `ty` alongside `ruff`)
/// finishes installing mid-session while the first server is already running,
/// `probe_installed_servers` spawns only the missing server in registry order,
/// sends `didOpen` for open documents only to the new server (leaving the
/// already-running server untouched), and merges its capabilities, while
/// ordinary `ensure_clients` keeps skipping non-empty lists.
#[cfg(unix)]
#[test]
fn late_installed_sibling_server_spawns_alongside_running_server_and_receives_open_docs() {
    use std::os::unix::fs::PermissionsExt;

    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("sessions.py");
    std::fs::write(&file, "def merge_setting():\n    pass\n").expect("write sessions.py");

    let ruff_script = root.join("fake_ruff.py");
    let ruff_log = root.join("ruff.log");
    std::fs::write(&ruff_script, recorder_script("CAPABILITIES = {}\n")).expect("write fake_ruff");

    let ty_script = root.join("fake_ty.py");
    let ty_log = root.join("ty.log");
    std::fs::write(
        &ty_script,
        recorder_script("CAPABILITIES = {\"referencesProvider\": True}\n"),
    )
    .expect("write fake_ty");

    // `fake-ty` wrapper does not exist yet on first open (simulates pending managed install).
    let ty_bin = root.join("fake-ty-bin");

    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ty",
            command: ty_bin.display().to_string(),
            args: vec![],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ruff",
            command: python.display().to_string(),
            args: vec![
                ruff_script.display().to_string(),
                ruff_log.display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );

    let restarted = Arc::new(AtomicBool::new(false));
    let (diag_tx, _diag_rx) = std_mpsc::channel();
    let (prog_tx, _prog_rx) = std_mpsc::channel();
    let mut state = WorkerState {
        workspace_root: root.clone(),
        eslint: Default::default(),
        settings: Default::default(),
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support: Arc::new(StdMutex::new(LangCapabilitySupport::default())),
        semantic_refresh: Arc::new(AtomicBool::new(false)),
        inlay_refresh: Arc::new(AtomicBool::new(false)),
        diagnostic_refresh: Arc::new(AtomicBool::new(false)),
        workspace_report_tx: std_mpsc::channel().0,
        diagnostics_tx: diag_tx,
        progress_tx: prog_tx,
        restarts: ServerRestarts::reporting_to(restarted),
        in_flight_decorations: HashMap::new(),
    };
    let key: ClientKey = (Language::PYTHON, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    // 1. Opening a Python file starts `fake-ruff` only (`fake-ty` is not installed yet).
    handle.block_on(state.open_doc(
        file.clone(),
        String::from("def merge_setting():\n    pass\n"),
    ));
    fn names<'a>(state: &'a WorkerState, key: &ClientKey) -> Vec<&'a str> {
        state.clients[key].iter().map(|c| c.name.as_str()).collect()
    }
    assert_eq!(names(&state, &key), vec!["fake-ruff"]);
    let ruff_pid = state.clients[&key][0].pid;
    assert_eq!(
        state
            .capability_support
            .lock()
            .unwrap()
            .references
            .get(&Language::PYTHON),
        Some(&false)
    );
    crate::test_budget::await_spawned(Duration::from_secs(5), "ruff didOpen", || {
        std::fs::read_to_string(&ruff_log).is_ok_and(|s| s.contains("textDocument/didOpen"))
    });

    // 2. Now `fake-ty` lands on disk. Ordinary `ensure_clients` must NOT
    //    re-probe a non-empty client list.
    std::fs::write(
        &ty_bin,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}'\n",
            python.display(),
            ty_script.display(),
            ty_log.display()
        ),
    )
    .expect("write ty wrapper");
    std::fs::set_permissions(&ty_bin, std::fs::Permissions::from_mode(0o755))
        .expect("chmod ty wrapper");

    handle.block_on(state.ensure_clients(Language::PYTHON, &root));
    assert_eq!(
        names(&state, &key),
        vec!["fake-ruff"],
        "ordinary ensure_clients must keep skipping non-empty lists"
    );

    // 3. `probe_installed_servers` (triggered by `take_just_installed()`)
    //    spawns `fake-ty` in registry priority order, leaves `fake-ruff`
    //    untouched, opens `sessions.py` on `fake-ty` only, and merges capabilities.
    handle.block_on(state.probe_installed_servers(Language::PYTHON));
    assert_eq!(
        names(&state, &key),
        vec!["fake-ty", "fake-ruff"],
        "late-installed server must spawn and sort into registry priority order"
    );
    assert_eq!(
        state.clients[&key][1].pid, ruff_pid,
        "already-running sibling server must not be restarted"
    );
    crate::test_budget::await_spawned(Duration::from_secs(5), "ty didOpen", || {
        std::fs::read_to_string(&ty_log).is_ok_and(|s| s.contains("textDocument/didOpen"))
    });
    let ruff_contents = std::fs::read_to_string(&ruff_log).unwrap_or_default();
    assert_eq!(
        ruff_contents.matches("textDocument/didOpen").count(),
        1,
        "already-running sibling must not receive a duplicate didOpen: {ruff_contents:?}"
    );
    {
        let support = state.capability_support.lock().unwrap();
        assert_eq!(
            support.references.get(&Language::PYTHON),
            Some(&true),
            "merged capabilities must reflect the newly spawned server"
        );
        assert_eq!(
            support.document_clients.get(&file).map(Vec::as_slice),
            Some(["fake-ty".to_string(), "fake-ruff".to_string()].as_slice())
        );
    }
    assert!(state.semantic_refresh.load(Ordering::Relaxed));
    assert!(state.inlay_refresh.load(Ordering::Relaxed));
    assert!(state.diagnostic_refresh.load(Ordering::Relaxed));

    handle.block_on(state.shutdown_all());
}

/// A worker over `registry` rooted at `root`, for the late-install tests.
#[cfg(unix)]
fn late_install_worker(root: &Path, registry: ServerRegistry) -> WorkerState {
    let (diag_tx, _diag_rx) = std_mpsc::channel();
    let (prog_tx, _prog_rx) = std_mpsc::channel();
    WorkerState {
        workspace_root: root.to_path_buf(),
        eslint: Default::default(),
        settings: Default::default(),
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support: Arc::new(StdMutex::new(LangCapabilitySupport::default())),
        semantic_refresh: Arc::new(AtomicBool::new(false)),
        inlay_refresh: Arc::new(AtomicBool::new(false)),
        diagnostic_refresh: Arc::new(AtomicBool::new(false)),
        workspace_report_tx: std_mpsc::channel().0,
        diagnostics_tx: diag_tx,
        progress_tx: prog_tx,
        restarts: ServerRestarts::reporting_to(Arc::new(AtomicBool::new(false))),
        in_flight_decorations: HashMap::new(),
    }
}

/// Make `bin` an executable that runs `python` on `args`, as a managed
/// install landing on disk mid-session would.
#[cfg(unix)]
fn install_wrapper(bin: &Path, python: &Path, args: &[&Path]) {
    use std::os::unix::fs::PermissionsExt;
    let args: Vec<String> = args.iter().map(|a| format!("'{}'", a.display())).collect();
    std::fs::write(
        bin,
        format!(
            "#!/bin/sh\nexec '{}' {}\n",
            python.display(),
            args.join(" ")
        ),
    )
    .expect("write wrapper");
    std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).expect("chmod wrapper");
}

/// #1119: an install reports the first language its server declares, so a
/// server for both `typescript` and `typescriptreact` that lands while only
/// a `.tsx` file is open (its other server already running there) must
/// still start on the `typescriptreact` root and get that file. Probing the
/// reported language alone left it off until croft restarted.
#[cfg(unix)]
#[test]
fn a_late_installed_server_starts_for_every_language_it_serves() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("app.tsx");
    let text = "export const App = () => <div />;\n";
    std::fs::write(&file, text).expect("write app.tsx");
    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("LOG_LANGUAGE_ID = True\n"))
        .expect("write fake server");
    let running_log = root.join("running.log");
    let sibling_log = root.join("sibling.log");
    let sibling_bin = root.join("fake-sibling-bin");

    // Both servers are declared for both languages, and carry the first
    // one as their own, as `manifest::entries` registers them.
    let mut registry = ServerRegistry::new();
    for lang in [Language::TYPESCRIPT, Language::TSX] {
        registry.register(
            lang,
            ServerConfig {
                name: "fake-running",
                command: python.display().to_string(),
                args: vec![
                    script.display().to_string(),
                    running_log.display().to_string(),
                ],
                language: Language::TYPESCRIPT,
                initialization_options: None,
                provision: None,
            },
        );
        registry.register(
            lang,
            ServerConfig {
                name: "fake-sibling",
                command: sibling_bin.display().to_string(),
                args: vec![],
                language: Language::TYPESCRIPT,
                initialization_options: None,
                provision: None,
            },
        );
    }
    let mut state = late_install_worker(&root, registry);
    let key: ClientKey = (Language::TYPESCRIPT, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    handle.block_on(state.open_doc(file.clone(), text.to_string()));
    let names = |state: &WorkerState| -> Vec<String> {
        state.clients[&key].iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(names(&state), vec!["fake-running"]);

    install_wrapper(&sibling_bin, &python, &[&script, &sibling_log]);
    // What the app sends once the install finishes: the server's first
    // language, not the `.tsx` file's.
    handle.block_on(state.probe_installed_servers(Language::TYPESCRIPT));
    assert_eq!(
        names(&state),
        vec!["fake-running", "fake-sibling"],
        "the server must start on the typescriptreact root too"
    );
    assert_eq!(state.clients.len(), 1, "both languages use the family root");
    crate::test_budget::await_spawned(Duration::from_secs(5), "sibling didOpen", || {
        std::fs::read_to_string(&sibling_log)
            .is_ok_and(|s| s.contains("textDocument/didOpen typescriptreact"))
    });
    let running = std::fs::read_to_string(&running_log).unwrap_or_default();
    assert_eq!(
        running.matches("textDocument/didOpen").count(),
        1,
        "the running server keeps its one didOpen: {running:?}"
    );

    handle.block_on(state.shutdown_all());
}

/// #1119: a server that finished installing but never answers `initialize`
/// must not hold the worker loop, which takes no other command meanwhile:
/// past the deadline it is killed and left off, the running sibling keeps
/// serving the file, and a later install that does answer still gets the
/// open file.
#[cfg(unix)]
#[test]
fn a_late_installed_server_that_never_initializes_is_left_off() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("sessions.py");
    std::fs::write(&file, "x = 1\n").expect("write sessions.py");
    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("")).expect("write fake server");
    // Logs its pid, then reads requests forever without answering any.
    let mute = root.join("mute_lsp.py");
    std::fs::write(
        &mute,
        "import os, sys\nopen(sys.argv[1], 'a').write(str(os.getpid()) + '\\n')\nfor _ in sys.stdin.buffer:\n    pass\n",
    )
    .expect("write mute server");
    let ruff_log = root.join("ruff.log");
    let ty_log = root.join("ty.log");
    let ty_bin = root.join("fake-ty-bin");

    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ty",
            command: ty_bin.display().to_string(),
            args: vec![],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ruff",
            command: python.display().to_string(),
            args: vec![script.display().to_string(), ruff_log.display().to_string()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = late_install_worker(&root, registry);
    let key: ClientKey = (Language::PYTHON, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    handle.block_on(state.open_doc(file.clone(), "x = 1\n".to_string()));
    let ruff_pid = state.clients[&key][0].pid;
    let names = |state: &WorkerState| -> Vec<String> {
        state.clients[&key].iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(names(&state), vec!["fake-ruff"]);

    install_wrapper(&ty_bin, &python, &[&mute, &root.join("ty.pids")]);
    // The outer bound only turns a regression into a failure, not a hang.
    let probe = handle.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(60),
            state.probe_installed_servers_within(Language::PYTHON, Duration::from_millis(500)),
        )
        .await
    });
    assert!(
        probe.is_ok(),
        "the probe must give up on a server that never answers"
    );
    assert_eq!(
        names(&state),
        vec!["fake-ruff"],
        "the silent server is left off"
    );
    assert_eq!(
        state.clients[&key][0].pid, ruff_pid,
        "the running server is kept"
    );
    let mute_pid = logged_pids(&root, "ty", 1);
    assert_eq!(mute_pid.len(), 1, "the silent server was started once");
    assert!(process_exits(mute_pid[0]), "the silent server is stopped");

    // The worker goes on serving the file on the server already running.
    handle.block_on(state.change_doc(file.clone(), "x = 2\n".to_string()));
    crate::test_budget::await_spawned(Duration::from_secs(5), "ruff didChange", || {
        std::fs::read_to_string(&ruff_log).is_ok_and(|s| s.contains("textDocument/didChange"))
    });

    // One that kept stopping is not started by a probe for another (#2276).
    install_wrapper(&ty_bin, &python, &[&script, &ty_log]);
    let gave_up = (key.clone(), String::from("fake-ty"));
    state.restarts.framework_gave_up.insert(gave_up.clone());
    handle.block_on(state.probe_installed_servers(Language::PYTHON));
    assert_eq!(names(&state), vec!["fake-ruff"]);
    state.restarts.framework_gave_up.remove(&gave_up);

    // A server that does answer still starts, and gets the open file.
    handle.block_on(state.probe_installed_servers(Language::PYTHON));
    assert_eq!(names(&state), vec!["fake-ty", "fake-ruff"]);
    crate::test_budget::await_spawned(Duration::from_secs(5), "ty didOpen", || {
        std::fs::read_to_string(&ty_log).is_ok_and(|s| s.contains("textDocument/didOpen"))
    });

    handle.block_on(state.shutdown_all());
}

/// #1470: a server that starts for a file and never answers `initialize` is
/// stopped at the deadline and left off, so it neither holds the worker loop
/// nor is started again by the next request. Restarting tries it again.
#[cfg(unix)]
#[test]
fn a_started_server_that_never_initializes_is_left_off_until_restarted() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    // Logs its pid, then reads requests forever without answering any.
    let mute = root.join("mute_lsp.py");
    std::fs::write(
        &mute,
        "import os, sys\nopen(sys.argv[1], 'a').write(str(os.getpid()) + '\\n')\nfor _ in sys.stdin.buffer:\n    pass\n",
    )
    .expect("write mute server");
    let java = Language("java");
    let mut registry = ServerRegistry::new();
    registry.register(
        java,
        ServerConfig {
            name: "mute-java",
            command: python.display().to_string(),
            args: vec![
                mute.display().to_string(),
                root.join("java.pids").display().to_string(),
            ],
            language: java,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = late_install_worker(&root, registry);
    let key: ClientKey = (java, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    // Long enough for the process to start and log its pid.
    let limit = Duration::from_secs(3);
    let (none_started, none_later) = runtime.handle().block_on(async {
        // The outer bound only turns a regression into a failure, not a hang.
        tokio::time::timeout(Duration::from_secs(60), async {
            let first = state.ensure_clients_within(java, &root, limit).await;
            let first = first.is_empty();
            // The ordinary limit is a minute, so this returns in time only
            // when it does not start the server again.
            (first, state.ensure_clients(java, &root).await.is_empty())
        })
        .await
        .expect("a server that never answers must not hold the worker")
    });
    assert!(none_started && none_later);
    let pids = logged_pids(&root, "java", 1);
    assert_eq!(pids.len(), 1, "the silent server was started once");
    assert!(process_exits(pids[0]), "the silent server is stopped");
    assert!(!state.restarts.unanswered.is_empty());

    runtime.handle().block_on(state.retire_key(&key));
    assert!(state.restarts.unanswered.is_empty(), "a restart retries it");
}

/// #1119: an item listed by one server is resolved by that server, even
/// after a sibling that also completes finished installing and sorted
/// ahead of it. Resolving through whichever server completes first sent
/// the listing server's `data` to the new one, which does not know it, and
/// the accepted item lost its auto-import.
#[cfg(unix)]
#[test]
fn a_listed_item_is_resolved_by_its_own_server_after_a_sibling_sorts_ahead() {
    use std::os::unix::fs::PermissionsExt;

    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("sessions.py");
    std::fs::write(&file, "load\n").expect("write sessions.py");
    let completes = "CAPABILITIES = {\"completionProvider\": {\"resolveProvider\": True}}\n";
    let ruff_script = root.join("fake_ruff.py");
    let ruff_log = root.join("ruff.log");
    std::fs::write(&ruff_script, recorder_script(completes)).expect("write fake_ruff");
    let ty_script = root.join("fake_ty.py");
    let ty_log = root.join("ty.log");
    std::fs::write(&ty_script, recorder_script(completes)).expect("write fake_ty");
    // Not on disk until its install "finishes" below.
    let ty_bin = root.join("fake-ty-bin");

    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ty",
            command: ty_bin.display().to_string(),
            args: vec![],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "fake-ruff",
            command: python.display().to_string(),
            args: vec![
                ruff_script.display().to_string(),
                ruff_log.display().to_string(),
            ],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let (diag_tx, _diag_rx) = std_mpsc::channel();
    let (prog_tx, _prog_rx) = std_mpsc::channel();
    let mut state = WorkerState {
        workspace_root: root.clone(),
        eslint: Default::default(),
        settings: Default::default(),
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support: Arc::new(StdMutex::new(LangCapabilitySupport::default())),
        semantic_refresh: Arc::new(AtomicBool::new(false)),
        inlay_refresh: Arc::new(AtomicBool::new(false)),
        diagnostic_refresh: Arc::new(AtomicBool::new(false)),
        workspace_report_tx: std_mpsc::channel().0,
        diagnostics_tx: diag_tx,
        progress_tx: prog_tx,
        restarts: ServerRestarts::reporting_to(Arc::new(AtomicBool::new(false))),
        in_flight_decorations: HashMap::new(),
    };
    let key: ClientKey = (Language::PYTHON, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(file.clone(), String::from("load\n")));
    assert_eq!(state.clients[&key].len(), 1, "only fake-ruff is installed");

    // fake-ruff lists an item it resolves lazily; the popup holds it.
    let listed = listed_item(
        serde_json::from_value(serde_json::json!({ "label": "load", "data": 7 })).unwrap(),
        "fake-ruff",
        true,
    )
    .resolve
    .expect("kept for resolve");

    // fake-ty finishes installing and sorts ahead of fake-ruff.
    std::fs::write(
        &ty_bin,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}'\n",
            python.display(),
            ty_script.display(),
            ty_log.display()
        ),
    )
    .expect("write ty wrapper");
    std::fs::set_permissions(&ty_bin, std::fs::Permissions::from_mode(0o755))
        .expect("chmod ty wrapper");
    handle.block_on(state.probe_installed_servers(Language::PYTHON));
    let names: Vec<&str> = state.clients[&key]
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["fake-ty", "fake-ruff"]);

    // Accepting the item resolves it with the server that listed it.
    let (tx, rx) = std_mpsc::channel();
    handle.block_on(state.resolve_completion(1, file.clone(), listed, &tx));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the resolve is answered");
    let ruff = std::fs::read_to_string(&ruff_log).unwrap_or_default();
    let ty = std::fs::read_to_string(&ty_log).unwrap_or_default();
    assert!(
        ruff.contains("completionItem/resolve"),
        "fake-ruff listed the item and resolves it: {ruff:?}"
    );
    assert!(
        !ty.contains("completionItem/resolve"),
        "fake-ty never saw the item: {ty:?}"
    );

    handle.block_on(state.shutdown_all());
}

/// #978: `build_client_capabilities()` must declare `snippetSupport: true` so
/// servers that gate `completionProvider` on it (`vscode-json-language-server`,
/// `vscode-css-language-server`, `vscode-html-language-server`) register
/// completions on handshake.
#[test]
fn client_capabilities_advertise_snippet_support_for_completion_servers() {
    let caps = build_client_capabilities();
    let snippet_support = caps
        .text_document
        .as_ref()
        .and_then(|td| td.completion.as_ref())
        .and_then(|c| c.completion_item.as_ref())
        .and_then(|ci| ci.snippet_support);
    assert_eq!(
        snippet_support,
        Some(true),
        "textDocument.completion.completionItem.snippetSupport must be true"
    );

    let Some(python) = python_for_stub_server() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let script = root.join("snippet_gated_server.py");
    std::fs::write(
        &script,
        r#"import json, sys

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode("utf-8").split(":", 1)
        headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n).decode("utf-8"))

def write_msg(obj):
    body = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "initialize":
        ci = (
            msg.get("params", {})
            .get("capabilities", {})
            .get("textDocument", {})
            .get("completion", {})
            .get("completionItem", {})
        )
        caps = {}
        if ci.get("snippetSupport") is True:
            caps["completionProvider"] = {"triggerCharacters": ['"', ":"]}
        write_msg({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": caps}})
    elif method == "shutdown":
        write_msg({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif method == "exit":
        break
"#,
    )
    .expect("write stub server");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let config = ServerConfig {
            name: "snippet-gated-json",
            command: python.to_string_lossy().into_owned(),
            args: vec![script.to_string_lossy().into_owned()],
            language: Language::JSON,
            initialization_options: None,
            provision: None,
        };
        let (diag_tx, _diag_rx) = std_mpsc::channel();
        let (prog_tx, _prog_rx) = std_mpsc::channel();
        let client = LspClient::spawn(
            &config,
            &root,
            build_client_capabilities(),
            None,
            None,
            &[],
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            diag_tx,
            prog_tx,
        )
        .await
        .expect("stub server handshakes");
        assert!(
            client.capabilities().completion_provider.is_some(),
            "server gated on snippetSupport must advertise completionProvider"
        );
        assert_eq!(completion_triggers_of(client.capabilities()), "\":");
    });
}

/// `semantic_tokens_delta_supported` and `apply_semantic_token_edits` detect
/// server delta support, splice unsorted inserts/deletes/replacements relative
/// to the original token stream, and fail safely on invalid ranges.
#[test]
fn semantic_tokens_delta_support_and_edit_splicing() {
    use lsp_types::{SemanticToken, SemanticTokensEdit};

    let make_caps = |full: Option<SemanticTokensFullOptions>| ServerCapabilities {
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: vec![SemanticTokenType::VARIABLE],
                    token_modifiers: vec![],
                },
                range: None,
                full,
                work_done_progress_options: Default::default(),
            },
        )),
        ..Default::default()
    };

    assert!(semantic_tokens_delta_supported(&make_caps(Some(
        SemanticTokensFullOptions::Delta { delta: Some(true) }
    ))));
    assert!(!semantic_tokens_delta_supported(&make_caps(Some(
        SemanticTokensFullOptions::Delta { delta: Some(false) }
    ))));
    assert!(!semantic_tokens_delta_supported(&make_caps(Some(
        SemanticTokensFullOptions::Bool(true)
    ))));
    assert!(!semantic_tokens_delta_supported(
        &ServerCapabilities::default()
    ));

    // Original flat stream: 3 tokens (15 u32 values).
    let prev: Vec<u32> = vec![
        0, 0, 3, 1, 0, // token 0 [0..5]
        1, 2, 4, 2, 0, // token 1 [5..10]
        2, 0, 5, 3, 0, // token 2 [10..15]
    ];
    assert_eq!(apply_semantic_token_edits(&prev, &[]), Some(prev.clone()));

    let tok_a = SemanticToken {
        delta_line: 0,
        delta_start: 4,
        length: 6,
        token_type: 9,
        token_modifiers_bitset: 1,
    };
    let tok_b = SemanticToken {
        delta_line: 1,
        delta_start: 0,
        length: 2,
        token_type: 7,
        token_modifiers_bitset: 0,
    };
    // Unsorted edits: replace token 2 [10..15] with tok_b AND insert tok_a at 5.
    let spliced = apply_semantic_token_edits(
        &prev,
        &[
            SemanticTokensEdit {
                start: 10,
                delete_count: 5,
                data: Some(vec![tok_b]),
            },
            SemanticTokensEdit {
                start: 5,
                delete_count: 0,
                data: Some(vec![tok_a]),
            },
        ],
    )
    .expect("valid unsorted edits splice cleanly");
    assert_eq!(
        spliced,
        vec![
            0, 0, 3, 1, 0, // token 0
            0, 4, 6, 9, 1, // inserted tok_a
            1, 2, 4, 2, 0, // original token 1
            1, 0, 2, 7, 0, // replaced token 2 -> tok_b
        ]
    );

    // Pure delete of token 1.
    let deleted = apply_semantic_token_edits(
        &prev,
        &[SemanticTokensEdit {
            start: 5,
            delete_count: 5,
            data: None,
        }],
    )
    .expect("pure delete");
    assert_eq!(deleted, vec![0, 0, 3, 1, 0, 2, 0, 5, 3, 0]);

    // Out-of-bounds and overlapping edits return None so the caller falls back.
    assert_eq!(
        apply_semantic_token_edits(
            &prev,
            &[SemanticTokensEdit {
                start: 12,
                delete_count: 5,
                data: None,
            }]
        ),
        None
    );
    assert_eq!(
        apply_semantic_token_edits(
            &prev,
            &[
                SemanticTokensEdit {
                    start: 0,
                    delete_count: 6,
                    data: None,
                },
                SemanticTokensEdit {
                    start: 5,
                    delete_count: 5,
                    data: None,
                },
            ]
        ),
        None
    );
}

/// #1281: exercise a real project-local ESLint without ever installing a
/// tool as a test side effect. Set CROFT_TEST_ESLINT_NODE_MODULES to a
/// node_modules folder with ESLint 9+ and put its language server on PATH.
#[cfg(unix)]
#[test]
fn eslint_checks_the_current_document_only_after_the_project_is_allowed() {
    let Some(modules) = std::env::var_os("CROFT_TEST_ESLINT_NODE_MODULES") else {
        eprintln!("SKIPPED: no ESLint fixture");
        return;
    };
    let server = "vscode-eslint-language-server";
    let command = crate::proc::find::on_path(server).expect("ESLint server on PATH");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::os::unix::fs::symlink(
        std::fs::canonicalize(modules).unwrap(),
        root.join("node_modules"),
    )
    .unwrap();
    std::fs::write(root.join("package.json"), r#"{"type":"module"}"#).unwrap();
    std::fs::write(root.join("eslint.config.js"),r#"
import {writeFileSync} from 'node:fs';
writeFileSync(new URL('./executed',import.meta.url),'yes');
export default [{rules:{eqeqeq:'error','no-debugger':'error','no-unused-vars':'error',semi:'error'}}];
"#).unwrap();
    let path = root.join("a.js");
    std::fs::write(&path, "// clean disk\n").unwrap();
    // Keep this fixture independent of vtsls and its installation status.
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::JAVASCRIPT,
        ServerConfig {
            name: server,
            command: command.display().to_string(),
            args: vec!["--stdio".into()],
            language: Language::JAVASCRIPT,
            initialization_options: None,
            provision: None,
        },
    );
    let mut manager = LspManager::new(root.clone()).unwrap();
    manager
        .cmd_tx
        .send(Cmd::ReplaceRegistry { registry })
        .unwrap();
    let text = "const unused = 42\ndebugger;\nif (1 == 0) {}\n";
    manager.open_doc(path.clone(), text.into());
    let (actions, reply) = drain_blocking(
        || {
            if let ServerEvent::Question { actions, reply, .. } =
                manager.drain_server_update()?.event
            {
                Some((actions, reply))
            } else {
                None
            }
        },
        Duration::from_secs(8),
    )
    .expect("consent prompt");
    assert!(!root.join("executed").exists());
    assert_eq!(actions[0].title, "Keep ESLint off");
    // Replacing the default registry can also set this flag.
    let _ = manager.take_servers_restarted();
    reply.send(Some(actions[1].clone())).unwrap();
    // With no type server, a newly available client marks its previously
    // empty list as restarted. The app then resends all open documents.
    drain_blocking(
        || manager.take_servers_restarted().then_some(()),
        Duration::from_secs(10),
    )
    .expect("refresh");
    manager.open_doc(path.clone(), text.into());
    let update = drain_blocking(
        || {
            manager
                .drain_diagnostics()
                .filter(|u| u.server == server && !u.diagnostics.is_empty())
        },
        Duration::from_secs(15),
    )
    .expect("ESLint report");
    assert_eq!(update.path, path);
    let rules: Vec<&str> = update
        .diagnostics
        .iter()
        .filter_map(|d| d.code.as_ref().map(|c| c.value.as_str()))
        .collect();
    for expected in ["eqeqeq", "no-debugger", "no-unused-vars", "semi"] {
        assert!(rules.contains(&expected), "{rules:?}");
    }
    manager.request_code_action(
        path,
        (0, 0),
        (3, 0),
        update.diagnostics,
        Some("source.fixAll.eslint".into()),
    );
    let actions = drain_blocking(|| manager.drain_code_action(), Duration::from_secs(8))
        .unwrap()
        .items
        .unwrap();
    assert!(
        actions
            .iter()
            .any(|a| a.server == server && a.edits.as_ref().is_ok_and(|edits| !edits.is_empty()))
    );
}

#[cfg(unix)]
#[test]
fn eslint_restart_and_reconciliation_drop_ineligible_linter_without_restarting_vtsls() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let eslint_pkg = root.join("node_modules/eslint");
    std::fs::create_dir_all(&eslint_pkg).unwrap();
    std::fs::write(eslint_pkg.join("package.json"), "{}").unwrap();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    let nested_cfg = src.join(".eslintrc.json");
    std::fs::write(&nested_cfg, "{}").unwrap();
    let file = src.join("a.js");
    std::fs::write(&file, "const x = 1;\n").unwrap();

    let script = root.join("fake_lsp.py");
    std::fs::write(&script, recorder_script("CAPABILITIES = {}\n")).unwrap();
    let vtsls_log = root.join("vtsls.log");
    let eslint_log = root.join("eslint.log");

    let mut registry = ServerRegistry::new();
    for (name, log) in [
        ("vtsls", &vtsls_log),
        ("vscode-eslint-language-server", &eslint_log),
    ] {
        for lang in [
            Language::TYPESCRIPT,
            Language::TSX,
            Language::JAVASCRIPT,
            Language::JSX,
        ] {
            registry.register(
                lang,
                ServerConfig {
                    name,
                    command: python.display().to_string(),
                    args: vec![script.display().to_string(), log.display().to_string()],
                    language: Language::TYPESCRIPT,
                    initialization_options: None,
                    provision: None,
                },
            );
        }
    }

    let (cmd_tx, mut cmd_rx) = tokio_mpsc::unbounded_channel();
    let restarted = Arc::new(AtomicBool::new(false));
    let (diag_tx, _diag_rx) = std_mpsc::channel();
    let (workspace_report_tx, _workspace_report_rx) = std_mpsc::channel();
    let (prog_tx, prog_rx) = std_mpsc::channel();
    let mut state = WorkerState {
        workspace_root: root.clone(),
        eslint: eslint::Projects::new(cmd_tx.downgrade()),
        settings: Default::default(),
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support: Arc::new(StdMutex::new(LangCapabilitySupport::default())),
        semantic_refresh: Arc::new(AtomicBool::new(false)),
        inlay_refresh: Arc::new(AtomicBool::new(false)),
        diagnostic_refresh: Arc::new(AtomicBool::new(false)),
        diagnostics_tx: diag_tx,
        workspace_report_tx,
        progress_tx: prog_tx,
        restarts: ServerRestarts::reporting_to(restarted),
        in_flight_decorations: HashMap::new(),
    };
    let key: ClientKey = (Language::TYPESCRIPT, root.clone());
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    // 1. Opening src/a.js finds src/.eslintrc.json and prompts with project + package scope.
    handle.block_on(state.open_doc(file.clone(), "const x = 1;\n".into()));
    let names = |s: &WorkerState| -> Vec<String> {
        s.clients[&key].iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(names(&state), vec!["vtsls"]);
    let (text, actions, reply) = match prog_rx.try_recv().expect("consent prompt").event {
        ServerEvent::Question {
            text,
            actions,
            reply,
        } => (text, actions, reply),
        other => panic!("expected question, got {other:?}"),
    };
    assert!(text.contains("src/.eslintrc.json"), "{text}");
    assert!(text.contains("node_modules/eslint"), "{text}");
    reply.send(Some(actions[1].clone())).unwrap();
    let cmd = handle
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv()).await })
        .expect("AllowEslint command")
        .expect("channel open");
    match cmd {
        Cmd::AllowEslint { project, lang } => handle.block_on(state.enable_eslint(project, lang)),
        _ => panic!("expected AllowEslint"),
    }
    assert_eq!(
        names(&state),
        vec!["vtsls", "vscode-eslint-language-server"]
    );

    // 2. Removing config and calling restart_key keeps vtsls without marking restart incomplete.
    std::fs::remove_file(&nested_cfg).unwrap();
    handle.block_on(state.restart_key(key.clone()));
    assert_eq!(names(&state), vec!["vtsls"]);
    assert!(
        !state.restarts.incomplete.contains_key(&key),
        "intentionally excluded ESLint must not mark vtsls restart incomplete"
    );
    let vtsls_pid = state.clients[&key][0].pid;
    handle.block_on(state.restart_dead_servers());
    assert_eq!(state.clients[&key][0].pid, vtsls_pid);

    // 3. Re-approving on a recreated config and then deleting it retires only ESLint on next open.
    std::fs::write(&nested_cfg, "{}").unwrap();
    handle.block_on(state.open_doc(file.clone(), "const x = 2;\n".into()));
    let (_, actions, reply) = match prog_rx.try_recv().expect("re-consent prompt").event {
        ServerEvent::Question {
            text,
            actions,
            reply,
        } => (text, actions, reply),
        other => panic!("expected question, got {other:?}"),
    };
    reply.send(Some(actions[1].clone())).unwrap();
    let cmd = handle
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv()).await })
        .expect("second AllowEslint")
        .expect("channel open");
    match cmd {
        Cmd::AllowEslint { project, lang } => handle.block_on(state.enable_eslint(project, lang)),
        _ => panic!("expected AllowEslint"),
    }
    assert_eq!(
        names(&state),
        vec!["vtsls", "vscode-eslint-language-server"]
    );
    let vtsls_pid = state.clients[&key][0].pid;
    std::fs::remove_file(&nested_cfg).unwrap();
    handle.block_on(state.open_doc(file, "const x = 3;\n".into()));
    assert_eq!(names(&state), vec!["vtsls"]);
    assert_eq!(
        state.clients[&key][0].pid, vtsls_pid,
        "retiring ineligible ESLint must keep vtsls running"
    );
    handle.block_on(state.shutdown_all());
}

/// #1061: TypeScript, TSX, JavaScript, and JSX belong to the `typescript`
/// server family and share one server instance per project root
/// during both prewarm and document opens/edits, while still sending each
/// file's exact `languageId` (`typescript`, `typescriptreact`, `javascript`,
/// `javascriptreact`) and sharing capabilities + restart/retire semantics.
#[cfg(unix)]
#[test]
fn ts_js_family_shares_one_server_instance_across_prewarm_open_change_and_restart() {
    let Some(python) = python_for_stub_server() else {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    std::fs::write(root.join("tsconfig.json"), "{}\n").unwrap();
    let ts_file = root.join("util.ts");
    let tsx_file = root.join("Widget.tsx");
    let js_file = root.join("app.js");
    let jsx_file = root.join("View.jsx");
    std::fs::write(&ts_file, "export const A = 1;\n").unwrap();
    std::fs::write(&tsx_file, "import { A } from './util';\n").unwrap();
    std::fs::write(&js_file, "export const B = 2;\n").unwrap();
    std::fs::write(&jsx_file, "export const C = <div/>;\n").unwrap();

    let script = root.join("fake_vtsls.py");
    std::fs::write(
        &script,
        recorder_script(
            r#"import os, sys
open(sys.argv[2], "a").write(str(os.getpid()) + "\n")
LOG_LANGUAGE_ID = True
CAPABILITIES = {"completionProvider": {"triggerCharacters": ["."]}, "referencesProvider": True}
"#,
        ),
    )
    .expect("write fake server");
    let log_path = root.join("vtsls.log");
    let pids_path = root.join("vtsls.pids");

    let mut registry = ServerRegistry::new();
    for lang in [
        Language::TYPESCRIPT,
        Language::TSX,
        Language::JAVASCRIPT,
        Language::JSX,
    ] {
        registry.register(
            lang,
            ServerConfig {
                name: "vtsls",
                command: python.display().to_string(),
                args: vec![
                    script.display().to_string(),
                    log_path.display().to_string(),
                    pids_path.display().to_string(),
                ],
                language: Language::TYPESCRIPT,
                initialization_options: None,
                provision: None,
            },
        );
    }
    let mut state = late_install_worker(&root, registry);
    let capability_support = state.capability_support.clone();
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    // 1. Prewarm with tsconfig.json spawns ONE server, not four.
    handle.block_on(state.prewarm_root(root.clone()));
    assert_eq!(
        state.clients.len(),
        1,
        "prewarm must hold one shared client slot for the TS/JS family"
    );
    assert!(
        state
            .clients
            .contains_key(&(Language::TYPESCRIPT, root.clone()))
    );

    // 2. Open .ts, edit it (unsaved), then open .tsx, .js, .jsx: ALL go to the
    //    exact same server process, each with its real languageId.
    handle.block_on(state.open_doc(ts_file.clone(), String::from("export const A = 1;\n")));
    handle.block_on(state.change_doc(
        ts_file.clone(),
        String::from("export const A = 1;\nexport const TAX = 0.2;\n"),
    ));
    handle.block_on(state.open_doc(
        tsx_file.clone(),
        String::from("import { TAX } from './util';\n"),
    ));
    handle.block_on(state.open_doc(js_file.clone(), String::from("export const B = 2;\n")));
    handle.block_on(state.open_doc(jsx_file.clone(), String::from("export const C = <div/>;\n")));

    let pids = logged_pids(&root, "vtsls", 1);
    assert_eq!(
        pids.len(),
        1,
        "opening .ts/.tsx/.js/.jsx must reuse the single shared server process: {pids:?}"
    );
    assert_eq!(state.clients.len(), 1);

    crate::test_budget::await_spawned(
        Duration::from_secs(10),
        "four didOpen and an unsaved change",
        || {
            std::fs::read_to_string(&log_path).is_ok_and(|s| {
                s.matches("textDocument/didOpen ").count() >= 4
                    && s.contains("textDocument/didChange")
            })
        },
    );
    let logged = std::fs::read_to_string(&log_path).unwrap();
    for id in [
        "typescript",
        "typescriptreact",
        "javascript",
        "javascriptreact",
    ] {
        assert_eq!(
            logged
                .matches(&format!("textDocument/didOpen {id}\n"))
                .count(),
            1,
            "{logged}"
        );
    }

    // Capabilities published once under the family key cover sibling lookups.
    {
        let support = capability_support.lock().unwrap();
        assert_eq!(support.references.get(&Language::TYPESCRIPT), Some(&true));
        assert_eq!(
            support
                .completion_triggers
                .get(&(Language::TYPESCRIPT, root.clone()))
                .map(String::as_str),
            Some(".")
        );
    }

    let mut manager = LspManager::new(root.clone()).unwrap();
    manager.capability_support = capability_support;
    for file in [&ts_file, &tsx_file, &js_file, &jsx_file] {
        assert_eq!(manager.completion_triggers(file).as_deref(), Some("."));
    }
    assert_eq!(
        manager.language_supports(Language::TSX, |s| &s.references),
        Some(true)
    );

    // 3. Restarting for Widget.tsx restarts the shared server and drops all
    //    four family docs cleanly.
    handle.block_on(state.restart_servers_for(&tsx_file));
    let pids_after = logged_pids(&root, "vtsls", 2);
    assert_eq!(pids_after.len(), 2, "restart spawns one replacement server");
    assert!(process_exits(pids_after[0]), "old shared server exited");
    assert!(state.docs.is_empty(), "all family docs cleared for reopen");

    // An independent project still gets a separate server.
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("tsconfig.json"), "{}").unwrap();
    handle.block_on(state.prewarm_root(other.clone()));
    assert_eq!(state.clients.len(), 2);
    assert!(state.clients.contains_key(&(Language::TYPESCRIPT, other)));
    assert_eq!(logged_pids(&root, "vtsls", 3).len(), 3);
    handle.block_on(state.shutdown_all());
}

#[test]
fn client_capabilities_declare_apply_edit_and_resource_operations() {
    let caps = build_client_capabilities();
    let ws = caps.workspace.expect("workspace capabilities");
    assert_eq!(ws.apply_edit, Some(true));
    let we = ws.workspace_edit.expect("workspace_edit capabilities");
    assert_eq!(we.document_changes, Some(true));
    let ops = we.resource_operations.expect("resource_operations");
    assert!(ops.contains(&lsp_types::ResourceOperationKind::Create));
    assert!(ops.contains(&lsp_types::ResourceOperationKind::Rename));
    assert!(ops.contains(&lsp_types::ResourceOperationKind::Delete));
}

#[test]
fn parse_workspace_edit_ops_preserves_order_and_prefers_document_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let new_file = tmp.path().join("extracted.ts");
    let new_uri = Url::from_file_path(&new_file).unwrap();
    let edit = WorkspaceEdit {
        changes: Some(std::collections::HashMap::from([(
            new_uri.clone(),
            vec![TextEdit {
                range: lsp_types::Range::new(Position::new(0, 0), Position::new(0, 0)),
                new_text: String::from("should be ignored when document_changes is present"),
            }],
        )])),
        document_changes: Some(DocumentChanges::Operations(vec![
            DocumentChangeOperation::Op(lsp_types::ResourceOp::Create(lsp_types::CreateFile {
                uri: new_uri.clone(),
                options: Some(lsp_types::CreateFileOptions {
                    overwrite: Some(true),
                    ignore_if_exists: None,
                }),
                annotation_id: None,
            })),
            DocumentChangeOperation::Edit(lsp_types::TextDocumentEdit {
                text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
                    uri: new_uri,
                    version: None,
                },
                edits: vec![OneOf::Left(TextEdit {
                    range: lsp_types::Range::new(Position::new(0, 0), Position::new(0, 0)),
                    new_text: String::from("export const x = 1;\n"),
                })],
            }),
        ])),
        change_annotations: None,
    };
    let ops = parse_workspace_edit_ops(&edit).expect("parse ops");
    assert_eq!(ops.len(), 2);
    assert!(matches!(
        &ops[0],
        WorkspaceEditOp::CreateFile { path, overwrite: true, .. } if path == &new_file
    ));
    assert!(matches!(
        &ops[1],
        WorkspaceEditOp::TextEdits { path, edits, .. } if path == &new_file && edits.len() == 1 && edits[0].new_text == "export const x = 1;\n"
    ));
}

#[test]
fn opening_a_pinned_document_preserves_the_editor_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deploy");
    let (tx, mut rx) = tokio_mpsc::unbounded_channel();
    let mut manager = LspManager::new(dir.path().to_path_buf()).unwrap();
    manager.cmd_tx = tx;
    manager.open_doc_with_language(
        path.clone(),
        String::from("#!/bin/sh"),
        Some(Language::PYTHON),
        Some(8),
    );
    assert!(manager.has_pending_doc_sync(&path, 8));
    let Cmd::OpenDoc {
        language,
        edit_seq,
        epoch,
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!("expected OpenDoc");
    };
    assert_eq!(language, Some(Language::PYTHON));
    assert_eq!(edit_seq, Some(8));
    WorkerState::mark_doc_synced(&manager.capability_support, &path, Some(0), edit_seq, epoch);
    assert!(manager.document_version_matches(&path, 0, 8));
    assert!(!manager.document_version_matches(&path, 0, 7));
}

#[test]
fn older_sequence_sync_completion_does_not_clear_newer_untracked_proposal_hold() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lib.rs");
    let (tx, mut rx) = tokio_mpsc::unbounded_channel();
    let mut manager = LspManager::new(dir.path().to_path_buf()).unwrap();
    manager.cmd_tx = tx;
    let capability_support = manager.capability_support.clone();

    // 1. UI queues sequence-aware edit (epoch 1), then queues a sequence-less
    //    approval proposal check (epoch 2) before epoch 1 finishes on the worker.
    manager.change_doc_seq(path.clone(), String::from("real v1\n"), 5);
    manager.change_doc(path.clone(), String::from("proposal\n"));

    let cmd1 = rx.try_recv().expect("epoch 1 queued");
    let (seq1, epoch1) = match cmd1 {
        Cmd::ChangeDoc {
            edit_seq, epoch, ..
        } => (edit_seq, epoch),
        _ => panic!("expected ChangeDoc"),
    };
    assert_eq!(seq1, Some(5));
    let cmd2 = rx.try_recv().expect("epoch 2 queued");
    let (seq2, epoch2) = match cmd2 {
        Cmd::ChangeDoc {
            edit_seq, epoch, ..
        } => (edit_seq, epoch),
        _ => panic!("expected ChangeDoc"),
    };
    assert_eq!(seq2, None);
    assert!(epoch2 > epoch1);

    // 2. Epoch 1 completes on the worker while epoch 2 is still queued/sending.
    //    The hold must remain active so proposal-based edits cannot apply.
    WorkerState::mark_doc_synced(&capability_support, &path, Some(1), seq1, epoch1);
    assert!(
        manager.has_pending_doc_sync(&path, 5),
        "older sequence-aware completion must not clear a newer untracked proposal hold"
    );
    assert!(
        !manager.document_version_matches(&path, 1, 5),
        "document_version_matches must remain false while the proposal hold is active"
    );

    // 3. After the proposal closes, a newer sequence-aware sync (epoch 3)
    //    completes and restores correspondence.
    manager.change_doc_seq(path.clone(), String::from("real v1\n"), 5);
    let cmd3 = rx.try_recv().expect("epoch 3 queued");
    let (seq3, epoch3) = match cmd3 {
        Cmd::ChangeDoc {
            edit_seq, epoch, ..
        } => (edit_seq, epoch),
        _ => panic!("expected ChangeDoc"),
    };
    assert!(epoch3 > epoch2);
    WorkerState::mark_doc_synced(&capability_support, &path, Some(3), seq3, epoch3);
    assert!(!manager.has_pending_doc_sync(&path, 5));
    assert!(manager.document_version_matches(&path, 3, 5));
}

/// #2276: `{node_modules}` in server args (Angular's `--tsProbeLocations` /
/// `--ngProbeLocations`) expands to the project root's `node_modules`, the
/// hoisted workspace root's `node_modules` when distinct, and the server's own
/// install `node_modules`.
#[test]
fn expand_server_args_substitutes_node_modules_for_root_workspace_and_server() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("monorepo");
    let app = ws.join("apps").join("web");
    let managed_bin = tmp
        .path()
        .join("servers")
        .join("angular-language-server")
        .join("node_modules")
        .join(".bin")
        .join("ngserver");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::create_dir_all(managed_bin.parent().unwrap()).unwrap();
    std::fs::write(&managed_bin, "#!/bin/sh\n").unwrap();

    let mut cfg = ServerConfig {
        name: "angular-language-server",
        command: managed_bin.to_string_lossy().into_owned(),
        args: vec![
            "--stdio".into(),
            "--tsProbeLocations".into(),
            "{node_modules}".into(),
            "--ngProbeLocations".into(),
            "{node_modules}".into(),
        ],
        language: Language::HTML,
        initialization_options: None,
        provision: None,
    };
    expand_server_args(&mut cfg, &app, &ws);
    let expected = format!(
        "{},{},{}",
        app.join("node_modules").display(),
        ws.join("node_modules").display(),
        tmp.path()
            .join("servers")
            .join("angular-language-server")
            .join("node_modules")
            .display()
    );
    assert_eq!(
        cfg.args,
        vec![
            "--stdio",
            "--tsProbeLocations",
            expected.as_str(),
            "--ngProbeLocations",
            expected.as_str(),
        ]
    );

    // Servers without `{node_modules}` stay untouched.
    let mut plain = ServerConfig::vtsls();
    expand_server_args(&mut plain, &app, &ws);
    assert_eq!(plain.args, vec!["--stdio"]);
}

/// Parameterised fake LSP server for additive multi-server fan-out tests (#2276).
/// Pass `role` on argv[1]: `primary`, `fallback`, or `additive`.
const FAKE_LSP_ADDITIVE: &str = r#"
import json, os, sys

role = sys.argv[1]

def read_msg():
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
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length))

def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method", "")
    if "id" in msg:
        if method == "initialize":
            triggers = {"primary": ["<"], "fallback": ["!"], "additive": ["-"]}[role]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {
                "completionProvider": {"triggerCharacters": triggers, "resolveProvider": True},
                "hoverProvider": True,
                "definitionProvider": True,
                "colorProvider": True,
            }}})
        elif method == "textDocument/completion":
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [
                {"label": f"{role}-item", "data": {"from": role}}
            ]})
        elif method == "completionItem/resolve":
            item = dict(msg["params"])
            item["detail"] = f"resolved-by-{role}"
            send({"jsonrpc": "2.0", "id": msg["id"], "result": item})
        elif method == "textDocument/hover":
            if role == "additive" and os.path.exists(sys.argv[0] + ".silent"):
                continue
            if role == "fallback":
                send({"jsonrpc": "2.0", "id": msg["id"], "result": {"contents": "fallback-hover"}})
            else:
                send({"jsonrpc": "2.0", "id": msg["id"], "result": {"contents": f"{role}-hover"}})
        elif method == "textDocument/definition":
            if role == "additive":
                uri = msg["params"]["textDocument"]["uri"]
                send({"jsonrpc": "2.0", "id": msg["id"], "result": {
                    "uri": uri,
                    "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 8}},
                }})
            else:
                send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
        elif method == "textDocument/documentColor":
            col = {"primary": (1.0, 0.0, 0.0, 1.0), "fallback": (0.0, 1.0, 0.0, 1.0), "additive": (0.0, 0.0, 1.0, 1.0)}[role]
            line = {"primary": 0, "fallback": 1, "additive": 2}[role]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": [{
                "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 5}},
                "color": {"red": col[0], "green": col[1], "blue": col[2], "alpha": col[3]},
            }]})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    if method == "exit":
        break
"#;

/// #2276: an additive framework server (Angular / Tailwind CSS) fans out
/// alongside the primary language server for completions, completionItem/resolve,
/// completion triggers, hover, definition fallthrough, and document colours,
/// while a non-additive fallback server stays behind primary (ty/basedpyright)
/// and workspace markers gate whether the additive server spawns at all.
#[test]
fn additive_server_merges_completion_resolve_hover_definition_colors_and_triggers() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("index.html");
    std::fs::write(&file, "<div class=\"bg-blue-500\"></div>\n").unwrap();
    let script = root.join("fake_additive_lsp.py");
    std::fs::write(&script, FAKE_LSP_ADDITIVE).unwrap();

    let make_registry = || {
        let mut registry = ServerRegistry::new();
        for (name, role, activation) in [
            (
                "fake-primary",
                "primary",
                crate::ext_manifest::ServerActivation::default(),
            ),
            (
                "fake-fallback",
                "fallback",
                crate::ext_manifest::ServerActivation::default(),
            ),
            (
                "fake-additive",
                "additive",
                crate::ext_manifest::ServerActivation {
                    additive: true,
                    workspace_markers: vec!["tailwind.config.ts".into()],
                    package_deps: Vec::new(),
                },
            ),
        ] {
            registry.register_with_activation(
                Language::HTML,
                ServerConfig {
                    name,
                    command: "python3".into(),
                    args: vec![script.display().to_string(), role.into()],
                    language: Language::HTML,
                    initialization_options: None,
                    provision: None,
                },
                activation,
            );
        }
        registry
    };

    let make_state = |registry| test_worker(&root, registry);

    let runtime = LspRuntime::new().expect("runtime");

    // 1. Without the marker file, the gated additive server does NOT spawn.
    let mut plain_state = make_state(make_registry());
    runtime.handle().clone().block_on(async {
        plain_state
            .open_doc(file.clone(), "<div class=\"bg-blue-500\"></div>\n".into())
            .await;
    });
    let spawned_plain: Vec<&str> = plain_state
        .clients
        .get(&(Language::HTML, root.clone()))
        .unwrap()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(spawned_plain, vec!["fake-primary", "fake-fallback"]);
    runtime
        .handle()
        .clone()
        .block_on(plain_state.shutdown_all());

    // 2. With the marker file, the additive server spawns and fans out.
    std::fs::write(root.join("tailwind.config.ts"), "export default {}\n").unwrap();
    let mut state = make_state(make_registry());
    let (comp_tx, comp_rx) = std_mpsc::channel();
    let (hover_tx, hover_rx) = std_mpsc::channel();
    let (def_tx, def_rx) = std_mpsc::channel();
    let (col_tx, col_rx) = std_mpsc::channel();

    runtime.handle().clone().block_on(async {
        state
            .open_doc(file.clone(), "<div class=\"bg-blue-500\"></div>\n".into())
            .await;
        state
            .request_completion(1, file.clone(), 0, 12, CompletionTrigger::Invoked, &comp_tx)
            .await;
        state.request_hover(2, file.clone(), 0, 12, &hover_tx).await;
        state
            .request_definition(3, file.clone(), 0, 12, &def_tx)
            .await;
        state
            .request_document_colors(file.clone(), 1, &col_tx)
            .await;
    });

    // Trigger characters merge primary (`<`) + additive (`-`), excluding fallback (`!`).
    let triggers = state
        .capability_support
        .lock()
        .unwrap()
        .completion_triggers
        .get(&(Language::HTML, root.clone()))
        .cloned()
        .unwrap_or_default();
    assert_eq!(triggers, "<-");

    // Completions merge primary + additive and exclude non-additive fallback.
    let comp = comp_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let labels: Vec<&str> = comp.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["primary-item", "additive-item"]);

    // Resolving the additive item routes back to `fake-additive`, not `fake-primary`.
    let additive_wire = comp.items[1]
        .resolve
        .clone()
        .expect("additive item kept for resolve");
    runtime.handle().clone().block_on(async {
        state
            .resolve_completion(4, file.clone(), additive_wire, &comp_tx)
            .await;
    });
    let resolved = comp_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(resolved.items.len(), 1);
    assert_eq!(
        resolved.items[0].detail.as_deref(),
        Some("resolved-by-additive")
    );

    // Hover merges primary + additive (excluding fallback).
    let hover = hover_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(
        hover.text.as_ref().map(|part| part.value.as_str()),
        Some("primary-hover\n\n---\n\nadditive-hover")
    );

    // Definition falls through from primary's None to additive's location.
    let def = def_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(def.target, Some((file.clone(), 2, 4)));

    // Document colours merge primary + additive swatches (excluding fallback).
    let colors = col_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let lines: Vec<u32> = colors.colors.iter().map(|c| c.line).collect();
    assert_eq!(lines, vec![0, 2]);

    let hover_of = |state: &mut WorkerState, path: &Path| {
        let asked = state.request_hover(5, path.to_path_buf(), 0, 12, &hover_tx);
        runtime.handle().clone().block_on(asked);
        let hover = hover_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        hover.text.map(|part| part.value).unwrap_or_default()
    };

    // 3. A file outside the workspace borrows its servers, but not the one
    // the workspace's own files called for.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let outside = elsewhere.path().join("page.html");
    std::fs::write(&outside, "<div class=\"flex\"></div>\n").unwrap();
    let handle = runtime.handle().clone();
    handle.block_on(state.open_doc(outside.clone(), "<div class=\"flex\"></div>\n".into()));
    let open_on = |state: &WorkerState, path: &Path| {
        state.capability_support.lock().unwrap().document_clients[path].clone()
    };
    assert_eq!(open_on(&state, &outside), ["fake-primary", "fake-fallback"]);
    assert_eq!(hover_of(&mut state, &outside), "primary-hover");

    // 4. When it exits it comes back by itself, and the others keep running.
    let key = (Language::HTML, root.clone());
    let pid_of = |state: &WorkerState, name: &str| {
        let clients = &state.clients[&key];
        clients.iter().find(|c| c.name == name).and_then(|c| c.pid)
    };
    let before = (
        pid_of(&state, "fake-primary"),
        pid_of(&state, "fake-additive"),
    );
    std::process::Command::new("kill")
        .args(["-9", &before.1.unwrap().to_string()])
        .status()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while pid_of(&state, "fake-additive") == before.1 {
        assert!(Instant::now() < deadline, "the server never came back");
        std::thread::sleep(Duration::from_millis(20));
        handle.block_on(state.restart_dead_servers());
    }
    assert_eq!(pid_of(&state, "fake-primary"), before.0);
    assert!(pid_of(&state, "fake-additive").is_some());
    assert_eq!(open_on(&state, &file).len(), 3);
    assert_eq!(open_on(&state, &outside).len(), 2);
    assert_eq!(
        hover_of(&mut state, &file),
        "primary-hover\n\n---\n\nadditive-hover"
    );

    // 5. While it does not answer, the primary's answer is shown without it.
    std::fs::write(root.join("fake_additive_lsp.py.silent"), "").unwrap();
    assert_eq!(hover_of(&mut state, &file), "primary-hover");

    // 6. A restart after the project stopped asking for it is a whole one.
    std::fs::remove_file(root.join("tailwind.config.ts")).unwrap();
    handle.block_on(state.restart_key(key.clone()));
    assert_eq!(state.clients[&key].len(), 2);
    assert!(state.restarts.incomplete.is_empty());

    runtime.handle().clone().block_on(state.shutdown_all());
}

#[test]
fn restart_key_notifies_restarted_when_respawn_is_empty() {
    let Some(python) = python_for_stub_server() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let file = root.join("app.py");
    std::fs::write(&file, "x = 1\n").unwrap();
    let script = root.join("fake_ty.py");
    std::fs::write(&script, recorder_script("")).unwrap();
    let log_path = root.join("ty.log");

    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name: "ty",
            command: python.display().to_string(),
            args: vec![script.display().to_string(), log_path.display().to_string()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    let mut state = late_install_worker(&root, registry);
    let runtime = LspRuntime::new().expect("runtime");
    let handle = runtime.handle().clone();

    let key = (Language::PYTHON, root.clone());
    handle.block_on(state.open_doc(file.clone(), String::from("x = 1\n")));
    assert!(state.docs.contains_key(&file));
    assert_eq!(state.clients.get(&key).map(Vec::len), Some(1));
    state.restarts.restarted.store(false, Ordering::Relaxed);

    // Make the replacement spawn fail (script removed -> exit before initialize).
    std::fs::remove_file(&script).unwrap();
    handle.block_on(state.restart_key(key.clone()));
    assert!(!state.docs.contains_key(&file));
    assert!(
        state.clients.get(&key).is_some_and(Vec::is_empty),
        "replacement client list should be empty when spawn fails"
    );
    assert!(
        state.restarts.restarted.load(Ordering::Relaxed),
        "restart_key must notify the app to resend opens even when respawn is empty"
    );

    // Simulate the app clearing `last_seen` and resending `open_doc` while
    // initialization still fails: the app re-records `file` in `last_seen`
    // even though the worker could not open it yet.
    state.restarts.restarted.store(false, Ordering::Relaxed);
    handle.block_on(state.open_doc(file.clone(), String::from("x = 1\n")));
    assert!(!state.docs.contains_key(&file));
    assert!(state.clients.get(&key).is_some_and(Vec::is_empty));

    // Once the server becomes available again, the next edit arrives from the
    // app as `change_doc` (not `open_doc`) and must reconnect the tab.
    std::fs::write(&script, recorder_script("")).unwrap();
    handle.block_on(state.change_doc(file.clone(), String::from("x = 2\n")));
    assert_eq!(
        state.clients.get(&key).map(Vec::len),
        Some(1),
        "subsequent change_doc must respawn the recovered server"
    );
    assert!(
        state.restarts.restarted.load(Ordering::Relaxed),
        "server recovery must also notify the app to resend any other open tabs"
    );
    let doc = state
        .docs
        .get(&file)
        .expect("tab must be tracked again after server recovers");
    assert_eq!(doc.version, 0);
    assert_eq!(doc.last_text, "x = 2\n");

    // Subsequent edits continue over normal incremental/full `didChange`.
    handle.block_on(state.change_doc(file.clone(), String::from("x = 3\n")));
    let doc = state.docs.get(&file).expect("doc remains tracked");
    assert_eq!(doc.version, 1);
    assert_eq!(doc.last_text, "x = 3\n");
    handle.block_on(state.shutdown_all());
}

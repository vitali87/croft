//! Extensions: enabling, consent, uninstalling and recommendations.

use super::*;

/// An extension whose command asks for its first-run consent, for the
/// consent tests below.
const CONSENT_EXT: &str = r#"
id = "tconsent"
name = "tconsent"
api_version = 1
[[mcp_servers]]
id = "srv"
command = "/bin/false"
[[commands]]
id = "tconsent.go"
title = "tconsent: go"
server = "srv"
tool = "go"
arg = "q"
prompt = "Query"
"#;

/// Whether the open prompt asks for an extension's first-run consent.
fn asks_for_consent(app: &App) -> bool {
    matches!(
        app.input_prompt.as_ref().map(|p| &p.purpose),
        Some(crate::widgets::input_prompt::InputPurpose::McpConsent { .. })
    )
}

/// #3298: a consent is about the manifest it was given for. When another croft
/// replaces that one, this window asks again, though its settings still name
/// the extension, and an answer to a prompt about the old one allows nothing.
#[test]
fn a_replaced_manifest_asks_for_consent_again() {
    let (_scratch, croft) = scratch_config(&[("tconsent", CONSENT_EXT)]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    let replace = |command: &str| {
        let manifest = CONSENT_EXT.replace("/bin/false", command);
        std::fs::write(croft.join("extensions/tconsent/extension.toml"), manifest).unwrap();
    };
    let title = |app: &App| app.input_prompt.as_ref().unwrap().title.clone();

    app.run_extension_command("tconsent.go");
    assert!(asks_for_consent(&app) && title(&app).contains("/bin/false"));
    replace("/bin/second");
    app.submit_input_prompt();
    assert!(asks_for_consent(&app) && title(&app).contains("/bin/second"));
    assert!(!consent_on_disk(&croft).contains("tconsent"));
    app.submit_input_prompt();
    assert!(!asks_for_consent(&app), "allowed: on to its argument");
    assert!(consent_on_disk(&croft).contains("tconsent"));

    // Replaced while the argument is typed, and then a cancelled prompt.
    app.input_prompt.as_mut().unwrap().value = String::from("query");
    replace("/bin/third");
    app.submit_input_prompt();
    assert!(app.mcp_rx.is_none(), "nothing ran");
    assert!(asks_for_consent(&app) && title(&app).contains("/bin/third"));
    app.close_input_prompt();
    app.run_extension_command("tconsent.go");
    assert!(asks_for_consent(&app), "cancelling allowed nothing");

    // Back to one that was allowed before: the prompt showed the third.
    replace("/bin/second");
    app.submit_input_prompt();
    assert!(asks_for_consent(&app) && title(&app).contains("/bin/second"));

    // The command is another extension's by the time of the answer, one the
    // user was asked about before and did not allow.
    let taker = croft.join("extensions/taker");
    std::fs::create_dir_all(&taker).unwrap();
    let old = croft.join("extensions/tconsent/extension.toml");
    let theirs = CONSENT_EXT.replace("\"tconsent\"", "\"taker\"");
    std::fs::write(taker.join("extension.toml"), theirs).unwrap();
    let aside = croft.join("aside.toml");
    std::fs::rename(&old, &aside).unwrap();
    app.run_extension_command("tconsent.go");
    assert!(asks_for_consent(&app) && title(&app).contains("taker"));
    app.close_input_prompt();
    std::fs::rename(&aside, &old).unwrap();
    app.disabled_extensions.insert("taker".into());
    app.run_extension_command("tconsent.go");
    assert!(asks_for_consent(&app) && title(&app).contains("tconsent"));
    app.disabled_extensions = std::iter::once("tconsent".to_string()).collect();
    app.submit_input_prompt();
    assert!(asks_for_consent(&app) && title(&app).contains("taker"));
    assert!(!consent_on_disk(&croft).contains("taker"));
}

/// #3298: a saved consent names the manifest it was given for, so at the next
/// start, in this profile or another, it does not pass to a replacement. An id
/// the user wrote into the file holds until croft installs over it.
#[test]
fn a_saved_consent_does_not_pass_to_a_replaced_manifest() {
    let (_scratch, croft) = scratch_config(&[("tconsent", CONSENT_EXT)]);
    let tmp = tempfile::tempdir().unwrap();
    let asks = |consents: &str| {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.config_dir = croft.clone();
        app.apply_merged_settings(&serde_json::from_str(consents).unwrap());
        app.run_extension_command("tconsent.go");
        asks_for_consent(&app)
    };
    let sha256 = crate::net::sha256_hex(CONSENT_EXT.as_bytes());
    let given = format!(
        r#"{{"mcp_consented":["tconsent"],"mcp_consented_manifests":{{"tconsent":"{sha256}"}}}}"#
    );
    let by_hand = r#"{"mcp_consented":["tconsent"]}"#;
    assert!(!asks(&given) && !asks(by_hand) && asks("{}"));

    let dir = croft.join("extensions/tconsent");
    let next = CONSENT_EXT.replace("/bin/false", "/bin/next");
    std::fs::write(dir.join("extension.toml"), &next).unwrap();
    assert!(asks(&given), "another manifest");
    assert!(!asks(by_hand), "the user's own edit");
    // Another profile uninstalls it, which takes the note along, and installs
    // the next one: nothing says any more that there was an earlier manifest.
    let next = crate::net::sha256_hex(next.as_bytes());
    std::fs::write(dir.join(".croft-added"), format!("{next}\n")).unwrap();
    assert!(asks(by_hand), "croft installed it, so the id may be older");
    assert!(!asks(&given.replace(&sha256, &next)));
}

/// First-run MCP consent gate (#485 review) and settings-reload sync (#2920):
/// a session grant skips re-prompting, an unwritable prefs file still holds the
/// session grant while reporting the save error, removing a saved consent from
/// `config.json` re-prompts on reload, a consent granted in croft survives a
/// reload alongside `config.local.json`, and an unsaved session grant stays
/// across file reloads.
#[test]
fn sidecar_consent_gate_and_settings_reload_sync() {
    use crate::widgets::input_prompt::InputPurpose;

    // 1) Session gate and unwritable prefs fallback (#485 review).
    let (_scratch, croft) = scratch_config(&[("tconsent", CONSENT_EXT)]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.consented_extensions = consent_on_disk(&croft);

    app.consented_extensions.insert("tconsent".into());
    app.run_extension_command("tconsent.go");
    assert!(
        matches!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(InputPurpose::McpArg { .. })
        ),
        "a consented extension goes straight to its argument prompt, not consent: {:?}",
        app.input_prompt.as_ref().map(|p| p.title.clone())
    );

    app.close_input_prompt();
    app.consented_extensions.remove("tconsent");
    std::fs::create_dir_all(croft.join("config.json")).unwrap();
    app.run_extension_command("tconsent.go");
    assert!(
        asks_for_consent(&app),
        "fixture: an unconsented extension is asked first"
    );
    app.submit_input_prompt();
    assert!(
        app.status.contains("could not be saved"),
        "a failed prefs write is reported: {:?}",
        app.status
    );
    assert!(
        matches!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(InputPurpose::McpArg { .. })
        ),
        "and the command went on to its argument prompt"
    );
    assert!(
        app.consented_extensions.contains("tconsent"),
        "the session grant holds"
    );

    // 2) Settings reload sync across config layers and session grants (#2920).
    let (_scratch, croft) = scratch_config(&[("tconsent", CONSENT_EXT)]);
    std::fs::write(
        croft.join("config.local.json"),
        r#"{ "mcp_consented": ["another"] }"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.consented_extensions.insert("unsaved".into());

    // Grant through the prompt, then immediately remove from applied settings
    // before any disk reload so croft's own snapshot update is exercised.
    app.run_extension_command("tconsent.go");
    assert!(
        asks_for_consent(&app),
        "fixture: a new extension is asked first"
    );
    app.submit_input_prompt();
    app.close_input_prompt();
    assert!(
        consent_on_disk(&croft).contains("tconsent"),
        "fixture: allowing saves the consent"
    );
    let mut without = app.applied_settings.clone();
    without.mcp_consented.remove("tconsent");
    app.apply_merged_settings(&without);
    app.run_extension_command("tconsent.go");
    assert!(
        asks_for_consent(&app),
        "a consent taken out of the settings file asks again on reload: {:?}",
        app.input_prompt.as_ref().map(|p| p.title.clone())
    );
    assert!(
        app.consented_extensions.contains("unsaved"),
        "a session grant the file never held stays"
    );

    // Re-grant and reload merged layers beside `config.local.json`: both the
    // just-granted consent and the local-file consent apply, and removing the
    // file consent revokes only it while keeping the unsaved session grant.
    app.submit_input_prompt();
    app.close_input_prompt();
    let mut merged =
        crate::config_layers::load_merged_from(&croft, None, crate::layer_file::current_platform());
    app.apply_merged_settings(&merged.prefs);
    assert!(
        app.consented_extensions.contains("another"),
        "a consent put in the file applies: {:?}",
        app.consented_extensions
    );
    app.run_extension_command("tconsent.go");
    assert!(
        !asks_for_consent(&app),
        "a consent granted in croft survives reload beside a local list: {:?}",
        app.input_prompt.as_ref().map(|p| p.title.clone())
    );
    app.close_input_prompt();

    merged.prefs.mcp_consented.remove("another");
    app.apply_merged_settings(&merged.prefs);
    assert!(
        !app.consented_extensions.contains("another"),
        "a consent taken out of the file is gone: {:?}",
        app.consented_extensions
    );
    assert!(
        app.consented_extensions.contains("unsaved"),
        "an unsaved session grant still survives reload"
    );
}

/// Uninstalling an extension forgets its disabled state, tool fingerprints,
/// and consent across session, `config.json`, `config.local.json`, platform
/// blocks, and `extends` files while keeping other settings, comments, and
/// sibling extensions' records intact (#2920 review).
#[test]
fn uninstalling_an_extension_forgets_consents_disabled_state_and_fingerprints() {
    let time = crate::ext_manifest::CATALOG_MANIFESTS
        .iter()
        .copied()
        .find(|m| m.contains("id = \"mcp-time\""))
        .expect("mcp-time catalog manifest");
    const OTH: &str = r#"
id = "oth"
name = "oth"
api_version = 1
[[mcp_servers]]
id = "srv"
command = "/bin/false"
[[commands]]
id = "oth.go"
title = "oth: go"
server = "srv"
tool = "go"
"#;

    // 1) Top-level config.json + config.local.json (preserving comments/keys)
    // + disabled state + tool fingerprints.
    let (_scratch, croft) = scratch_config(&[("mcp-time", time), ("oth", OTH)]);
    std::fs::write(
        croft.join("config.local.json"),
        "{\n  // this box only\n  \"theme\": \"nord\",\n  \"mcp_consented\": [\"mcp-time\", \"other\"]\n}\n",
    )
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.consented_extensions = consent_on_disk(&croft);
    crate::prefs::save_mcp_consent_in(&croft, "mcp-time", "sum").unwrap();
    app.consented_extensions.insert("mcp-time".into());
    app.disabled_extensions.insert("mcp-time".into());
    crate::prefs::set_extension_disabled_in(&croft, "mcp-time", true).unwrap();
    assert!(crate::prefs::trust_mcp_tool_in(&croft, "time.now", "fp1"));
    assert!(crate::prefs::trust_mcp_tool_in(&croft, "oth.go", "o1"));

    app.perform_extension_uninstall("mcp-time");
    assert!(
        app.status.starts_with("Uninstalled"),
        "fixture: the catalog entry uninstalls cleanly: {:?}",
        app.status
    );
    let disabled_on_disk = crate::prefs::Prefs::load(&croft.join("config.json"))
        .unwrap_or_default()
        .disabled_extensions;
    assert!(
        !disabled_on_disk.contains("mcp-time"),
        "disabled state is cleared in config.json: {disabled_on_disk:?}"
    );
    assert!(
        !app.consented_extensions.contains("mcp-time"),
        "session consent is gone"
    );
    let saved = consent_on_disk(&croft);
    assert!(
        !saved.contains("mcp-time"),
        "config.json consent is gone: {saved:?}"
    );
    let local = std::fs::read_to_string(croft.join("config.local.json")).unwrap();
    assert!(
        !local.contains("\"mcp-time\""),
        "local consent is gone: {local}"
    );
    assert!(
        local.contains("\"other\"") && local.contains("// this box only") && local.contains("nord"),
        "rest of config.local.json stays: {local}"
    );
    let merged =
        crate::config_layers::load_merged_from(&croft, None, crate::layer_file::current_platform());
    assert!(
        !merged.prefs.mcp_consented.contains("mcp-time"),
        "no layer consents to mcp-time: {:?}",
        merged.prefs.mcp_consented
    );
    assert!(
        crate::prefs::trust_mcp_tool_in(&croft, "time.now", "fp2"),
        "re-added tool is approved afresh"
    );
    assert!(
        !crate::prefs::trust_mcp_tool_in(&croft, "oth.go", "o2"),
        "another extension's tool fingerprint stays"
    );

    // 2) Platform blocks and `extends` files in config.json / config.local.json.
    let (_scratch, croft) = scratch_config(&[]);
    std::fs::create_dir_all(&croft).unwrap();
    let platform = crate::layer_file::current_platform();
    std::fs::write(
        croft.join("team.json"),
        "{ \"mcp_consented\": [\"csvlens\", \"team-tool\"] }\n",
    )
    .unwrap();
    std::fs::write(
        croft.join("config.json"),
        format!(
            "{{\n  \"extends\": \"team.json\",\n  \"{platform}\": {{ \"mcp_consented\": [\"csvlens\"] }}\n}}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        croft.join("config.local.json"),
        format!(
            "{{\n  // this box only\n  \"{platform}\": {{ \"mcp_consented\": [\"csvlens\", \"other\"] }}\n}}\n"
        ),
    )
    .unwrap();
    let consented = || {
        crate::config_layers::load_merged_from(&croft, None, platform)
            .prefs
            .mcp_consented
    };
    assert!(
        consented().contains("csvlens"),
        "fixture: the user layers consent to csvlens"
    );
    app.config_dir = croft.clone();
    app.consented_extensions.insert("csvlens".into());
    app.perform_extension_uninstall("csvlens");
    assert!(
        app.status.starts_with("Uninstalled"),
        "uninstall and its settings writes succeed: {:?}",
        app.status
    );
    let after = consented();
    assert!(
        !after.contains("csvlens"),
        "no user settings file consents to csvlens any more: {after:?}"
    );
    assert!(
        after.contains("team-tool") && after.contains("other"),
        "the other consents stay: {after:?}"
    );
    let local = std::fs::read_to_string(croft.join("config.local.json")).unwrap();
    assert!(local.contains("// this box only"), "{local}");
}

/// #2920 review: a settings file may `extends` something that is no file at
/// all, such as a named pipe. The settings loader refuses to read it, and
/// the uninstall's forget step must too, or it waits on the pipe for good;
/// the consent in the file that names it is still forgotten.
#[cfg(unix)]
#[test]
fn forgetting_a_consent_skips_an_extends_the_settings_loader_refuses() {
    use std::os::unix::ffi::OsStrExt as _;
    let (_scratch, croft) = scratch_config(&[]);
    std::fs::create_dir_all(&croft).unwrap();
    let pipe = croft.join("pipe.json");
    let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    assert_eq!(
        unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
        0,
        "fixture: a named pipe"
    );
    std::fs::write(
        croft.join("config.json"),
        "{ \"extends\": \"pipe.json\", \"mcp_consented\": [\"csvlens\"] }\n",
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = croft.clone();
    std::thread::spawn(move || {
        let forgot = crate::config_layers::forget_mcp_consent_in(&dir, "csvlens");
        let _ = tx.send(forgot.map_err(|e| e.to_string()));
    });
    let forgot = rx.recv_timeout(std::time::Duration::from_secs(10));
    if forgot.is_err() {
        // Free the read stuck on the pipe: a writer that opens and closes it
        // hands that read its end.
        let _ = std::fs::OpenOptions::new().write(true).open(&pipe);
    }
    assert!(
        matches!(forgot, Ok(Ok(()))),
        "the forget step finishes without reading the pipe: {forgot:?}"
    );
    let config = std::fs::read_to_string(croft.join("config.json")).unwrap();
    assert!(!config.contains("csvlens"), "{config}");
}

/// Extensions panel toggling across AVAILABLE, installed, and FROM VS CODE
/// rows: adding from AVAILABLE clears stale disabled state and reports save
/// errors (#1842), disabling an installed extension forgets only its tool
/// fingerprints while re-enabling keeps the new record (#624 review), and
/// `.vscode/extensions.json` recommendations appear under FROM VS CODE where
/// toggling a built-in row reports what croft ships without mutating prefs
/// (#352).
#[test]
fn extensions_panel_toggle_handles_available_installed_and_vscode_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // 1) Adding from AVAILABLE clears stale disabled state & reports unwritable config (#1842).
    let (_scratch, croft) = scratch_config(&[]);
    app.config_dir = croft.clone();
    let add_time = |app: &mut App| {
        app.disabled_extensions.insert(String::from("mcp-time"));
        let _ = crate::prefs::set_extension_disabled_in(&app.config_dir, "mcp-time", true);
        app.extensions
            .set_items(crate::widgets::extensions::items_from_available(
                crate::ext_manifest::summaries(crate::ext_manifest::CATALOG_MANIFESTS)
                    .into_iter()
                    .filter(|s| s.id == "mcp-time")
                    .collect(),
            ));
        let pos = app
            .extensions
            .visible_indices()
            .iter()
            .position(|&i| app.extensions.items()[i].id == "mcp-time")
            .expect("the Time row is visible");
        app.extensions.select(pos);
        app.toggle_selected_extension();
    };
    add_time(&mut app);
    assert!(app.status.starts_with("Added 'mcp-time'"), "{}", app.status);
    assert!(croft.join("extensions/mcp-time/extension.toml").is_file());
    assert!(!app.disabled_extensions.contains("mcp-time"));
    let saved = crate::prefs::Prefs::load(&croft.join("config.json"))
        .unwrap_or_default()
        .disabled_extensions;
    assert!(!saved.contains("mcp-time"), "{saved:?}");

    std::fs::remove_dir_all(croft.join("extensions/mcp-time")).unwrap();
    std::fs::remove_file(croft.join("config.json")).unwrap();
    std::fs::create_dir_all(croft.join("config.json")).unwrap();
    add_time(&mut app);
    assert!(
        app.status.starts_with("Setting not saved"),
        "{}",
        app.status
    );

    // 2) Toggling an installed extension off forgets only its tool fingerprints (#624 review).
    const EXT: &str = r#"
id = "tfp"
name = "tfp"
api_version = 1
[[mcp_servers]]
id = "srv"
command = "/bin/false"
[[commands]]
id = "tfp.go"
title = "tfp: go"
server = "srv"
tool = "go"
"#;
    let other = EXT.replace("tfp", "oth");
    let (_scratch, croft) = scratch_config(&[("tfp", EXT), ("oth", &other)]);
    app.config_dir = croft.clone();
    app.disabled_extensions.clear();
    let toggle_tfp = |app: &mut App| {
        app.extensions
            .set_items(crate::widgets::extensions::items_from_summaries(
                crate::ext_manifest::summaries(&[EXT]),
                &app.disabled_extensions,
            ));
        let pos = app
            .extensions
            .visible_indices()
            .iter()
            .position(|&i| app.extensions.items()[i].id == "tfp")
            .expect("the tfp row is visible");
        app.extensions.select(pos);
        app.toggle_selected_extension();
    };
    assert!(crate::prefs::trust_mcp_tool_in(&croft, "tfp.go", "fp1"));
    assert!(crate::prefs::trust_mcp_tool_in(&croft, "oth.go", "o1"));
    toggle_tfp(&mut app);
    assert!(app.disabled_extensions.contains("tfp"), "{}", app.status);
    assert!(
        crate::prefs::trust_mcp_tool_in(&croft, "tfp.go", "fp2"),
        "the changed tool is approved afresh"
    );
    assert!(
        !crate::prefs::trust_mcp_tool_in(&croft, "oth.go", "o2"),
        "another extension's record stays"
    );
    toggle_tfp(&mut app);
    assert!(!app.disabled_extensions.contains("tfp"), "{}", app.status);
    assert!(!crate::prefs::trust_mcp_tool_in(&croft, "tfp.go", "fp3"));

    // 3) `.vscode/extensions.json` recommendations appear under FROM VS CODE (#352).
    std::fs::create_dir(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode").join("extensions.json"),
        r#"{ "recommendations": ["rust-lang.rust-analyzer", "nobody.nothing"] }"#,
    )
    .unwrap();
    app.refresh_extensions();
    let ids: Vec<String> = app
        .extensions
        .items()
        .iter()
        .filter(|i| i.vscode)
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(ids, ["rust-lang.rust-analyzer", "nobody.nothing"]);
    let pos = app
        .extensions
        .visible_indices()
        .iter()
        .position(|&i| app.extensions.items()[i].id == "rust-lang.rust-analyzer")
        .expect("the rust-analyzer row is visible");
    app.extensions.select(pos);
    let before = app.disabled_extensions.clone();
    app.toggle_selected_extension();
    assert!(
        app.status
            .starts_with("rust-lang.rust-analyzer: built in: lsp-rust"),
        "the status restates the row: {}",
        app.status
    );
    assert_eq!(app.disabled_extensions, before, "nothing was toggled");
}

/// #1053: cancelling a lossy-save prompt and editing the buffer forces a fresh
/// prompt naming the newly typed character before S writes.
#[test]
fn an_edit_between_refusal_and_consent_forces_a_fresh_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "plain");
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.editor.lines = vec![String::from("日")];
    app.editor.dirty = true;
    app.save();
    assert_eq!(app.pending_lossy_save.as_ref().unwrap().chars, ['日']);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.editor.insert_char('語');
    app.save();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "plain",
        "nothing was consented to, so this press asks again"
    );
    assert_eq!(
        app.pending_lossy_save.as_ref().unwrap().chars,
        ['語', '日'],
        "the fresh prompt names the newly typed character"
    );
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        std::fs::read(tmp.path().join("a.txt")).unwrap(),
        b"&#35486;&#26085;",
        "consent given after the prompt that named both characters writes"
    );
}

/// #1632: an open file follows a grammar that an extension brings, changes
/// the state of or takes away, unless its language was picked by hand.
#[test]
fn open_files_follow_the_grammars_of_extensions() {
    let label = |app: &App| app.editor.language_label().to_string();
    let (_scratch, croft) = scratch_config(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.gleam", "pub fn main() {}\n");
    app.config_dir = croft.clone();
    app.refresh_extensions();
    let plain = label(&app);
    let dir = croft.join("extensions/lang-gleam");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = "id = \"lang-gleam\"\nname = \"Gleam\"\napi_version = 1\n\
                    [[grammars]]\nid = \"gleam\"\nname = \"Gleam\"\n\
                    extensions = [\"gleam\"]\nkeywords = [\"pub\", \"fn\"]\n";
    std::fs::write(dir.join("extension.toml"), manifest).unwrap();
    app.refresh_extensions();
    assert_eq!(label(&app), "Gleam");
    app.set_extension_enabled("lang-gleam", false);
    assert_eq!(label(&app), plain);
    app.set_extension_enabled("lang-gleam", true);
    assert_eq!(label(&app), "Gleam");

    // Added again while disabled, and already on disk when an earlier add
    // refreshed the panel (#3298): it takes effect all the same.
    app.set_extension_enabled("lang-gleam", false);
    app.refresh_extensions();
    crate::prefs::set_extension_disabled_in(&croft, "lang-gleam", false).unwrap();
    let added = crate::jobs::Job::finished(Ok(()));
    app.ext_adds.push(extension_add("lang-gleam", false, added));
    assert!(app.drain_extension_adds());
    assert_eq!(label(&app), "Gleam");
    // Disabled in another window once the install was done: it goes off here.
    crate::prefs::set_extension_disabled_in(&croft, "lang-gleam", true).unwrap();
    let added = crate::jobs::Job::finished(Ok(()));
    app.ext_adds.push(extension_add("lang-gleam", false, added));
    assert!(app.drain_extension_adds());
    assert_eq!(label(&app), plain);
    app.set_extension_enabled("lang-gleam", true);

    app.set_editor_language("rust");
    app.set_extension_enabled("lang-gleam", false);
    app.set_extension_enabled("lang-gleam", true);
    assert_eq!(label(&app), "Rust");
}

/// #3095: an extension from the signed index is added off the main loop. Its
/// row waits, a failed download says why and adds nothing, and a finished one
/// is taken in, enabled even if it was switched off before.
#[test]
fn an_extension_downloads_in_the_background_and_settles_on_a_tick() {
    use crate::jobs::Job;
    let (_scratch, croft) = scratch_config(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    assert!(!app.drain_extension_adds(), "nothing is being added");

    let failed = Job::finished(Err(String::from("no network")));
    app.ext_adds.push(extension_add("codeql", false, failed));
    assert!(app.drain_extension_adds());
    assert_eq!(app.status, "Could not add 'codeql': no network");
    assert!(app.ext_adds.is_empty() && !app.is_extension_enabled("codeql"));

    app.disabled_extensions.insert("codeql".into());
    let dir = croft.join("extensions/codeql");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        crate::mcp::registry_index::CODEQL_MANIFEST,
    )
    .unwrap();
    app.ext_adds
        .push(extension_add("codeql", false, Job::finished(Ok(()))));
    assert!(app.drain_extension_adds());
    assert!(app.status.starts_with("Added 'codeql'"), "{}", app.status);
    assert!(app.is_extension_enabled("codeql"));
}

/// #3095: a newer version in the index is offered on the row, a failed update
/// says why there, and a successful one keeps the extension disabled if it was
/// and asks again before it runs anything.
#[test]
fn an_installed_extension_updates_from_its_row() {
    use crate::jobs::Job;
    let versioned = |version: &str| {
        crate::mcp::registry_index::CODEQL_MANIFEST.replacen(
            "name =",
            &format!("version = \"{version}\"\nname ="),
            1,
        )
    };
    let cache = tempfile::tempdir().unwrap();
    let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
    crate::mcp::registry_index::cache_index_for_test(&[&versioned("1.0.0")]);
    let old = versioned("0.9.0");
    let (_scratch, croft) = scratch_config(&[("codeql", &old)]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    crate::prefs::set_extension_disabled_in(&croft, "codeql", true).unwrap();
    app.disabled_extensions.insert("codeql".into());
    app.refresh_extensions();
    let line = |app: &App| app.ext_updates.get("codeql").cloned();
    assert_eq!(line(&app).as_deref(), Some("Update 0.9.0 to 1.0.0"));

    let failed = Job::finished(Err(String::from("no network")));
    app.ext_adds.push(extension_add("codeql", true, failed));
    assert!(app.drain_extension_adds());
    assert_eq!(app.status, "Could not update 'codeql': no network");
    assert_eq!(app.ext_failures["codeql"], "Could not update: no network");
    assert!(line(&app).is_some(), "it can be tried again");

    app.consented_extensions.insert("codeql".into());
    let manifest = croft.join("extensions/codeql/extension.toml");
    let under_way = Job::finished(Ok(()));
    app.ext_adds.push(extension_add("codeql", true, under_way));
    app.perform_extension_uninstall("codeql");
    assert!(app.status.contains("is being updated"), "{}", app.status);
    assert!(manifest.is_file());
    app.ext_adds.clear();
    std::fs::write(
        croft.join("extensions/codeql/extension.toml"),
        versioned("1.0.0"),
    )
    .unwrap();
    app.ext_adds
        .push(extension_add("codeql", true, Job::finished(Ok(()))));
    assert!(app.drain_extension_adds());
    assert_eq!(app.status, "Updated 'codeql'");
    assert!(line(&app).is_none() && app.ext_failures.is_empty());
    assert!(!app.is_extension_enabled("codeql"), "still disabled");
    assert!(!app.consented_extensions.contains("codeql"));

    // One that is newer than the index's, as from a bundle, is left alone.
    std::fs::write(
        croft.join("extensions/codeql/extension.toml"),
        versioned("1.1.0"),
    )
    .unwrap();
    app.run_command(crate::widgets::command_palette::Command::UpdateExtensions);
    assert_eq!(app.status, "Every extension croft installed is up to date");
}

pub(super) fn extension_add(
    id: &str,
    update: bool,
    job: crate::jobs::Job<Result<(), String>>,
) -> crate::app::commands::ExtensionAdd {
    crate::app::commands::ExtensionAdd {
        id: id.to_string(),
        update,
        job,
    }
}

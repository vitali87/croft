//! CodeQL: databases, queries, query history, SARIF results, code scanning
//! and variant analysis.

use super::*;

// ---------------------------------------------------------------------------
// Shared CodeQL test helpers
// ---------------------------------------------------------------------------

/// Run `body` with an isolated cache/home directory and scratch workspace,
/// serialized against other tests that redirect the process-global cache dir.
fn with_codeql_env(body: impl FnOnce(&Path, &Path)) {
    let _guard = relay_test_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let home = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || body(home.path(), tmp.path()));
}

/// Send an unmodified key press to `app`.
fn press(app: &mut App, code: KeyCode) {
    app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
}

/// Type `text` into the active prompt/picker and press Enter.
fn type_and_enter(app: &mut App, text: &str) {
    type_keys(app, text);
    press(app, KeyCode::Enter);
}

/// Poll `step` every `poll_ms` until it returns `true`, or panic after `secs`.
fn wait_until(secs: u64, poll_ms: u64, label: &str, mut step: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !step() {
        assert!(
            std::time::Instant::now() < deadline,
            "{label} never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(poll_ms));
    }
}

/// Poll a CodeQL background job up to 10 seconds until `step` returns `true`.
#[cfg(unix)]
fn wait_codeql(label: &str, step: impl FnMut() -> bool) {
    wait_until(10, 20, label, step);
}

/// Write an executable shell script at `dir/name` and return its path.
fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

/// Build an uncompressed zip archive in memory from `(name, bytes)` entries.
fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut z = zip::ZipWriter::new(&mut out);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in entries {
        z.start_file(*name, opts).unwrap();
        z.write_all(body).unwrap();
    }
    z.finish().unwrap();
    out.into_inner()
}

/// Write an uncompressed zip archive at `path`.
fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    std::fs::write(path, zip_bytes(entries)).unwrap();
}

/// Create a minimal CodeQL database directory at `root/name` for `lang`.
fn make_codeql_db(root: &Path, name: &str, lang: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("codeql-database.yml"),
        format!("primaryLanguage: \"{lang}\"\n"),
    )
    .unwrap();
    dir
}

/// Make database `index` the current one and select the side bar's
/// database card, which acts on it.
fn select_codeql_database(app: &mut App, index: usize) {
    app.activate_codeql(crate::widgets::codeql::Hit::Action(
        crate::widgets::codeql::Action::SelectDatabase(index),
    ));
    app.codeql.select_database_card();
}

/// Drain the database download or extraction in flight until it lands.
fn wait_for_codeql_db_job(app: &mut App) {
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(20),
        "the CodeQL database job",
        || {
            app.drain_codeql_db_job();
            app.codeql_jobs.db_job.is_none()
        },
    );
}

/// A one-database CodeQL zip (Python) at `dir/<name>.zip`.
fn codeql_db_zip(dir: &Path, name: &str) -> PathBuf {
    let zp = dir.join(format!("{name}.zip"));
    write_zip(
        &zp,
        &[(
            "python/codeql-database.yml",
            b"primaryLanguage: \"python\"\n",
        )],
    );
    zp
}

/// A stand-in `gh`: lists one `python` database, and downloads `zip` once
/// a `go` file appears in `dir` (or after five seconds), as a large
/// database takes its time.
fn slow_fake_gh(dir: &Path, zip: &Path) -> PathBuf {
    write_script(
        dir,
        "gh",
        &format!(
            "#!/bin/sh\ncase \"$*\" in *--jq*) echo python; exit 0;; esac\n\
             i=0; while [ ! -f '{go}' ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done\n\
             cat '{zip}'\n",
            go = dir.join("go").display(),
            zip = zip.display()
        ),
    )
}

/// Save a query history of `(query, started, status, output)` runs, with
/// each output file written, for the history management tests.
fn seed_codeql_history(tmp: &Path, runs: &[(&str, u64, crate::codeql_query::RunStatus, PathBuf)]) {
    let mut history = crate::codeql_query::History::default();
    for (query, started, status, output) in runs {
        std::fs::write(tmp.join(query), "select 1").unwrap();
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        std::fs::write(output, "col0\n1\n").unwrap();
        history.push(crate::codeql_query::HistoryEntry {
            query: tmp.join(query),
            database: String::from("app"),
            database_path: None,
            started: *started,
            seconds: 3,
            status: status.clone(),
            output: output.clone(),
            name: None,
            results: None,
        });
    }
    history.save(&App::codeql_history_path()).unwrap();
}

/// Drain until the walk for the workspace's queries lands (#840): opening
/// the CodeQL view starts it off the UI thread.
fn wait_for_codeql_queries(app: &mut App) {
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the CodeQL query discovery to land",
        || {
            app.drain_codeql_queries();
            app.codeql_jobs.queries_job.is_none()
        },
    );
}

/// A workspace folder holding one CodeQL pack named `name`.
fn codeql_pack_workspace_840(name: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let pack = tmp.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("qlpack.yml"),
        format!("name: {name}\nextractor: go\n"),
    )
    .unwrap();
    std::fs::write(pack.join("a.ql"), "select 1").unwrap();
    tmp
}

/// A stand-in `codeql` with extra shell snippet `before_exit` inserted before `exit 0`.
#[cfg(unix)]
fn fake_codeql_with(dir: &Path, body: &str, before_exit: &str) -> PathBuf {
    let program = fake_codeql(dir, body, 0, "");
    let script = std::fs::read_to_string(&program).unwrap();
    std::fs::write(
        &program,
        script.replace("exit 0", &format!("{before_exit}\nexit 0")),
    )
    .unwrap();
    program
}

/// A workspace whose pack `acme/rust` holds `a.ql`, `b.ql` and `c.ql`,
/// database "app" current, the CodeQL view open on the pack's line, and a
/// stand-in `codeql` in `bin` that fails whatever runs `b.ql`.
#[cfg(unix)]
fn codeql_pack_fixture(tmp: &Path, bin: &Path) -> App {
    let pack = tmp.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("qlpack.yml"),
        "name: acme/rust\nextractor: rust\n",
    )
    .unwrap();
    for q in ["a", "b", "c"] {
        std::fs::write(pack.join(format!("{q}.ql")), "select 1").unwrap();
    }
    let mut app = codeql_query_fixture(tmp, "select 1");
    let reply = bin.join("codeql-reply");
    std::fs::write(&reply, "col0\n1\n").unwrap();
    app.codeql_jobs.program = write_script(
        bin,
        "codeql",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\n\
             case \"$*\" in *b.ql*) echo 'ERROR: b is broken' >&2; exit 1 ;; esac\n\
             for a in \"$@\"; do case \"$a\" in --output=*) cp '{reply}' \"${{a#--output=}}\" ;; esac; done\n\
             exit 0\n",
            log = bin.join("codeql-calls.log").display(),
            reply = reply.display(),
        ),
    );
    app.open_codeql_view();
    wait_for_codeql_queries(&mut app);
    app.focus = Pane::Tree;
    let row = app
        .codeql
        .lines()
        .iter()
        .position(|l| {
            matches!(
                l,
                crate::widgets::codeql::Line::Action(
                    crate::widgets::codeql::Action::TogglePack(0),
                    _
                )
            )
        })
        .expect("the pack is listed");
    app.codeql.selected = row;
    app
}

/// Drain until one query run lands (the next of a pack run may start).
#[cfg(unix)]
fn drain_one_codeql_run(app: &mut App) {
    wait_codeql("the query run", || app.drain_codeql_run());
}

/// Offline stand-ins for the CodeQL CLI's network calls (#578): the
/// latest release is `latest`, and a download copies `zip` (or fails with
/// `offline` when there is none), noting each URL asked for in `urls`.
#[cfg(unix)]
fn offline_codeql_net(
    latest: &str,
    zip: Option<PathBuf>,
    urls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> crate::codeql_cli::Net {
    let latest = latest.to_string();
    crate::codeql_cli::Net {
        latest: std::sync::Arc::new(move || Ok(latest.clone())),
        download: std::sync::Arc::new(move |url, dest, progress| {
            urls.lock().unwrap().push(url.to_string());
            let zip = zip.as_ref().ok_or_else(|| String::from("offline"))?;
            let n = std::fs::copy(zip, dest).map_err(|e| e.to_string())?;
            progress(n);
            Ok(())
        }),
    }
}

/// A stand-in `codeql` still open for writing, the way a test's freshly
/// written script is while another test thread forks: exec fails with
/// "Text file busy" until the writer lets go. The handle is dropped after
/// `hold`.
#[cfg(unix)]
fn busy_codeql(dir: &Path, hold: std::time::Duration) -> PathBuf {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let bin = dir.join("codeql");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&bin)
        .unwrap();
    f.write_all(b"#!/bin/sh\necho ran\n").unwrap();
    f.flush().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(f);
    });
    bin
}

/// Build a real Python CodeQL database from `files` under `tmp/src`, save it
/// as the current database `db_name`, and return `(app, src_dir)`.
#[cfg(unix)]
fn real_python_db(
    tmp: &Path,
    codeql: &Path,
    db_name: &str,
    files: &[(&str, &str)],
) -> (App, PathBuf) {
    let src = tmp.join("src");
    for (rel, body) in files {
        let p = src.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
    }
    let db = tmp.join("db");
    let made = std::process::Command::new(codeql)
        .args(["database", "create", "--language=python", "--source-root"])
        .arg(&src)
        .arg(&db)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    crate::codeql_db::DatabaseStore {
        databases: vec![crate::codeql_db::DbEntry {
            name: String::from(db_name),
            path: db,
            language: Some(String::from("python")),
            added: 0,
            former_names: Vec::new(),
        }],
        current: Some(0),
        sort_by: None,
    }
    .save(&App::codeql_db_store_path())
    .unwrap();
    let mut app = codeql_app(tmp.to_path_buf());
    app.codeql_jobs.program = codeql.to_path_buf();
    (app, src)
}

/// Create a real Python query pack `me/q` under `tmp/q`, install its
/// dependencies, write `query_name`, and return the query path.
#[cfg(unix)]
fn real_python_pack(tmp: &Path, codeql: &Path, query_name: &str, source: &str) -> PathBuf {
    let pack = tmp.join("q");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("qlpack.yml"),
        "name: me/q\nversion: 0.0.1\ndependencies:\n  codeql/python-all: \"*\"\n",
    )
    .unwrap();
    let installed = std::process::Command::new(codeql)
        .args(["pack", "install"])
        .arg(&pack)
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let query = pack.join(query_name);
    std::fs::write(&query, source).unwrap();
    query
}

/// Drain a real CodeQL query run until it finishes, up to `secs`.
#[cfg(unix)]
fn wait_for_real_codeql_run(app: &mut App, secs: u64) {
    wait_until(secs, 50, "the real CodeQL query run", || {
        app.drain_codeql_run();
        app.codeql_jobs.run.is_none()
    });
}

// ---------------------------------------------------------------------------
// Extension lifecycle, side bar chrome, and LSP registration
// ---------------------------------------------------------------------------

/// #578: The QL icon sits directly below Testing, opens the CodeQL side bar
/// with its sections and first-run card, its Add Database button opens the
/// four-source picker into the GitHub prompt, and the view label round-trips.
#[test]
fn codeql_sidebar_opens_from_activity_bar_and_add_database_picker() {
    use crate::widgets::codeql::{Action, Hit};
    use crate::widgets::input_prompt::{CodeqlDbSource, InputPurpose};
    use crate::widgets::list_picker::ListPurpose;

    assert_eq!(sidebar_view_label(SidebarView::CodeQL), "CodeQL");
    assert_eq!(sidebar_view_from_label("CodeQL"), Some(SidebarView::CodeQL));

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let ql = app.sidebar_areas.activity_icons[ActivityIcon::CodeQL];
        let testing = app.sidebar_areas.activity_icons[ActivityIcon::Testing];
        assert!(ql.width > 0, "the QL icon lays out on a tall bar");
        assert_eq!(ql.y, testing.y + testing.height, "directly below Testing");

        left_click(&mut app, ql.x, ql.y);
        assert_eq!(app.sidebar_view, SidebarView::CodeQL);
        term.draw(|f| app.render(f)).unwrap();
        let screen = screen_text(&term).to_lowercase();
        let side = app.last_sidebar_area.expect("the side bar is shown");
        let title_row: String = (side.left()..side.right())
            .map(|x| term.backend().buffer()[(x, side.y)].symbol())
            .collect();
        assert!(
            title_row.to_lowercase().contains("codeql"),
            "the pane's frame:\n{screen}"
        );
        for section in [
            "language",
            "queries",
            "variant analysis",
            "query history",
            "tools",
        ] {
            assert!(
                screen.contains(section),
                "section {section:?} listed:\n{screen}"
            );
        }
        for text in [
            "query your code for bugs",
            "+  add database",
            "from a folder, archive,",
            "try quick query",
            "ast · log · model",
        ] {
            assert!(screen.contains(text), "{text:?} shown:\n{screen}");
        }

        // The first-run card's Add Database button opens the 4-source picker.
        app.focus = Pane::Tree;
        app.codeql.select_action(Action::AddDatabase);
        assert_eq!(
            app.codeql.selected_hit(),
            Some(Hit::Action(Action::AddDatabase))
        );
        press(&mut app, KeyCode::Enter);
        let picker = app.list_picker.as_ref().expect("the sources picker");
        assert_eq!(picker.purpose, ListPurpose::CodeqlDbSource);
        let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "From a folder",
                "From an archive",
                "From a URL (as a zip file)",
                "From GitHub"
            ]
        );
        type_and_enter(&mut app, "GitHub");
        assert!(app.list_picker.is_none());
        let prompt = app.input_prompt.as_ref().expect("the GitHub prompt");
        assert_eq!(
            prompt.purpose,
            InputPurpose::CodeqlDatabase {
                source: CodeqlDbSource::Github
            }
        );
        assert_eq!(prompt.title, "Add CodeQL Database from GitHub");
    });
}

/// #1842: CodeQL is not built in. Until it is added there is no QL icon,
/// no side bar and no CodeQL command in the palette; the signed index offers
/// it under AVAILABLE, adding it brings them, disabling hides its icon and
/// leaves its view, and uninstalling takes them away again.
#[test]
fn codeql_is_added_from_the_index_and_uninstalled_back_to_it() {
    use crate::widgets::command_palette::Command;
    with_codeql_env(|_home, tmp| {
        let summaries = crate::ext_manifest::summaries(crate::ext_manifest::BUNDLED_MANIFESTS);
        assert!(!summaries.iter().any(|s| s.id == "codeql"), "not built in");
        assert_eq!(Command::from_id("show_codeql"), Some(Command::ShowCodeQL));
        assert_eq!(Command::ShowCodeQL.title(), "View: Show CodeQL");
        let (_scratch, croft) = scratch_config(&[]);
        let mut app = App::new(tmp.to_path_buf()).unwrap();
        app.config_dir = croft.clone();
        let codeql_rows = |app: &mut App| -> usize {
            app.open_command_palette();
            let palette = app.command_palette.as_mut().expect("the palette opens");
            palette.set_query("CodeQL");
            let n = palette
                .results
                .iter()
                .filter(|i| i.title().contains("CodeQL"))
                .count();
            app.command_palette = None;
            n
        };
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].width,
            0,
            "no QL icon"
        );
        assert_eq!(codeql_rows(&mut app), 0, "no CodeQL commands");
        app.open_codeql_view();
        assert_ne!(app.sidebar_view, SidebarView::CodeQL);
        assert_eq!(
            app.status,
            "CodeQL is not installed - add it from the Extensions view to show its side bar"
        );
        app.run_command(Command::CodeqlQuickQuery);
        assert_eq!(
            app.status,
            "CodeQL is not installed - add it from the Extensions view"
        );

        let cache = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
        crate::mcp::registry_index::cache_index_for_test(&[
            crate::mcp::registry_index::CODEQL_MANIFEST,
        ]);
        assert!(
            crate::mcp::registry_index::available_summaries(
                &Default::default(),
                &crate::mcp::catalog::installed_ids(&croft.join("extensions")),
            )
            .iter()
            .any(|s| s.id == "codeql")
        );
        add_codeql_in(&croft);
        app.set_sidebar_view(SidebarView::Extensions);
        term.draw(|f| app.render(f)).unwrap();
        assert!(
            app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].width > 0,
            "the QL icon"
        );
        assert!(codeql_rows(&mut app) > 1, "the CodeQL commands");
        app.open_codeql_view();
        assert_eq!(app.sidebar_view, SidebarView::CodeQL);

        // Disabling hides the icon, leaves the view, and blocks reopening until re-enabled.
        app.set_extension_enabled("codeql", false);
        assert_eq!(
            app.sidebar_view,
            SidebarView::Explorer,
            "a disabled feature's view does not stay open"
        );
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].width,
            0,
            "the icon is gone"
        );
        assert!(
            app.sidebar_areas.activity_icons[ActivityIcon::Settings].width > 0,
            "the gear still lays out"
        );
        app.open_codeql_view();
        assert_ne!(
            app.sidebar_view,
            SidebarView::CodeQL,
            "cannot open while disabled"
        );
        assert!(app.status.contains("disabled"), "{}", app.status);
        app.set_extension_enabled("codeql", true);
        term.draw(|f| app.render(f)).unwrap();
        assert!(
            app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].width > 0,
            "re-enabling restores it"
        );
        app.open_codeql_view();
        assert_eq!(app.sidebar_view, SidebarView::CodeQL);

        app.perform_extension_uninstall("codeql");
        assert!(app.status.starts_with("Uninstalled"), "{}", app.status);
        assert!(!croft.join("extensions/codeql").exists());
        assert_eq!(app.sidebar_view, SidebarView::Explorer, "its view closes");
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].width,
            0,
            "the icon goes"
        );
        assert_eq!(codeql_rows(&mut app), 0, "and its commands");
    });
}

/// #1842: CodeQL's language server is registered as soon as CodeQL is added,
/// not at the next launch, and its `.ql` files resolve to their language at
/// once. Turning it off, or removing it, takes the server away the same way.
#[test]
fn adding_codeql_registers_its_language_server_without_a_relaunch() {
    use crate::lsp::Language;
    let (_scratch, croft) = scratch_config(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.reload_lsp_extensions();
    let ql = Language("ql");
    let registered = |app: &App| {
        app.lsp
            .manager
            .as_ref()
            .expect("a language-server manager")
            .server_registered(ql, "codeql")
    };
    assert!(!registered(&app), "not added yet");
    assert_eq!(Language::from_extension("ql"), None);

    add_codeql_in(&croft);
    app.refresh_extensions();
    assert!(registered(&app), "added, its server is registered at once");
    assert_eq!(Language::from_extension("ql"), Some(ql), "and .ql is QL");

    let unopened = tmp.path().join("Unopened.ql");
    let error = || diag(0, 1, crate::lsp::manager::DiagnosticSeverity::Error);
    let stored = app.lsp.diagnostics.entry(unopened.clone()).or_default();
    stored.insert(String::from("codeql"), vec![error()]);
    stored.insert(String::from("Markdown Lint"), vec![error()]);

    app.set_extension_enabled("codeql", false);
    assert!(!registered(&app), "turned off, its server goes");
    let left = |app: &App| {
        let mut keys: Vec<String> = app.lsp.diagnostics[&unopened].keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(left(&app), ["Markdown Lint"], "and what it reported");
    let report = || crate::lsp::manager::DiagnosticsUpdate {
        path: unopened.clone(),
        server: String::from("codeql"),
        diagnostics: vec![error()],
        pulled: false,
    };
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_diagnostics_for_test(report());
    app.drain_lsp_diagnostics();
    assert_eq!(left(&app), ["Markdown Lint"], "nothing would clear it");
    assert_eq!(
        Language::from_extension("ql"),
        Some(ql),
        "a disabled extension keeps its language"
    );
    app.set_extension_enabled("codeql", true);
    assert!(registered(&app), "turned back on, it returns");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_diagnostics_for_test(report());
    app.drain_lsp_diagnostics();
    assert_eq!(left(&app), ["Markdown Lint", "codeql"], "and reports again");

    std::fs::remove_dir_all(croft.join("extensions/codeql")).unwrap();
    app.refresh_extensions();
    assert!(!registered(&app), "removed, its server goes");
    assert_eq!(Language::from_extension("ql"), None, "and so does QL");
}

// ---------------------------------------------------------------------------
// Databases: folder/archive/GitHub import, card picker, sizing, management,
// upgrades/cache cleanup, source-to-workspace, and unused cleanup
// ---------------------------------------------------------------------------

/// #578: Adding folder databases rejects non-databases, persists the list and
/// current selection, computes sizes off the UI thread with caching, switches
/// via the card picker, and supports rename/sort/reveal/remove from both the
/// side bar and command palette (deleting only croft-cached folders).
#[test]
fn codeql_database_card_picker_sizing_and_sidebar_management() {
    use crate::widgets::codeql::{Action, Hit};
    use crate::widgets::command_palette::Command;
    use crate::widgets::input_prompt::{CodeqlDbSource, InputPurpose};
    use crate::widgets::list_picker::ListPurpose;

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());

        // Empty-state refusals.
        app.run_command(Command::CodeqlRemoveDatabase);
        assert!(
            app.status.contains("Select a CodeQL database"),
            "{}",
            app.status
        );
        assert!(app.input_prompt.is_none());
        app.submit_codeql_database(CodeqlDbSource::Folder, &tmp.display().to_string());
        assert!(
            app.status.contains("not a CodeQL database"),
            "{}",
            app.status
        );
        assert!(app.codeql.databases.is_empty());

        // Valid folder DB: persists and computes folder size asynchronously with cache.
        let flask = make_codeql_db(tmp, "flask-db", "python");
        app.tree.refresh_children(0);
        std::fs::write(flask.join("blob.bin"), vec![0u8; 4096]).unwrap();
        app.submit_codeql_database(CodeqlDbSource::Folder, &flask.display().to_string());
        assert!(
            app.status.contains("Added CodeQL database flask-db"),
            "{}",
            app.status
        );
        assert_eq!(app.codeql.databases.len(), 1);
        assert_eq!(app.codeql.current_db, Some(0));
        wait_until(10, 5, "database size walk", || {
            app.sync_explorer_panels();
            app.codeql.db_sizes.contains_key(&flask)
        });
        let size = *app.codeql.db_sizes.get(&flask).expect("the size landed");
        assert!(size >= 4096, "{size}");
        assert!(app.codeql_jobs.size_pending.is_empty());
        app.refresh_codeql_databases();
        assert!(
            app.codeql_jobs.size_pending.is_empty(),
            "a cached size is not walked again"
        );
        assert_eq!(app.codeql.db_sizes.get(&flask), Some(&size));

        // Second DB inside croft's cache dir so remove later deletes its files.
        let cached_root = App::codeql_db_cache_dir().join("gin-cache");
        let cached = make_codeql_db(&cached_root, "gin-db", "go");
        app.submit_codeql_database(CodeqlDbSource::Folder, &cached.display().to_string());
        assert_eq!(app.codeql.current_db, Some(1));

        // Card click opens the database picker; filtering & Enter switches and persists.
        app.run_command(Command::CodeqlFocusSideBar);
        let (x, y) = draw_and_find(&mut app, 120, 44, "◆ gin-db").expect("the card");
        left_click(&mut app, x + 3, y);
        assert_eq!(
            app.codeql.selected_hit(),
            Some(Hit::Action(Action::PickDatabase)),
            "the click selects the name row"
        );
        let picker = app.list_picker.as_ref().expect("the database picker");
        assert_eq!(picker.purpose, ListPurpose::CodeqlDatabase);
        let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["○ flask-db · Python", "● gin-db · Go"]);
        type_and_enter(&mut app, "flask");
        assert!(app.list_picker.is_none());
        assert_eq!(app.codeql.current_db, Some(0), "{}", app.status);
        assert_eq!(app.status, "Current CodeQL database: flask-db");
        assert_eq!(
            crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path()).current,
            Some(0),
            "saved"
        );
        assert!(draw_and_find(&mut app, 120, 44, "◆ flask-db").is_some());
        assert!(
            draw_and_find(&mut app, 120, 44, "Python · ").is_some(),
            "the meta row names the language, then the size"
        );

        // Fresh session restores the persisted list, language, and current selection.
        let mut again = codeql_app(tmp.to_path_buf());
        again.open_codeql_view();
        assert_eq!(again.codeql.databases.len(), 2, "the list persists");
        assert_eq!(again.codeql.current_db, Some(0), "the selection persists");
        assert_eq!(
            again.codeql.databases[0].language.as_deref(),
            Some("python")
        );

        // Enter on the name row opens the picker too.
        app.codeql.select_database_card();
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.list_picker.as_ref().map(|p| &p.purpose),
            Some(&ListPurpose::CodeqlDatabase)
        );
        press(&mut app, KeyCode::Esc);

        // Palette rename & command identity.
        app.run_command(Command::CodeqlRenameDatabase);
        assert_eq!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(&InputPurpose::CodeqlRenameDatabase {
                path: flask.clone()
            })
        );
        app.close_input_prompt();
        assert_eq!(
            Command::from_id("codeql_reveal_database"),
            Some(Command::CodeqlRevealDatabase)
        );
        assert_eq!(
            Command::CodeqlRemoveDatabase.title(),
            "CodeQL: Remove Database"
        );

        // Side bar F2 renames, `s` sorts by name (and palette cycles sort), `e` reveals.
        app.focus = Pane::Tree;
        app.codeql.select_database_card();
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.input_prompt.as_ref().unwrap().value, "flask-db");
        for _ in 0.."flask-db".len() {
            press(&mut app, KeyCode::Backspace);
        }
        type_and_enter(&mut app, "web");
        assert_eq!(app.codeql.databases[0].name, "web", "{}", app.status);
        assert_eq!(
            crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path()).databases[0].name,
            "web",
            "saved"
        );

        press(&mut app, KeyCode::Char('s'));
        let names: Vec<_> = app
            .codeql
            .databases
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(names, ["gin-db", "web"]);
        assert_eq!(app.codeql.db_sort, Some(crate::codeql_db::DbSort::Name));
        assert_eq!(app.codeql.current_db, Some(1), "web is still current");
        assert_eq!(app.codeql.selected_database(), Some(1), "still on web");
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.sidebar_view, SidebarView::Explorer);
        assert_eq!(app.tree.nodes[app.tree.selected].path, flask);
        app.open_codeql_view();
        app.focus = Pane::Tree;
        app.run_command(Command::CodeqlSortDatabases);
        assert_eq!(app.codeql.db_sort, Some(crate::codeql_db::DbSort::Language));

        // Delete on user folder asks first, Esc keeps it, Enter forgets without deleting files.
        app.codeql.select_database_card();
        press(&mut app, KeyCode::Delete);
        assert!(
            app.input_prompt
                .as_ref()
                .unwrap()
                .title
                .contains("folder stays"),
            "the user's own folder is only forgotten"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.codeql.databases.len(), 2, "Esc keeps it");
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.codeql.databases.len(), 1, "{}", app.status);
        assert!(flask.is_dir(), "not croft's to delete");
        assert_eq!(
            app.codeql.selected_hit(),
            Some(Hit::Action(Action::PickDatabase)),
            "stays on the card"
        );
        assert_eq!(app.codeql.current_db, None, "the current one went");

        // Delete on croft-cached database removes its files too.
        app.activate_codeql(Hit::Action(Action::SelectDatabase(0)));
        press(&mut app, KeyCode::Delete);
        assert!(
            app.input_prompt
                .as_ref()
                .unwrap()
                .title
                .contains("files are deleted"),
            "{}",
            app.input_prompt.as_ref().unwrap().title
        );
        press(&mut app, KeyCode::Enter);
        assert!(app.codeql.databases.is_empty(), "{}", app.status);
        assert!(!cached_root.exists(), "the whole cached copy is gone");
        assert_eq!(app.codeql.current_db, None);
    });
}

/// #578, #917: Adding databases from GitHub reports missing `gh`, handles
/// HTTP errors cleanly without leaving partial files, runs downloads off the
/// UI thread one at a time, and archive imports extract under croft's cache.
#[test]
fn codeql_database_import_from_archive_and_github() {
    use crate::widgets::input_prompt::CodeqlDbSource;

    with_codeql_env(|home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        let cache = App::codeql_db_cache_dir();

        // Missing `gh` says how to get it on both lookup and download (#917).
        app.gh_program = tmp.join("missing-gh");
        for (value, context) in [
            (
                "psf/requests",
                "Could not look up psf/requests's CodeQL databases",
            ),
            ("psf/requests python", "Download failed"),
        ] {
            app.submit_codeql_database(CodeqlDbSource::Github, value);
            wait_for_codeql_db_job(&mut app);
            assert_eq!(app.status, format!("{context}: {}", crate::gh::MISSING));
        }
        assert_eq!(
            std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0),
            0,
            "no partial download left in {}",
            cache.display()
        );

        // Failing `gh` reports stderr and leaves no partial files.
        app.gh_program = write_script(
            tmp,
            "gh-fail",
            "#!/bin/sh\necho 'HTTP 404: Not Found' >&2\nexit 1\n",
        );
        app.submit_codeql_database(CodeqlDbSource::Github, "psf/requests python");
        wait_for_codeql_db_job(&mut app);
        assert_eq!(app.status, "Download failed: HTTP 404: Not Found");
        assert!(app.codeql.databases.is_empty());
        assert_eq!(
            std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0),
            0,
            "no partial download left in {}",
            cache.display()
        );

        // Slow `gh` returns immediately, refuses a concurrent second download, and cleans up zip.
        let zip = codeql_db_zip(tmp, "requests-db");
        app.gh_program = slow_fake_gh(tmp, &zip);
        let started = std::time::Instant::now();
        app.submit_codeql_database(CodeqlDbSource::Github, "psf/requests");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the download held the UI for {:?}",
            started.elapsed()
        );
        assert_eq!(
            app.status,
            "Adding the CodeQL database psf/requests\u{2026}"
        );
        assert!(app.codeql.databases.is_empty(), "not there yet");
        app.submit_codeql_database(CodeqlDbSource::Github, "pallets/flask");
        assert_eq!(
            app.status, "Still adding the CodeQL database psf/requests",
            "one download at a time"
        );
        std::fs::write(tmp.join("go"), b"").unwrap();
        wait_for_codeql_db_job(&mut app);
        assert_eq!(app.status, "Added CodeQL database python (python)");
        assert_eq!(app.codeql.databases.len(), 1);
        assert!(
            app.codeql.databases[0].path.starts_with(home),
            "extracted under croft's cache: {}",
            app.codeql.databases[0].path.display()
        );
        let leftovers: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".download.zip"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "the download is removed once unpacked"
        );

        // Archive import extracts under croft's cache.
        let zp = tmp.join("kafka-db.zip");
        write_zip(
            &zp,
            &[("java/codeql-database.yml", b"primaryLanguage: \"java\"\n")],
        );
        app.submit_codeql_database(CodeqlDbSource::Archive, &zp.display().to_string());
        wait_for_codeql_db_job(&mut app);
        assert_eq!(app.codeql.databases.len(), 2, "{}", app.status);
        let entry = &app.codeql.databases[1];
        assert_eq!(entry.language.as_deref(), Some("java"));
        assert!(
            entry.path.starts_with(home),
            "extracted under croft's cache, not beside the archive: {}",
            entry.path.display()
        );
    });
}

/// #578: Database upgrade (`u`) and cache cleanup (`clear`, `trim`, `overlay`)
/// run off the UI thread, surface CLI errors, and mutually exclude one another
/// and active query runs.
#[cfg(unix)]
#[test]
fn codeql_database_upgrade_and_cache_cleanup_jobs() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 0, "");
        app.open_codeql_view();
        app.focus = Pane::Tree;
        select_codeql_database(&mut app, 0);
        let db = tmp.join("dbs/app");
        let calls_log = bin.path().join("codeql-calls.log");

        // Upgrade via `u`: off UI thread, refuses concurrent upgrade & query run.
        let u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE);
        app.handle_codeql_key(u);
        assert_eq!(app.status, "Upgrading CodeQL database app\u{2026}");
        app.handle_codeql_key(u);
        assert_eq!(app.status, "A CodeQL database upgrade is already running");
        app.run_command(Command::CodeqlRunQuery);
        assert_eq!(app.status, "Wait for the CodeQL database upgrade to finish");
        assert!(app.codeql_jobs.run.is_none());
        wait_codeql("the upgrade", || app.drain_codeql_upgrade());
        assert_eq!(app.status, "Upgraded CodeQL database app");
        assert_eq!(
            std::fs::read_to_string(&calls_log).unwrap().trim(),
            format!("database upgrade {}", db.display())
        );

        // Failing upgrade reports CLI error.
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 1, "ERROR: the database is too new");
        app.run_command(Command::CodeqlUpgradeDatabase);
        wait_codeql("the failed upgrade", || app.drain_codeql_upgrade());
        assert_eq!(
            app.status,
            "Could not upgrade CodeQL database app: ERROR: the database is too new"
        );

        // Cache cleanup commands (`clear`, `trim`, `overlay`) interlock with upgrade & query.
        let _ = std::fs::remove_file(&calls_log);
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 0, "");
        app.run_command(Command::CodeqlClearCache);
        assert_eq!(
            app.status,
            "Clearing the cache of CodeQL database app\u{2026}"
        );
        app.run_command(Command::CodeqlUpgradeDatabase);
        assert_eq!(
            app.status,
            "A CodeQL database cache cleanup is already running"
        );
        app.run_command(Command::CodeqlRunQuery);
        assert_eq!(
            app.status,
            "Wait for the CodeQL database cache cleanup to finish"
        );
        wait_codeql("clear cache", || app.drain_codeql_upgrade());
        assert_eq!(app.status, "Cleared the cache of CodeQL database app");

        app.run_command(Command::CodeqlTrimCache);
        wait_codeql("trim cache", || app.drain_codeql_upgrade());
        assert_eq!(app.status, "Trimmed the cache of CodeQL database app");

        app.run_command(Command::CodeqlTrimCacheToOverlay);
        wait_codeql("trim cache to overlay", || app.drain_codeql_upgrade());
        assert_eq!(
            app.status,
            "Trimmed the cache of CodeQL database app to its overlay base"
        );
        let calls = std::fs::read_to_string(&calls_log).unwrap();
        let expected: Vec<String> = ["clear", "trim", "overlay"]
            .iter()
            .map(|m| format!("database cleanup --cache-cleanup={m} {}", db.display()))
            .collect();
        assert_eq!(calls.lines().collect::<Vec<_>>(), expected);

        app.codeql_jobs.program = fake_codeql(bin.path(), "", 1, "ERROR: the cache is locked");
        app.run_command(Command::CodeqlTrimCache);
        wait_codeql("failed cache cleanup", || app.drain_codeql_upgrade());
        assert_eq!(
            app.status,
            "Could not clean up the cache of CodeQL database app: ERROR: the cache is locked"
        );

        // While a query runs, both upgrade and cache cleanup wait their turn.
        app.codeql_jobs.program = fake_codeql(bin.path(), "col0\n1\n", 0, "");
        app.run_command(Command::CodeqlRunQuery);
        assert!(app.codeql_jobs.run.is_some());
        app.run_command(Command::CodeqlUpgradeDatabase);
        assert_eq!(
            app.status,
            "Wait for the CodeQL query run to finish before upgrading"
        );
        assert!(app.codeql_jobs.upgrade.is_none());
        app.run_command(Command::CodeqlClearCache);
        assert_eq!(
            app.status,
            "Wait for the CodeQL query run to finish before cleaning up the cache"
        );
        assert!(app.codeql_jobs.upgrade.is_none());
        wait_for_codeql(&mut app);

        assert_eq!(
            Command::from_id("codeql_upgrade_database"),
            Some(Command::CodeqlUpgradeDatabase)
        );
        assert_eq!(
            Command::CodeqlUpgradeDatabase.title(),
            "CodeQL: Upgrade Database"
        );
        assert_eq!(
            Command::from_id("codeql_trim_cache_to_overlay_base"),
            Some(Command::CodeqlTrimCacheToOverlay)
        );
    });
}

/// #578: "CodeQL: Add Database Source to Workspace" adds a `src` folder
/// directly, extracts `src.zip` once into croft's cache (again when `src.zip`
/// changes), and reports bare databases.
#[test]
fn a_codeql_databases_source_is_added_to_the_workspace() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let folder_db = make_codeql_db(&tmp.join("dbs"), "folder", "go");
        std::fs::create_dir_all(folder_db.join("src/proj")).unwrap();
        std::fs::write(folder_db.join("src/proj/main.go"), "package main\n").unwrap();
        let zip_db = make_codeql_db(&tmp.join("dbs"), "zipped", "go");
        write_zip(
            &zip_db.join("src.zip"),
            &[("proj/main.go", b"package main\n")],
        );
        let bare_db = make_codeql_db(&tmp.join("dbs"), "bare", "go");
        let mut store = crate::codeql_db::DatabaseStore::default();
        for db in [&folder_db, &zip_db, &bare_db] {
            store.add(db).unwrap();
        }
        store.current = Some(0);
        store.save(&App::codeql_db_store_path()).unwrap();
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut app = codeql_app(ws);
        app.workspace_folders_path = tmp.join("folders.json");
        let has_root =
            |app: &App, p: &Path| app.roots.iter().any(|r| r == p.canonicalize().unwrap());

        app.run_command(Command::CodeqlAddDatabaseSource);
        app.settle_workspace_load();
        assert_eq!(
            app.status,
            "Added the source of CodeQL database folder to the workspace"
        );
        assert!(has_root(&app, &folder_db.join("src")));
        app.run_command(Command::CodeqlAddDatabaseSource);
        app.settle_workspace_load();
        assert_eq!(
            app.status,
            "The source of CodeQL database folder is already in the workspace"
        );

        app.open_codeql_view();
        app.focus = Pane::Tree;
        select_codeql_database(&mut app, 1);
        let w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        assert_eq!(
            app.status,
            "Added the source of CodeQL database zipped to the workspace"
        );
        let extracted = App::codeql_source_cache_dir().join(crate::codeql_db::source_cache_name(
            &zip_db,
            &zip_db.join("src.zip"),
        ));
        assert_eq!(
            std::fs::read_to_string(extracted.join("proj/main.go")).unwrap(),
            "package main\n"
        );
        assert!(has_root(&app, &extracted));

        // Extracted once: adding it again reuses the folder as it is.
        std::fs::write(extracted.join("mine.txt"), "kept").unwrap();
        app.remove_workspace_folder(extracted.canonicalize().unwrap());
        assert!(!has_root(&app, &extracted));
        app.set_sidebar_view(SidebarView::CodeQL);
        app.focus = Pane::Tree;
        select_codeql_database(&mut app, 1);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        assert!(has_root(&app, &extracted));
        assert!(extracted.join("mine.txt").exists());

        // Replacing `src.zip` extracts afresh and leaves the earlier one.
        app.remove_workspace_folder(extracted.canonicalize().unwrap());
        write_zip(
            &zip_db.join("src.zip"),
            &[("proj/main.go", b"package main // v2\n")],
        );
        app.set_sidebar_view(SidebarView::CodeQL);
        app.focus = Pane::Tree;
        select_codeql_database(&mut app, 1);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        let fresh = App::codeql_source_cache_dir().join(crate::codeql_db::source_cache_name(
            &zip_db,
            &zip_db.join("src.zip"),
        ));
        assert_ne!(fresh, extracted);
        assert_eq!(
            std::fs::read_to_string(fresh.join("proj/main.go")).unwrap(),
            "package main // v2\n"
        );
        assert!(has_root(&app, &fresh));
        assert!(extracted.is_dir(), "it may be open in another window");
        // A result opens in the source of the archive that is there now, also
        // when that is the first one again.
        let opened = |app: &App| {
            app.codeql_source_file(Path::new("/proj/main.go"), Some(&zip_db))
                .unwrap()
        };
        std::fs::write(extracted.join("later.txt"), "newer").unwrap();
        // The next croft reads it from the notes on disk.
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the note of the added source",
            || {
                let known = std::mem::take(&mut app.codeql_jobs.sources_added);
                let noted = opened(&app) == fresh.join("proj/main.go");
                app.codeql_jobs.sources_added = known;
                noted
            },
        );
        // From here on no note gets to disk, and results open right all the
        // same.
        let (stuck, _requests) = std::sync::mpsc::channel();
        let (_answers, none) = std::sync::mpsc::channel();
        app.codeql_jobs.source_notes = Some(crate::jobs::Worker::from_channels(stuck, none));
        assert_eq!(opened(&app), fresh.join("proj/main.go"));
        write_zip(
            &zip_db.join("src.zip"),
            &[("proj/main.go", b"package main\n")],
        );
        app.set_sidebar_view(SidebarView::CodeQL);
        app.focus = Pane::Tree;
        select_codeql_database(&mut app, 1);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        std::fs::write(fresh.join("later.txt"), "newer").unwrap();
        assert_eq!(opened(&app), extracted.join("proj/main.go"));
        // A source already in the workspace is not added again.
        write_zip(
            &zip_db.join("src.zip"),
            &[("proj/main.go", b"package main // v2\n")],
        );
        select_codeql_database(&mut app, 1);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        assert!(app.status.contains("already in"), "{}", app.status);
        assert_eq!(opened(&app), extracted.join("proj/main.go"));
        // An extraction whose load was cancelled is not the one they open in.
        let v3: &[(&str, &[u8])] = &[("proj/main.go", b"package main // v3\n")];
        write_zip(&zip_db.join("src.zip"), v3);
        select_codeql_database(&mut app, 1);
        app.handle_codeql_key(w);
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the source to be extracted",
            || !matches!(app.workspace_loader.poll(), crate::jobs::Poll::Pending),
        );
        assert!(app.cancel_workspace_load());
        let cancelled = App::codeql_source_cache_dir().join(crate::codeql_db::source_cache_name(
            &zip_db,
            &zip_db.join("src.zip"),
        ));
        assert!(cancelled.is_dir());
        let note = cancelled.with_added_extension("added");
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "");
        assert_eq!(opened(&app), extracted.join("proj/main.go"));
        // Nor is a file missing from it looked for in the others.
        std::fs::write(cancelled.join("proj/new.go"), "").unwrap();
        std::fs::write(fresh.join("proj/new.go"), "").unwrap();
        let new = Path::new("/proj/new.go");
        assert_eq!(app.codeql_source_file(new, Some(&zip_db)), None);
        assert_eq!(app.codeql_source_file(new, None), None);
        // AST and CFG views refuse a file from another archive's source.
        let db = store.databases[1].clone();
        let current = |dir: &Path| {
            App::check_codeql_source_is_current(&db, &dir.join("proj/main.go")).is_ok()
        };
        assert!(current(&cancelled) && !current(&extracted));
        // Preparing an archive another croft has just added leaves its note.
        std::fs::remove_dir_all(&cancelled).unwrap();
        std::fs::write(&note, "7").unwrap();
        App::prepare_codeql_source(&db).unwrap();
        assert!(cancelled.is_dir());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "7");
        assert!(!current(&fresh.canonicalize().unwrap()));
        assert!(current(tmp));

        select_codeql_database(&mut app, 2);
        app.handle_codeql_key(w);
        app.settle_workspace_load();
        assert_eq!(
            app.status,
            "CodeQL database bare has no src folder or src.zip"
        );
        assert_eq!(
            Command::CodeqlAddDatabaseSource.title(),
            "CodeQL: Add Database Source to Workspace"
        );
    });
}

/// #578: "CodeQL: Delete Unused Databases" removes only cached copies without
/// history runs, preserving current, outside, path-matched renamed, legacy
/// name-matched (pinning their path on rename), and ambiguous same-named copies.
#[test]
fn deleting_unused_codeql_databases_preserves_used_renamed_and_ambiguous_ones() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::input_prompt::InputPurpose;

    with_codeql_env(|_home, tmp| {
        let cache = App::codeql_db_cache_dir();
        let cached = |name: &str| make_codeql_db(&cache.join(name), name, "go");
        let used = cached("used");
        let legacy = cached("legacy");
        let current = cached("current");
        let stale_a = cached("stale-a");
        let stale_b = cached("stale-b");
        let outside = make_codeql_db(tmp, "outside", "go");
        let dup_one = make_codeql_db(&cache.join("one"), "dup", "go");
        let dup_two = make_codeql_db(&cache.join("two"), "dup", "go");
        let mut store = crate::codeql_db::DatabaseStore::default();
        for db in [
            &used, &legacy, &current, &stale_a, &stale_b, &outside, &dup_one, &dup_two,
        ] {
            store.add(db).unwrap();
        }
        store.rename(0, "used, renamed").unwrap();
        store.current = Some(2);
        store.save(&App::codeql_db_store_path()).unwrap();

        let mut history = crate::codeql_query::History::default();
        for (output, name, path) in [
            (used.join("unused-output.csv"), "used", Some(used.clone())),
            (legacy.join("unused-output.csv"), "legacy", None),
            (tmp.join("dup-r.csv"), "dup", None),
        ] {
            history.push(crate::codeql_query::HistoryEntry {
                query: tmp.join("q.ql"),
                database: name.to_string(),
                database_path: path,
                started: 1,
                seconds: 1,
                status: crate::codeql_query::RunStatus::Succeeded,
                output,
                name: None,
                results: None,
            });
        }
        history.save(&App::codeql_history_path()).unwrap();

        let mut app = codeql_app(tmp.to_path_buf());
        // Renaming a uniquely named legacy database pins its history entry to its path.
        app.submit_rename_codeql_database(&legacy, "legacy, renamed");
        // Renaming one of two same-named databases leaves history unpinned and protects both.
        app.submit_rename_codeql_database(&dup_one, "dup, renamed");
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        assert!(history.entries.iter().any(
            |e| e.database == "legacy" && e.database_path.as_deref() == Some(legacy.as_path())
        ));
        assert!(
            history
                .entries
                .iter()
                .any(|e| e.database == "dup" && e.database_path.is_none()),
            "ambiguous: not pinned to either"
        );

        app.run_command(Command::CodeqlDeleteUnusedDatabases);
        let prompt = app.input_prompt.as_ref().expect("asks first");
        assert_eq!(prompt.title, "Delete 2 unused CodeQL databases?");
        assert_eq!(
            prompt.purpose,
            InputPurpose::CodeqlDeleteUnusedDatabases {
                paths: vec![stale_a.clone(), stale_b.clone()]
            }
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status, "Deleted 2 unused CodeQL databases");

        let store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        let names: Vec<&str> = store.databases.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "used, renamed",
                "legacy, renamed",
                "current",
                "outside",
                "dup, renamed",
                "dup",
            ]
        );
        assert_eq!(store.current, Some(2), "still the current one");
        assert!(!cache.join("stale-a").exists() && !cache.join("stale-b").exists());
        for kept in [&used, &legacy, &current, &outside, &dup_one, &dup_two] {
            assert!(kept.exists(), "{}", kept.display());
        }

        app.run_command(Command::CodeqlDeleteUnusedDatabases);
        assert!(app.input_prompt.is_none());
        assert_eq!(app.status, "There are no unused CodeQL databases to delete");
        assert_eq!(
            Command::from_id("codeql_delete_unused_databases"),
            Some(Command::CodeqlDeleteUnusedDatabases)
        );
    });
}

// ---------------------------------------------------------------------------
// Query history, results export, table walk, compare, result sets, and alerts
// ---------------------------------------------------------------------------

/// #578: Query history palette commands act on the selected or newest run
/// (even when sorted by name), Focus Side Bar takes keyboard focus, and side
/// bar keys rename, sort, view query, open results directory, and delete
/// (preserving outside files and refusing running entries).
#[test]
fn codeql_query_history_sidebar_and_palette_management() {
    use crate::codeql_query::{HistSort, RunStatus};
    use crate::widgets::command_palette::Command;
    use crate::widgets::input_prompt::InputPurpose;

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        app.config_dir = tmp.join("config");
        assert_eq!(
            Command::from_id("codeql_focus_side_bar"),
            Some(Command::CodeqlFocusSideBar)
        );
        assert_eq!(
            Command::CodeqlFocusSideBar.title(),
            "CodeQL: Focus Side Bar"
        );
        assert_eq!(
            Command::from_id("codeql_remove_history"),
            Some(Command::CodeqlRemoveHistory)
        );
        assert_eq!(Command::CodeqlViewQuery.title(), "CodeQL: View Query");

        // Empty history refusals.
        app.run_command(Command::CodeqlRemoveHistory);
        assert!(
            app.status.contains("no CodeQL query history"),
            "{}",
            app.status
        );
        assert!(app.input_prompt.is_none());
        app.run_command(Command::CodeqlOpenResultsDirectory);
        assert_eq!(app.status, "No CodeQL query has run yet");

        let cached = App::codeql_results_dir().join("200-a");
        let elsewhere = tmp.join("elsewhere");
        seed_codeql_history(
            tmp,
            &[
                (
                    "c.ql",
                    50,
                    RunStatus::Running,
                    App::codeql_results_dir().join("50-c/results.csv"),
                ),
                (
                    "b.ql",
                    100,
                    RunStatus::Succeeded,
                    elsewhere.join("results.csv"),
                ),
                (
                    "a.ql",
                    200,
                    RunStatus::Succeeded,
                    cached.join("results.csv"),
                ),
            ],
        );
        app.focus = Pane::Editor;
        app.run_command(Command::CodeqlFocusSideBar);
        assert_eq!(app.sidebar_view, SidebarView::CodeQL);
        assert!(app.focus == Pane::Tree, "the side bar takes the keys");
        assert_eq!(app.codeql.history.len(), 3);
        assert_eq!(app.codeql.history[0].name, "a.ql", "newest first");

        // Nothing selected in Query History: palette picks the newest run.
        app.run_command(Command::CodeqlOpenResultsDirectory);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(cached.join("results.csv").as_path())
        );
        // Selecting a row makes palette commands act on it instead.
        app.codeql.select_history(1);
        app.run_command(Command::CodeqlOpenResultsDirectory);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(elsewhere.join("results.csv").as_path()),
            "{}",
            app.status
        );
        app.run_command(Command::CodeqlViewQuery);
        assert_eq!(app.editor.path.as_deref(), Some(tmp.join("b.ql").as_path()));

        // F2 renames, starting from the query's name.
        app.focus = Pane::Tree;
        app.codeql.select_history(0);
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.input_prompt.as_ref().unwrap().value, "a.ql");
        for _ in 0.."a.ql".len() {
            press(&mut app, KeyCode::Backspace);
        }
        type_and_enter(&mut app, "zeta");
        assert_eq!(app.codeql.history[0].name, "zeta", "{}", app.status);

        // `s` sorts history by name without touching databases; selection follows.
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.codeql.history_sort, HistSort::Name);
        assert_eq!(app.codeql.db_sort, None, "databases untouched");
        assert_eq!(app.codeql.history[0].name, "b.ql");
        assert_eq!(app.codeql.selected_history(), Some(2), "still on zeta");
        assert_eq!(
            crate::codeql_query::History::load(&App::codeql_history_path()).sort_by,
            HistSort::Name,
            "the order is saved"
        );

        // `v` opens the query; `o` opens the results in their cache folder.
        press(&mut app, KeyCode::Char('v'));
        assert_eq!(app.editor.path.as_deref(), Some(tmp.join("a.ql").as_path()));
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(
            app.editor.path.as_deref(),
            Some(cached.join("results.csv").as_path())
        );
        assert!(app.status.contains("Results directory"), "{}", app.status);

        // Sorted by name so newest isn't row 0: palette with no history selected still picks newest.
        app.codeql.selected = 0;
        app.run_command(Command::CodeqlRenameHistory);
        assert_eq!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(&InputPurpose::CodeqlRenameHistory {
                output: cached.join("results.csv")
            })
        );
        app.close_input_prompt();
        app.run_command(Command::CodeqlViewQuery);
        assert_eq!(app.editor.path.as_deref(), Some(tmp.join("a.ql").as_path()));

        // A run in flight is not removed.
        app.focus = Pane::Tree;
        app.codeql.select_history(1);
        press(&mut app, KeyCode::Delete);
        assert!(app.input_prompt.is_none());
        assert!(app.status.contains("still running"), "{}", app.status);

        // Delete asks first; Esc keeps it; results outside croft's cache stay on disk.
        app.codeql.select_history(0);
        press(&mut app, KeyCode::Delete);
        assert!(
            app.input_prompt
                .as_ref()
                .unwrap()
                .title
                .contains("stay on disk"),
            "{}",
            app.input_prompt.as_ref().unwrap().title
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.codeql.history.len(), 3, "Esc keeps it");
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.codeql.history.len(), 2, "{}", app.status);
        assert!(
            elsewhere.join("results.csv").is_file(),
            "not croft's to delete"
        );
        assert_eq!(app.codeql.selected_history(), Some(0), "stays in the list");

        // Croft's own results folder goes with its entry.
        app.codeql.select_history(1);
        press(&mut app, KeyCode::Delete);
        assert!(
            app.input_prompt
                .as_ref()
                .unwrap()
                .title
                .contains("results are deleted"),
            "{}",
            app.input_prompt.as_ref().unwrap().title
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.codeql.history.len(), 1, "{}", app.status);
        assert!(!cached.exists(), "the run's folder is gone");
        assert!(
            App::codeql_results_dir().join("50-c").is_dir(),
            "only that run's folder"
        );

        // Palette sort cycles history sort order too.
        app.run_command(Command::CodeqlSortHistory);
        assert_eq!(app.codeql.history_sort, HistSort::Status);
    });
}

/// #578: Space expands a history row so clicking its Export chip opens the
/// export prompt for that run (Left folds it), and exporting skips failed runs,
/// refuses overwrites and dangling symlinks, and handles missing source files.
#[test]
fn codeql_results_export_chip_and_file_safety() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::command_palette::Command;
    use crate::widgets::input_prompt::{CodeqlDbSource, InputPurpose};

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        app.run_command(Command::CodeqlExportResults);
        assert_eq!(
            app.status,
            "There is no successful CodeQL query run to export"
        );
        assert!(app.input_prompt.is_none());

        // Sidebar history expansion + Export chip.
        let out = |n: &str| App::codeql_results_dir().join(format!("{n}/results.csv"));
        seed_codeql_history(
            tmp,
            &[
                ("old.ql", 100, RunStatus::Succeeded, out("100-old")),
                ("new.ql", 200, RunStatus::Succeeded, out("200-new")),
            ],
        );
        let db = make_codeql_db(tmp, "app", "python");
        app.submit_codeql_database(CodeqlDbSource::Folder, &db.display().to_string());
        app.run_command(Command::CodeqlFocusSideBar);
        app.codeql.select_history(1);
        press(&mut app, KeyCode::Char(' '));
        assert!(app.codeql.is_expanded(1));
        assert!(app.input_prompt.is_none() && app.list_picker.is_none());
        app.codeql.select_history(0);
        let (x, y) = draw_and_find(&mut app, 120, 44, "↓ Export").expect("the chip");
        left_click(&mut app, x, y);
        let prompt = app.input_prompt.as_ref().expect("the export prompt");
        assert_eq!(
            prompt.purpose,
            InputPurpose::CodeqlExportResults {
                output: out("100-old")
            }
        );
        assert_eq!(prompt.title, "Export the results of old.ql");
        assert_eq!(app.codeql.selected_history(), Some(1), "its row selected");
        app.close_input_prompt();
        app.focus = Pane::Tree;
        press(&mut app, KeyCode::Left);
        assert!(!app.codeql.is_expanded(1));

        // Palette Export skips newer failed runs and never overwrites existing targets.
        seed_codeql_history(
            tmp,
            &[
                ("q.ql", 2, RunStatus::Succeeded, out("2-q")),
                (
                    "r.ql",
                    5,
                    RunStatus::Failed(String::from("x")),
                    App::codeql_results_dir().join("5-r/results.sarif"),
                ),
            ],
        );
        app.codeql.selected = 0;
        app.run_command(Command::CodeqlExportResults);
        let dest = app.workspace_root().join("q-results.csv");
        assert_eq!(
            app.input_prompt.as_ref().expect("the prompt opens").value,
            dest.display().to_string()
        );
        app.submit_input_prompt();
        assert_eq!(
            app.status,
            format!("Exported results to {}", dest.display())
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "col0\n1\n");

        std::fs::write(&dest, "mine").unwrap();
        app.run_command(Command::CodeqlExportResults);
        app.submit_input_prompt();
        assert_eq!(
            app.status,
            format!(
                "{} already exists; export the results to a new file",
                dest.display()
            )
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "mine");

        #[cfg(unix)]
        {
            let link = app.workspace_root().join("link.csv");
            let target = app.workspace_root().join("nowhere.csv");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            app.run_command(Command::CodeqlExportResults);
            app.input_prompt.as_mut().unwrap().value = link.display().to_string();
            app.submit_input_prompt();
            assert!(app.status.contains("already exists"), "{}", app.status);
            assert!(!target.exists(), "the link's target was not created");
        }

        let fresh = app.workspace_root().join("fresh.csv");
        app.run_command(Command::CodeqlExportResults);
        app.input_prompt.as_mut().unwrap().value = fresh.display().to_string();
        std::fs::remove_file(out("2-q")).unwrap();
        app.submit_input_prompt();
        assert!(
            app.status.starts_with("Could not read the results at "),
            "{}",
            app.status
        );
        assert!(!fresh.exists(), "no file was created for a failed export");
        assert_eq!(
            Command::from_id("codeql_export_results"),
            Some(Command::CodeqlExportResults)
        );
    });
}

/// #578: Result-set picker selects among decoded CSVs, Compare Results writes
/// differing rows to a diff CSV, and walking a results table opens each
/// entity's code even after focus moves to the editor or the table is sorted.
#[test]
fn codeql_results_table_walk_compare_and_result_set_picker() {
    use crate::codeql_query::{CellLoc, RowLocs, RunStatus};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        app.run_command(Command::CodeqlResultsDown);
        assert_eq!(app.status, "Open a CodeQL results table first");
        app.run_command(Command::CodeqlShowResultSet);
        assert_eq!(app.status, "No CodeQL query has run yet");

        // Single run: neither Compare nor Result Set picker has a second target.
        let out = |n: &str| App::codeql_results_dir().join(n).join("results.csv");
        seed_codeql_history(tmp, &[("q.ql", 1, RunStatus::Succeeded, out("1-q"))]);
        app.run_command(Command::CodeqlCompareResults);
        assert_eq!(
            app.status,
            "There is no earlier successful run of q.ql to compare with"
        );
        app.run_command(Command::CodeqlShowResultSet);
        assert_eq!(app.status, "q.ql has one result set");

        // Second result set opens the picker.
        let calls = out("1-q").with_file_name("results-calls.csv");
        std::fs::write(&calls, "c,s\nx,y\n").unwrap();
        app.run_command(Command::CodeqlShowResultSet);
        let picker = app.list_picker.as_ref().expect("the picker opens");
        assert_eq!(picker.title, "Result sets of q.ql");
        let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["#select", "calls"]);
        app.list_picker.as_mut().unwrap().selected = 1;
        app.confirm_list_picker();
        assert_eq!(app.editor.path.as_deref(), Some(calls.as_path()));
        assert_eq!(app.status, "Result set calls");

        // Compare two runs' CSV tables.
        seed_codeql_history(
            tmp,
            &[
                ("q.ql", 1, RunStatus::Succeeded, out("1-q")),
                ("q.ql", 2, RunStatus::Succeeded, out("2-q")),
            ],
        );
        for (dir, body) in [("1-q", "f\na\nb\n"), ("2-q", "f\nb\nc\n")] {
            std::fs::create_dir_all(out(dir).parent().unwrap()).unwrap();
            std::fs::write(out(dir), body).unwrap();
        }
        app.run_command(Command::CodeqlCompareResults);
        assert_eq!(app.status, "2 rows differ between the runs");
        let compared = out("2-q").with_file_name("compare-1.csv");
        assert_eq!(app.editor.path.as_deref(), Some(compared.as_path()));
        let text = std::fs::read_to_string(&compared).unwrap();
        assert!(text.starts_with("run,f\n"), "{text}");
        assert!(text.contains(",a\n") && text.contains(",c\n"), "{text}");

        // Results table walking into source code, including after sorting.
        let src = tmp.join("app.py");
        std::fs::write(&src, "a = 1\nb = 2\ndef f():\n    pass\n").unwrap();
        let csv = tmp.join("results.csv");
        std::fs::write(
            &csv,
            "\"x\",\"n\"\n\"Name b\",\"2\"\n\"Function f\",\"3\"\n\"plain\",\"9\"\n",
        )
        .unwrap();
        let at = |line: u32, column: u32| {
            Some(CellLoc {
                path: src.clone(),
                line,
                column,
            })
        };
        let rows = vec![
            RowLocs {
                cells: vec!["Name b".into(), "2".into()],
                locs: vec![at(2, 1), None],
            },
            RowLocs {
                cells: vec!["Function f".into(), "3".into()],
                locs: vec![at(3, 5), None],
            },
            RowLocs {
                cells: vec!["plain".into(), "9".into()],
                locs: vec![None, None],
            },
        ];
        std::fs::write(
            crate::codeql_query::locations_path(&csv),
            serde_json::to_string(&rows).unwrap(),
        )
        .unwrap();
        app.editor.open(&csv).unwrap();

        app.run_command(Command::CodeqlResultsDown);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(src.as_path()),
            "{}",
            app.status
        );
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 4));
        app.run_command(Command::CodeqlResultsUp);
        assert_eq!(app.editor.cursor_row, 1, "{}", app.status);
        app.run_command(Command::CodeqlResultsRight);
        assert_eq!(app.editor.cursor_row, 1, "{}", app.status);
        app.run_command(Command::CodeqlResultsDown);
        app.run_command(Command::CodeqlResultsDown);
        assert_eq!(app.status, "Result 3 has no location");

        // Sorted descending (plain, Name b, Function f), Down still maps to Name b.
        app.editor.open(&csv).unwrap();
        let data = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        data.cur_col = 0;
        data.sort_by_column(0);
        data.sort_by_column(0);
        data.cur_row = 0;
        app.run_command(Command::CodeqlResultsDown);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(src.as_path()),
            "{}",
            app.status
        );
        assert_eq!(app.editor.cursor_row, 1, "Name b is on line 2");
    });
}

/// #578: Query History's View Alerts (SARIF/CSV) and View Results (CSV) open
/// raw SARIF JSON, interpret alerts via CLI, decode kept BQRS, and handle
/// table runs cleanly.
#[cfg(unix)]
#[test]
fn an_alert_runs_alerts_and_raw_results_open_as_csv_or_sarif_text() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        app.codeql_jobs.program = fake_codeql(
            bin.path(),
            "\"Calls\",,\"warning\",\"A call.\",\"/app.py\",\"4\",\"5\",\"4\",\"18\"\n",
            0,
            "",
        );
        let table = App::codeql_results_dir().join("1-t/results.csv");
        let alerts = App::codeql_results_dir().join("2-a/results.sarif");
        seed_codeql_history(
            tmp,
            &[
                ("t.ql", 1, RunStatus::Succeeded, table.clone()),
                ("Alert.ql", 2, RunStatus::Succeeded, alerts.clone()),
            ],
        );
        std::fs::write(&alerts, r#"{"version":"2.1.0","runs":[]}"#).unwrap();

        app.run_command(Command::CodeqlViewAlertsSarif);
        assert_eq!(app.status, "Alerts of Alert.ql (SARIF)");
        assert_eq!(app.editor.path.as_deref(), Some(alerts.as_path()));
        assert!(app.editor.sarif.is_none(), "the JSON, not the viewer");
        assert_eq!(app.editor.lines[0], r#"{"version":"2.1.0","runs":[]}"#);

        app.run_command(Command::CodeqlViewAlertsCsv);
        wait_codeql("alerts CSV", || app.drain_codeql_doc());
        assert_eq!(app.status, "Alerts of Alert.ql (CSV)");
        let csv = alerts.with_file_name("alerts.csv");
        assert_eq!(app.editor.path.as_deref(), Some(csv.as_path()));
        let calls = std::fs::read_to_string(bin.path().join("codeql-calls.log")).unwrap();
        assert_eq!(
            calls.lines().last().unwrap(),
            format!(
                "database interpret-results --format=csv --output={} {} {}",
                csv.display(),
                tmp.join("dbs/app").display(),
                tmp.join("Alert.ql").display()
            )
        );

        app.run_command(Command::CodeqlViewResultsCsv);
        assert_eq!(
            app.status,
            "The database no longer keeps the results of Alert.ql"
        );
        let kept = tmp.join("dbs/app/results/me/q/Alert.bqrs");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "").unwrap();
        app.run_command(Command::CodeqlViewResultsCsv);
        wait_codeql("raw results CSV", || app.drain_codeql_doc());
        assert_eq!(app.status, "Results of Alert.ql (CSV)");
        assert_eq!(
            app.editor.path.as_deref(),
            Some(alerts.with_file_name("raw-results.csv").as_path())
        );

        app.open_codeql_view();
        app.codeql.select_history(1);
        app.run_command(Command::CodeqlViewAlertsCsv);
        assert_eq!(
            app.status,
            "t.ql did not produce alerts; its results are a table"
        );
        app.run_command(Command::CodeqlViewResultsCsv);
        assert_eq!(app.editor.path.as_deref(), Some(table.as_path()));
    });
}

// ---------------------------------------------------------------------------
// Evaluator logs, query logs, performance compare, packs, quick query, help, qlref
// ---------------------------------------------------------------------------

/// #578: Raw and summarised evaluator logs (`generate log-summary --format=text`
/// cached on disk), newest query log in the run's logs folder, and `--logdir=`
/// passed on query execution.
#[cfg(unix)]
#[test]
fn codeql_evaluator_and_query_logs_open_raw_summary_and_newest() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_app(tmp.to_path_buf());
        let out = App::codeql_results_dir().join("1-q").join("results.csv");
        seed_codeql_history(tmp, &[("q.ql", 1, RunStatus::Succeeded, out.clone())]);

        // Missing evaluator & query logs are reported cleanly.
        app.run_command(Command::CodeqlShowEvaluatorLog);
        assert_eq!(app.status, "q.ql has no evaluator log");
        app.run_command(Command::CodeqlShowQueryLog);
        assert_eq!(app.status, "q.ql has no query log");

        // Raw evaluator log opens directly; summary runs CLI once and caches result.
        let log = crate::codeql_query::evaluator_log(&out);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "{\"type\":\"LOG_HEADER\"}\n").unwrap();
        app.run_command(Command::CodeqlShowEvaluatorLog);
        assert_eq!(app.editor.path.as_deref(), Some(log.as_path()));

        app.codeql_jobs.program = fake_codeql_with(
            bin.path(),
            "",
            "[ \"$1\" = generate ] && echo 'Summary' > \"$5\"",
        );
        app.run_command(Command::CodeqlShowEvaluatorLogSummary);
        assert_eq!(app.status, "Summarising the evaluator log\u{2026}");
        wait_codeql("the evaluator log summary", || {
            app.drain_codeql_log_summary()
        });
        let summary = crate::codeql_query::evaluator_log_summary(&out);
        assert_eq!(app.status, "Opened the evaluator log summary");
        assert_eq!(app.editor.path.as_deref(), Some(summary.as_path()));
        let calls = std::fs::read_to_string(bin.path().join("codeql-calls.log")).unwrap();
        assert_eq!(
            calls.trim(),
            format!(
                "generate log-summary --format=text {} {}",
                log.display(),
                summary.display()
            )
        );
        app.run_command(Command::CodeqlShowEvaluatorLogSummary);
        assert!(app.codeql_jobs.log_summary.is_none());
        assert_eq!(app.editor.path.as_deref(), Some(summary.as_path()));
        assert_eq!(
            Command::from_id("codeql_show_evaluator_log_summary"),
            Some(Command::CodeqlShowEvaluatorLogSummary)
        );

        // Query log picks the newest `.log` file, ignoring non-`.log` files.
        let logs = crate::codeql_query::query_log_dir(&out);
        std::fs::create_dir_all(&logs).unwrap();
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        for (name, secs) in [
            ("execute-new.log", 20),
            ("execute-old.log", 10),
            ("x.txt", 30),
        ] {
            let f = std::fs::File::create(logs.join(name)).unwrap();
            f.set_modified(at(secs)).unwrap();
        }
        app.run_command(Command::CodeqlShowQueryLog);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(logs.join("execute-new.log").as_path())
        );
        assert_eq!(
            Command::from_id("codeql_show_query_log"),
            Some(Command::CodeqlShowQueryLog)
        );

        // A real query run passes `--logdir` pointing to its own log directory.
        let bin2 = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "import rust\nselect 1");
        app.codeql_jobs.program = fake_codeql(bin2.path(), "", 0, "");
        app.run_command(Command::CodeqlRunQuery);
        wait_for_codeql(&mut app);
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        let run = &history.entries[history.newest().unwrap()];
        let calls = std::fs::read_to_string(bin2.path().join("codeql-calls.log")).unwrap();
        let logdir = format!(
            "--logdir={}",
            crate::codeql_query::query_log_dir(&run.output).display()
        );
        assert!(calls.starts_with("query run "), "{calls}");
        assert!(calls.contains(&logdir), "{calls}");
    });
}

/// #578: Evaluator Log Viewer parses `--format=predicates` into a folded
/// editor/side-bar predicate tree (cached on disk, reporting CLI errors), and
/// Compare Performance diffs two runs' predicate timings side by side.
#[cfg(unix)]
#[test]
fn codeql_evaluator_log_viewer_and_performance_comparison() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::codeql::{Action, Hit, Line};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_app(tmp.to_path_buf());
        let out = App::codeql_results_dir().join("1-q").join("results.csv");
        seed_codeql_history(tmp, &[("q.ql", 1, RunStatus::Succeeded, out.clone())]);

        // Evaluator Log Viewer: missing log, generated tree, side bar tree, cache, CLI failure.
        app.run_command(Command::CodeqlShowEvaluatorLogViewer);
        assert_eq!(app.status, "q.ql has no evaluator log");
        assert!(app.codeql_jobs.log_viewer.is_none());

        let log = crate::codeql_query::evaluator_log(&out);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "{\"type\":\"LOG_HEADER\"}\n").unwrap();
        let sample = concat!(
            r#"{"summaryLogVersion":"0.4.0"}"#,
            "\n",
            r#"{"predicateName":"Foo::fast#a","evaluationStrategy":"COMPUTE_SIMPLE","millis":7,"resultSize":2,"dependencies":{"files":"h"},"ra":{"pipeline":["{1} r1 = SCAN files","return r1"]},"pipelineRuns":[{"raReference":"pipeline"}]}"#,
            "\n",
            r#"{"predicateName":"Foo::slow#b","evaluationStrategy":"COMPUTE_RECURSIVE","millis":1500,"resultSize":1234,"predicateIterationMillis":[500,1000],"ra":{"base":["return r1"],"standard":["return r2"]}}"#,
            "\n",
        );
        let reply = tmp.join("reply.jsonl");
        std::fs::write(&reply, sample).unwrap();
        app.codeql_jobs.program = fake_codeql_with(
            bin.path(),
            "",
            &format!("[ \"$1\" = generate ] && cp '{}' \"$5\"", reply.display()),
        );

        app.run_command(Command::CodeqlShowEvaluatorLogViewer);
        assert_eq!(app.status, "Reading the evaluator log\u{2026}");
        wait_codeql("the evaluator log viewer", || app.drain_codeql_log_viewer());
        assert_eq!(app.status, "Opened the evaluator log viewer");
        assert_eq!(
            app.editor.path.as_deref(),
            Some(Path::new("Evaluator Log (q.ql)"))
        );
        assert_eq!(
            app.editor.lines[2],
            "\u{25b8} 1,500 ms  1,234 rows  Foo::slow#b (COMPUTE_RECURSIVE), 2 iterations"
        );
        assert!(
            app.editor
                .lines
                .iter()
                .any(|l| l.starts_with("\u{25b8} 7 ms  2 rows  Foo::fast#a")),
            "{:?}",
            app.editor.lines
        );
        assert!(app.editor.lines.iter().any(|l| l == "        files"));
        assert!(app.editor.is_line_hidden(3), "predicates start folded");

        // Side bar Evaluator Log Viewer tree mirrors the folded predicates.
        let eval_rows = |app: &App| -> Vec<(Action, String)> {
            app.codeql
                .lines()
                .into_iter()
                .filter_map(|l| match l {
                    Line::Action(
                        a @ (Action::EvalPredicate(_)
                        | Action::EvalDependency(_)
                        | Action::ClearEvalLog),
                        t,
                    ) => Some((a, t)),
                    _ => None,
                })
                .collect()
        };
        let folded = eval_rows(&app);
        assert_eq!(folded.len(), 3, "{folded:?}");
        assert_eq!(folded[0].1, "Clear \u{b7} q.ql");
        assert!(folded[1].1.contains("Foo::slow#b"), "slowest first");
        assert!(folded[2].1.contains("Foo::fast#a"));
        app.activate_codeql(Hit::Action(Action::EvalPredicate(1)));
        let open = eval_rows(&app);
        assert!(open[2].1.starts_with("\u{25be}"), "{open:?}");
        assert!(
            open.iter().any(|(_, t)| t == "  Pipeline pipeline"),
            "{open:?}"
        );
        let dep = open
            .iter()
            .find(|(a, _)| matches!(a, Action::EvalDependency(_)))
            .expect("the dependency row");
        assert_eq!(dep.1, "  \u{2192} files");
        app.activate_codeql(Hit::Action(dep.0));
        assert!(app.status.contains("not in this log"), "{}", app.status);
        app.activate_codeql(Hit::Action(Action::ClearEvalLog));
        assert!(app.codeql.evallog.is_none());

        let predicates = crate::codeql_query::evaluator_log_predicates(&out);
        let calls_log = bin.path().join("codeql-calls.log");
        assert_eq!(
            std::fs::read_to_string(&calls_log).unwrap().trim(),
            format!(
                "generate log-summary --format=predicates {} {}",
                log.display(),
                predicates.display()
            )
        );
        // Cached on disk: second open does not call the CLI again.
        app.run_command(Command::CodeqlShowEvaluatorLogViewer);
        wait_codeql("cached log viewer", || app.drain_codeql_log_viewer());
        assert_eq!(app.status, "Opened the evaluator log viewer");
        assert_eq!(
            std::fs::read_to_string(&calls_log)
                .unwrap()
                .trim()
                .lines()
                .count(),
            1
        );
        assert_eq!(
            Command::from_id("codeql_show_evaluator_log_viewer"),
            Some(Command::CodeqlShowEvaluatorLogViewer)
        );

        // CLI failure reports the reason.
        std::fs::remove_file(&predicates).unwrap();
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 2, "no such log");
        app.run_command(Command::CodeqlShowEvaluatorLogViewer);
        wait_codeql("failing log viewer", || app.drain_codeql_log_viewer());
        assert_eq!(app.status, "Could not read the evaluator log: no such log");

        // Compare Performance: missing-log checks, cached earlier run + generated newer run.
        let bin2 = tempfile::tempdir().unwrap();
        let old_out = App::codeql_results_dir().join("1-perf/results.sarif");
        let new_out = App::codeql_results_dir().join("2-perf/results.csv");
        seed_codeql_history(tmp, &[("q.ql", 2, RunStatus::Succeeded, new_out.clone())]);
        app.run_command(Command::CodeqlComparePerformance);
        assert_eq!(app.status, "q.ql has no evaluator log");
        let new_log = crate::codeql_query::evaluator_log(&new_out);
        std::fs::write(&new_log, "{}\n").unwrap();
        app.run_command(Command::CodeqlComparePerformance);
        assert_eq!(
            app.status,
            "There is no earlier successful run of q.ql to compare with"
        );

        seed_codeql_history(
            tmp,
            &[
                ("q.ql", 1, RunStatus::Succeeded, old_out.clone()),
                ("q.ql", 2, RunStatus::Succeeded, new_out.clone()),
            ],
        );
        app.run_command(Command::CodeqlComparePerformance);
        assert_eq!(app.status, "q.ql has no evaluator log", "the earlier run's");
        assert!(app.codeql_jobs.perf_compare.is_none());

        std::fs::write(crate::codeql_query::evaluator_log(&old_out), "{}\n").unwrap();
        std::fs::write(
            crate::codeql_query::evaluator_log_predicates(&old_out),
            concat!(
                r#"{"predicateName":"Foo::bar#abc","evaluationStrategy":"COMPUTE_SIMPLE","millis":3400,"resultSize":12}"#,
                "\n",
                r#"{"predicateName":"Gone::p#1","evaluationStrategy":"COMPUTE_SIMPLE","millis":500,"resultSize":4}"#,
                "\n",
            ),
        )
        .unwrap();
        let perf_reply = tmp.join("perf-reply.jsonl");
        std::fs::write(
            &perf_reply,
            concat!(
                r#"{"predicateName":"Foo::bar#def","evaluationStrategy":"COMPUTE_SIMPLE","millis":4600,"resultSize":15}"#,
                "\n",
                r#"{"predicateName":"Added::r#2","evaluationStrategy":"COMPUTE_SIMPLE","millis":90,"resultSize":7}"#,
                "\n",
            ),
        )
        .unwrap();
        app.codeql_jobs.program = fake_codeql_with(
            bin2.path(),
            "",
            &format!(
                "[ \"$1\" = generate ] && cp '{}' \"$5\"",
                perf_reply.display()
            ),
        );
        app.run_command(Command::CodeqlComparePerformance);
        assert_eq!(app.status, "Comparing the evaluator logs\u{2026}");
        wait_codeql("the performance comparison", || {
            app.drain_codeql_perf_compare()
        });
        assert_eq!(app.status, "Opened the performance comparison");
        assert_eq!(
            app.editor.path.as_deref(),
            Some(Path::new("Performance (q.ql)"))
        );
        assert_eq!(
            app.editor.lines[..6],
            [
                "Performance: earlier (app) \u{2192} later (app)",
                "3,900 \u{2192} 4,690 ms in all (+790 ms), 3 predicates: 1 in both, 1 only before, 1 only after",
                "",
                "+1,200 ms  3,400 \u{2192} 4,600 ms  12 \u{2192} 15 rows  Foo::bar#def",
                "  -500 ms  500 \u{2192} \u{2013} ms  4 \u{2192} \u{2013} rows  Gone::p#1",
                "   +90 ms  \u{2013} \u{2192} 90 ms  \u{2013} \u{2192} 7 rows  Added::r#2",
            ]
        );
        let calls = std::fs::read_to_string(bin2.path().join("codeql-calls.log")).unwrap();
        assert_eq!(
            calls.trim(),
            format!(
                "generate log-summary --format=predicates {} {}",
                new_log.display(),
                crate::codeql_query::evaluator_log_predicates(&new_out).display()
            )
        );
        assert_eq!(
            Command::from_id("codeql_compare_performance"),
            Some(Command::CodeqlComparePerformance)
        );
    });
}

/// #578: Pack commands install dependencies and download packs off the UI
/// thread, Quick Query scaffolds a scratch pack once and reuses it once locked,
/// and Run Queries in Published Pack validates, downloads, analyzes into SARIF,
/// and aborts on download failure.
#[cfg(unix)]
#[test]
fn codeql_pack_install_download_published_and_quick_query() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.join("pack")).unwrap();
        std::fs::write(tmp.join("pack/qlpack.yml"), "name: acme/rust\n").unwrap();
        std::fs::write(tmp.join("pack/a.ql"), "select 1").unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 0, "");
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);

        // Pack install requires a selected pack/query and refuses concurrent jobs.
        app.run_command(Command::CodeqlInstallPackDependencies);
        assert_eq!(
            app.status,
            "Select a query pack or one of its queries in the CodeQL side bar first"
        );
        let row = app
            .codeql
            .lines()
            .iter()
            .position(|l| {
                matches!(
                    l,
                    crate::widgets::codeql::Line::Action(
                        crate::widgets::codeql::Action::RunQuery(0, 0),
                        _
                    )
                )
            })
            .expect("a.ql is listed");
        app.codeql.selected = row;
        app.run_command(Command::CodeqlInstallPackDependencies);
        assert_eq!(
            app.status,
            "Installing the dependencies of acme/rust\u{2026}"
        );
        app.run_command(Command::CodeqlInstallPackDependencies);
        assert_eq!(
            app.status,
            "A CodeQL pack install or download is already running"
        );
        wait_codeql("pack install", || app.drain_codeql_pack_job());
        assert_eq!(app.status, "Installed the dependencies of acme/rust");

        app.run_command(Command::CodeqlDownloadPacks);
        append_and_submit_prompt(&mut app, "codeql/java-queries codeql/python-all@1.0.0");
        wait_codeql("pack download", || app.drain_codeql_pack_job());
        assert_eq!(
            app.status,
            "Downloaded codeql/java-queries, codeql/python-all@1.0.0"
        );
        let calls = std::fs::read_to_string(bin.path().join("codeql-calls.log")).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                format!("pack install {}", tmp.join("pack").display()),
                String::from("pack download codeql/java-queries codeql/python-all@1.0.0"),
            ]
        );

        app.codeql_jobs.program = fake_codeql(bin.path(), "", 1, "ERROR: no such pack");
        app.run_command(Command::CodeqlDownloadPacks);
        append_and_submit_prompt(&mut app, "acme/missing");
        wait_codeql("failed pack download", || app.drain_codeql_pack_job());
        assert_eq!(
            app.status,
            "Could not download acme/missing: ERROR: no such pack"
        );

        // Quick Query scaffolds a scratch pack once, installs deps, then reuses locked pack.
        let bin2 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program = fake_codeql(bin2.path(), "", 0, "");
        app.run_command(Command::CodeqlQuickQuery);
        let query = app.editor.path.clone().expect("the quick query is open");
        assert!(
            query.ends_with("quick-query/rust/quick-query.ql"),
            "{}",
            query.display()
        );
        assert!(app.editor.lines.iter().any(|l| l == "import rust"));
        let dir = query.parent().unwrap().to_path_buf();
        assert!(
            std::fs::read_to_string(dir.join("qlpack.yml"))
                .unwrap()
                .contains("codeql/rust-all")
        );
        assert_eq!(
            app.status,
            "Installing codeql/rust-all for the quick query\u{2026}"
        );
        wait_codeql("quick query install", || app.drain_codeql_pack_job());
        assert_eq!(
            app.status,
            "Quick query ready: codeql/rust-all is installed"
        );
        assert_eq!(
            std::fs::read_to_string(bin2.path().join("codeql-calls.log"))
                .unwrap()
                .trim(),
            format!("pack install {}", dir.display())
        );

        std::fs::write(dir.join("codeql-pack.lock.yml"), "lockVersion: 1.0.0\n").unwrap();
        std::fs::write(&query, "import rust\nselect 2\n").unwrap();
        app.run_command(Command::CodeqlQuickQuery);
        assert_eq!(app.status, "Opened the rust quick query");
        assert!(app.editor.lines.iter().any(|l| l == "select 2"));
        assert!(app.codeql_jobs.pack_job.is_none(), "no second install");

        // Published pack: validates scope/name, downloads + analyzes to SARIF, stops on failure.
        let bin3 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program = fake_codeql(bin3.path(), r#"{"runs":[{"results":[{}]}]}"#, 0, "");
        app.run_command(Command::CodeqlRunPublishedPack);
        app.input_prompt.as_mut().expect("which pack").value = String::from("python-queries");
        app.submit_input_prompt();
        assert_eq!(
            app.status,
            "\"python-queries\" is not a pack: write scope/name"
        );
        assert!(app.codeql_jobs.run.is_none());

        app.run_command(Command::CodeqlRunPublishedPack);
        app.input_prompt.as_mut().unwrap().value =
            String::from("codeql/python-queries@1.8.11:Security/CWE-078");
        app.submit_input_prompt();
        assert_eq!(
            app.status,
            "Running codeql/python-queries@1.8.11:Security/CWE-078 on app\u{2026}"
        );
        wait_for_codeql(&mut app);
        assert!(
            app.status
                .starts_with("codeql/python-queries@1.8.11:Security/CWE-078 finished in "),
            "{}",
            app.status
        );
        let calls = std::fs::read_to_string(bin3.path().join("codeql-calls.log")).unwrap();
        let calls: Vec<&str> = calls.lines().collect();
        assert_eq!(calls[0], "pack download codeql/python-queries@1.8.11");
        assert!(
            calls[1].starts_with(&format!(
                "database analyze {} codeql/python-queries@1.8.11:Security/CWE-078 --format=sarif-latest",
                tmp.join("dbs/app").display()
            )),
            "{}",
            calls[1]
        );
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        let entry = &history.entries[history.newest().unwrap()];
        assert_eq!(entry.status, crate::codeql_query::RunStatus::Succeeded);
        assert_eq!(entry.results, Some(1));
        assert_eq!(
            app.editor.path.as_ref(),
            Some(&entry.output),
            "its SARIF is open"
        );

        let bin4 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program =
            fake_codeql(bin4.path(), "", 2, "A fatal error occurred: no such pack");
        app.run_command(Command::CodeqlRunPublishedPack);
        app.input_prompt.as_mut().unwrap().value = String::from("acme/missing");
        app.submit_input_prompt();
        wait_for_codeql(&mut app);
        assert!(
            app.status.starts_with("acme/missing failed: "),
            "{}",
            app.status
        );
        assert_eq!(
            std::fs::read_to_string(bin4.path().join("codeql-calls.log")).unwrap(),
            "pack download acme/missing\n"
        );
    });
}

/// #578: Preview Query Help renders Markdown off the UI thread (falling back
/// to the newest history entry and reporting missing/errored help), and Open
/// Referenced File resolves `.qlref` targets via `codeql resolve qlref`.
#[cfg(unix)]
#[test]
fn codeql_query_help_and_qlref_resolution() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");

        // Query help renders open .ql to Markdown preview.
        app.codeql_jobs.program = fake_codeql(bin.path(), "# Q\n\nFinds things.\n", 0, "");
        app.run_command(Command::CodeqlPreviewQueryHelp);
        assert_eq!(app.status, "Rendering the help of q.ql\u{2026}");
        wait_codeql("query help", || app.drain_codeql_query_help());
        assert_eq!(app.status, "Query help for q.ql");
        let help = croft_cache_dir().join("codeql/help/q.md");
        assert_eq!(app.editor.path.as_deref(), Some(help.as_path()));
        assert!(app.editor.markdown_preview.is_some());
        assert_eq!(
            std::fs::read_to_string(bin.path().join("codeql-calls.log"))
                .unwrap()
                .trim(),
            format!(
                "generate query-help --format=markdown --output={} {}",
                help.display(),
                tmp.join("q.ql").display()
            )
        );

        // No .ql open falls back to newest history run; empty output reports missing help.
        seed_codeql_history(
            tmp,
            &[(
                "h.ql",
                5,
                crate::codeql_query::RunStatus::Succeeded,
                App::codeql_results_dir().join("5-h/results.csv"),
            )],
        );
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 0, "");
        app.run_command(Command::CodeqlPreviewQueryHelp);
        assert_eq!(app.status, "Rendering the help of h.ql\u{2026}");
        wait_codeql("missing query help", || app.drain_codeql_query_help());
        assert_eq!(
            app.status,
            "h.ql has no query help (no .qhelp or .md beside it)"
        );

        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.codeql_jobs.program = fake_codeql(bin.path(), "", 2, "ERROR: no help");
        app.run_command(Command::CodeqlPreviewQueryHelp);
        wait_codeql("errored query help", || app.drain_codeql_query_help());
        assert_eq!(app.status, "q.ql has no query help: ERROR: no help");
        assert_eq!(
            Command::from_id("codeql_preview_query_help"),
            Some(Command::CodeqlPreviewQueryHelp)
        );

        // `.qlref` resolution: refuses non-`.qlref`, then opens resolved query path.
        app.run_command(Command::CodeqlOpenReferencedFile);
        assert_eq!(app.status, "Open a .qlref file first");

        let query = tmp.join("src/Alert.ql");
        std::fs::create_dir_all(query.parent().unwrap()).unwrap();
        std::fs::write(&query, "select 1").unwrap();
        let qlref = tmp.join("test/A.qlref");
        std::fs::create_dir_all(qlref.parent().unwrap()).unwrap();
        std::fs::write(&qlref, "Alert.ql\n").unwrap();
        let bin2 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program = write_script(
            bin2.path(),
            "codeql",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 echo '{{ \"resolvedPath\" : \"{q}\", \"resolvedPostprocessingPaths\" : [ ] }}'\n",
                log = bin2.path().join("calls.log").display(),
                q = query.display()
            ),
        );
        app.editor.open(&qlref).unwrap();
        app.run_command(Command::CodeqlOpenReferencedFile);
        wait_codeql("qlref resolution", || app.drain_codeql_doc());
        assert_eq!(app.status, "The query A.qlref references");
        assert_eq!(app.editor.path.as_deref(), Some(query.as_path()));
        assert_eq!(
            std::fs::read_to_string(bin2.path().join("calls.log"))
                .unwrap()
                .trim(),
            format!("resolve qlref {}", qlref.display())
        );
    });
}

// ---------------------------------------------------------------------------
// Query execution, cancellation, pack/batch queues, and multi-DB runs
// ---------------------------------------------------------------------------

/// #578: Running queries records table result counts, preserves query text as
/// it was when it ran (`t`), reopens history results, records CLI failure
/// messages, opens `@kind problem` runs as SARIF, and runs side-bar query rows
/// from disk regardless of what the editor has open.
#[cfg(unix)]
#[test]
fn codeql_single_query_run_lifecycle_and_sidebar_trigger() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::codeql::{Action, Hit, Line};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        std::fs::create_dir_all(tmp.join("pack")).unwrap();
        std::fs::write(
            tmp.join("pack/qlpack.yml"),
            "name: acme/rust\nextractor: rust\n",
        )
        .unwrap();
        std::fs::write(tmp.join("pack/r.ql"), "/** @kind problem */ select 1").unwrap();
        let mut app = codeql_query_fixture(tmp, "import rust\nselect 1");

        // 1) Table query succeeds: opens CSV, records result count, reopens from history, keeps snapshot.
        let bin1 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program = fake_codeql(bin1.path(), "col0\n1\n2\n", 0, "");
        app.run_command(Command::CodeqlRunQuery);
        wait_for_codeql(&mut app);
        let csv = app.editor.path.clone().expect("the results open");
        assert_eq!(csv.extension().and_then(|e| e.to_str()), Some("csv"));
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        assert_eq!(history.entries[0].results, Some(2), "{}", app.status);
        assert_eq!(app.codeql.history[0].results, Some(2));

        std::fs::write(tmp.join("q.ql"), "import rust\nselect 2").unwrap();
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.activate_codeql(Hit::Action(Action::OpenHistory(0)));
        assert_eq!(app.editor.path.as_deref(), Some(csv.as_path()));

        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        app.focus = Pane::Tree;
        app.codeql.select_history(0);
        press(&mut app, KeyCode::Char('t'));
        let snapshot = app.editor.path.clone().expect("the query text opened");
        assert!(
            snapshot.starts_with(App::codeql_results_dir()),
            "{snapshot:?}: {}",
            app.status
        );
        assert_eq!(snapshot.file_name().unwrap(), "q.ql");
        assert_eq!(app.editor.lines, ["import rust", "select 1"]);
        assert!(
            app.status.contains("as it was when it ran"),
            "{}",
            app.status
        );

        // 2) Failed table query records CodeQL's own error words.
        let bin2 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program =
            fake_codeql(bin2.path(), "", 2, "ERROR: could not resolve module rust");
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.run_command(Command::CodeqlRunQuery);
        wait_for_codeql(&mut app);
        assert_eq!(
            app.codeql.history[0].status,
            RunStatus::Failed(String::from("ERROR: could not resolve module rust"))
        );
        assert_eq!(app.codeql.history[0].name, "q.ql");
        assert!(
            app.status.contains("could not resolve module"),
            "{}",
            app.status
        );
        let calls = std::fs::read_to_string(bin2.path().join("codeql-calls.log")).unwrap();
        assert!(
            calls.starts_with("query run "),
            "a table query runs as a query: {calls}"
        );

        // 3) `@kind problem` query shows Running mid-flight, invokes `database analyze`, opens SARIF.
        let bin3 = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.join("q.ql"),
            "/**\n * @kind problem\n */\nimport rust\nselect 1",
        )
        .unwrap();
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.codeql_jobs.program = fake_codeql(
            bin3.path(),
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"CodeQL"}},"results":[{"ruleId":"q","message":{"text":"From codeql."}}]}]}"#,
            0,
            "",
        );
        app.run_command(Command::CodeqlRunQuery);
        assert!(app.status.contains("Running q.ql on app"), "{}", app.status);
        assert_eq!(app.codeql.history[0].status, RunStatus::Running);
        wait_for_codeql(&mut app);
        let opened = app.editor.path.clone().expect("the SARIF opens");
        assert_eq!(opened.extension().and_then(|e| e.to_str()), Some("sarif"));
        assert!(
            std::fs::read_to_string(&opened)
                .unwrap()
                .contains("From codeql.")
        );
        let run = &app.codeql.history[0];
        assert_eq!(
            (&run.status, run.name.as_str(), run.database.as_str()),
            (&RunStatus::Succeeded, "q.ql", "app")
        );
        let calls = std::fs::read_to_string(bin3.path().join("codeql-calls.log")).unwrap();
        assert!(calls.starts_with("database analyze "), "{calls}");

        // 4) Side bar query row runs `pack/r.ql` from disk even while `q.ql` is open.
        let bin4 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program =
            fake_codeql(bin4.path(), r#"{"version":"2.1.0","runs":[]}"#, 0, "");
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme/rust", crate::codeql_query::NO_PACK]);
        let row = app
            .codeql
            .lines()
            .iter()
            .position(|l| {
                matches!(l, Line::Action(Action::RunQuery(0, 0), label) if label.trim() == "r.ql")
            })
            .expect("the pack's query is listed");
        app.codeql.selected = row;
        app.focus = Pane::Tree;
        app.handle_codeql_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.status.contains("Running r.ql on app"), "{}", app.status);
        wait_for_codeql(&mut app);
        let run = &app.codeql.history[0];
        assert_eq!(
            (&run.status, run.name.as_str(), run.database.as_str()),
            (&RunStatus::Succeeded, "r.ql", "app")
        );
        let calls = std::fs::read_to_string(bin4.path().join("codeql-calls.log")).unwrap();
        assert!(
            calls.starts_with("database analyze ") && calls.contains("pack/r.ql"),
            "the saved file's @kind picks SARIF: {calls}"
        );
    });
}

/// #578: A running query shows a progress chip in the status bar; clicking it
/// kills the child process promptly, records `RunStatus::Cancelled`, and clears
/// the chip.
#[cfg(unix)]
#[test]
fn a_running_codeql_query_shows_in_the_status_bar_and_a_click_cancels_it() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "import rust\nselect 1");
        app.run_command(Command::CodeqlCancelRunningQuery);
        assert_eq!(app.status, "No CodeQL query is running");

        app.codeql_jobs.program = fake_codeql_with(bin.path(), "col0\n1\n", "exec sleep 30");
        app.run_command(Command::CodeqlRunQuery);
        let started = std::time::Instant::now();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("CodeQL q.ql 0:0"), "{screen}");
        let chip = app.status_hits.codeql;
        assert!(chip.width > 0, "the chip is a click target");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chip.x + 1,
            row: chip.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.status.starts_with("Cancelling"), "{}", app.status);
        wait_for_codeql(&mut app);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "killed, not waited out"
        );
        assert_eq!(app.status, "q.ql cancelled");
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        assert_eq!(
            history.entries[0].status,
            crate::codeql_query::RunStatus::Cancelled
        );
        assert_eq!(
            app.codeql.history[0].status,
            crate::codeql_query::RunStatus::Cancelled,
            "{:?}",
            app.codeql.history[0]
        );
        term.draw(|f| app.render(f)).unwrap();
        assert!(!screen_text(&term).contains("CodeQL q.ql"), "the chip goes");
        assert_eq!(app.status_hits.codeql, ratatui::layout::Rect::default());

        // Cancelling a batch ends it without a sum of what ran, and leaves
        // alone the newer run of another croft window in the same history.
        let q = tmp.join("q.ql");
        app.run_codeql_batch(vec![q.clone(), q], "none");
        let mut history = crate::codeql_query::History::load(&App::codeql_history_path());
        let mut theirs = history.entries[0].clone();
        theirs.started += 60;
        theirs.output = tmp.join("theirs.csv");
        history.push(theirs.clone());
        history.save(&App::codeql_history_path()).unwrap();
        app.run_command(Command::CodeqlCancelRunningQuery);
        wait_for_codeql(&mut app);
        assert_eq!(app.status, "q.ql cancelled");
        assert_eq!(app.codeql_jobs.batch, (0, 0));
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        let running: Vec<_> = history
            .entries
            .iter()
            .filter(|e| e.status == crate::codeql_query::RunStatus::Running)
            .collect();
        assert_eq!(running, [&theirs]);

        // The outcome shows even when another window saved the history
        // without this run's entry, and theirs stays as it was.
        app.run_command(Command::CodeqlRunQuery);
        assert!(app.codeql_jobs.run.is_some(), "{}", app.status);
        let mut history = crate::codeql_query::History::load(&App::codeql_history_path());
        history.entries = vec![theirs.clone()];
        history.save(&App::codeql_history_path()).unwrap();
        app.run_command(Command::CodeqlCancelRunningQuery);
        wait_for_codeql(&mut app);
        assert_eq!(app.status, "q.ql cancelled");
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        assert_eq!(history.entries, [theirs]);
    });
}

/// #578: Running a pack (`r`), every workspace query, or Explorer-marked
/// queries queues each query in order past failures; queued queries are
/// cancelled via palette or Esc without leaving the side bar first; pack runs
/// are refused while busy, unselected, or without a current database.
#[cfg(unix)]
#[test]
fn codeql_pack_and_batch_query_queue() {
    use crate::codeql_query::RunStatus;
    use crate::widgets::codeql::{Action, Line};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_pack_fixture(tmp, bin.path());
        let pack = tmp.join("pack");
        assert_eq!(
            app.codeql.queries[0].queries,
            [pack.join("a.ql"), pack.join("b.ql"), pack.join("c.ql")]
        );

        // 1) `r` on a pack row runs a.ql, b.ql (failing), c.ql in order.
        app.handle_codeql_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(
            app.status,
            "Running CodeQL queries 1/3: a.ql on app\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert_eq!(
            app.status,
            "Running CodeQL queries 2/3: b.ql on app\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert_eq!(
            app.status,
            "Running CodeQL queries 3/3: c.ql on app\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert_eq!(app.status, "Ran 3 CodeQL queries, 1 failed");
        assert!(app.codeql_jobs.run.is_none());
        assert!(app.codeql_jobs.run_queue.is_empty());
        assert_eq!(app.codeql.history.len(), 3, "{:?}", app.codeql.history);
        let runs: Vec<(&RunStatus, &str, &str)> = app
            .codeql
            .history
            .iter()
            .map(|r| (&r.status, r.name.as_str(), r.database.as_str()))
            .collect();
        let failed = RunStatus::Failed(String::from("ERROR: b is broken"));
        assert_eq!(
            runs,
            [
                (&RunStatus::Succeeded, "c.ql", "app"),
                (&failed, "b.ql", "app"),
                (&RunStatus::Succeeded, "a.ql", "app"),
            ]
        );
        let calls = std::fs::read_to_string(bin.path().join("codeql-calls.log")).unwrap();
        let at = |q: &str| calls.find(&format!("pack/{q}.ql")).unwrap();
        assert!(at("a") < at("b") && at("b") < at("c"), "{calls}");

        // 2) Run All workspace queries and Run Selected Explorer queries.
        let listed: usize = app.codeql.queries.iter().map(|p| p.queries.len()).sum();
        assert!(listed >= 3);
        app.run_command(Command::CodeqlRunAllQueries);
        assert!(
            app.status
                .starts_with(&format!("Running CodeQL queries 1/{listed}: ")),
            "{}",
            app.status
        );
        while app.codeql_jobs.run.is_some() {
            drain_one_codeql_run(&mut app);
        }
        assert_eq!(app.status, format!("Ran {listed} CodeQL queries, 1 failed"));

        app.tree.marked.clear();
        app.tree.marked.insert(pack.join("qlpack.yml"));
        app.run_command(Command::CodeqlRunSelectedQueries);
        assert!(app.status.starts_with("Select .ql files"), "{}", app.status);

        app.tree.marked.clear();
        app.tree.marked.insert(pack.join("c.ql"));
        app.tree.marked.insert(pack.join("a.ql"));
        app.run_command(Command::CodeqlRunSelectedQueries);
        assert_eq!(
            app.status,
            "Running CodeQL queries 1/2: a.ql on app\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert_eq!(
            app.status,
            "Running CodeQL queries 2/2: c.ql on app\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert_eq!(app.status, "Ran 2 CodeQL queries");

        // 3) Cancelling queued queries from palette and with Esc.
        let before = app.codeql.history.len();
        app.run_command(Command::CodeqlRunPack);
        assert!(app.status.contains("1/3"), "{}", app.status);
        app.run_command(Command::CodeqlCancelQueue);
        assert_eq!(app.status, "Cancelled 2 queued CodeQL queries");
        wait_for_codeql(&mut app);
        assert_eq!(app.codeql.history.len(), before + 1);
        assert_eq!(
            (
                &app.codeql.history[0].status,
                app.codeql.history[0].name.as_str()
            ),
            (&RunStatus::Succeeded, "a.ql")
        );

        app.set_sidebar_view(SidebarView::CodeQL);
        app.focus = Pane::Tree;
        app.handle_codeql_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        app.handle_codeql_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.status, "Cancelled 2 queued CodeQL queries");
        assert!(app.sidebar_view == SidebarView::CodeQL);
        wait_for_codeql(&mut app);
        assert_eq!(app.codeql.history.len(), before + 2);
        app.run_command(Command::CodeqlCancelQueue);
        assert_eq!(app.status, "No CodeQL queries are queued");
        app.handle_codeql_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.sidebar_view == SidebarView::Explorer);
        assert_eq!(
            Command::from_id("codeql_run_pack"),
            Some(Command::CodeqlRunPack)
        );
        assert_eq!(
            Command::CodeqlRunPack.title(),
            "CodeQL: Run Queries in Pack"
        );
        assert_eq!(
            Command::CodeqlCancelQueue.title(),
            "CodeQL: Cancel Queued Queries"
        );

        // 4) Pack run refused while a query is running, without a pack selected, or without a DB.
        let before = app.codeql.history.len();
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        app.focus = Pane::Tree;
        app.codeql.selected = app
            .codeql
            .lines()
            .iter()
            .position(|l| matches!(l, Line::Action(Action::TogglePack(0), _)))
            .expect("the pack is listed");
        app.run_command(Command::CodeqlRunQuery);
        assert!(app.codeql_jobs.run.is_some());
        app.handle_codeql_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(app.status, "A CodeQL query is already running");
        assert!(app.codeql_jobs.run_queue.is_empty());
        wait_for_codeql(&mut app);
        assert_eq!(app.codeql.history.len(), before + 1);

        app.codeql.selected = 0;
        app.run_command(Command::CodeqlRunPack);
        assert!(app.status.contains("Select a query pack"), "{}", app.status);

        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        store.current = None;
        store.save(&App::codeql_db_store_path()).unwrap();
        app.open_codeql_view();
        app.codeql.selected = app
            .codeql
            .lines()
            .iter()
            .position(|l| matches!(l, Line::Action(Action::RunQuery(0, 1), _)))
            .expect("b.ql is listed");
        app.run_command(Command::CodeqlRunPack);
        assert_eq!(app.status, "Add a CodeQL database and select it first");
        assert!(app.codeql_jobs.run.is_none());
        assert!(app.codeql_jobs.run_queue.is_empty());
        assert_eq!(app.codeql.history.len(), before + 1);
    });
}

/// #578: "Run Query on Multiple Databases" lets the user check databases in a
/// picker, refuses an unsaved query and running with none checked, runs the
/// query on each checked database in order, records its text as it was at each
/// start, and skips a database removed before its turn.
#[cfg(unix)]
#[test]
fn a_codeql_query_runs_on_each_database_checked_in_the_list() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        app.codeql_jobs.program = fake_codeql(bin.path(), "col0\n1\n", 0, "");
        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        for name in ["lib", "gone"] {
            let path = tmp.join("dbs").join(name);
            std::fs::create_dir_all(&path).unwrap();
            store.databases.push(crate::codeql_db::DbEntry {
                name: name.to_string(),
                path,
                language: None,
                added: 0,
                former_names: Vec::new(),
            });
        }
        store.save(&App::codeql_db_store_path()).unwrap();
        app.editor.dirty = true;
        app.run_command(Command::CodeqlRunQueryOnDatabases);
        assert!(app.list_picker.is_none());
        assert_eq!(
            app.status,
            "Save q.ql before running it: CodeQL reads it from disk"
        );
        app.editor.dirty = false;

        app.run_command(Command::CodeqlRunQueryOnDatabases);
        let labels = |app: &App| -> Vec<String> {
            let picker = app.list_picker.as_ref().expect("the databases");
            picker.rows.iter().map(|r| r.label.clone()).collect()
        };
        assert_eq!(
            app.list_picker.as_ref().unwrap().title,
            "Run q.ql on databases"
        );
        assert_eq!(
            labels(&app),
            [
                "\u{25b6} Run on the checked database",
                "[x] app (rust)",
                "[ ] lib",
                "[ ] gone",
            ]
        );
        for row in [2, 3] {
            app.list_picker.as_mut().unwrap().selected = row;
            app.confirm_list_picker();
            assert_eq!(app.list_picker.as_ref().unwrap().selected, row);
        }
        assert_eq!(labels(&app)[0], "\u{25b6} Run on the 3 checked databases");
        assert_eq!(labels(&app)[3], "[x] gone");
        for row in [1, 2, 3] {
            app.list_picker.as_mut().unwrap().selected = row;
            app.confirm_list_picker();
        }
        app.list_picker.as_mut().unwrap().selected = 0;
        app.confirm_list_picker();
        assert_eq!(app.status, "Check at least one database to run on");
        for row in [3, 2, 1] {
            app.list_picker.as_mut().unwrap().selected = row;
            app.confirm_list_picker();
        }

        app.list_picker.as_mut().unwrap().selected = 0;
        app.confirm_list_picker();
        assert!(app.list_picker.is_none());
        assert_eq!(
            app.status,
            "Running CodeQL queries 1/3: q.ql on app\u{2026}"
        );
        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        store.databases.retain(|db| db.name != "gone");
        store.save(&App::codeql_db_store_path()).unwrap();
        std::fs::write(tmp.join("q.ql"), "select 2").unwrap();
        drain_one_codeql_run(&mut app);
        assert_eq!(
            app.status,
            "Running CodeQL queries 2/3: q.ql on lib\u{2026}"
        );
        drain_one_codeql_run(&mut app);
        assert!(app.codeql_jobs.run.is_none());
        assert_eq!(app.status, "Ran 3 CodeQL queries, 1 failed");

        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        let ran: Vec<&str> = history
            .entries
            .iter()
            .map(|e| e.database.as_str())
            .collect();
        assert_eq!(ran.len(), 2);
        assert!(ran.contains(&"app") && ran.contains(&"lib"), "{ran:?}");
        for e in &history.entries {
            let text =
                std::fs::read_to_string(crate::codeql_query::query_text_path(&e.output, &e.query))
                    .unwrap();
            let ran = if e.database == "app" {
                "select 1"
            } else {
                "select 2"
            };
            assert_eq!(text, ran, "on {}", e.database);
        }
    });
}

// ---------------------------------------------------------------------------
// AST Viewer, View CFG, Quick Evaluation, and Model Editor
// ---------------------------------------------------------------------------

/// #578: AST Viewer decodes the open file's AST into the side bar with unfold,
/// go-to-code, and Clear; View CFG runs `print-cfg.qls` for the cursor's line
/// and opens the Mermaid graph as a read-only document.
#[cfg(unix)]
#[test]
fn codeql_ast_viewer_and_cfg_open_code_and_graph() {
    use crate::widgets::codeql::{Action, Hit, Line};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        let src = tmp.join("app.py");
        std::fs::write(&src, "import os\n\ndef run(cmd):\n    os.system(cmd)\n").unwrap();

        // 1) AST Viewer: resolve -> pack install -> query run -> bqrs decode -> tree & go-to-code.
        let pack = bin.path().join("rust-all");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join("qlpack.yml"), "name: codeql/rust-all\n").unwrap();
        let ast_query = pack.join("printAst.ql");
        std::fs::write(&ast_query, "select 1").unwrap();
        let file = src.display().to_string();
        let graph = format!(
            r#"{{"nodes": {{"tuples": [
              [{{"id": 0, "label": "[Import] import os", "url": {{"uri": "file://{file}", "startLine": 1, "startColumn": 1}}}}, "semmle.order", "1"],
              [{{"id": 1, "label": "[FunctionDef] run", "url": {{"uri": "file://{file}", "startLine": 3, "startColumn": 1}}}}, "semmle.order", "2"],
              [{{"id": 2, "label": "[Call] os.system(cmd)", "url": {{"uri": "file://{file}", "startLine": 4, "startColumn": 5}}}}, "semmle.label", "[Call] os.system(cmd)"]]}},
             "edges": {{"tuples": [
              [{{"id": 1}}, {{"id": 2}}, "semmle.label", "body"]]}}}}"#
        );
        std::fs::write(bin.path().join("graph.json"), graph).unwrap();
        app.codeql_jobs.program = write_script(
            bin.path(),
            "codeql-ast",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 case \"$1 $2\" in 'resolve queries') echo '[\"{query}\"]'; exit 0 ;; esac\n\
                 for a in \"$@\"; do case \"$a\" in --output=*) cp '{graph}' \"${{a#--output=}}\" ;; --external=selectedSourceFile=*) cp \"${{a#--external=selectedSourceFile=}}\" '{sel}' ;; esac; done\n\
                 exit 0\n",
                log = bin.path().join("ast-calls.log").display(),
                query = ast_query.display(),
                graph = bin.path().join("graph.json").display(),
                sel = bin.path().join("selected.csv").display(),
            ),
        );

        app.editor.open(&src).unwrap();
        app.run_command(Command::CodeqlViewAst);
        assert_eq!(app.status, "Reading the AST of app.py from app\u{2026}");
        wait_codeql("the AST read", || app.drain_codeql_ast());
        assert_eq!(app.status, "AST of app.py: 3 nodes");
        let calls = std::fs::read_to_string(bin.path().join("ast-calls.log")).unwrap();
        let calls: Vec<&str> = calls.lines().collect();
        assert!(
            calls[0].starts_with("resolve queries --format=json "),
            "{calls:?}"
        );
        assert_eq!(calls[1], format!("pack install {}", pack.display()));
        assert!(calls[2].starts_with("query run --database="), "{calls:?}");
        assert!(
            calls[3].starts_with("bqrs decode --format=json"),
            "{calls:?}"
        );
        assert_eq!(
            std::fs::read_to_string(bin.path().join("selected.csv")).unwrap(),
            format!("\"{file}\"\n"),
            "the file is named as the source archive names it"
        );

        app.open_codeql_view();
        let rows: Vec<String> = app
            .codeql
            .lines()
            .iter()
            .filter_map(|l| match l {
                Line::Action(Action::AstNode(_) | Action::ClearAst, text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                "Clear \u{b7} app.py in app",
                "  [Import] import os  1:1",
                "\u{25b8} [FunctionDef] run  3:1"
            ]
        );
        let row = app
            .codeql
            .lines()
            .iter()
            .position(|l| matches!(l, Line::Action(Action::AstNode(1), _)))
            .unwrap();
        app.codeql.selected = row;
        app.focus = Pane::Tree;
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.editor.path.as_deref(), Some(src.as_path()));
        assert_eq!(app.editor.cursor_row, 2);
        assert!(app.codeql.lines().iter().any(|l| matches!(
            l,
            Line::Action(Action::AstNode(2), t) if t == "    body: [Call] os.system(cmd)  4:5"
        )));
        app.activate_codeql(Hit::Action(Action::ClearAst));
        assert!(app.codeql.ast.is_none());

        // 2) View CFG at cursor opens Mermaid control-flow document.
        let cfg_query = bin.path().join("printCfg.ql");
        std::fs::write(&cfg_query, "select 1").unwrap();
        let reply = serde_json::json!({"mermaid": {"tuples": [[
            "flowchart TD\n1[\"Entry\"]\n2[\"Exit\"]\n3[\"os.system(cmd)\"]\n1 --> 3\n3 --> 2"
        ]]}});
        std::fs::write(bin.path().join("cfg.json"), reply.to_string()).unwrap();
        app.codeql_jobs.program = write_script(
            bin.path(),
            "codeql-cfg",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 case \"$1 $2\" in 'resolve queries') echo '[\"{query}\"]'; exit 0 ;; esac\n\
                 for a in \"$@\"; do case \"$a\" in --output=*) cp '{reply}' \"${{a#--output=}}\" ;; --external=selectedSourceLine=*) cp \"${{a#--external=selectedSourceLine=}}\" '{line}' ;; esac; done\n\
                 exit 0\n",
                log = bin.path().join("cfg-calls.log").display(),
                query = cfg_query.display(),
                reply = bin.path().join("cfg.json").display(),
                line = bin.path().join("line.csv").display(),
            ),
        );

        app.editor.open(&src).unwrap();
        app.editor.cursor_row = 2;
        app.run_command(Command::CodeqlViewCfg);
        assert_eq!(
            app.status,
            "Reading the control flow graph at app.py:3\u{2026}"
        );
        wait_codeql("the CFG read", || app.drain_codeql_doc());
        assert_eq!(app.status, "Control flow graph");
        let doc = app.editor.path.clone().unwrap();
        assert!(doc.starts_with(croft_cache_dir()), "{doc:?}");
        let text = app.editor.lines.join("\n");
        assert!(
            text.starts_with("# Control flow graph of app.py:3:1 in app"),
            "{text}"
        );
        assert!(text.contains("- Entry \u{2192} os.system(cmd)"), "{text}");
        assert!(text.contains("```mermaid"), "{text}");
        assert_eq!(
            std::fs::read_to_string(bin.path().join("line.csv")).unwrap(),
            "3\n"
        );
        let calls = std::fs::read_to_string(bin.path().join("cfg-calls.log")).unwrap();
        assert!(calls.contains("print-cfg.qls"), "{calls}");
    });
}

/// #578: Quick Evaluation (and its count variant) sends the predicate under
/// the cursor through the query server's JSON-RPC protocol, records the run in
/// query history, surfaces server refusals, and blocks empty/unsaved targets.
#[cfg(unix)]
#[test]
fn quick_evaluation_runs_the_predicate_at_the_cursor_through_the_query_server() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(
            tmp,
            "import python\n\npredicate isCall(Call c) { exists(c) }\n\nfrom Call c\nwhere isCall(c)\nselect c\n",
        );
        app.codeql_jobs.program = fake_query_server(
            bin.path(),
            r#"{"resultType": 0, "message": "", "evaluationTime": 384}"#,
            "\"c\"\n\"run()\"\n",
        );
        let query = tmp.join("q.ql");
        app.editor.cursor_row = 2;
        app.editor.cursor_col = 13;
        app.run_command(Command::CodeqlQuickEval);
        assert_eq!(
            app.status,
            "Running Quick evaluation of isCall on app\u{2026}"
        );
        wait_for_codeql(&mut app);
        assert!(app.status.contains("finished"), "{}", app.status);
        assert_eq!(
            app.codeql.history[0].name, "Quick evaluation of isCall",
            "{:?}",
            app.codeql.history[0]
        );
        let requests: Vec<serde_json::Value> =
            std::fs::read_to_string(bin.path().join("requests.jsonl"))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
        assert_eq!(requests[0]["method"], "evaluation/registerDatabases");
        assert_eq!(requests[1]["method"], "evaluation/runQuery");
        let body = &requests[1]["params"]["body"];
        assert_eq!(body["queryPath"], query.display().to_string());
        assert_eq!(
            body["target"]["quickEval"]["quickEvalPos"],
            serde_json::json!({"fileName": query.display().to_string(), "line": 3, "column": 11, "endLine": 3, "endColumn": 16})
        );
        assert!(body["target"]["quickEval"].get("countOnly").is_none());

        app.editor.open(&query).unwrap();
        app.editor.cursor_row = 2;
        app.editor.cursor_col = 13;
        app.run_command(Command::CodeqlQuickEvalCount);
        wait_for_codeql(&mut app);
        assert!(
            app.codeql.history[0]
                .name
                .contains("Quick evaluation count of isCall")
        );
        let last: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(bin.path().join("requests.jsonl"))
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            last["params"]["body"]["target"]["quickEval"]["countOnly"],
            true
        );

        std::fs::write(
            bin.path().join("result.json"),
            r#"{"resultType": 2, "message": "ERROR: The selection is not a valid quick-eval target. (q.ql:1,1-6)\n", "evaluationTime": -1}"#,
        )
        .unwrap();
        app.editor.open(&query).unwrap();
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 2;
        app.run_command(Command::CodeqlQuickEval);
        wait_for_codeql(&mut app);
        assert!(
            app.status.ends_with(
                "failed: ERROR: The selection is not a valid quick-eval target. (q.ql:1,1-6)"
            ),
            "{}",
            app.status
        );

        app.editor.open(&query).unwrap();
        app.editor.cursor_row = 1;
        app.editor.cursor_col = 0;
        app.run_command(Command::CodeqlQuickEval);
        assert_eq!(
            app.status,
            "Put the cursor on a predicate, or select an expression"
        );
        app.editor.dirty = true;
        app.run_command(Command::CodeqlQuickEval);
        assert!(
            app.status.starts_with("Save the query first"),
            "{}",
            app.status
        );
    });
}

/// #578: Model Editor lists a database's endpoints by group with go-to-code
/// and folding, models an endpoint into a `.github/codeql/extensions` pack
/// passed via `--model-packs=` on query runs, and removes models back out.
#[cfg(unix)]
#[test]
fn codeql_model_editor_lists_models_and_removes_endpoints() {
    use crate::widgets::codeql::{Action, Hit, Line};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        // Point the current database at Python "lib" so the generated model pack targets python-all.
        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        store.databases[0].name = String::from("lib");
        store.databases[0].language = Some(String::from("python"));
        store.save(&App::codeql_db_store_path()).unwrap();

        let src = tmp.join("core.py");
        std::fs::write(
            &src,
            "import os\n\ndef run(cmd, shell=True):\n    return os.system(cmd)\n",
        )
        .unwrap();
        let query = bin.path().join("FrameworkModeEndpoints.ql");
        std::fs::write(&query, "select 1").unwrap();
        let rows = format!(
            r#"{{"columns":[],"tuples":[
              [{{"label":"Function run","url":{{"uri":"file://{f}","startLine":3,"startColumn":1}}}},"mylib","core","run","(cmd,shell)",false,"core.py","",{{"label":"Function"}}],
              [{{"label":"Function go","url":{{"uri":"file://{f}","startLine":3,"startColumn":1}}}},"mylib","core.Runner","go","(self,what)",true,"core.py","",{{"label":"InstanceMethod"}}]]}}"#,
            f = src.display()
        );
        std::fs::write(bin.path().join("rows.json"), rows).unwrap();
        app.codeql_jobs.program = write_script(
            bin.path(),
            "codeql",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 case \"$1 $2\" in 'resolve queries') echo '[\"{query}\"]'; exit 0 ;; esac\n\
                 for a in \"$@\"; do case \"$a\" in --output=*) cp '{rows}' \"${{a#--output=}}\" ;; esac; done\n\
                 exit 0\n",
                log = bin.path().join("calls.log").display(),
                query = query.display(),
                rows = bin.path().join("rows.json").display(),
            ),
        );

        app.run_command(Command::CodeqlOpenModelEditor);
        assert_eq!(app.status, "Reading the endpoints of lib\u{2026}");
        wait_codeql("the model editor", || app.drain_codeql_model());
        assert_eq!(app.status, "2 endpoints of lib, 1 modeled by CodeQL");
        let calls = std::fs::read_to_string(bin.path().join("calls.log")).unwrap();
        let calls: Vec<&str> = calls.lines().collect();
        assert!(
            calls[0].starts_with("resolve queries --format=json "),
            "{calls:?}"
        );
        assert!(calls[1].starts_with("query run --database="), "{calls:?}");
        assert!(calls[2].contains("--result-set=#select"), "{calls:?}");

        let rows: Vec<(Action, String)> = app
            .codeql
            .lines()
            .into_iter()
            .filter_map(|l| match l {
                Line::Action(
                    a
                    @ (Action::OpenModelEditor | Action::ModelGroup(_) | Action::ModelEndpoint(_)),
                    t,
                ) => Some((a, t)),
                _ => None,
            })
            .collect();
        let texts: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Refresh \u{b7} lib (python)",
                "\u{25be} mylib.core  0/1 modeled",
                "  \u{25cb} run(cmd,shell)",
                "\u{25be} mylib.core.Runner  1/1 modeled",
                "  \u{2713} go(self,what)",
            ]
        );
        // Enter on an endpoint goes to its code; group folds.
        app.activate_codeql(Hit::Action(rows[2].0));
        assert_eq!(app.editor.path.as_deref(), Some(src.as_path()));
        assert_eq!(app.editor.cursor_row, 2);
        assert_eq!(app.status, "run(cmd,shell) (Function): not modeled");
        app.activate_codeql(Hit::Action(rows[3].0));
        assert!(
            !app.codeql
                .lines()
                .iter()
                .any(|l| matches!(l, Line::Action(_, t) if t.contains("go(self")))
        );

        // Modeling an endpoint writes the model pack YAML and passes `--model-packs=` on runs.
        app.open_codeql_view();
        app.focus = Pane::Tree;
        app.codeql.selected = app
            .codeql
            .lines()
            .iter()
            .position(|l| matches!(l, Line::Action(Action::ModelEndpoint(0), _)))
            .unwrap();
        press(&mut app, KeyCode::Char('m'));
        let picker = app.list_picker.as_ref().expect("what to model it as");
        assert_eq!(picker.title, "Model run(cmd,shell)");
        let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "source ReturnValue (remote)",
                "sink Argument[0,cmd:] (command-injection)",
                "sink Argument[1,shell:] (command-injection)",
                "summary Argument[0,cmd:] \u{2192} ReturnValue (taint)",
                "summary Argument[1,shell:] \u{2192} ReturnValue (taint)",
            ]
        );
        app.list_picker.as_mut().unwrap().selected = 1;
        app.confirm_list_picker();
        assert_eq!(
            app.input_prompt.as_ref().expect("its kind").value,
            "command-injection"
        );
        app.submit_input_prompt();
        let pack = tmp.join(".github/codeql/extensions/lib-python");
        assert!(
            app.status
                .starts_with("Modeled run(cmd,shell) as a sink Argument[0,cmd:]"),
            "{}",
            app.status
        );
        assert_eq!(
            std::fs::read_to_string(pack.join("models/lib-python.model.yml")).unwrap(),
            "extensions:\n  - addsTo:\n      pack: codeql/python-all\n      extensible: sinkModel\n    data:\n      - ['mylib', 'Member[core].Member[run].Argument[0,cmd:]', 'command-injection']\n"
        );
        assert!(
            std::fs::read_to_string(pack.join("codeql-pack.yml"))
                .unwrap()
                .starts_with("name: croft/lib-python\n")
        );
        assert!(
            app.codeql.lines().iter().any(|l| matches!(
                l,
                Line::Action(Action::ModelEndpoint(0), t) if t == "  \u{25cf} run(cmd,shell)"
            )),
            "marked as modeled by you"
        );

        let bin2 = tempfile::tempdir().unwrap();
        app.codeql_jobs.program = fake_codeql(bin2.path(), "col0\n1\n", 0, "");
        app.editor.open(&tmp.join("q.ql")).unwrap();
        app.run_command(Command::CodeqlRunQuery);
        wait_for_codeql(&mut app);
        let calls = std::fs::read_to_string(bin2.path().join("codeql-calls.log")).unwrap();
        assert!(calls.contains("--model-packs=croft/lib-python"), "{calls}");

        // Removing its models empties the extension.
        app.open_codeql_view();
        app.focus = Pane::Tree;
        app.codeql.selected = app
            .codeql
            .lines()
            .iter()
            .position(|l| matches!(l, Line::Action(Action::ModelEndpoint(0), _)))
            .unwrap();
        press(&mut app, KeyCode::Char('m'));
        let remove = app
            .list_picker
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.id == "0:remove")
            .expect("remove is offered");
        app.list_picker.as_mut().unwrap().selected = remove;
        app.confirm_list_picker();
        assert!(
            app.status
                .starts_with("Removed the models of run(cmd,shell)"),
            "{}",
            app.status
        );
        assert_eq!(
            std::fs::read_to_string(pack.join("models/lib-python.model.yml")).unwrap(),
            "extensions:\n  []\n"
        );
    });
}

// ---------------------------------------------------------------------------
// CodeQL Testing view, test output acceptance, and CLI management
// ---------------------------------------------------------------------------

/// #578, #856: CodeQL: Run Tests updates status from running to passed on
/// finish (#856), refuses non-test workspaces, runs test packs through the
/// Testing view, runs single tree-clicked tests with the configured CLI, and
/// CodeQL: Accept Test Output accepts open or failed tests.
#[cfg(unix)]
#[test]
fn codeql_testing_run_tree_click_status_and_accept_output() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::widgets::command_palette::Command;

    assert_eq!(
        Command::from_id("codeql_run_tests"),
        Some(Command::CodeqlRunTests)
    );
    assert_eq!(Command::CodeqlRunTests.title(), "CodeQL: Run Tests");
    assert_eq!(
        Command::from_id("codeql_accept_test_output"),
        Some(Command::CodeqlAcceptTestOutput)
    );

    // #856: finishing a passing test run replaces "Running CodeQL tests" with the outcome.
    {
        let mut s = CodeqlStandIn::new();
        s.will(STAND_IN_PASS, 0);
        s.app.run_codeql_tests();
        assert_eq!(s.app.status, "Running CodeQL tests");
        s.finish();
        assert!(
            s.app.status.starts_with("CodeQL tests passed ("),
            "{}",
            s.app.status
        );
    }

    with_codeql_env(|_home, plain| {
        // Non-test workspace refusal.
        let mut app = codeql_app(plain.to_path_buf());
        app.run_command(Command::CodeqlRunTests);
        assert!(
            app.status.starts_with("No CodeQL tests here"),
            "{}",
            app.status
        );

        // Failing test pack via `CodeqlRunTests`.
        let tmp_bad = tempfile::tempdir().unwrap();
        let root_bad = tmp_bad.path().canonicalize().unwrap();
        std::fs::create_dir_all(root_bad.join("test/Bad")).unwrap();
        std::fs::write(
            root_bad.join("test/qlpack.yml"),
            "name: acme/tests\nextractor: rust\ntests: .\n",
        )
        .unwrap();
        std::fs::write(root_bad.join("test/Bad/Bad.ql"), "select 1").unwrap();
        std::fs::write(root_bad.join("test/Bad/Bad.expected"), "").unwrap();
        let bin_bad = tempfile::tempdir().unwrap();
        let log_bad = bin_bad.path().join("calls.log");
        let prog_bad = write_script(
            bin_bad.path(),
            "codeql",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 echo '[1/1 comp 1s eval 9ms] FAILED(RESULT) {root}/test/Bad/Bad.ql'\n\
                 echo '--- expected'\necho '+++ actual'\necho '+| 1 |'\n\
                 echo '0 tests passed; 1 tests failed:'\nexit 1\n",
                log = log_bad.display(),
                root = root_bad.display(),
            ),
        );
        let mut app = App::new(root_bad).unwrap();
        let _config = add_codeql(&mut app);
        app.set_codeql_program(prog_bad);
        app.run_command(Command::CodeqlRunTests);
        assert_eq!(app.status, "Running CodeQL tests");
        assert!(app.sidebar_view == SidebarView::Testing);
        wait_codeql("failing CodeQL test run", || {
            let _ = app.test_worker.drain(&mut app.testing);
            !app.testing.is_busy()
                && app
                    .testing
                    .cases_for_test()
                    .contains(&(String::from("test/Bad::Bad.ql"), TestStatus::Failed))
        });
        assert_eq!(app.testing.failed_count(), 1);
        assert_eq!(
            std::fs::read_to_string(&log_bad).unwrap(),
            "test run test\n"
        );

        // Single clicked test in tree uses configured CLI, then Accept Test Output.
        let tmp_find = tempfile::tempdir().unwrap();
        let root_find = tmp_find.path().canonicalize().unwrap();
        let dir = root_find.join("test/Find");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            root_find.join("test/qlpack.yml"),
            "name: acme/tests\ntests: .\n",
        )
        .unwrap();
        std::fs::write(dir.join("Find.qlref"), "Find.ql\n").unwrap();
        std::fs::write(dir.join("Find.expected"), "old\n").unwrap();
        let bin_find = tempfile::tempdir().unwrap();
        let log_find = bin_find.path().join("calls.log");
        let prog_find = write_script(
            bin_find.path(),
            "codeql",
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 echo '[1/1 comp 1s eval 9ms] PASSED {root}/test/Find/Find.qlref'\nexit 0\n",
                log = log_find.display(),
                root = root_find.display(),
            ),
        );
        let mut app = App::new(root_find.clone()).unwrap();
        let _config = add_codeql(&mut app);
        app.set_codeql_program(prog_find);
        app.run_test(String::from("test/Find::Find.qlref"));
        wait_codeql("clicked CodeQL test", || {
            let _ = app.test_worker.drain(&mut app.testing);
            app.testing.status_of("test/Find::Find.qlref") == Some(TestStatus::Passed)
        });
        assert_eq!(
            std::fs::read_to_string(&log_find).unwrap(),
            "test run test/Find/Find.qlref\n"
        );

        // CodeQL: Accept Test Output (no target, missing .actual, open test, failed tests).
        let bin_acc = tempfile::tempdir().unwrap();
        app.set_codeql_program(fake_codeql(bin_acc.path(), "", 0, ""));
        app.run_command(Command::CodeqlAcceptTestOutput);
        assert!(
            app.status.starts_with("No CodeQL test to accept"),
            "{}",
            app.status
        );
        app.editor.open(&dir.join("Find.expected")).unwrap();
        app.run_command(Command::CodeqlAcceptTestOutput);
        assert!(app.status.starts_with("No actual output"), "{}", app.status);

        std::fs::write(dir.join("Find.actual"), "new\n").unwrap();
        app.run_command(Command::CodeqlAcceptTestOutput);
        wait_codeql("accept open test", || app.drain_codeql_pack_job());
        assert_eq!(app.status, "Accepted the output of Find.qlref as expected");
        assert_eq!(
            std::fs::read_to_string(bin_acc.path().join("codeql-calls.log"))
                .unwrap()
                .trim(),
            format!("test accept {}", dir.join("Find.qlref").display())
        );

        app.editor.open(&root_find.join("test/qlpack.yml")).unwrap();
        app.testing.apply_case(TestCase {
            name: String::from("test/Find::Find.qlref"),
            status: TestStatus::Failed,
        });
        app.run_command(Command::CodeqlAcceptTestOutput);
        wait_codeql("accept failed tests", || app.drain_codeql_pack_job());
        assert_eq!(app.status, "Accepted the output of Find.qlref as expected");
    });
}

/// #578: Copy Version copies croft + CLI version, Check for CLI Updates
/// detects newer releases, Download CLI installs/switches/reuses the managed
/// CLI or reports offline failures, and `codeql_cli_path` in settings retains
/// precedence over managed copies.
#[cfg(unix)]
#[test]
fn codeql_cli_version_update_check_and_download() {
    use crate::widgets::command_palette::Command;

    with_codeql_env(|home, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let urls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut app = codeql_app(tmp.to_path_buf());

        // Offline download failure reports reason and keeps default CLI program.
        app.codeql_jobs.cli_net = offline_codeql_net("2.30.0", None, urls.clone());
        app.start_codeql_cli_download("codeql-linux64.zip");
        wait_codeql("failed CLI download", || {
            app.drain_codeql_cli_download();
            app.codeql_jobs.cli_download.is_none()
        });
        assert_eq!(
            app.status,
            "Could not install the CodeQL CLI: download failed: offline"
        );
        assert_eq!(app.codeql_jobs.program, PathBuf::from("codeql"));

        // Copy version, check for updates, download and switch, verify up-to-date & reuse.
        let zip = bin.path().join("release.zip");
        crate::codeql_cli::write_test_archive(&zip, "#!/bin/sh\necho 2.30.0\n");
        let urls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        app.codeql_jobs.cli_net = offline_codeql_net("2.30.0", Some(zip.clone()), urls.clone());
        let on_path = fake_codeql_with(bin.path(), "", "echo 2.19.3");
        app.set_codeql_program(on_path);
        app.codeql_jobs.cli_source = crate::codeql_cli::Source::Path;

        app.run_command(Command::CodeqlCopyVersion);
        wait_codeql("version copy", || app.drain_codeql_version());
        assert_eq!(app.status, "Copied CodeQL version information");
        let clip = crate::clipboard::read_string().unwrap();
        assert!(clip.contains(concat!("croft version: ", env!("CARGO_PKG_VERSION"))));
        assert!(clip.contains("CodeQL CLI version: 2.19.3"));
        assert_eq!(
            std::fs::read_to_string(bin.path().join("codeql-calls.log"))
                .unwrap()
                .trim(),
            "version --format=terse"
        );

        app.run_command(Command::CodeqlCheckCliUpdates);
        wait_codeql("CLI update check", || app.drain_codeql_cli_check());
        assert_eq!(
            app.status,
            "CodeQL CLI v2.30.0 is available \u{2014} run CodeQL: Download CLI to install it"
        );

        app.start_codeql_cli_download("codeql-linux64.zip");
        wait_codeql("CLI download", || {
            app.drain_codeql_cli_download();
            app.codeql_jobs.cli_download.is_none()
        });
        assert_eq!(
            app.status,
            "Installed CodeQL CLI v2.30.0 and switched to it"
        );
        let root = crate::codeql_cli::cli_root(&home.join(".cache").join("croft"));
        assert_eq!(
            urls.lock().unwrap().as_slice(),
            [crate::codeql_cli::download_url(
                "2.30.0",
                "codeql-linux64.zip"
            )]
        );
        assert_eq!(
            app.codeql_jobs.program,
            crate::codeql_cli::managed_program(&root, "2.30.0")
        );
        assert!(!root.join("2.30.0.download.zip").exists());

        app.run_command(Command::CodeqlCheckCliUpdates);
        wait_codeql("up-to-date CLI check", || app.drain_codeql_cli_check());
        assert_eq!(app.status, "The CodeQL CLI is up to date (v2.30.0)");

        app.start_codeql_cli_download("codeql-linux64.zip");
        wait_codeql("reused CLI download", || {
            app.drain_codeql_cli_download();
            app.codeql_jobs.cli_download.is_none()
        });
        assert_eq!(
            app.status,
            "Installed CodeQL CLI v2.30.0 and switched to it"
        );
        assert_eq!(urls.lock().unwrap().len(), 1);

        // Settings CLI keeps precedence over downloaded pinned release; clearing resolves managed.
        std::fs::remove_dir_all(&root).unwrap();
        let bin2 = tempfile::tempdir().unwrap();
        let mut app2 = codeql_app(tmp.to_path_buf());
        app2.codeql_jobs.cli_net = offline_codeql_net("2.30.0", Some(zip), urls.clone());
        let mine = fake_codeql(bin2.path(), "", 0, "");
        app2.codeql_jobs.cli_setting = Some(mine.display().to_string());
        app2.resolve_codeql_cli();
        assert_eq!(
            app2.codeql_jobs.cli_source,
            crate::codeql_cli::Source::Settings
        );
        app2.start_codeql_cli_download("codeql-linux64.zip");
        wait_codeql("pinned CLI download", || {
            app2.drain_codeql_cli_download();
            app2.codeql_jobs.cli_download.is_none()
        });
        assert_eq!(
            app2.status,
            format!(
                "Installed CodeQL CLI v{}; codeql_cli_path in settings still takes precedence",
                crate::codeql_cli::PINNED_VERSION
            )
        );
        assert_eq!(app2.codeql_jobs.program, mine);

        app2.codeql_jobs.cli_setting = None;
        let resolved =
            crate::codeql_cli::resolve(None, None, None, &crate::paths::croft_cache_dir());
        assert_eq!(
            resolved.source,
            crate::codeql_cli::Source::Managed(crate::codeql_cli::PINNED_VERSION.into())
        );
    });
}

/// #578: with no CLI in settings, on `PATH` or in croft's cache, running a
/// query downloads one and then runs it, a pack's queries in turn; a failed
/// download says why and leaves no run behind, and a cancel drops the wait.
#[cfg(unix)]
#[test]
fn a_query_run_without_a_cli_downloads_one_and_then_runs() {
    use crate::widgets::command_palette::Command;
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    if crate::codeql_cli::asset_name(os, arch).is_none()
        || crate::proc::find::on_path("codeql").is_some()
    {
        return;
    }
    with_codeql_env(|_, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let script = std::fs::read_to_string(fake_codeql(bin.path(), "col0\n1\n", 0, "")).unwrap();
        let zip = bin.path().join("release.zip");
        crate::codeql_cli::write_test_archive(&zip, &script);
        let urls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut app = codeql_query_fixture(tmp, "select 1");
        let settle = |app: &mut App| {
            wait_codeql("CLI download", || {
                app.drain_codeql_cli_download();
                app.codeql_jobs.cli_download.is_none()
            });
        };
        let runs = || crate::codeql_query::History::load(&App::codeql_history_path()).entries;

        app.codeql_jobs.cli_net = offline_codeql_net("2.30.0", None, urls.clone());
        app.run_command(Command::CodeqlRunQuery);
        assert_eq!(
            app.status,
            "Downloading the CodeQL CLI; q.ql runs when it is ready"
        );
        settle(&mut app);
        assert_eq!(
            app.status,
            "Could not install the CodeQL CLI: download failed: offline"
        );
        assert!(app.codeql_jobs.cli_wait.is_none() && app.codeql_jobs.run.is_none());
        assert!(runs().is_empty(), "nothing ran, so no history entry");

        app.run_command(Command::CodeqlRunQuery);
        app.run_command(Command::CodeqlCancelRunningQuery);
        settle(&mut app);
        assert!(app.codeql_jobs.cli_wait.is_none() && app.codeql_jobs.run.is_none());

        // Esc drops a whole batch that waits, its first query too.
        let other = tmp.join("r.ql");
        std::fs::write(&other, "select 2").unwrap();
        app.run_codeql_batch(vec![tmp.join("q.ql"), other.clone()], "none");
        app.handle_codeql_key(KeyEvent::from(KeyCode::Esc));
        assert!(!app.codeql_jobs.run_pending() && app.codeql_jobs.run_queue.is_empty());
        settle(&mut app);

        // A selection in a query saved again since is not evaluated.
        let q = tmp.join("q.ql");
        app.run_codeql_file(q.clone(), "select 1");
        let quick = crate::codeql_qs::QuickEval {
            span: crate::codeql_qs::Span {
                line: 1,
                column: 1,
                end_line: 1,
                end_column: 6,
            },
            count: false,
            label: String::from("select"),
        };
        let mut held = app.codeql_jobs.cli_wait.take().unwrap();
        held.mode = super::super::codeql::CodeqlRunMode::Quick(quick);
        std::fs::write(&q, "\nselect 1").unwrap();
        app.resume_held_codeql_run(held);
        assert_eq!(
            app.status,
            "q.ql changed while the CodeQL CLI downloaded; select what to evaluate again"
        );
        assert!(!app.codeql_jobs.run_pending());
        std::fs::write(&q, "select 1").unwrap();
        settle(&mut app);

        app.codeql_jobs.cli_net = offline_codeql_net("2.30.0", Some(zip), urls);
        app.run_codeql_batch(vec![tmp.join("q.ql"), other], "none");
        assert!(app.codeql_jobs.cli_wait.is_some());
        // Meanwhile another query is turned away, not put in its place, and
        // selecting another database does not move what was asked for.
        app.run_command(Command::CodeqlRunQuery);
        assert_eq!(
            app.status,
            "A CodeQL query is already waiting for the CLI to download"
        );
        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        let asked = store.databases[store.current.unwrap()].path.clone();
        let mut second = store.databases[store.current.unwrap()].clone();
        second.path = tmp.join("second-db");
        std::fs::create_dir_all(&second.path).unwrap();
        store.databases.push(second);
        store.current = Some(store.databases.len() - 1);
        store.save(&App::codeql_db_store_path()).unwrap();
        // The query is saved again too: the text on record is what ran.
        std::fs::write(tmp.join("q.ql"), "select 3").unwrap();
        settle(&mut app);
        wait_for_codeql(&mut app);
        assert_eq!(app.status, "Ran 2 CodeQL queries");
        let done = runs();
        assert_eq!(done.len(), 2);
        assert!(
            done.iter()
                .all(|e| e.database_path.as_ref() == Some(&asked))
        );
        let first = done.iter().find(|e| e.query.ends_with("q.ql")).unwrap();
        let text = crate::codeql_query::query_text_path(&first.output, &first.query);
        assert_eq!(std::fs::read_to_string(text).unwrap(), "select 3");
        assert!(
            done.iter()
                .all(|e| e.status == crate::codeql_query::RunStatus::Succeeded)
        );
    });
}

/// While a batch waits for the CLI, "Delete Unused Databases" keeps the
/// databases it is for, and one removed by hand fails alone.
#[cfg(unix)]
#[test]
fn a_batch_that_waits_for_the_cli_keeps_its_databases_and_loses_only_a_removed_one() {
    with_codeql_env(|_, tmp| {
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(tmp, "select 1");
        let cache = App::codeql_db_cache_dir();
        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        let [first, second, idle] = ["first", "second", "idle"].map(|name| {
            let path = make_codeql_db(&cache.join(name), name, "go");
            store.add(&path).unwrap();
            path
        });
        store.current = Some(0);
        store.save(&App::codeql_db_store_path()).unwrap();

        let query = tmp.join("q.ql");
        app.codeql_jobs.batch = (2, 0);
        app.codeql_jobs.cli_wait = Some(super::super::codeql::CodeqlHeldRun {
            query: query.clone(),
            source: String::from("select 1"),
            on_disk: Some(String::from("select 1")),
            mode: super::super::codeql::CodeqlRunMode::Whole,
            database: first.clone(),
        });
        let next = crate::codeql_query::QueuedRun {
            query,
            database: second.clone(),
        };
        app.codeql_jobs.run_queue.push_back(next);
        assert_eq!(app.unused_codeql_databases(), [idle]);

        let mut store = crate::codeql_db::DatabaseStore::load(&App::codeql_db_store_path());
        store.databases.retain(|db| db.path != first);
        store.save(&App::codeql_db_store_path()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let program = fake_codeql(bin.path(), "col0\n1\n", 0, "");
        let installed = Ok((String::from("2.30.0"), program));
        tx.send(crate::codeql_cli::JobUpdate::Done(installed))
            .unwrap();
        app.codeql_jobs.cli_download = Some(rx);
        app.drain_codeql_cli_download();
        wait_for_codeql(&mut app);
        assert_eq!(app.status, "Ran 2 CodeQL queries, 1 failed");
        let ran = crate::codeql_query::History::load(&App::codeql_history_path()).entries;
        let on: Vec<_> = ran.iter().map(|e| e.database_path.clone()).collect();
        assert_eq!(on, [Some(second)]);
    });
}

/// Spawning `codeql` retries a briefly busy executable (ETXTBSY) for stdout,
/// command, and version calls, fails within a bounded window if it stays busy,
/// and fails immediately when the binary is missing.
#[test]
fn codeql_cli_spawn_retries_busy_executable_and_fails_missing() {
    let dir = tempfile::tempdir().unwrap();
    let started = std::time::Instant::now();
    let err = App::codeql_stdout(&dir.path().join("codeql"), &[]).unwrap_err();
    assert!(
        err.starts_with("could not run codeql: No such file"),
        "{err}"
    );
    assert!(started.elapsed() < std::time::Duration::from_millis(200));

    #[cfg(unix)]
    {
        let short = std::time::Duration::from_millis(100);
        let d1 = tempfile::tempdir().unwrap();
        assert_eq!(
            App::codeql_stdout(&busy_codeql(d1.path(), short), &[]),
            Ok(String::from("ran\n"))
        );
        let d2 = tempfile::tempdir().unwrap();
        assert_eq!(
            App::codeql_command(&busy_codeql(d2.path(), short), &[]),
            Ok(())
        );
        let d3 = tempfile::tempdir().unwrap();
        assert_eq!(
            App::read_codeql_version(&busy_codeql(d3.path(), short)),
            Ok(String::from("ran"))
        );

        let d4 = tempfile::tempdir().unwrap();
        let bin = busy_codeql(d4.path(), std::time::Duration::from_secs(3));
        let started = std::time::Instant::now();
        let err = App::codeql_stdout(&bin, &[]).unwrap_err();
        assert!(
            err.starts_with("could not run codeql: Text file busy"),
            "{err}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the wait is bounded, took {:?}",
            started.elapsed()
        );
    }
}

// ---------------------------------------------------------------------------
// Query creation, run prerequisites, and async query discovery walk (#840)
// ---------------------------------------------------------------------------

/// #578: Running a query requires an open `.ql` file and a current database;
/// CodeQL: Create Query scaffolds a starter query into the selected pack (and
/// refuses duplicates) or creates a query + `qlpack.yml` in an empty workspace.
#[test]
fn creating_a_codeql_query_and_run_prerequisites() {
    use crate::widgets::codeql::{Action, Hit, Section};
    use crate::widgets::command_palette::Command;
    use crate::widgets::input_prompt::InputPurpose;

    with_codeql_env(|_home, tmp| {
        // Running a query needs an open .ql file and a current database.
        let prereq = tmp.join("prereq");
        std::fs::create_dir_all(&prereq).unwrap();
        std::fs::write(prereq.join("a.rs"), "fn main() {}\n").unwrap();
        let mut app = codeql_app(prereq.clone());
        app.editor.open(&prereq.join("a.rs")).unwrap();
        app.run_command(Command::CodeqlRunQuery);
        assert!(app.status.contains("Open a .ql query"), "{}", app.status);
        std::fs::write(prereq.join("q.ql"), "select 1").unwrap();
        app.editor.open(&prereq.join("q.ql")).unwrap();
        app.run_command(Command::CodeqlRunQuery);
        assert!(
            app.status.contains("Add a CodeQL database"),
            "{}",
            app.status
        );
        assert!(app.codeql_jobs.run.is_none());

        // Creating a query in a selected pack writes, opens, focuses, lists it, and refuses duplicates.
        let ws = tmp.join("with-pack");
        let pack = ws.join("pack");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join("qlpack.yml"), "name: acme/go\nextractor: go\n").unwrap();
        std::fs::write(pack.join("a.ql"), "select 1").unwrap();
        let mut app = codeql_app(ws);
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        app.focus = Pane::Tree;
        let row = app
            .codeql
            .lines()
            .iter()
            .position(|l| {
                matches!(
                    l,
                    crate::widgets::codeql::Line::Action(Action::TogglePack(0), _)
                )
            })
            .expect("the pack is listed");
        app.codeql.selected = row;
        app.run_command(Command::CodeqlCreateQuery);
        let prompt = app.input_prompt.as_ref().expect("a name is asked for");
        assert_eq!(
            prompt.purpose,
            InputPurpose::CodeqlCreateQuery {
                dir: pack.clone(),
                language: Some(String::from("go")),
            }
        );
        assert!(prompt.title.contains("acme/go"), "{}", prompt.title);
        type_and_enter(&mut app, "find-calls");
        let created = pack.join("find-calls.ql");
        let text = std::fs::read_to_string(&created).expect("written");
        assert!(text.contains("\nimport go\n"), "{text}");
        assert!(text.contains("@id go/find-calls"), "{text}");
        assert_eq!(app.editor.path.as_deref(), Some(created.as_path()));
        assert!(app.focus == Pane::Editor);
        assert!(app.codeql.queries[0].queries.contains(&created), "listed");
        assert!(app.status.contains("pack/find-calls.ql"), "{}", app.status);
        assert!(!pack.join("sub").exists());

        app.set_sidebar_view(SidebarView::CodeQL);
        app.focus = Pane::Tree;
        press(&mut app, KeyCode::Char('n'));
        type_and_enter(&mut app, "find-calls.ql");
        assert!(app.status.contains("already exists"), "{}", app.status);
        assert_eq!(std::fs::read_to_string(&created).unwrap(), text);

        // Empty workspace: welcome row writes query + qlpack.yml in the chosen language.
        let empty = tmp.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut app = codeql_app(empty.clone());
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        app.focus = Pane::Tree;
        app.codeql.language = Some(6);
        app.codeql.collapsed.insert(Section::Databases);
        app.codeql.toggle(Section::Queries);
        let row = app
            .codeql
            .lines()
            .iter()
            .position(|l| {
                matches!(
                    l,
                    crate::widgets::codeql::Line::Action(Action::CreateQuery, _)
                )
            })
            .expect("the welcome offers to create one");
        app.codeql.selected = row;
        assert_eq!(
            app.codeql.selected_hit(),
            Some(Hit::Action(Action::CreateQuery))
        );
        press(&mut app, KeyCode::Enter);
        type_and_enter(&mut app, "hello");
        let created = empty.join("hello.ql");
        assert!(
            std::fs::read_to_string(&created)
                .unwrap()
                .contains("import python"),
            "{}",
            app.status
        );
        let qlpack = std::fs::read_to_string(empty.join("qlpack.yml")).unwrap();
        assert!(qlpack.contains("codeql/python-all"), "{qlpack}");
        assert_eq!(app.editor.path.as_deref(), Some(created.as_path()));
        assert!(
            app.codeql
                .queries
                .iter()
                .any(|p| p.queries.contains(&created)),
            "{:?}",
            app.codeql.queries
        );
        assert_eq!(
            Command::from_id("codeql_create_query"),
            Some(Command::CodeqlCreateQuery)
        );
        assert_eq!(Command::CodeqlCreateQuery.title(), "CodeQL: Create Query");
    });
}

/// #840: Opening the CodeQL view runs workspace query discovery off the UI
/// thread, keeps an in-flight walk on reopen, drops stale walks when a query
/// is created or a worker dies, and never lands or reuses a walk from a
/// workspace root the app has already left.
#[test]
fn codeql_async_query_walk_lifecycle_and_workspace_switch() {
    use crate::widgets::codeql::Line;

    with_codeql_env(|_home, _tmp| {
        // 1) View switches immediately, shows "Discovering queries…", then lands on drain.
        let go_ws = codeql_pack_workspace_840("acme/go");
        let pack = go_ws.path().join("pack");
        let mut app = codeql_app(go_ws.path().to_path_buf());
        assert!(
            !app.drain_codeql_queries(),
            "nothing in flight, nothing changes"
        );
        app.open_codeql_view();
        assert_eq!(app.sidebar_view, SidebarView::CodeQL);
        assert!(
            app.codeql_jobs.queries_job.is_some(),
            "the walk is off the UI thread"
        );
        assert!(app.codeql.queries.is_empty());
        assert!(
            app.codeql
                .lines()
                .contains(&Line::Text("Discovering queries\u{2026}"))
        );
        wait_for_codeql_queries(&mut app);
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme/go"]);
        assert!(!app.codeql.discovering_queries);

        // 2) Reopening while a walk is in flight keeps that walk (channel delivery proves it).
        let (tx, rx) = std::sync::mpsc::channel();
        app.codeql_jobs.queries_job = Some((app.workspace_root().to_path_buf(), rx));
        app.open_codeql_view();
        tx.send(vec![crate::codeql_query::QueryPack {
            name: String::from("acme/in-flight"),
            language: None,
            dir: go_ws.path().to_path_buf(),
            queries: Vec::new(),
        }])
        .unwrap();
        assert!(app.drain_codeql_queries());
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme/in-flight"]);

        // 3) A dead walk thread clears discovering_queries and leaves the list intact.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<crate::codeql_query::QueryPack>>();
        drop(tx);
        app.codeql_jobs.queries_job = Some((app.workspace_root().to_path_buf(), rx));
        app.codeql.discovering_queries = true;
        assert!(app.drain_codeql_queries());
        assert!(!app.codeql.discovering_queries);
        assert!(app.codeql_jobs.queries_job.is_none());

        // 4) Double-opening on the current root lands normally; creating a query drops older walk.
        app.open_codeql_view();
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme/go"]);
        assert!(!app.codeql.discovering_queries);

        app.open_codeql_view();
        assert!(app.codeql_jobs.queries_job.is_some());
        assert_eq!(app.codeql.queries[0].queries, [pack.join("a.ql")]);
        app.submit_create_codeql_query(&pack, Some("go"), "later");
        let created = pack.join("later.ql");
        assert!(
            app.codeql.queries[0].queries.contains(&created),
            "{:?}",
            app.codeql.queries
        );
        assert!(
            !app.drain_codeql_queries(),
            "the older walk is dropped, never listed over the new query"
        );

        // 5) Workspace switch discards old root's walk (whether drained or reopened immediately).
        let a = codeql_pack_workspace_840("acme/a");
        let b = codeql_pack_workspace_840("acme/b");
        let mut app = codeql_app(a.path().to_path_buf());
        app.open_codeql_view();
        assert!(
            app.codeql_jobs.queries_job.is_some(),
            "fixture: a's walk in flight"
        );
        app.change_workspace_root(b.path().to_path_buf());
        app.settle_workspace_load();
        wait_for_codeql_queries(&mut app);
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert!(
            !names.contains(&"acme/a"),
            "a's queries landed on b: {names:?}"
        );
        app.open_codeql_view();
        wait_for_codeql_queries(&mut app);
        let names: Vec<&str> = app.codeql.queries.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme/b"]);

        let mut app2 = codeql_app(a.path().to_path_buf());
        app2.open_codeql_view();
        app2.change_workspace_root(b.path().to_path_buf());
        app2.settle_workspace_load();
        // Undrained, a's walk is still in flight; reopening walks b instead of waiting on a.
        app2.open_codeql_view();
        wait_for_codeql_queries(&mut app2);
        let names: Vec<&str> = app2
            .codeql
            .queries
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["acme/b"]);
    });
}

// ---------------------------------------------------------------------------
// SARIF viewer integration with CodeQL databases and multi-log / baseline
// ---------------------------------------------------------------------------

/// #1369: CodeQL SARIF results resolve `%SRCROOT%` through the database's
/// `sourceLocationPrefix` (including for added logs), fall back read-only to
/// `src.zip`, and convert UTF-16 columns across non-BMP characters.
#[test]
fn codeql_sarif_results_open_from_db_source_archive_and_added_logs() {
    with_codeql_env(|_home, tmp| {
        // 1) Local `sourceLocationPrefix` sub-folder opens directly without Locate prompt.
        let app_dir = tmp.join("cq/app");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("web.py"), WEB_PY_1369).unwrap();
        let db_local = tmp.join("db-local");
        std::fs::create_dir_all(&db_local).unwrap();
        std::fs::write(
            db_local.join(crate::codeql_db::DB_MARKER),
            format!("sourceLocationPrefix: {}\n", app_dir.display()),
        )
        .unwrap();
        let log_local = codeql_run_on(tmp, &db_local);
        let mut app = codeql_app(tmp.join("cq"));
        app.editor.open_preview(&log_local).unwrap();
        app.editor.sarif.as_mut().unwrap().selected = 1;
        app.open_selected_sarif_result();
        assert!(
            app.input_prompt.is_none(),
            "no Locate prompt: {}",
            app.status
        );
        assert_eq!(
            app.editor.path.as_deref(),
            Some(app_dir.join("web.py").as_path())
        );
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (3, 4));

        // 2) An added CodeQL log inside another SARIF viewer looks up its own database.
        let other = tmp.join("ci.sarif");
        std::fs::write(
            &other,
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"lint"}},"results":[
                {"message":{"text":"elsewhere"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"gone.py"},"region":{"startLine":1}}}]}
            ]}]}"#,
        )
        .unwrap();
        app.editor.open_preview(&other).unwrap();
        {
            let view = app.editor.sarif.as_mut().unwrap();
            let parsed =
                crate::sarif::load::parse_log(&std::fs::read_to_string(&log_local).unwrap())
                    .unwrap();
            assert!(view.add_log(&log_local, parsed));
            let rows = view.rows();
            view.selected = rows
                .iter()
                .position(|r| matches!(r, crate::sarif::view::Row::Item { entry } if view.entries[*entry].log == 1))
                .unwrap();
        }
        app.open_selected_sarif_result();
        assert!(
            app.input_prompt.is_none(),
            "no Locate prompt: {}",
            app.status
        );
        assert_eq!(
            app.editor.path.as_deref(),
            Some(app_dir.join("web.py").as_path())
        );

        // 3) Source not on this machine opens read-only from `src.zip`.
        let db_zip = tmp.join("db-zip");
        std::fs::create_dir_all(&db_zip).unwrap();
        std::fs::write(
            db_zip.join(crate::codeql_db::DB_MARKER),
            "sourceLocationPrefix: /home/someone/app\n",
        )
        .unwrap();
        write_zip(
            &db_zip.join("src.zip"),
            &[("home/someone/app/web.py", WEB_PY_1369.as_bytes())],
        );
        let log_zip = codeql_run_on(&tmp.join("arc"), &db_zip);
        app.editor.open_preview(&log_zip).unwrap();
        app.editor.sarif.as_mut().unwrap().selected = 1;
        app.open_selected_sarif_result();
        assert!(
            app.input_prompt.is_none(),
            "no Locate prompt: {}",
            app.status
        );
        let opened = app.editor.path.clone().expect("the archived copy opened");
        assert!(opened.starts_with(croft_cache_dir()), "{opened:?}");
        assert_eq!(opened.file_name().unwrap(), "web.py");
        assert_eq!(app.editor.lines.join("\n"), WEB_PY_1369.trim_end());
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (3, 4));
        assert_eq!(
            app.status,
            "Opened web.py from the CodeQL database's source archive (read-only)"
        );

        // 4) Archived line with non-BMP emoji converts UTF-16 startColumn into character index.
        let db_utf16 = tmp.join("db-utf16");
        std::fs::create_dir_all(&db_utf16).unwrap();
        std::fs::write(
            db_utf16.join(crate::codeql_db::DB_MARKER),
            "sourceLocationPrefix: /home/someone/app\n",
        )
        .unwrap();
        let source = "s = '\u{1F600}'; run(s)\n";
        write_zip(
            &db_utf16.join("src.zip"),
            &[("home/someone/app/web.py", source.as_bytes())],
        );
        let log_utf16 = codeql_run_on(&tmp.join("utf16"), &db_utf16);
        std::fs::write(
            &log_utf16,
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"CodeQL"}},"results":[
                {"message":{"text":"run call"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"web.py","uriBaseId":"%SRCROOT%"},"region":{"startLine":1,"startColumn":11}}}]}
            ]}]}"#,
        )
        .unwrap();
        app.editor.open_preview(&log_utf16).unwrap();
        app.editor.sarif.as_mut().unwrap().selected = 1;
        app.open_selected_sarif_result();
        let opened = app.editor.path.clone().expect("the archived copy opened");
        assert!(opened.starts_with(croft_cache_dir()), "{opened:?}");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 9));
    });
}

/// #577: Moving the cursor onto a finding selects it in a pinned SARIF viewer;
/// adding a second log merges and deduplicates it with Logs-tab removal; and
/// baseline comparison classifies Unchanged/New/Absent without publishing
/// diagnostics for Absent findings.
#[test]
fn sarif_viewer_multi_log_baseline_and_cursor_sync() {
    use crate::sarif::semantics::BaselineState;
    use crate::widgets::input_prompt::InputPurpose;

    // 1) Cursor sync onto a result selects it in the pinned SARIF viewer.
    {
        let (tmp, log) = sarif_nav_fixture();
        let mut app = codeql_app(tmp.path().to_path_buf());
        app.editor.open(&log).unwrap();
        app.editor.pin_active();
        app.open_at(&tmp.path().join("a.rs"), 4, 0).unwrap();
        app.sync_sarif_selection_to_cursor();
        let viewer = (0..app.editor.tab_count())
            .find(|&i| app.editor.tab_path(i).as_deref() == Some(log.as_path()))
            .unwrap();
        let view = app.editor.editors[viewer].sarif.as_ref().unwrap();
        assert_eq!(view.selected_entry().unwrap().message, "second");
    }

    // 2) Multi-log merge, deduplication, and Logs-tab Delete (preserving last log).
    {
        let (tmp, log) = sarif_fixture();
        let second = tmp.path().join("second.sarif");
        std::fs::write(
            &second,
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"other"}},"results":[
                {"ruleId":"Z1","message":{"text":"From the second log."}}]}]}"#,
        )
        .unwrap();
        let mut app = codeql_app(tmp.path().to_path_buf());
        app.editor.open(&log).unwrap();
        app.handle_sarif_key(key(KeyCode::Char('o'), KeyModifiers::NONE));
        assert!(
            matches!(
                app.input_prompt.as_ref().map(|p| &p.purpose),
                Some(InputPurpose::SarifAddLog)
            ),
            "o asks for a log"
        );
        app.submit_sarif_add_log(&second.display().to_string());
        let view = app.editor.sarif.as_ref().unwrap();
        assert_eq!(view.logs.len(), 2);
        assert_eq!(view.entries.len(), 2);
        assert!(
            view.entries
                .iter()
                .any(|e| e.message == "From the second log.")
        );
        app.submit_sarif_add_log(&second.display().to_string());
        assert_eq!(app.editor.sarif.as_ref().unwrap().logs.len(), 2);

        app.handle_sarif_key(key(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_sarif_key(key(KeyCode::Tab, KeyModifiers::NONE));
        let view = app.editor.sarif.as_mut().unwrap();
        assert_eq!(view.tab, crate::sarif::view::Tab::Logs);
        let rows = view.rows();
        view.selected = rows
            .iter()
            .position(|r| matches!(r, crate::sarif::view::Row::Group { label, .. } if label == "second.sarif"))
            .unwrap();
        app.handle_sarif_key(key(KeyCode::Delete, KeyModifiers::NONE));
        let view = app.editor.sarif.as_ref().unwrap();
        assert_eq!(view.logs.len(), 1);
        assert!(
            view.entries
                .iter()
                .all(|e| e.message != "From the second log.")
        );
        app.handle_sarif_key(key(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(
            app.editor.sarif.as_ref().unwrap().logs.len(),
            1,
            "{}",
            app.status
        );
    }

    // 3) Baseline comparison marks Unchanged/New/Absent and omits Absent diagnostics.
    {
        let tmp = tempfile::tempdir().unwrap();
        let result = |rule: &str, file: &str, line: i64| {
            format!(
                r#"{{"ruleId":"{rule}","message":{{"text":"{rule} here"}},"locations":[{{"physicalLocation":{{"artifactLocation":{{"uri":"{file}"}},"region":{{"startLine":{line}}}}}}}]}}"#
            )
        };
        let write_log = |name: &str, results: &[String]| {
            let p = tmp.path().join(name);
            std::fs::write(
                &p,
                format!(
                    r#"{{"version":"2.1.0","runs":[{{"tool":{{"driver":{{"name":"T"}}}},"results":[{}]}}]}}"#,
                    results.join(",")
                ),
            )
            .unwrap();
            p
        };
        for f in ["a.js", "c.js", "d.js"] {
            std::fs::write(tmp.path().join(f), "one\ntwo\nthree\n").unwrap();
        }
        let now = write_log(
            "now.sarif",
            &[result("kept", "a.js", 3), result("fresh", "d.js", 2)],
        );
        let before = write_log(
            "before.sarif",
            &[result("kept", "a.js", 3), result("gone", "c.js", 1)],
        );
        let mut app = codeql_app(tmp.path().to_path_buf());
        app.editor.open(&now).unwrap();
        app.handle_sarif_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(
            matches!(
                app.input_prompt.as_ref().map(|p| &p.purpose),
                Some(InputPurpose::SarifBaseline)
            ),
            "b asks for a baseline"
        );
        app.submit_sarif_baseline(&before.display().to_string());
        let view = app.editor.sarif.as_ref().unwrap();
        assert_eq!(view.baseline, Some(1));
        let state = |rule: &str| {
            view.entries
                .iter()
                .find(|e| e.rule_id == rule)
                .map(|e| e.baseline)
        };
        assert_eq!(state("kept"), Some(BaselineState::Unchanged));
        assert_eq!(state("fresh"), Some(BaselineState::New));
        assert_eq!(state("gone"), Some(BaselineState::Absent));
        assert_eq!(view.entries.len(), 3);
        app.sync_sarif_diagnostics();
        let c = tmp.path().join("c.js");
        assert!(
            app.lsp
                .diagnostics
                .get(&c)
                .is_none_or(|m| m.values().all(Vec::is_empty)),
            "absent results publish no diagnostics"
        );
        assert!(
            app.lsp
                .diagnostics
                .get(&tmp.path().join("d.js"))
                .is_some_and(|m| m.values().any(|v| !v.is_empty()))
        );
    }
}

// ---------------------------------------------------------------------------
// Variant analysis: repository setup, bundling/submission, results, code search
// ---------------------------------------------------------------------------

/// #578: Variant Analysis Repositories CRUD, selection, persistence, corrupt
/// config protection, and per-run Copy Repository List / View Logs actions.
#[test]
fn codeql_variant_analysis_repositories_and_run_actions() {
    use crate::codeql_submit::{parse_progress, parse_submission, record_submitted};
    use crate::codeql_variant::{Item, Selection, VariantConfig};
    use crate::widgets::codeql::{Action, Line, Section};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let mut app = codeql_app(tmp.to_path_buf());
        app.open_codeql_view();
        app.focus = Pane::Tree;
        let saved = || VariantConfig::load(&App::codeql_variant_path()).unwrap();

        // Welcome row sets up controller and refuses invalid repos.
        assert!(app.codeql.folded(Section::VariantAnalysis));
        app.codeql.toggle(Section::VariantAnalysis);
        app.codeql.select_action(Action::SetUpControllerRepository);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(&crate::widgets::input_prompt::InputPurpose::CodeqlControllerRepository)
        );
        type_and_enter(&mut app, "not a repo");
        assert!(
            app.status.contains("is not a GitHub repository"),
            "{}",
            app.status
        );
        assert!(!App::codeql_variant_path().exists(), "nothing saved");
        press(&mut app, KeyCode::Enter);
        type_and_enter(&mut app, "https://github.com/me/ctl.git");
        assert_eq!(saved().controller_repo.as_deref(), Some("me/ctl"));
        assert!(app.codeql.lines().contains(&Line::Action(
            Action::SetUpControllerRepository,
            "Controller: me/ctl".into()
        )));

        // `l` adds a list, `a` adds a repository (deduplicating case-insensitively).
        press(&mut app, KeyCode::Char('l'));
        type_and_enter(&mut app, "top");
        assert_eq!(app.codeql.selected_variant_item(), Some(Item::List(0)));
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(
            app.input_prompt.as_ref().unwrap().title,
            "Add Repository to top"
        );
        type_and_enter(&mut app, "github/codeql");
        assert_eq!(saved().lists[0].repos, ["github/codeql"]);
        assert_eq!(
            app.codeql.selected_variant_item(),
            Some(Item::Repo(Some(0), 0))
        );
        press(&mut app, KeyCode::Char('a'));
        type_and_enter(&mut app, "GitHub/CodeQL");
        assert!(app.status.contains("already in list top"), "{}", app.status);

        // `o` adds an owner; palette adds a single repository.
        press(&mut app, KeyCode::Char('o'));
        type_and_enter(&mut app, "octo-org");
        assert_eq!(saved().owners, ["octo-org"]);
        assert_eq!(app.codeql.selected_variant_item(), Some(Item::Owner(0)));
        app.run_command(Command::CodeqlAddVariantRepo);
        type_and_enter(&mut app, "https://github.com/e/f/tree/main");
        assert_eq!(saved().repos, ["e/f"]);

        // Enter selects target, `g` opens its URL, and config persists across sessions.
        assert_eq!(
            app.codeql.selected_variant_item(),
            Some(Item::Repo(None, 0))
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            saved().selected,
            Some(Selection::Repo {
                nwo: "e/f".into(),
                list: None
            })
        );
        assert!(
            app.codeql
                .lines()
                .contains(&Line::Action(Action::VariantRepo(None, 0), "● e/f".into()))
        );
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.status, "Open https://github.com/e/f");

        let mut again = codeql_app(tmp.to_path_buf());
        again.open_codeql_view();
        assert_eq!(again.codeql.variant, saved());

        // F2 renames a list, Space folds it, Delete removes owner immediately & prompts on list.
        app.codeql.select_variant_item(Item::List(0));
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.input_prompt.as_ref().unwrap().value, "top");
        for _ in 0.."top".len() {
            press(&mut app, KeyCode::Backspace);
        }
        type_and_enter(&mut app, "best");
        assert_eq!(saved().lists[0].name, "best", "{}", app.status);
        press(&mut app, KeyCode::Char(' '));
        assert!(
            !app.codeql
                .lines()
                .iter()
                .any(|l| matches!(l, Line::Action(Action::VariantRepo(Some(_), _), _)))
        );
        assert_eq!(app.codeql.selected_variant_item(), Some(Item::List(0)));

        app.codeql.select_variant_item(Item::Owner(0));
        press(&mut app, KeyCode::Delete);
        assert!(saved().owners.is_empty(), "{}", app.status);
        app.codeql.select_variant_item(Item::List(0));
        press(&mut app, KeyCode::Delete);
        assert!(
            app.input_prompt
                .as_ref()
                .unwrap()
                .title
                .contains("and its 1 repository"),
            "{}",
            app.input_prompt.as_ref().unwrap().title
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(saved().lists.len(), 1, "Esc keeps it");
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Enter);
        assert!(saved().lists.is_empty(), "{}", app.status);
        assert!(app.codeql.selected_hit().is_some(), "still on a row");

        // Run needs an open .ql query; config opens in editor; corrupt JSON is never overwritten.
        app.run_command(Command::CodeqlRunVariantAnalysis);
        assert!(app.status.contains("Open a .ql query"), "{}", app.status);
        app.run_command(Command::CodeqlOpenVariantConfig);
        assert_eq!(
            app.editor.path.as_deref(),
            Some(App::codeql_variant_path().as_path())
        );

        std::fs::write(App::codeql_variant_path(), "{ broken").unwrap();
        app.run_command(Command::CodeqlAddVariantList);
        type_and_enter(&mut app, "x");
        assert!(app.status.contains("unchanged"), "{}", app.status);
        assert_eq!(
            std::fs::read_to_string(App::codeql_variant_path()).unwrap(),
            "{ broken"
        );
        app.open_codeql_view();
        assert!(app.codeql.variant_error);
        assert_eq!(
            Command::from_id("codeql_set_up_controller_repository"),
            Some(Command::CodeqlSetUpController)
        );

        // Variant run actions: copy repository list & view Actions logs (empty -> pending -> ready).
        app.run_command(Command::CodeqlCopyVariantRepoList);
        assert_eq!(app.status, "No variant analysis has been submitted yet");
        let run = parse_submission(
            r#"{"id": 9}"#,
            "me/ctl",
            Path::new("/w/Find.ql"),
            "python",
            0,
        )
        .unwrap();
        record_submitted(&App::codeql_variant_runs_path(), run.clone()).unwrap();
        app.run_command(Command::CodeqlCopyVariantRepoList);
        assert_eq!(
            app.status,
            "Variant analysis 9 has not reported its repositories yet"
        );
        app.run_command(Command::CodeqlViewVariantLogs);
        assert!(
            app.status.contains("has no Actions run yet"),
            "{}",
            app.status
        );

        let mut later = run;
        later.id = 10;
        later.workflow_run = Some(777);
        later.progress = parse_progress(
            r#"{"status": "in_progress", "scanned_repositories": [
                {"repository": {"full_name": "a/b"}, "analysis_status": "succeeded", "result_count": 1},
                {"repository": {"full_name": "c/d"}, "analysis_status": "pending"}]}"#,
        )
        .ok();
        record_submitted(&App::codeql_variant_runs_path(), later).unwrap();
        app.run_command(Command::CodeqlCopyVariantRepoList);
        assert_eq!(
            app.status,
            "Copied the 2 repositories of variant analysis 10"
        );
        assert_eq!(crate::clipboard::read_string().unwrap(), "a/b\nc/d");
        app.run_command(Command::CodeqlViewVariantLogs);
        assert_eq!(
            app.status,
            "Open https://github.com/me/ctl/actions/runs/777"
        );
    });
}

/// #578: "CodeQL: Run Variant Analysis" bundles the open query with its pack,
/// posts it via `gh` to the controller, polls until completion, opens its
/// Markdown report from the side bar, and refuses unsaved queries.
#[test]
fn codeql_run_variant_analysis_bundles_the_query_and_posts_it_to_the_controller() {
    use crate::codeql_submit::load_submitted;
    use crate::codeql_variant::{Item, VariantConfig};
    use crate::widgets::command_palette::Command;
    use base64::Engine;

    with_codeql_env(|_home, tmp| {
        let ws = tmp.join("ws");
        let pack = ws.join("mypack");
        std::fs::create_dir_all(pack.join("src")).unwrap();
        std::fs::write(
            pack.join("qlpack.yml"),
            "name: me/q\nversion: 0.0.1\ndependencies:\n  codeql/python-all: \"*\"\ndefaultSuite:\n  - queries: .\n",
        )
        .unwrap();
        std::fs::write(pack.join("src/Lib.qll"), "predicate p() { any() }").unwrap();
        let query = pack.join("src/Find.ql");
        std::fs::write(&query, "import python\nselect 1").unwrap();

        let log = tmp.join("log");
        let codeql = write_script(
            tmp,
            "codeql",
            &format!(
                r#"#!/bin/sh
echo "codeql $*" >> '{log}'
case "$1 $2" in
  "pack install") exit 0 ;;
  "pack bundle") out="${{4#--output=}}"; dir="$6"
     {{ cat "$dir/qlpack.yml"; (cd "$dir" && find . -type f | sort); }} > "$out" ;;
esac
"#,
                log = log.display()
            ),
        );
        let body = tmp.join("body.json");
        let gh = write_script(
            tmp,
            "gh",
            &format!(
                r#"#!/bin/sh
echo "gh $*" >> '{log}'
case "$2" in
  */variant-analyses/4242)
    if [ -e '{polls}' ]; then
      echo '{{"status": "succeeded", "scanned_repositories": [{{"repository": {{"full_name": "a/b"}}, "analysis_status": "succeeded", "result_count": 3}}, {{"repository": {{"full_name": "c/d"}}, "analysis_status": "succeeded", "result_count": 2}}]}}'
    else
      touch '{polls}'
      echo '{{"status": "in_progress", "scanned_repositories": [{{"repository": {{"full_name": "a/b"}}, "analysis_status": "succeeded", "result_count": 3}}, {{"repository": {{"full_name": "c/d"}}, "analysis_status": "in_progress"}}]}}'
    fi
    exit 0 ;;
esac
while [ $# -gt 0 ]; do [ "$1" = --input ] && cp "$2" '{body}'; shift; done
echo '{{"id": 4242, "actions_workflow_run_id": 99, "skipped_repositories": {{"no_codeql_db_repos": {{"repository_count": 1}}}}}}'
"#,
                log = log.display(),
                body = body.display(),
                polls = tmp.join("polled").display()
            ),
        );

        let mut app = codeql_app(ws);
        app.gh_program = gh;
        app.set_codeql_program(codeql);

        app.editor.open(&query).unwrap();
        app.run_command(Command::CodeqlRunVariantAnalysis);
        assert!(
            app.status.contains("controller repository"),
            "{}",
            app.status
        );

        let mut config = VariantConfig::default();
        config.set_controller("me/ctl").unwrap();
        config.add_list("top").unwrap();
        config.add_repo(Some(0), "a/b").unwrap();
        config.add_repo(Some(0), "c/d").unwrap();
        config.save(&App::codeql_variant_path()).unwrap();
        app.run_command(Command::CodeqlRunVariantAnalysis);
        assert!(
            app.status.contains("Select a repository list"),
            "{}",
            app.status
        );

        config.select(Item::List(0)).unwrap();
        config.save(&App::codeql_variant_path()).unwrap();
        app.run_command(Command::CodeqlRunVariantAnalysis);
        assert!(
            app.status
                .contains("Submitting Find.ql as a variant analysis against 2 repositories"),
            "{}",
            app.status
        );
        wait_until(20, 10, "variant submission", || {
            app.drain_codeql_variant_submit()
        });
        assert_eq!(
            app.status,
            "Variant analysis 4242 of Find.ql submitted, 1 repository skipped: https://github.com/me/ctl/actions/runs/99"
        );

        let asked = std::fs::read_to_string(&log).unwrap();
        assert!(asked.contains("codeql pack install"), "{asked}");
        assert!(
            asked.contains(
                "gh api --method POST repos/me/ctl/code-scanning/codeql/variant-analyses --input"
            ),
            "{asked}"
        );
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&body).unwrap()).unwrap();
        assert_eq!(sent["language"], "python", "from the pack's dependency");
        assert_eq!(sent["repositories"], serde_json::json!(["a/b", "c/d"]));
        let bundled = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(sent["query_pack"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert!(
            bundled.contains("defaultSuite:\n  - query: \"src/Find.ql\"\n"),
            "{bundled}"
        );
        assert!(
            !bundled.contains("queries: ."),
            "the pack's own suite is replaced: {bundled}"
        );
        assert!(bundled.contains("./src/Lib.qll"), "{bundled}");

        let runs = load_submitted(&App::codeql_variant_runs_path());
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].id, runs[0].controller.as_str()), (4242, "me/ctl"));
        assert!(
            !croft_cache_dir()
                .join("codeql/variant")
                .read_dir()
                .is_ok_and(|mut d| d.next().is_some()),
            "the work folder is cleaned up"
        );

        assert_eq!(app.codeql.variant_runs, ["Find.ql · submitted"]);
        let poll = |app: &mut App| {
            app.poll_codeql_variant_runs();
            assert!(app.codeql_jobs.variant_poll.is_some(), "a read started");
            wait_until(20, 10, "variant poll", || app.poll_codeql_variant_runs());
        };
        poll(&mut app);
        assert_eq!(
            app.codeql.variant_runs,
            ["Find.ql · running · 1/2 repos · 3 results"]
        );
        app.poll_codeql_variant_runs();
        assert!(
            app.codeql_jobs.variant_poll.is_none(),
            "not again before the interval"
        );
        app.codeql_jobs.variant_polled = None;
        poll(&mut app);
        assert_eq!(
            app.status,
            "Variant analysis 4242 of Find.ql succeeded: 2/2 repositories, 5 results"
        );
        assert_eq!(
            app.codeql.variant_runs,
            ["Find.ql · succeeded · 2/2 repos · 5 results"]
        );
        let reads = || {
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .filter(|l| l.ends_with("variant-analyses/4242"))
                .count()
        };
        assert_eq!(reads(), 2);
        app.codeql_jobs.variant_polled = None;
        app.poll_codeql_variant_runs();
        assert!(
            app.codeql_jobs.variant_poll.is_none(),
            "a finished run is not read"
        );
        assert_eq!(reads(), 2);

        app.open_codeql_view();
        app.codeql
            .select_action(crate::widgets::codeql::Action::VariantRun(0));
        app.focus = Pane::Tree;
        press(&mut app, KeyCode::Enter);
        let report = app.editor.lines.join("\n");
        assert!(
            report.starts_with("# Variant analysis 4242 of Find.ql"),
            "{report}"
        );
        assert!(
            report.contains("| [c/d](https://github.com/c/d) | succeeded | 2 |  |"),
            "{report}"
        );

        app.editor.open(&query).unwrap();
        app.editor.dirty = true;
        app.run_command(Command::CodeqlRunVariantAnalysis);
        assert!(app.status.contains("Save the query"), "{}", app.status);
    });
}

/// #578: "CodeQL: Run Variant Analysis with Published Pack" downloads the pack,
/// posts its alert queries to the controller, and names the run after the pack.
#[test]
fn codeql_run_variant_analysis_with_a_published_pack_posts_its_alert_queries() {
    use crate::codeql_submit::load_submitted;
    use crate::codeql_variant::{Item, VariantConfig};
    use crate::widgets::command_palette::Command;
    use base64::Engine;

    with_codeql_env(|_home, tmp| {
        let pack = tmp.join("packages/codeql/python-queries/1.8.11");
        std::fs::create_dir_all(pack.join("Security")).unwrap();
        std::fs::write(
            pack.join("qlpack.yml"),
            "name: codeql/python-queries\nextractor: python\n",
        )
        .unwrap();
        for (name, kind) in [
            ("Security/Inject.ql", "path-problem"),
            ("Lines.ql", "metric"),
        ] {
            std::fs::write(pack.join(name), format!("/**\n * @kind {kind}\n */")).unwrap();
        }
        // A library the pack brings along, which the registry may not have.
        let library = pack.join(".codeql/libraries/acme/shared/0.0.1");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("qlpack.yml"), "library: true").unwrap();
        let queries =
            serde_json::to_string(&[pack.join("Security/Inject.ql"), pack.join("Lines.ql")])
                .unwrap();
        let log = tmp.join("log");
        let codeql = write_script(
            tmp,
            "codeql",
            &format!(
                r#"#!/bin/sh
echo "codeql $*" >> '{log}'
case "$1 $2 $3" in
  "pack download acme/missing") echo "A fatal error occurred: no such pack" >&2; exit 2 ;;
  "resolve queries"*) echo '{queries}' ;;
  "pack bundle"*) cp "$7/qlpack.yml" "${{5#--output=}}" ;;
esac
"#,
                log = log.display()
            ),
        );
        let body = tmp.join("body.json");
        let gh = write_script(
            tmp,
            "gh",
            &format!(
                r#"#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = --input ] && cp "$2" '{}'; shift; done
echo '{{"id": 7}}'
"#,
                body.display()
            ),
        );
        std::fs::create_dir(tmp.join("ws")).unwrap();
        let mut app = codeql_app(tmp.join("ws"));
        app.gh_program = gh;
        app.set_codeql_program(codeql);
        let run = |app: &mut App, reference: &str| {
            app.run_command(Command::CodeqlRunVariantPack);
            app.input_prompt.as_mut().expect("which pack").value = String::from(reference);
            app.submit_input_prompt();
        };

        run(&mut app, "python-queries");
        assert!(
            app.status.ends_with("is not a pack: write scope/name"),
            "{}",
            app.status
        );
        run(&mut app, "codeql/python-queries");
        assert!(
            app.status.contains("controller repository"),
            "{}",
            app.status
        );

        let mut config = VariantConfig::default();
        config.set_controller("me/ctl").unwrap();
        config.add_repo(None, "a/b").unwrap();
        config.select(Item::Repo(None, 0)).unwrap();
        config.save(&App::codeql_variant_path()).unwrap();

        run(&mut app, "acme/missing");
        wait_until(20, 10, "a pack that is not there", || {
            app.drain_codeql_variant_submit()
        });
        assert!(
            app.status.contains("downloading the pack failed"),
            "{}",
            app.status
        );
        assert!(load_submitted(&App::codeql_variant_runs_path()).is_empty());

        app.codeql.language = crate::codeql_db::LANGUAGE_IDS
            .iter()
            .position(|l| *l == "python");
        for code in ['Y', 'y'] {
            assert!(app.handle_cmd_k_chord(key(KeyCode::Char(code), KeyModifiers::SHIFT)));
            let offered = app.input_prompt.take().expect("the prompt").value;
            assert_eq!(offered, "codeql/python-queries", "{code}");
        }
        run(&mut app, "codeql/python-queries@1.8.11:Security");
        assert_eq!(
            app.status,
            "Submitting codeql/python-queries@1.8.11:Security as a variant analysis against a/b\u{2026}"
        );
        wait_until(20, 10, "variant submission", || {
            app.drain_codeql_variant_submit()
        });
        assert_eq!(
            app.status,
            "Variant analysis 7 of codeql/python-queries@1.8.11:Security submitted: https://github.com/me/ctl/actions"
        );
        assert_eq!(
            app.codeql.variant_runs,
            ["codeql/python-queries@1.8.11:Security \u{b7} submitted"]
        );
        let asked = std::fs::read_to_string(&log).unwrap();
        for call in [
            "codeql pack download codeql/python-queries@1.8.11\n",
            "codeql resolve queries --format=json codeql/python-queries@1.8.11:Security\n",
        ] {
            assert!(asked.contains(call), "{asked}");
        }
        for step in ["install", "bundle"] {
            let call = format!(
                "codeql pack {step} --additional-packs={} ",
                library.display()
            );
            assert!(asked.contains(&call), "{asked}");
        }
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&body).unwrap()).unwrap();
        assert_eq!(sent["language"], "python");
        let bundled = base64::engine::general_purpose::STANDARD
            .decode(sent["query_pack"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            String::from_utf8(bundled).unwrap(),
            "name: codeql/python-queries\nextractor: python\ndefaultSuite:\n  - query: \"Security/Inject.ql\"\n"
        );
    });
}

/// #578: Variant analysis results download each repository's artifact once,
/// merge SARIF alerts and decoded CSV tables, open cross-repo findings on
/// GitHub, reuse downloads on reopen, and export to Markdown folders or gists.
#[test]
fn codeql_variant_results_are_fetched_once_and_opened_per_repository() {
    use crate::codeql_submit::{parse_progress, parse_submission, record_submitted};
    use crate::widgets::command_palette::Command;
    use std::io::{BufRead, Write};

    with_codeql_env(|_home, tmp| {
        let sarif = r#"{"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "CodeQL"}}, "results": [{"ruleId": "r", "message": {"text": "found it"}, "locations": [{"physicalLocation": {"artifactLocation": {"uri": "src/x.py"}, "region": {"startLine": 4}}}]}]}]}"#;
        let files = std::sync::Arc::new(vec![
            (
                "/ab.zip",
                zip_bytes(&[("results/results.sarif", sarif.as_bytes())]),
            ),
            ("/cd.zip", zip_bytes(&[("results.bqrs", b"binary")])),
        ]);
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        {
            let (files, served) = (files.clone(), served.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                            break;
                        }
                    }
                    served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let body = files
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|(_, b)| b.clone());
                    let mut stream = stream;
                    match body {
                        Some(b) => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                b.len()
                            );
                            let _ = stream.write_all(&b);
                        }
                        None => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                        }
                    }
                }
            });
        }

        let log = tmp.join("log");
        let gh = write_script(
            tmp,
            "gh",
            &format!(
                r#"#!/bin/sh
echo "gh $*" >> '{log}'
case "$2" in
  */repos/a/b) echo '{{"analysis_status": "succeeded", "artifact_url": "http://127.0.0.1:{port}/ab.zip", "database_commit_sha": "abc"}}' ;;
  */repos/c/d) echo '{{"analysis_status": "succeeded", "artifact_url": "http://127.0.0.1:{port}/cd.zip"}}' ;;
  create) echo "- Creating gist"; echo "https://gist.github.com/me/0123" ;;
  *) echo 'HTTP 404: Not Found' >&2; exit 1 ;;
esac
"#,
                log = log.display()
            ),
        );
        let codeql = write_script(
            tmp,
            "codeql",
            &format!(
                r#"#!/bin/sh
echo "codeql $*" >> '{log}'
out="${{4#--output=}}"; printf '"name","count"\n"x","1"\n' > "$out"
"#,
                log = log.display()
            ),
        );

        let mut run = parse_submission(
            r#"{"id": 9}"#,
            "me/ctl",
            Path::new("/w/Find.ql"),
            "python",
            0,
        )
        .unwrap();
        run.progress = parse_progress(
            r#"{"status": "succeeded", "scanned_repositories": [
                {"repository": {"full_name": "a/b"}, "analysis_status": "succeeded", "result_count": 1},
                {"repository": {"full_name": "c/d"}, "analysis_status": "succeeded", "result_count": 1},
                {"repository": {"full_name": "e/f"}, "analysis_status": "succeeded", "result_count": 4},
                {"repository": {"full_name": "g/h"}, "analysis_status": "succeeded", "result_count": 0}]}"#,
        )
        .ok();
        record_submitted(&App::codeql_variant_runs_path(), run).unwrap();

        let mut app = codeql_app(tmp.to_path_buf());
        app.gh_program = gh;
        app.set_codeql_program(codeql);

        app.run_command(Command::CodeqlOpenVariantResults);
        assert!(
            app.status
                .starts_with("Fetching the results of 3 repositories"),
            "{}",
            app.status
        );
        wait_until(20, 10, "variant results fetch", || {
            app.drain_codeql_variant_results()
        });
        let dir = croft_cache_dir().join("codeql/variant-results/me-ctl-9");
        assert!(
            app.status
                .starts_with("Results of 2 repositories; tables in "),
            "{}",
            app.status
        );
        assert!(
            app.status.ends_with("; e/f failed: HTTP 404: Not Found"),
            "{}",
            app.status
        );
        assert_eq!(
            app.editor.path.as_deref(),
            Some(dir.join("results.sarif").as_path())
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("results.csv")).unwrap(),
            "\"repository\",\"name\",\"count\"\n\"c/d\",\"x\",\"1\"\n"
        );
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 2);

        let view = app.editor.sarif.as_mut().expect("the SARIF viewer is open");
        assert_eq!(view.entries.len(), 1);
        view.selected = view
            .rows()
            .iter()
            .position(|r| matches!(r, crate::sarif::view::Row::Item { .. }))
            .unwrap();
        app.open_sarif_loc(&crate::sarif::details::LocRef {
            label: "src/x.py".into(),
            uri: "src/x.py".into(),
            line: 4,
            column: 1,
            ..Default::default()
        });
        assert_eq!(
            app.status,
            "Open https://github.com/a/b/blob/abc/src/x.py#L4"
        );

        let gh_calls = std::fs::read_to_string(&log)
            .unwrap()
            .matches("gh api")
            .count();
        app.run_command(Command::CodeqlOpenVariantResults);
        wait_until(20, 10, "cached variant results fetch", || {
            app.drain_codeql_variant_results()
        });
        assert_eq!(
            served.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "nothing downloaded twice"
        );
        assert_eq!(
            std::fs::read_to_string(&log)
                .unwrap()
                .matches("gh api")
                .count(),
            gh_calls + 1,
            "only the failed repository is asked again"
        );

        // Export to Markdown folder.
        app.run_command(Command::CodeqlExportVariantResults);
        let offered = tmp.join("codeql-variant-analysis-9");
        assert_eq!(
            app.input_prompt.as_ref().map(|p| p.value.clone()),
            Some(offered.display().to_string())
        );
        press(&mut app, KeyCode::Enter);
        wait_until(20, 10, "variant Markdown export", || {
            app.drain_codeql_variant_export()
        });
        assert!(
            app.status
                .starts_with(&format!("Exported 2 repositories to {}", offered.display())),
            "{}",
            app.status
        );
        assert_eq!(
            app.editor.path.as_deref(),
            Some(offered.join("_summary.md").as_path())
        );
        let summary = std::fs::read_to_string(offered.join("_summary.md")).unwrap();
        assert!(summary.contains("| [a/b](a-b.md) | 1 |"), "{summary}");
        assert!(summary.contains("| [c/d](c-d.md) | 1 |"), "{summary}");
        let ab = std::fs::read_to_string(offered.join("a-b.md")).unwrap();
        assert!(
            ab.contains("- found it ([src/x.py:4](https://github.com/a/b/blob/abc/src/x.py#L4))"),
            "{ab}"
        );
        assert!(
            std::fs::read_to_string(offered.join("c-d.md"))
                .unwrap()
                .contains("| x | 1 |")
        );
        assert_eq!(
            served.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "export reuses the downloads"
        );

        // Export as a secret gist, `_summary.md` first.
        app.run_command(Command::CodeqlExportVariantResults);
        if let Some(p) = app.input_prompt.as_mut() {
            p.value = String::from("gist");
        }
        let _ = std::fs::write(&log, "");
        press(&mut app, KeyCode::Enter);
        wait_until(20, 10, "variant gist export", || {
            app.drain_codeql_variant_export()
        });
        assert!(
            app.status
                .starts_with("Exported 2 repositories to https://gist.github.com/me/0123"),
            "{}",
            app.status
        );
        let asked = std::fs::read_to_string(&log).unwrap();
        let gist = asked
            .lines()
            .find(|l| l.starts_with("gh gist create"))
            .unwrap_or_default();
        assert!(
            gist.contains("--desc Find.ql (variant analysis 9 of 2 repositories)"),
            "{gist}"
        );
        let first_file = gist
            .split_whitespace()
            .find(|w| w.ends_with(".md"))
            .unwrap_or_default();
        assert!(first_file.ends_with("/_summary.md"), "{gist}");
    });
}

/// #578: GitHub Code Search runs off the UI thread page by page scoped to the
/// side bar's language, deduplicates repositories into the selected list, and
/// preserves earlier pages on partial rate-limit errors.
#[test]
fn codeql_code_search_adds_the_repositories_it_finds_to_the_selected_list() {
    use crate::codeql_variant::{Item, VariantConfig};
    use crate::widgets::command_palette::Command;

    with_codeql_env(|_home, tmp| {
        let log = tmp.join("gh-args");
        let gh = write_script(
            tmp,
            "gh",
            &format!(
                r#"#!/bin/sh
echo "$@" >> '{log}'
case "$*" in
  *broken*) echo 'gh: Validation Failed (HTTP 422)' >&2; exit 1 ;;
  *cut*" page=1 "*) i=0; while [ $i -lt 100 ]; do echo "c/r$i"; i=$((i+1)); done ;;
  *cut*) echo 'API rate limit exceeded' >&2; exit 1 ;;
  *" page=1 "*) i=0; while [ $i -lt 100 ]; do echo "o/r$((i % 60))"; i=$((i+1)); done; echo "A/B" ;;
  *" page=2 "*) echo o/extra ;;
  *) echo "asked for a page past the short one" >&2; exit 1 ;;
esac
"#,
                log = log.display()
            ),
        );

        let mut app = codeql_app(tmp.to_path_buf());
        app.gh_program = gh;
        app.open_codeql_view();
        app.focus = Pane::Tree;
        let saved = || VariantConfig::load(&App::codeql_variant_path()).unwrap();

        app.run_command(Command::CodeqlVariantCodeSearch);
        assert!(app.input_prompt.is_none());
        assert!(
            app.status.contains("Select a repository list"),
            "{}",
            app.status
        );

        app.codeql
            .toggle(crate::widgets::codeql::Section::VariantAnalysis);
        app.codeql
            .select_action(crate::widgets::codeql::Action::SetUpControllerRepository);
        press(&mut app, KeyCode::Char('l'));
        type_and_enter(&mut app, "found");
        press(&mut app, KeyCode::Char('a'));
        type_and_enter(&mut app, "a/b");
        app.codeql.language = crate::codeql_db::LANGUAGE_IDS
            .iter()
            .position(|l| *l == "python");
        app.codeql.select_variant_item(Item::List(0));

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(
            app.input_prompt.as_ref().unwrap().title,
            "Add Repositories to found with GitHub Code Search"
        );
        type_and_enter(&mut app, "import torch");
        assert!(
            app.status.starts_with("Searching GitHub code"),
            "{}",
            app.status
        );
        wait_until(20, 10, "code search", || app.drain_codeql_code_search());

        let repos = saved().lists[0].repos.clone();
        assert_eq!(repos.len(), 1 + 60 + 1, "{repos:?}");
        assert_eq!(repos[..2], ["a/b", "o/r0"]);
        assert_eq!(repos.last().map(String::as_str), Some("o/extra"));
        assert_eq!(
            app.status, "Added 61 repositories to found (1 already there)",
            "{}",
            app.status
        );
        let asked = std::fs::read_to_string(&log).unwrap();
        assert_eq!(asked.lines().count(), 2, "stops at the short page: {asked}");
        assert!(asked.contains("q=import torch language:python"), "{asked}");

        app.codeql.select_variant_item(Item::List(0));
        app.run_command(Command::CodeqlVariantCodeSearch);
        type_and_enter(&mut app, "broken");
        wait_until(20, 10, "failed code search", || {
            app.drain_codeql_code_search()
        });
        assert!(
            app.status.contains("GitHub Code Search failed"),
            "{}",
            app.status
        );
        assert!(app.status.contains("Validation Failed"), "{}", app.status);
        assert_eq!(saved().lists[0].repos, repos);

        app.codeql.select_variant_item(Item::List(0));
        app.run_command(Command::CodeqlVariantCodeSearch);
        type_and_enter(&mut app, "cut");
        wait_until(20, 10, "partial code search", || {
            app.drain_codeql_code_search()
        });
        assert_eq!(saved().lists[0].repos.len(), repos.len() + 100);
        assert!(
            app.status.starts_with("Added 100 repositories to found; the search stopped early, page 2 failed: API rate limit exceeded"),
            "{}",
            app.status
        );
    });
}

// ---------------------------------------------------------------------------
// End-to-end tests against a real CodeQL CLI (#[ignore]d in normal CI)
// ---------------------------------------------------------------------------

/// Run a published pack's command-injection query through croft against the
/// real CLI and registry (#578), on a Flask app that runs a request argument.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and the pack registry; set CROFT_TEST_CODEQL"]
fn real_published_pack_runs_on_the_selected_database() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "flask",
            &[(
                "app.py",
                "import os\nfrom flask import Flask, request\napp = Flask(__name__)\n\n@app.route(\"/\")\ndef index():\n    os.system(request.args[\"cmd\"])\n    return \"\"\n",
            )],
        );
        app.run_codeql_published_pack("codeql/python-queries:Security/CWE-078/CommandInjection.ql");
        wait_for_real_codeql_run(&mut app, 900);
        let history = crate::codeql_query::History::load(&App::codeql_history_path());
        let entry = &history.entries[history.newest().unwrap()];
        assert_eq!(
            entry.status,
            crate::codeql_query::RunStatus::Succeeded,
            "{}",
            app.status
        );
        let sarif = std::fs::read_to_string(&entry.output).unwrap();
        assert!(
            sarif.contains("\"ruleId\":\"py/command-line-injection\""),
            "{sarif}"
        );
        assert_eq!(entry.results, Some(1));
    });
}

/// The real CLI bundles a published pack whose library was never published
/// itself (#578): `pack create` lays the pack out as the registry would hand
/// it over, and no workspace is near it when croft sends it.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn real_published_pack_brings_its_unpublished_library_along() {
    use crate::codeql_variant::{Item, VariantConfig};
    use base64::Engine;
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let author = tmp.join("author");
        for (file, text) in [
            ("codeql-workspace.yml", "provide:\n  - \"*/qlpack.yml\"\n"),
            (
                "shared/qlpack.yml",
                "name: acme/shared\nversion: 0.0.1\nlibrary: true\n",
            ),
            (
                "shared/AcmeShared.qll",
                "string acmeGreeting() { result = \"hello\" }\n",
            ),
            (
                "app/qlpack.yml",
                "name: acme/app-queries\nversion: 0.0.1\nextractor: python\ndependencies:\n  acme/shared: \"*\"\n  codeql/python-all: \"*\"\n",
            ),
            (
                "app/Files.ql",
                "/**\n * @name Files\n * @kind problem\n * @id acme/files\n * @problem.severity warning\n */\nimport python\nimport AcmeShared\n\nfrom Module m\nselect m, acmeGreeting()\n",
            ),
        ] {
            let path = author.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let registry = tmp.join("registry");
        let app_pack = author.join("app").display().to_string();
        let output = format!("--output={}", registry.display());
        for args in [
            vec!["pack", "install", &app_pack],
            vec!["pack", "create", &output, &app_pack],
        ] {
            let out = std::process::Command::new(&codeql)
                .args(&args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::fs::remove_dir_all(&author).unwrap();
        let published = registry.join("acme/app-queries/0.0.1");
        assert!(
            published
                .join(".codeql/libraries/acme/shared/0.0.1/AcmeShared.qll")
                .is_file()
        );

        // The real CLI, but for asking the registry for this pack by name.
        let wrapped = write_script(
            tmp,
            "codeql",
            &format!(
                r#"#!/bin/sh
case "$1 $2" in
  "pack download") [ "$3" = acme/app-queries ] && exit 0 ;;
  "resolve queries") [ "$4" = acme/app-queries ] && exec '{codeql}' resolve queries --format=json '{published}' ;;
esac
exec '{codeql}' "$@"
"#,
                codeql = codeql.display(),
                published = published.display()
            ),
        );
        let body = tmp.join("body.json");
        let gh = write_script(
            tmp,
            "gh",
            &format!(
                r#"#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = --input ] && cp "$2" '{}'; shift; done
echo '{{"id": 7}}'
"#,
                body.display()
            ),
        );
        let mut config = VariantConfig::default();
        config.set_controller("me/ctl").unwrap();
        config.add_repo(None, "a/b").unwrap();
        config.select(Item::Repo(None, 0)).unwrap();
        config.save(&App::codeql_variant_path()).unwrap();
        std::fs::create_dir(tmp.join("ws")).unwrap();
        let mut app = codeql_app(tmp.join("ws"));
        app.gh_program = gh;
        app.set_codeql_program(wrapped);

        let mut send = |reference: &str| {
            app.run_codeql_variant_pack(reference);
            wait_until(1500, 200, reference, || app.drain_codeql_variant_submit());
            assert!(app.status.contains("submitted"), "{}", app.status);
            let sent: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&body).unwrap()).unwrap();
            assert_eq!(sent["language"], "python");
            let bundle = tmp.join("sent.tgz");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(sent["query_pack"].as_str().unwrap())
                .unwrap();
            std::fs::write(&bundle, bytes).unwrap();
            let listing = std::process::Command::new("tar")
                .arg("-tzf")
                .arg(&bundle)
                .output()
                .unwrap();
            String::from_utf8_lossy(&listing.stdout).into_owned()
        };
        let listing = send("acme/app-queries");
        for file in ["Files.ql", "acme/shared/0.0.1/AcmeShared.qll"] {
            assert!(listing.lines().any(|l| l.ends_with(file)), "{listing}");
        }
        // One of GitHub's own, from the registry.
        let query = "Security/CWE-078/CommandInjection.ql";
        let listing = send(&format!("codeql/python-queries:{query}"));
        assert!(listing.lines().any(|l| l.ends_with(query)), "{listing}");
        let started = std::time::Instant::now();
        let listing = send("codeql/python-queries");
        let count = listing.lines().filter(|l| l.ends_with(".ql")).count();
        let size = std::fs::metadata(&body).unwrap().len();
        eprintln!("whole pack: {count} queries, {size} bytes, {:?}", started.elapsed());
    });
}

/// #578's View CFG against the real CLI: the control flow of a Python
/// function, read with the cursor on its definition.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn view_cfg_reads_a_real_functions_control_flow() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[("app.py", "import os\n\ndef run(cmd):\n    os.system(cmd)\n")],
        );
        app.editor.open(&src.join("app.py")).unwrap();
        app.editor.cursor_row = 2;
        app.run_command(crate::widgets::command_palette::Command::CodeqlViewCfg);
        wait_until(600, 50, "real CFG", || app.drain_codeql_doc());
        assert_eq!(app.status, "Control flow graph");
        let text = app.editor.lines.join("\n");
        assert!(text.contains("- Entry \u{2192} "), "{text}");
        assert!(text.contains("Exit"), "{text}");
    });
}

/// #578's result sets against the real CLI: a query with a `query
/// predicate` beside its `select` gets one CSV per set, not both tables
/// run together in one file.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn a_real_query_with_two_result_sets_decodes_each_to_its_own_csv() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[("app.py", "def run(cmd):\n    print(cmd)\n\nrun(input())\n")],
        );
        let query = real_python_pack(
            tmp,
            &codeql,
            "Two.ql",
            "import python\nquery predicate calls(Call c, string s) { s = c.toString() }\nfrom Function f\nselect f, f.getName()\n",
        );
        app.editor.open(&query).unwrap();
        app.run_command(crate::widgets::command_palette::Command::CodeqlRunQuery);
        wait_for_real_codeql_run(&mut app, 600);
        assert!(app.status.contains("2 result sets"), "{}", app.status);
        let output = app.editor.path.clone().unwrap();
        let main = std::fs::read_to_string(&output).unwrap();
        assert_eq!(main.lines().next(), Some("\"f\",\"col1\""), "{main}");
        assert!(
            !main.contains("\"c\",\"s\""),
            "only #select in the main CSV: {main}"
        );
        let calls = std::fs::read_to_string(output.with_file_name("results-calls.csv")).unwrap();
        assert_eq!(calls.lines().next(), Some("\"c\",\"s\""), "{calls}");
        assert_eq!(calls.lines().count(), 4, "{calls}");
    });
}

/// #578's alert views against the real CLI: after an alert query runs,
/// its alerts are written as CSV and its raw results decoded, both from
/// what the database keeps.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn a_real_alert_runs_alerts_and_raw_results_are_viewed_as_csv() {
    use crate::widgets::command_palette::Command;
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[("app.py", "def run(cmd):\n    print(cmd)\n\nrun(input())\n")],
        );
        let query = real_python_pack(
            tmp,
            &codeql,
            "Alert.ql",
            "/**\n * @name Calls\n * @kind problem\n * @id me/calls\n * @problem.severity warning\n */\nimport python\nfrom Call c\nselect c, \"A call.\"\n",
        );
        app.editor.open(&query).unwrap();
        app.run_command(Command::CodeqlRunQuery);
        wait_for_real_codeql_run(&mut app, 900);
        assert!(app.status.contains("finished"), "{}", app.status);
        app.run_command(Command::CodeqlViewAlertsCsv);
        wait_until(600, 50, "real alerts CSV", || app.drain_codeql_doc());
        assert_eq!(app.status, "Alerts of Alert.ql (CSV)");
        let text = std::fs::read_to_string(app.editor.path.as_ref().unwrap()).unwrap();
        assert_eq!(text.matches("\"A call.\"").count(), 3, "{text}");
        app.run_command(Command::CodeqlViewResultsCsv);
        wait_until(600, 50, "real raw results CSV", || app.drain_codeql_doc());
        assert_eq!(app.status, "Results of Alert.ql (CSV)");
        let text = std::fs::read_to_string(app.editor.path.as_ref().unwrap()).unwrap();
        assert!(text.contains("A call."), "{text}");
        assert_eq!(text.lines().count(), 4, "a header and three calls: {text}");
    });
}

/// #578's "open a referenced file" against the real CLI: a test pack's
/// `.qlref` names a query in the query pack it depends on.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn a_real_qlref_opens_the_query_in_the_pack_it_depends_on() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, ws| {
        std::fs::write(
            ws.join("codeql-workspace.yml"),
            "provide:\n  - \"*/qlpack.yml\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("test")).unwrap();
        std::fs::write(
            ws.join("src/qlpack.yml"),
            "name: me/src\nversion: 0.0.1\ndependencies:\n  codeql/python-all: \"*\"\n",
        )
        .unwrap();
        let query = ws.join("src/Alert.ql");
        std::fs::write(&query, "import python\nselect 1\n").unwrap();
        std::fs::write(
            ws.join("test/qlpack.yml"),
            "name: me/test\nversion: 0.0.1\ndependencies:\n  me/src: \"*\"\nextractor: python\ntests: .\n",
        )
        .unwrap();
        let qlref = ws.join("test/A.qlref");
        std::fs::write(&qlref, "Alert.ql\n").unwrap();
        for dir in ["src", "test"] {
            let out = std::process::Command::new(&codeql)
                .args(["pack", "install"])
                .current_dir(ws.join(dir))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let mut app = codeql_app(ws.to_path_buf());
        app.codeql_jobs.program = codeql;
        app.editor.open(&qlref).unwrap();
        app.run_command(crate::widgets::command_palette::Command::CodeqlOpenReferencedFile);
        wait_until(300, 50, "real qlref", || app.drain_codeql_doc());
        assert_eq!(app.status, "The query A.qlref references");
        assert_eq!(
            app.editor.path.as_ref().map(|p| p.canonicalize().unwrap()),
            Some(query.canonicalize().unwrap())
        );
    });
}

/// #578's quick evaluation against the real CLI's query server: a
/// predicate's tuples, and their count.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn quick_evaluation_against_a_real_query_server() {
    use crate::widgets::command_palette::Command;
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[("app.py", "def run(cmd):\n    print(cmd)\n\nrun(input())\n")],
        );
        let query = real_python_pack(
            tmp,
            &codeql,
            "Quick.ql",
            "import python\n\npredicate isCall(Call c) { exists(c) }\n\nfrom Call c\nwhere isCall(c)\nselect c\n",
        );
        let run = |app: &mut App, command: Command| {
            app.editor.open(&query).unwrap();
            app.editor.cursor_row = 2;
            app.editor.cursor_col = 13;
            app.run_command(command);
            wait_for_real_codeql_run(app, 900);
            assert!(app.status.contains("finished"), "{}", app.status);
            std::fs::read_to_string(app.editor.path.as_ref().unwrap()).unwrap()
        };
        let tuples = run(&mut app, Command::CodeqlQuickEval);
        assert_eq!(
            tuples.lines().count(),
            4,
            "a header and three calls: {tuples}"
        );
        let counts = run(&mut app, Command::CodeqlQuickEvalCount);
        assert!(counts.contains("\"Total tuples\",3"), "{counts}");
    });
}

/// #578's results walk against the real CLI: a table run keeps where its
/// entities are, and walking the table opens their code.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn a_real_results_table_is_walked_into_the_code() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[(
                "app.py",
                "import os\n\ndef run(cmd):\n    print(cmd)\n\ndef go():\n    run(input())\n",
            )],
        );
        let file = src.join("app.py");
        let query = real_python_pack(
            tmp,
            &codeql,
            "Functions.ql",
            "import python\nfrom Function f\nselect f, f.getName()\n",
        );
        app.editor.open(&query).unwrap();
        app.run_command(crate::widgets::command_palette::Command::CodeqlRunQuery);
        wait_for_real_codeql_run(&mut app, 900);
        let table = app.editor.path.clone().unwrap();
        assert!(
            crate::codeql_query::locations_path(&table).is_file(),
            "{}",
            app.status
        );
        let data = &mut app.editor.sheet.as_mut().expect("the table").sheets[0];
        data.cur_col = 0;
        data.sort_by_column(1);
        data.cur_row = 0;
        app.run_command(crate::widgets::command_palette::Command::CodeqlResultsRight);
        app.run_command(crate::widgets::command_palette::Command::CodeqlResultsLeft);
        assert_eq!(
            app.editor.path.as_ref().map(|p| p.canonicalize().unwrap()),
            Some(file.canonicalize().unwrap()),
            "{}",
            app.status
        );
        assert_eq!(app.editor.cursor_row, 5, "def go is on line 6");
        app.run_command(crate::widgets::command_palette::Command::CodeqlResultsDown);
        assert_eq!(app.editor.cursor_row, 2, "def run is on line 3");
    });
}

/// #578's Model Editor end to end against the real CLI: model a library
/// function as a source and another as a sink, and the command-injection
/// query, run through croft, finds the flow it misses without them.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-queries; set CROFT_TEST_CODEQL"]
fn real_models_made_in_the_model_editor_change_what_a_query_finds() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "lib",
            &[
                ("mylib/__init__.py", ""),
                (
                    "mylib/core.py",
                    "import os\n\ndef run(cmd, shell=True):\n    return os.system(cmd)\n\ndef fetch():\n    return \"x\"\n",
                ),
                (
                    "app.py",
                    "from mylib.core import run, fetch\nrun(fetch())\n",
                ),
            ],
        );
        let resolved = std::process::Command::new(&codeql)
            .args([
                "resolve",
                "queries",
                "--format=json",
                "codeql/python-queries:Security/CWE-078/CommandInjection.ql",
            ])
            .output()
            .unwrap();
        let query = crate::codeql_ast::first_query(&String::from_utf8_lossy(&resolved.stdout))
            .expect("the command-injection query");
        let run_query = |app: &mut App| -> String {
            app.editor.open(&query).unwrap();
            app.run_command(crate::widgets::command_palette::Command::CodeqlRunQuery);
            wait_for_real_codeql_run(app, 900);
            let history = crate::codeql_query::History::load(&App::codeql_history_path());
            std::fs::read_to_string(&history.entries[history.newest().unwrap()].output)
                .unwrap_or_else(|e| panic!("{e}: {}", app.status))
        };
        let before = run_query(&mut app);
        assert!(before.contains("\"results\":[]"), "no flow yet: {before}");

        app.run_command(crate::widgets::command_palette::Command::CodeqlOpenModelEditor);
        wait_until(900, 50, "real model editor", || app.drain_codeql_model());
        let find = |app: &App, f: &str| {
            app.codeql
                .model
                .as_ref()
                .unwrap_or_else(|| panic!("{}", app.status))
                .endpoints
                .iter()
                .position(|e| e.function == f)
                .unwrap()
        };
        let (fetch, run) = (find(&app, "fetch"), find(&app, "run"));
        app.choose_codeql_model(&format!("{fetch}:0"));
        app.submit_input_prompt();
        app.choose_codeql_model(&format!("{run}:1"));
        app.submit_input_prompt();
        let after = run_query(&mut app);
        assert!(
            after.contains("\"ruleId\":\"py/command-line-injection\""),
            "{after}"
        );
    });
}

/// #578's Model Editor against the real CLI: a Python library's
/// framework-mode endpoints, read from a database built in the test.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-queries; set CROFT_TEST_CODEQL"]
fn the_model_editor_reads_a_real_librarys_endpoints() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, _src) = real_python_db(
            tmp,
            &codeql,
            "lib",
            &[
                ("mylib/__init__.py", "from .core import run, Runner\n"),
                (
                    "mylib/core.py",
                    "import os\n\ndef run(cmd, shell=True):\n    return os.system(cmd)\n\nclass Runner:\n    def go(self, what):\n        return run(what)\n",
                ),
                (
                    "pyproject.toml",
                    "[project]\nname = \"mylib\"\nversion = \"0.1\"\n",
                ),
            ],
        );
        app.run_command(crate::widgets::command_palette::Command::CodeqlOpenModelEditor);
        wait_until(900, 50, "real model editor", || app.drain_codeql_model());
        let view = app
            .codeql
            .model
            .as_ref()
            .unwrap_or_else(|| panic!("{}", app.status));
        let labels: Vec<String> = view.endpoints.iter().map(|e| e.label()).collect();
        assert!(
            labels.contains(&String::from("run(cmd,shell)")),
            "{labels:?}"
        );
        assert!(
            labels.contains(&String::from("go(self,what)")),
            "{labels:?}"
        );
        let run = view.endpoints.iter().find(|e| e.function == "run").unwrap();
        assert_eq!(
            (run.namespace.as_str(), run.class.as_str()),
            ("mylib", "core")
        );
        assert_eq!(run.location.as_ref().map(|l| l.line), Some(3));
    });
}

/// #578's AST Viewer against the real CLI: build a Python database, read
/// the AST of its source file, and find the function in it. Needs a
/// `codeql` with the codeql/python-all pack downloaded; set
/// `CROFT_TEST_CODEQL` to it.
#[cfg(unix)]
#[test]
#[ignore = "needs the CodeQL CLI and codeql/python-all; set CROFT_TEST_CODEQL"]
fn the_ast_viewer_reads_a_real_databases_ast() {
    let codeql = PathBuf::from(std::env::var("CROFT_TEST_CODEQL").unwrap());
    with_codeql_env(|_home, tmp| {
        let (mut app, src) = real_python_db(
            tmp,
            &codeql,
            "py",
            &[("app.py", "import os\n\ndef run(cmd):\n    os.system(cmd)\n")],
        );
        let file = src.join("app.py");
        app.editor.open(&file).unwrap();
        app.run_command(crate::widgets::command_palette::Command::CodeqlViewAst);
        wait_until(600, 20, "real AST", || app.drain_codeql_ast());
        let view = app
            .codeql
            .ast
            .as_ref()
            .unwrap_or_else(|| panic!("{}", app.status));
        let def = view
            .tree
            .roots
            .iter()
            .copied()
            .find(|&i| view.tree.nodes[i].label.starts_with("[FunctionDef] run"))
            .expect("the function is a top-level node");
        assert_eq!(
            view.target(def).map(|t| (t.0, t.1)),
            Some((file.clone(), 3))
        );
        assert!(!view.tree.nodes[def].children.is_empty());
    });
}

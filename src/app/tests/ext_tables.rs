//! Files an extension's program shows as tables (#3095). The program here is
//! a shell script that shows a file's lines, two to a page.

use super::*;

const LINES: &str = r#"
page() { sed -n "$((2 * $1 + 1)),$((2 * $1 + 2))p" "$file" | sed 's/.*/["&",null]/' | paste -sd, -; }
count() { grep -c '' "$file"; }
shown() { [ "$(count)" -gt "$((2 * $1 + 2))" ] && more=true || more=false
  echo "{\"columns\":[\"line\",\"note\"],\"rows\":[$(page "$1")],\"more\":$more}"; }
while read -r ask; do
  id=$(echo "$ask" | sed 's/.*"id":\([0-9]*\).*/\1/')
  file=$(echo "$ask" | sed 's/.*"path":"\([^"]*\)".*/\1/')
  n=$(echo "$ask" | sed 's/.*"page":\([0-9]*\).*/\1/')
  case "$ask" in
    *initialize*) answer='{"protocol":2}';;
    *tables/open*) answer="{\"page_rows\":2,\"tables\":[{\"name\":\"lines\",\"first\":$(shown 0)}]}";;
    *tables/last_page*) answer="{\"page\":$((($(count) - 1) / 2))}";;
    *) answer=$(shown "$n");;
  esac
  echo "{\"id\":$id,\"result\":$answer}"
done
"#;

/// An app with the extension installed and allowed, and a five-line file.
fn app_with_program(tmp: &Path) -> (App, tempfile::TempDir, PathBuf) {
    let (scratch, croft) =
        scratch_config(&[("lines", &crate::ext_host::script_manifest_for_test("lines"))]);
    let store = scratch.path().join("store");
    crate::ext_host::install_script_for_test(&store, "lines", LINES);
    let file = tmp.join("data.tbl");
    std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.config_dir = croft;
    app.ext_programs = crate::ext_host::Programs::new(store);
    app.consented_extensions.insert("lines".into());
    (app, scratch, file)
}

fn open(app: &mut App, file: &Path) {
    let viewer = crate::mcp::registry::viewer_for_path_in_dir(
        &app.config_dir,
        &app.disabled_extensions,
        file,
    )
    .expect("the program opens .tbl files");
    app.open_in_viewer(&viewer, file);
}

fn settle(app: &mut App) {
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "the program to answer",
        || {
            app.drain_table_asks();
            app.table_asks.is_empty()
        },
    );
}

/// The sheet's name, its first column, and where the cursor is.
fn shown(app: &App) -> (String, Vec<String>, (usize, usize)) {
    let view = app.editor.sheet.as_ref().expect("a table tab");
    let data = &view.sheets[view.current_sheet];
    (
        data.name.clone(),
        data.rows.iter().map(|r| r[0].clone()).collect(),
        (data.cur_row, data.cur_col),
    )
}

#[test]
fn a_program_opens_a_file_as_pages_in_the_grid() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());

    app.consented_extensions.clear();
    open(&mut app, &file);
    let asked = app.input_prompt.as_ref().expect("consent comes first");
    assert!(
        asked.title.contains("lines/1.0.0-") && asked.title.contains("/run"),
        "{}",
        asked.title
    );
    assert!(app.table_asks.is_empty(), "nothing ran");
    app.submit_input_prompt();
    settle(&mut app);
    assert_eq!(app.editor.path.as_ref(), Some(&file));
    let (name, rows, _) = shown(&app);
    assert_eq!(name, "lines: rows 1-2, more follow");
    assert_eq!(rows, ["one", "two"]);
    let view = app.editor.sheet.as_ref().unwrap();
    assert!(view.sheets[0].null_cells.contains(&(0, 1)));

    // Page Down and Page Up turn the page from its last and first row.
    let press = |app: &mut App, code, with| {
        let data = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        if code == KeyCode::PageDown {
            data.cur_row = data.row_count() - 1;
        } else if code == KeyCode::PageUp {
            (data.cur_row, data.scroll_row) = (0, 0);
        }
        app.handle_sheet_key(key(code, with));
        settle(app);
        shown(app)
    };
    let (name, rows, _) = press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(name, "lines: rows 3-4, more follow");
    assert_eq!(rows, ["three", "four"]);
    let (name, rows, at) = press(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!((name.as_str(), at), ("lines: rows 5-5", (0, 1)));
    assert_eq!(rows, ["five"]);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(app.status, "Last page");
    let (_, rows, at) = press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!((rows, at), (vec!["three".into(), "four".into()], (1, 0)));
    let (_, rows, at) = press(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!((rows, at), (vec!["one".into(), "two".into()], (0, 0)));

    assert!(app.editor.sheet_save(false, true).is_err(), "read-only");
}

/// A change on disk is read again by the program, the reader kept in place;
/// the old rows stay until the new ones are there.
#[test]
fn a_changed_file_is_read_again_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    app.sqlite_load_page(1, true);
    settle(&mut app);

    std::fs::write(&file, "one\ntwo\n3\n4\n5\nsix\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(shown(&app).1, ["three", "four"], "until it is read");
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["3", "4"]);
    assert_eq!(shown(&app).2, (1, 0), "the same cell");

    // Shorter than the page they were on: the last there is.
    std::fs::write(&file, "one\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one"]);
}

/// An open tab outlives the extension it was opened with: the program of one
/// that replaced it runs only once the user allowed it, whatever asks.
#[test]
fn an_open_tab_does_not_run_a_replaced_program_without_consent() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    app.consented_extensions.clear();
    open(&mut app, &file);
    app.submit_input_prompt();
    settle(&mut app);

    let manifest = app.config_dir.join("extensions/lines/extension.toml");
    let before = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, format!("{before}# replaced\n")).unwrap();
    app.sqlite_load_page(1, true);
    assert!(app.table_asks.is_empty(), "a page");
    assert!(app.status.contains("not allowed"), "{}", app.status);
    std::fs::write(&file, "changed\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    assert!(app.table_asks.is_empty(), "a reload");
    assert_eq!(shown(&app).1, ["one", "two"], "what was read stays");
}

/// Two extensions that read the same file: choosing the other one while the
/// first is still at it opens the other.
#[test]
fn the_viewer_chosen_last_is_the_one_that_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    let source = crate::ext_host::script_manifest_for_test("other");
    let other = app.config_dir.join("extensions/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("extension.toml"), source).unwrap();
    crate::ext_host::install_script_for_test(&app.ext_programs.store, "other", LINES);
    app.consented_extensions.insert("other".into());
    for key in ["lines/tables", "other/tables"] {
        let viewer = crate::mcp::registry::viewer_by_id_in_dir(
            &app.config_dir,
            &app.disabled_extensions,
            key,
        )
        .unwrap();
        app.open_in_viewer(&viewer, &file);
    }
    settle(&mut app);
    let program = app.editor.sheet.as_ref().unwrap().program.as_ref();
    assert_eq!(program.unwrap().key, "other/tables");
}

#[test]
fn a_program_that_cannot_answer_leaves_the_tabs_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());

    app.editor.open(&file).unwrap();
    app.editor.dirty = true;
    open(&mut app, &file);
    assert!(app.status.contains("save"), "{}", app.status);
    assert!(app.table_asks.is_empty() && app.editor.sheet.is_none());
    app.editor.dirty = false;

    crate::ext_host::install_script_for_test(
        &app.ext_programs.store,
        "lines",
        "echo 'no disk' >&2; exit 1\n",
    );
    open(&mut app, &file);
    settle(&mut app);
    assert!(app.status.contains("no disk"), "{}", app.status);
    assert!(app.editor.sheet.is_none(), "the file is still text");

    crate::ext_payload::remove(&app.ext_programs.store, "lines").unwrap();
    app.consented_extensions.clear();
    open(&mut app, &file);
    assert!(app.status.contains("not fully installed"), "{}", app.status);
    assert!(app.input_prompt.is_none(), "nothing to allow");
}

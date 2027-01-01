//! Files an extension's program shows as tables (#3095). The program here is
//! a shell script that shows a file's lines, two to a page.

use super::*;
use crate::jobs::Job;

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
    *tables/open*) answer="{\"page_rows\":2,\"tables\":[{\"name\":\"lines\",\"editable\":true,\"first\":$(shown 0)}]}";;
    *'"value":"=sum'*'"confirmed":false'*) answer='{"confirm":"That is a sum."}';;
    *tables/save*) to=$(echo "$ask" | sed 's/.*"to":"\([^"]*\)".*/\1/')
      while [ -e "$file.wait" ]; do sleep 0.02; done
      cp "$file" "$to"
      echo "$ask" | grep -o '"row":[0-9]*,"table":"lines","value":"[^"]*"' | sed 's/"row":\([0-9]*\).*"value":"\(.*\)"/\1 \2/' |
        while read -r row value; do
          awk -v n="$((row + 1))" -v v="$value" 'NR == n { $0 = v } 1' "$to" > "$to.new" && mv "$to.new" "$to"
        done
      answer='{}';;
    *documents/open*) text=$(sed 's/$/\\n\\n/' "$file" | tr -d '\n')
      pictures=$(echo "$ask" | sed 's/.*"pictures":"\([^"]*\)".*/\1/')
      [ -e "$file.png" ] && cp "$file.png" "$pictures/a.png" && text="![a](a.png)\n\n$text"
      answer="{\"markdown\":\"**Notes**\n\n$text\"}";;
    *slow.box*) echo '{"method":"progress","params":{"message":"counting","percent":40}}'
      while [ ! -e "$file.go" ]; do sleep 0.02; done
      answer='{"nodes":[]}';;
    *problems/check*) found=$(grep -n 'bad' "$file" | sed 's/:.*//; s/.*/{"line":&,"column":2,"severity":"warning","message":"bad line"}/' | paste -sd, -)
      answer="{\"problems\":[$found]}";;
    *trees/open*) nodes=$(sed 's/ *$//; s/^\( *\)\(.*\)$/\1|\2/' "$file" | while IFS='|' read -r pad name; do
        case "$name" in (*.*) is=true;; (*) is=false;; esac
        printf '{"id":"%s","label":"%s","detail":"note","depth":%s,"file":%s},' "$name" "$name" "${#pad}" "$is"; done)
      answer="{\"nodes\":[${nodes%,}]}";;
    *trees/save*) node=$(echo "$ask" | sed 's/.*"node":"\([^"]*\)".*/\1/')
      to=$(echo "$ask" | sed 's/.*"to":"\([^"]*\)".*/\1/')
      [ "$node" = gone.txt ] || echo "text of $node" > "$to"
      answer='{}';;
    *syntax/highlight*) case "$ask" in *crash*) exit 9;; esac
      answer='{"spans":[[0,3,"keyword"],[2,4,"type"],[4,6,"string"],[6,900,"type"]]}';;
    *syntax/outline*) answer='{"symbols":[{"name":"HEY","kind":"class","at":[0,3],"range":[0,11]},{"name":"yo","kind":"function","at":[4,6],"range":[4,6],"depth":1},{"name":"gone","kind":"class","at":[900,904],"range":[900,904]}]}';;
    *syntax/selection_ranges*) answer='{"ranges":[[[4,6],[0,6],[900,901]]]}';;
    *tables/last_page*) answer="{\"page\":$((($(count) - 1) / 2))}";;
    *) answer=$(shown "$n");;
  esac
  printf '%s\n' "{\"id\":$id,\"result\":$answer}"
done
"#;

/// Allow the program of `id` to run, as the answer to the question does.
fn allow(app: &mut App, id: &str) {
    let source = crate::ext_host::script_manifest_for_test(id);
    let approval = app.approval(id, &crate::net::sha256_hex(source.as_bytes()));
    app.consented_extensions.insert(id.into());
    app.consented_manifests.insert(id.into(), approval);
}

/// Say yes to the question, once it was on screen.
fn say_yes(app: &mut App) {
    let screen = ratatui::layout::Rect::new(0, 0, 200, 50);
    let mut buf = ratatui::buffer::Buffer::empty(screen);
    let prompt = app.input_prompt.as_mut().expect("a question");
    crate::widgets::input_prompt::render_input_prompt(prompt, screen, &mut buf, app.theme);
    app.submit_input_prompt();
}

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
    allow(&mut app, "lines");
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
    say_yes(&mut app);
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

    assert!(app.editor.sheet_save(false).is_err(), "read-only");
}

/// A change on disk is read again by the program, the reader kept in place;
/// the old rows stay until the new ones are there.
#[test]
fn a_changed_file_is_read_again_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    app.table_load_page(1, true);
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
    say_yes(&mut app);
    settle(&mut app);

    let manifest = app.config_dir.join("extensions/lines/extension.toml");
    let before = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, format!("{before}# replaced\n")).unwrap();
    app.table_load_page(1, true);
    assert!(app.table_asks.is_empty(), "a page");
    assert!(app.status.contains("was replaced"), "{}", app.status);
    std::fs::write(&file, "changed\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    assert!(app.table_asks.is_empty(), "a reload");
    assert_eq!(shown(&app).1, ["one", "two"], "what was read stays");
}

/// The index can list another program for a manifest that did not change.
#[test]
fn a_consent_is_about_the_program_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    app.consented_extensions.clear();
    open(&mut app, &file);
    say_yes(&mut app);
    settle(&mut app);

    let other = format!("{LINES}# another");
    crate::ext_host::install_script_for_test(&app.ext_programs.store, "lines", &other);
    app.table_load_page(1, true);
    assert!(app.table_asks.is_empty());
    assert!(app.status.contains("was replaced"), "{}", app.status);
    open(&mut app, &file);
    assert!(app.input_prompt.is_some(), "asked again");
    // The tab that is still open is not handed to the new one.
    say_yes(&mut app);
    app.table_asks.clear();
    app.table_load_page(1, true);
    assert!(app.table_asks.is_empty() && app.status.contains("was replaced"));
    open(&mut app, &file);
    settle(&mut app);
    app.table_load_page(1, true);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["three", "four"]);
    let saved = crate::prefs::Prefs::load(&app.config_dir.join("config.json")).unwrap();
    assert_eq!(saved.mcp_consented_manifests, app.consented_manifests);
}

/// The id alone in the settings does not say which program was allowed.
#[test]
fn a_consent_to_an_id_alone_does_not_start_a_program() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    app.consented_manifests.clear();
    open(&mut app, &file);
    assert!(app.table_asks.is_empty());
    say_yes(&mut app);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
}

/// A yes covers the whole extension, so the question names all it runs.
#[test]
fn the_question_names_everything_the_extension_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    let manifest = app.config_dir.join("extensions/lines/extension.toml");
    let source = std::fs::read_to_string(&manifest).unwrap()
        + "\n[[mcp_servers]]\nid = \"s\"\ncommand = \"serve\"\nargs = [\"--all\"]\n\
           provision = { kind = \"uv\", package = \"tools\", version = \"1.2\", bin = \"other\" }\n\
           \n[[viewers]]\nid = \"v\"\nlabel = \"V\"\ncommand = \"sh\"\n\
           args = [\"-c\", \"less\"]\nextensions = [\"x\"]\n\
           \n[[commands]]\nid = \"lines.go\"\ntitle = \"Go\"\nserver = \"s\"\ntool = \"go\"\n";
    std::fs::write(&manifest, &source).unwrap();
    let parsed = crate::ext_manifest::parse(&source).unwrap();
    let (row, bytes) = crate::ext_payload::payload_for_test(&[("run", b"#!/bin/sh\n")]);
    let store = app.ext_programs.store.clone();
    crate::ext_payload::install(&store, &parsed, source.as_bytes(), &row, &bytes)
        .unwrap()
        .keep();
    app.consented_extensions.clear();
    open(&mut app, &file);
    let of_tables = app.input_prompt.take().unwrap().details;
    app.run_extension_command("lines.go");
    let of_command = app.input_prompt.take().unwrap().details;
    assert_eq!(of_tables, of_command);
    // Also while the program is out of its place.
    crate::ext_payload::remove(&store, "lines").unwrap();
    // And beside another manifest with the same id.
    let twin = app.config_dir.join("extensions/a-twin");
    std::fs::create_dir_all(&twin).unwrap();
    let body = crate::ext_host::script_manifest_for_test("lines");
    std::fs::write(twin.join("extension.toml"), body).unwrap();
    app.run_extension_command("lines.go");
    assert_eq!(app.input_prompt.take().unwrap().details, of_tables);
    // Also what croft installs for it, which the command does not say.
    let served = if cfg!(target_os = "android") {
        "serve --all (runs other from your PATH or the Termux package tools)"
    } else {
        "serve --all (runs other from your PATH or the PyPI package tools 1.2)"
    };
    assert_eq!(of_tables[0], served);
    assert!(of_tables[1].ends_with("/run"), "{of_tables:?}");
    assert_eq!(of_tables[2..], ["sh -c less {file}"]);
}

/// Written while the program reads it: what it read is shown, then the new.
#[test]
fn a_file_changed_while_it_is_opened_is_read_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    app.table_asks[0].stamp = None;
    std::fs::write(&file, "new\n").unwrap();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["new"]);
    let program = app.editor.sheet.as_ref().unwrap().program.as_ref();
    assert!(program.unwrap().waiting.is_none() && !program.unwrap().behind);

    // The same while it is read again, before the check of the disk notices.
    std::fs::write(&file, "newer\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    app.table_asks[0].stamp = None;
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "one more", || {
        app.drain_table_asks();
        app.table_asks.first().is_none_or(|a| a.stamp.is_some())
    });
    assert_eq!(app.table_asks.len(), 1, "asked once more");
    settle(&mut app);
    assert_eq!(shown(&app).1, ["newer"]);
}

#[test]
fn turning_an_extension_off_drops_what_it_was_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    assert_eq!(app.table_asks.len(), 1);
    app.stop_program("other");
    assert_eq!(app.table_asks.len(), 1);
    // So does taking its consent out of the settings.
    let allowed = r#"{"mcp_consented":["lines"]}"#;
    app.applied_settings = serde_json::from_str(allowed).unwrap();
    app.apply_merged_settings(&serde_json::from_str("{}").unwrap());
    assert!(app.table_asks.is_empty());
    allow(&mut app, "lines");
    open(&mut app, &file);
    assert_eq!(app.table_asks.len(), 1);
    app.set_extension_enabled("lines", false);
    assert!(app.table_asks.is_empty() && app.editor.sheet.is_none());
}

/// Pages of two versions of a file never mix: after a change the tables are
/// read again first, also when that failed once or the file changed meanwhile.
#[test]
fn a_page_turned_after_a_change_comes_with_the_new_tables() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    let change = |app: &mut App, text: &str| {
        std::fs::write(&file, text).unwrap();
        assert!(app.reload_open_file_after_external_change());
    };

    // The page asked for is still where the reader is going.
    app.table_load_page(1, true);
    change(&mut app, "1\n2\n3\n4\n5\n");
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(
        (shown(&app).1, shown(&app).2),
        (vec!["3".into(), "4".into()], (1, 0))
    );

    // One more change while the first is being read.
    change(&mut app, "a\nb\nc\nd\n");
    app.drain_table_asks();
    change(&mut app, "A\nB\nC\nD\n");
    settle(&mut app);
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["C", "D"]);

    // A reload that failed is made up for by the next page.
    app.disabled_extensions.insert("lines".into());
    change(&mut app, "x\ny\nz\n");
    app.drain_table_asks();
    assert!(app.status.contains("no longer available"), "{}", app.status);
    app.disabled_extensions.clear();
    app.table_load_page(0, false);
    settle(&mut app);
    let view = app.editor.sheet.as_ref().unwrap();
    assert!(!view.program.as_ref().unwrap().behind);
    assert_eq!(shown(&app).1, ["x", "y"]);
}

/// A file is empty for a moment while it is written anew. Read just then, it
/// has no such page, but the reader stays on theirs.
#[test]
fn a_page_outlasts_a_file_read_half_written() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    app.table_load_page(1, true);
    settle(&mut app);
    std::fs::write(&file, "").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    let ask = &mut app.table_asks[0];
    ask.job = Job::finished(ask.job.wait().expect("an answer"));
    std::fs::write(&file, "A\nB\nC\nD\n").unwrap();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["C", "D"]);
}

/// The same file in two groups, each on a page of its own.
#[test]
fn a_page_lands_in_the_tab_that_asked_for_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    app.split_editor();
    open(&mut app, &file);
    settle(&mut app);
    app.table_load_page(1, false);
    app.focus_editor_group(true);
    app.table_load_page(2, false);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["five"]);
    app.focus_editor_group(false);
    assert_eq!(shown(&app).1, ["three", "four"]);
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
    allow(&mut app, "other");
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
    // Under another name of the file too.
    let alias = tmp.path().join("alias.tbl");
    std::os::unix::fs::symlink(&file, &alias).unwrap();
    app.status.clear();
    open(&mut app, &alias);
    assert!(app.status.contains("save"), "{}", app.status);
    assert!(app.table_asks.is_empty());
    app.editor.dirty = false;

    crate::ext_host::install_script_for_test(
        &app.ext_programs.store,
        "lines",
        "echo 'no disk' >&2; exit 1\n",
    );
    allow(&mut app, "lines");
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

/// A program shows a file as a document too: rendered, read-only, read again in
/// place when the file changes, and laid out again from its text, not the
/// file, when the theme does.
#[test]
fn a_program_opens_a_file_as_a_document() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("notes.dtx");
    let lines = |n: usize| (0..n).map(|i| format!("line {i}\n")).collect::<String>();
    std::fs::write(&file, lines(40)).unwrap();
    open(&mut app, &file);
    settle(&mut app);
    let text = |app: &App| -> Vec<String> {
        let md = app.editor.markdown_preview.as_ref().expect("a document");
        md.lines.iter().map(|l| l.to_string()).collect()
    };
    let has = |app: &App, line: &str| text(app).iter().any(|l| l.trim() == line);
    assert_eq!(app.editor.path.as_ref(), Some(&file));
    assert!(
        has(&app, "Notes") && has(&app, "line 39"),
        "{:?}",
        text(&app)
    );
    assert!(!has(&app, "**Notes**"), "rendered, not its source");
    app.toggle_markdown_preview();
    assert!(has(&app, "Notes"), "its text is a stub, never shown");
    assert!(app.editor.has_non_text_view(), "read-only");

    app.editor.markdown_preview.as_mut().unwrap().scroll = 7;
    std::fs::write(&file, lines(50)).unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert!(
        has(&app, "line 39"),
        "the old one until the new one is here"
    );
    app.drain_table_asks();
    settle(&mut app);
    assert!(has(&app, "line 49"));
    assert_eq!(app.editor.markdown_preview.as_ref().unwrap().scroll, 7);

    // Written between the question and the answer: read once more.
    std::fs::write(&file, lines(45)).unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    app.table_asks[0].stamp = None;
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "one more", || {
        app.drain_table_asks();
        app.table_asks.first().is_none_or(|a| a.stamp.is_some())
    });
    assert_eq!(app.table_asks.len(), 1, "asked once more");
    settle(&mut app);
    assert!(has(&app, "line 44") && !has(&app, "line 49"));

    let before = text(&app);
    let style = |app: &App| app.editor.markdown_preview.as_ref().unwrap().lines[0].clone();
    let old = style(&app);
    app.apply_theme(match app.theme {
        crate::theme::Theme::BLACK => crate::theme::Theme::DARK_BLUE,
        _ => crate::theme::Theme::BLACK,
    });
    assert_eq!(text(&app), before);
    assert_ne!(style(&app), old, "in the new colours");
}

/// The program writes a document's pictures to a folder of the tab's own.
#[test]
fn a_document_has_its_pictures() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("notes.dtx");
    let picture = tmp.path().join("notes.dtx.png");
    std::fs::write(&file, "one\n").unwrap();
    image::RgbImage::new(8, 4).save(&picture).unwrap();
    open(&mut app, &file);
    settle(&mut app);
    let shown = |app: &App| {
        let md = app.editor.markdown_preview.as_ref().expect("a document");
        let folder = &md.program.as_ref().unwrap().pictures;
        let folder = folder.as_ref().map(|f| f.path().to_path_buf());
        let images: Vec<_> = md.images.iter().map(|i| i.path.clone()).collect();
        (folder, images)
    };
    let (folder, images) = shown(&app);
    let folder = folder.expect("a folder");
    assert_eq!(images, [folder.join("a.png")]);
    app.apply_theme(match app.theme {
        crate::theme::Theme::BLACK => crate::theme::Theme::DARK_BLUE,
        _ => crate::theme::Theme::BLACK,
    });
    assert_eq!(shown(&app).1, images, "laid out anew");

    std::fs::remove_file(&picture).unwrap();
    std::fs::write(&file, "one\ntwo\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app), (None, vec![]));
    assert!(!folder.exists(), "the pictures of the reading before");
}

/// Two tabs filled by one answer share the pictures: reading the file again in
/// one of them leaves the other its own.
#[test]
fn two_tabs_of_a_document_both_keep_its_pictures() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_database(tmp.path());
    let script = LINES.replace(
        "\"$file\" | tr -d '\\n')\n      pictures",
        "\"$file\" | tr -dc a-z)\n      pictures",
    );
    add_program(&mut app, "documents", &script);
    allow(&mut app, "documents");
    app.refresh_extensions();
    app.coloring_due = false;
    let file = tmp.path().join("memo.docx");
    std::fs::write(&file, b"PK\x03\x04\nhello\n").unwrap();
    let picture = tmp.path().join("memo.docx.png");
    image::RgbImage::new(8, 4).save(&picture).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.drain_table_asks();
    app.split_editor();
    app.drain_table_asks();
    assert_eq!(app.table_asks.len(), 1, "both wait for the same answer");
    settle(&mut app);
    let image = |app: &App| {
        let md = app.editor.markdown_preview.as_ref().expect("a document");
        md.images[0].path.clone()
    };
    let first = image(&app);
    let viewer = crate::mcp::registry::viewer_by_id_in_dir(
        &app.config_dir,
        &app.disabled_extensions,
        "documents/documents",
    );
    app.open_in_viewer(&viewer.unwrap(), &file);
    settle(&mut app);
    assert_ne!(image(&app), first, "read again");
    app.focus_editor_group(true);
    assert_eq!(image(&app), first);
    assert!(first.is_file(), "still shown here");
    app.editor.close_active();
    assert!(!first.exists(), "gone with its last tab");
}

/// A program shows a file as a tree: branches fold, a node's file opens
/// read-only in a tab of its own or is extracted to a folder, and a changed
/// file is read again with the reader kept in place.
#[test]
fn a_program_opens_a_file_as_a_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("things.box");
    std::fs::write(&file, "docs\n a.txt\n b.txt\ngone.txt\n").unwrap();
    open(&mut app, &file);
    settle(&mut app);
    let press = |app: &mut App, code| {
        app.handle_editor_key(key(code, KeyModifiers::NONE));
        settle(app);
    };
    let screen = |app: &mut App| draw_screen(app, 120, 40);
    let seen = screen(&mut app);
    for text in ["4 items", "▾ docs", "  b.txt", "note", "Enter: open"] {
        assert!(seen.contains(text), "{text}: {seen}");
    }
    assert!(app.editor.has_non_text_view(), "read-only");
    let at = |app: &App| {
        let tree = app.editor.tree.as_ref().expect("a tree tab");
        tree.selected_node().unwrap().id.clone()
    };

    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("▸ docs"));
    press(&mut app, KeyCode::Down);
    assert_eq!(at(&app), "gone.txt");
    press(&mut app, KeyCode::Enter);
    assert!(app.status.contains("there is none"), "{}", app.status);
    assert_eq!(app.editor.path.as_ref(), Some(&file), "no tab for it");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(at(&app), "a.txt");

    // Read again in place.
    std::fs::write(&file, "new.txt\ndocs\n a.txt\n b.txt\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(at(&app), "a.txt", "the old one until the new one is here");
    app.drain_table_asks();
    settle(&mut app);
    assert!(screen(&mut app).contains("new.txt"));
    assert_eq!(at(&app), "a.txt");

    // Extract, and not over a file that is there.
    let to = tmp.path().join("out");
    for said in ["Extracted to", "is there already"] {
        press(&mut app, KeyCode::Char('e'));
        let prompt = app.input_prompt.take().expect("asks where to");
        app.input_prompt = Some(prompt.with_value(to.display().to_string()));
        app.submit_input_prompt();
        settle(&mut app);
        assert!(app.status.contains(said), "{}", app.status);
        std::fs::write(to.join("a.txt"), "mine\n").unwrap();
    }

    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.lines, ["text of a.txt"], "{}", app.status);
    let copy = app.editor.path.clone().unwrap();
    assert!(copy.ends_with("things.box/a.txt"), "{}", copy.display());
    let meta = std::fs::metadata(&copy).unwrap();
    assert!(meta.permissions().readonly());
    let beside: Vec<_> = std::fs::read_dir(copy.parent().unwrap()).unwrap().collect();
    assert_eq!(beside.len(), 1, "nothing half written: {beside:?}");

    // Another tab comes in front while the prompt is open.
    app.editor.open_pinned(&file).unwrap();
    press(&mut app, KeyCode::Char('e'));
    let other = tmp.path().join("other.box");
    std::fs::write(&other, "a.txt\n").unwrap();
    open(&mut app, &other);
    settle(&mut app);
    assert_eq!(app.editor.path.as_ref(), Some(&other));
    let prompt = app.input_prompt.take().expect("still open");
    let to = tmp.path().join("later");
    app.input_prompt = Some(prompt.with_value(to.display().to_string()));
    app.submit_input_prompt();
    assert!(app.status.contains("things.box: reading"), "{}", app.status);
    settle(&mut app);
    assert!(to.join("a.txt").exists(), "{}", app.status);

    // The same file again is the same tab.
    app.editor.open_pinned(&copy).unwrap();
    let tabs = app.editor.editors.len();
    app.editor.open_pinned(&file).unwrap();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.path.as_ref(), Some(&copy));
    assert_eq!(app.editor.editors.len(), tabs);
}

/// Carets of the text that was in the tab point past the end of the viewer's
/// empty one.
#[test]
fn a_view_drops_the_carets_of_the_text_before_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("things.box");
    std::fs::write(&file, "one\ntwo one\none\n").unwrap();
    app.editor.open(&file).unwrap();
    app.editor.select_all_occurrences_of_word_at_cursor();
    assert!(app.editor.has_multi_cursor());
    open(&mut app, &file);
    settle(&mut app);
    assert!(app.editor.tree.is_some());
    app.handle_editor_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(!app.editor.has_multi_cursor() && !app.editor.dirty);
}

/// How far a program is shows in the status bar while the file opens.
#[test]
fn a_program_says_how_far_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("slow.box");
    std::fs::write(&file, "").unwrap();
    open(&mut app, &file);
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "its news", || {
        app.drain_table_asks() && app.status.ends_with("slow.box: counting (40%)")
    });
    assert!(!app.drain_table_asks(), "nothing new to draw");
    std::fs::write(tmp.path().join("slow.box.go"), "").unwrap();
    settle(&mut app);
    assert!(app.status.starts_with("Opened"), "{}", app.status);
    assert!(app.editor.tree.as_ref().unwrap().is_empty());
}

/// A program reports a file's problems when asked, and again at each save once
/// it is allowed; turned off, it takes them along.
#[test]
fn a_program_checks_a_file_for_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let file = tmp.path().join("a.chk");
    std::fs::write(&file, "good\nbad\nbad\n").unwrap();
    app.open_at(&file, 0, 0).unwrap();
    let rows = |app: &App| -> Vec<(u32, u32, String)> {
        let groups = app.problems.groups().iter().filter(|g| g.path == file);
        let items = groups.flat_map(|g| &g.items);
        items
            .map(|i| (i.line, i.col, format!("{}: {}", i.source, i.message)))
            .collect()
    };

    // Not allowed yet: a save neither runs it nor asks.
    app.consented_extensions.clear();
    app.check_saved_file(&file);
    assert!(app.table_asks.is_empty() && app.input_prompt.is_none());

    open(&mut app, &file);
    say_yes(&mut app);
    settle(&mut app);
    assert_eq!(app.status, "lines: 2 problems in a.chk");
    let row = |line| (line, 1, String::from("lines: bad line"));
    assert_eq!(rows(&app), [row(1), row(2)]);
    assert_eq!(app.editor.lines[0], "good", "the tab still shows its text");

    app.editor.insert_str("bad ");
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    settle(&mut app);
    assert_eq!(rows(&app), [row(0), row(1), row(2)]);

    // A check of the workspace before says nothing about the new one.
    app.check_saved_file(&file);
    assert_eq!(app.table_asks.len(), 1);
    app.forget_build_problems();
    settle(&mut app);
    assert_eq!(rows(&app), []);

    // However its manifest is written.
    let manifest = app.config_dir.join("extensions/lines/extension.toml");
    let source = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, source.replace("[runtime]", "[ runtime ]")).unwrap();
    let checkers = |app: &App| {
        crate::mcp::registry::checkers_for_path_in_dir(
            &app.config_dir,
            &app.disabled_extensions,
            &file,
        )
        .len()
    };
    assert_eq!(checkers(&app), 1);
    std::fs::write(&manifest, source).unwrap();

    app.check_saved_file(&file);
    settle(&mut app);
    assert_eq!(rows(&app).len(), 3);
    app.stop_program("lines");
    assert_eq!(rows(&app), []);
}

/// A save from a grid or from the hex view is checked like any other.
#[test]
fn a_save_from_another_view_is_checked_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let found = |app: &App, file: &Path| -> usize {
        let groups = app.problems.groups().iter().filter(|g| g.path == file);
        groups.map(|g| g.items.len()).sum()
    };
    let press = |app: &mut App, code| app.handle_key(key(code, KeyModifiers::NONE)).unwrap();

    let sheet = tmp.path().join("a.tsv");
    std::fs::write(&sheet, "name\tnote\nbad\t1\n").unwrap();
    let hex = tmp.path().join("a.chk");
    std::fs::write(&hex, "bad\n").unwrap();
    for file in [&sheet, &hex] {
        app.check_saved_file(file);
        settle(&mut app);
        assert_eq!(found(&app, file), 1);
    }

    app.open_at(&sheet, 0, 0).unwrap();
    assert!(app.editor.sheet.is_some());
    "good"
        .chars()
        .for_each(|c| press(&mut app, KeyCode::Char(c)));
    app.save();
    settle(&mut app);
    let text = std::fs::read_to_string(&sheet).unwrap();
    assert_eq!(text, "name\tnote\ngood\t1\n", "{}", app.status);
    assert_eq!(found(&app, &sheet), 0);

    app.editor.open_hex(&hex).unwrap();
    "41".chars().for_each(|c| press(&mut app, KeyCode::Char(c)));
    app.save();
    settle(&mut app);
    assert_eq!(std::fs::read(&hex).unwrap(), b"Aad\n", "{}", app.status);
    assert_eq!(found(&app, &hex), 0);
}

/// A program colors the code of a language once it is allowed to, and the
/// language's own rules do when it cannot.
#[test]
fn a_program_colors_code() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let sources = crate::ext_manifest::read_extension_sources_with_dirs(&app.extensions_dir());
    let load = |app: &mut App| {
        crate::highlight::reload_enabled_grammars(&sources, &app.disabled_extensions);
        app.sync_coloring_programs();
    };
    let file = tmp.path().join("a.loud");
    std::fs::write(&file, "HEY yo rule").unwrap();
    let spans = |app: &App| -> Vec<(usize, usize, bool)> {
        let bold = ratatui::style::Modifier::BOLD;
        let spans = app.editor.line_spans_for_test(0).into_iter();
        spans
            .map(|(start, end, style)| (start, end, style.add_modifier.contains(bold)))
            .collect()
    };

    // Not allowed: only opening it as told asks, and nothing runs.
    app.consented_extensions.clear();
    load(&mut app);
    app.open_at(&file, 0, 0).unwrap();
    let kind = crate::highlight::LangKind::Custom("loud");
    assert_eq!(app.editor.language(), Some(kind));
    assert!(crate::highlight::program_for(kind).is_none());
    app.run_viewer_command("lines/syntax");
    say_yes(&mut app);
    assert!(app.status.ends_with("on for .loud files"), "{}", app.status);
    assert!(crate::highlight::program_for(kind).is_some());

    // The second span begins inside the first and the last ends past the text.
    let colored = [(0, 3, true), (3, 4, false), (4, 6, false), (6, 11, false)];
    assert_eq!(spans(&app), colored);

    // It is asked again after an edit. Once it crashed, it is not.
    app.editor.insert_str("crash ");
    assert_ne!(spans(&app).first(), Some(&(0, 3, true)));
    let program = crate::highlight::program_for(kind).unwrap();
    assert!(program.color("loud", "HEY yo rule", None).is_none());
    assert_eq!(app.ext_programs.troubles().count(), 1);

    // Asked for by hand, it starts afresh; turned off, it is let go.
    app.editor.undo();
    app.run_viewer_command("lines/syntax");
    let program = crate::highlight::program_for(kind).unwrap();
    assert!(program.color("loud", "HEY yo rule", None).is_some());
    app.disabled_extensions.insert("lines".into());
    app.stop_program("lines");
    assert!(crate::highlight::program_for(kind).is_none());
    app.disabled_extensions.clear();
    app.sync_coloring_programs();
    assert!(crate::highlight::program_for(kind).is_some());
    app.consented_extensions.clear();
    app.stop_program("lines");
    assert!(crate::highlight::program_for(kind).is_none());
}

/// The outline and Expand Selection of a language whose program reads it (#3095).
#[test]
fn a_program_knows_the_parts_of_code() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_program(tmp.path());
    let sources = crate::ext_manifest::read_extension_sources_with_dirs(&app.extensions_dir());
    crate::highlight::reload_enabled_grammars(&sources, &app.disabled_extensions);
    let file = tmp.path().join("a.loud");
    std::fs::write(&file, "HEY yo rule").unwrap();
    app.open_at(&file, 0, 0).unwrap();
    app.sync_outline();
    assert!(app.outline.symbols().is_empty());

    app.sync_coloring_programs();
    let outlined = |app: &mut App| {
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the program's outline",
            || {
                app.sync_outline();
                app.outline_parse.is_none() && app.outline_parsed_for == app.outline_synced
            },
        );
        let symbols = app.outline.symbols().iter();
        symbols
            .map(|s| (s.name.clone(), s.line, s.character, s.depth))
            .collect::<Vec<_>>()
    };
    let found = [
        (String::from("HEY"), 0, 0, 0),
        (String::from("yo"), 0, 4, 1),
    ];
    assert_eq!(outlined(&mut app), found);
    // Asked again after an edit, though no language server counts them.
    app.editor.insert_str("é ");
    assert_eq!(outlined(&mut app)[1], (String::from("yo"), 0, 3, 1));
    app.editor.undo();

    let expand = |app: &mut App, presses: usize| {
        for _ in 0..presses {
            app.expand_selection();
        }
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the program's ranges",
            || {
                app.drain_lsp_selection_ranges();
                app.selection_range_request.is_none()
            },
        );
        app.editor.selection_text()
    };
    app.editor.cursor_col = 5;
    assert_eq!(expand(&mut app, 1), "yo");
    app.editor.clear_selection();
    app.editor.cursor_col = 5;
    assert_eq!(expand(&mut app, 2), "HEY yo");
    // Past the largest part it knows: the line.
    assert_eq!(expand(&mut app, 1), "HEY yo rule");
    expand(&mut app, 1);
    assert_eq!(app.status, "No larger range to select");

    // The caret moved on before the answer.
    app.editor.clear_selection();
    app.editor.cursor_col = 5;
    app.expand_selection();
    app.editor.cursor_col = 0;
    assert_eq!(expand(&mut app, 0), "");
    // The caret stayed, but what was selected up to it was dropped.
    app.editor.cursor_col = 5;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 4),
        head: (0, 5),
    });
    app.expand_selection();
    app.editor.clear_selection();
    assert_eq!(app.editor.cursor_col, 5);
    assert_eq!(expand(&mut app, 0), "");
}

/// Type `text` over the selected cell.
fn type_cell(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_sheet_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_sheet_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

fn select_row(app: &mut App, row: usize) {
    let view = app.editor.sheet.as_mut().unwrap();
    (view.sheets[0].cur_row, view.sheets[0].cur_col) = (row, 0);
}

/// Edits on two pages, saved together by the program. Until then they are only in
/// the tab, and turning the page keeps them.
#[test]
fn a_program_saves_the_cells_edited_on_every_page() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);

    // Left as it was, a cell is not edited.
    app.handle_sheet_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_sheet_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.editor.dirty);

    select_row(&mut app, 1);
    type_cell(&mut app, "TWO");
    assert!(app.editor.dirty);
    app.table_load_page(1, false);
    settle(&mut app);
    assert!(app.editor.dirty);
    type_cell(&mut app, "THREE");
    assert!(app.editor.undo());
    assert_eq!(shown(&app).1, ["three", "four"]);
    assert!(app.editor.dirty, "the other page's edit is still unsaved");
    assert!(app.editor.redo());
    app.table_load_page(0, false);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "TWO"]);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "one\ntwo\nthree\nfour\nfive\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    app.save();
    // It is not saved twice, and no page is turned under it.
    app.save();
    assert!(app.status.contains("still saving"), "{}", app.status);
    app.table_load_page(1, false);
    assert!(app.status.contains("Still saving"), "{}", app.status);
    settle(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "one\nTWO\nTHREE\nfour\nfive\n"
    );
    assert_eq!(app.status, "Saved data.tbl (2 cells)");
    assert!(!app.editor.dirty && !app.editor.disk_changed_externally());
    assert_eq!(shown(&app).1, ["one", "TWO"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }
    let there: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
    assert_eq!(there.len(), 1, "nothing is left beside it: {there:?}");
}

/// What the program says about a save is shown, and saving again goes ahead, but
/// only for the same cells.
#[test]
fn a_program_can_have_a_save_confirmed() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "=sum");
    let save = |app: &mut App| {
        app.save();
        settle(app);
    };
    save(&mut app);
    assert!(
        app.status.starts_with("That is a sum. Press"),
        "{}",
        app.status
    );
    assert!(app.editor.dirty);
    type_cell(&mut app, "=sums");
    save(&mut app);
    assert!(
        app.status.starts_with("That is a sum. Press"),
        "{}",
        app.status
    );
    app.save_all();
    settle(&mut app);
    assert!(app.status.contains("on its own"), "{}", app.status);
    save(&mut app);
    save(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "=sum\n=sums\nthree\nfour\nfive\n"
    );
    assert!(!app.editor.dirty);
}

/// Saving from the question that closing a tab or quitting asks goes through the
/// program too, and the tab or croft stays until its cells are in the file.
#[test]
fn closing_or_quitting_waits_for_the_program_to_save() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    let wait = tmp.path().join("data.tbl.wait");
    let read = || std::fs::read_to_string(&file).unwrap();
    open(&mut app, &file);
    settle(&mut app);

    type_cell(&mut app, "=sum");
    app.request_close_tab(0);
    app.answer_unsaved(true);
    settle(&mut app);
    assert!(app.editor.sheet.is_some() && app.editor.dirty);
    let why = "Did not close: still unsaved - data.tbl (That is a sum.";
    assert!(app.status.starts_with(why), "{}", app.status);

    std::fs::write(&wait, "").unwrap();
    select_row(&mut app, 0);
    type_cell(&mut app, "ONE");
    app.request_close_tab(0);
    app.answer_unsaved(true);
    assert!(app.status.contains("Saving data.tbl"), "{}", app.status);
    app.drain_table_asks();
    assert!(app.editor.sheet.is_some(), "it is not saved yet");
    // Typed meanwhile, without Enter, it is saved too before the tab goes.
    app.handle_sheet_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    std::fs::remove_file(&wait).unwrap();
    settle(&mut app);
    assert_eq!(read(), "ONE\n2\nthree\nfour\nfive\n");
    assert!(app.editor.sheet.is_none() && !app.quit);
    assert_eq!(app.status, "Saved and closed tab");

    // Not the tab in front, and with a cell still being typed into.
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "1");
    app.handle_sheet_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    app.new_untitled_file();
    app.guard_unsaved(UnsavedExit::Quit);
    app.answer_unsaved(true);
    assert!(!app.quit);
    settle(&mut app);
    assert_eq!(read(), "1\n2\nthree\nfour\nfive\n");
    assert!(app.quit);
}

/// A new question about unsaved changes takes the place of an exit that waits.
#[test]
fn an_exit_that_waits_for_a_save_can_be_called_off() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "ONE");
    app.guard_unsaved(UnsavedExit::Quit);
    app.answer_unsaved(true);
    app.guard_unsaved(UnsavedExit::Quit);
    app.cancel_unsaved();
    settle(&mut app);
    assert!(!app.quit && !app.editor.dirty, "{}", app.status);

    // A program that is gone keeps croft open, and says why.
    type_cell(&mut app, "TWO");
    app.consented_manifests.clear();
    app.guard_unsaved(UnsavedExit::Quit);
    app.answer_unsaved(true);
    assert!(!app.quit && app.editor.dirty);
    assert!(app.status.contains("not allowed"), "{}", app.status);
}

/// A cell edited while the save is under way stays unsaved.
#[test]
fn an_edit_during_a_save_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "ONE");
    let wait = tmp.path().join("data.tbl.wait");
    std::fs::write(&wait, "").unwrap();
    app.save();
    type_cell(&mut app, "TWO");
    select_row(&mut app, 0);
    type_cell(&mut app, "First");
    std::fs::remove_file(&wait).unwrap();
    settle(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "ONE\ntwo\nthree\nfour\nfive\n"
    );
    assert!(app.editor.dirty);
    assert_eq!(shown(&app).1, ["First", "TWO"]);
    app.save();
    settle(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "First\nTWO\nthree\nfour\nfive\n"
    );
    assert!(!app.editor.dirty);
}

/// Undoing an edit while it is saved leaves the old value to save, and reverting
/// then leaves the file alone.
#[test]
fn an_edit_undone_or_reverted_during_a_save_stays_so() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    let text = || std::fs::read_to_string(&file).unwrap();
    type_cell(&mut app, "ONE");
    app.save();
    assert!(app.editor.undo());
    assert!(!app.editor.dirty);
    settle(&mut app);
    assert_eq!(text(), "ONE\ntwo\nthree\nfour\nfive\n");
    assert!(app.editor.dirty);
    assert_eq!(shown(&app).1, ["one", "two"]);
    app.save();
    settle(&mut app);
    assert_eq!(text(), "one\ntwo\nthree\nfour\nfive\n");
    assert!(!app.editor.dirty);

    type_cell(&mut app, "ONE");
    app.save();
    let ask = &mut app.table_asks[0];
    ask.job = Job::finished(ask.job.wait().expect("an answer"));
    app.revert_file();
    settle(&mut app);
    assert_eq!(text(), "one\ntwo\nthree\nfour\nfive\n");
    assert_eq!(shown(&app).1, ["one", "two"]);
    let there = std::fs::read_dir(tmp.path()).unwrap().count();
    assert_eq!(there, 1, "what was not used is gone");
}

/// A cell edited once more while it is saved: undoing both edits, before the
/// tables are read again, leaves a value that is not in the file.
#[test]
fn undo_past_a_save_with_a_later_edit_is_unsaved() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "ONE");
    app.save();
    select_row(&mut app, 0);
    type_cell(&mut app, "1");
    let ask = &mut app.table_asks[0];
    ask.job = Job::finished(ask.job.wait().expect("an answer"));
    app.drain_table_asks();
    let saved = std::fs::read_to_string(&file).unwrap();
    assert_eq!(saved, "ONE\ntwo\nthree\nfour\nfive\n");
    assert!(app.editor.undo());
    assert!(app.editor.undo());
    assert!(app.editor.dirty);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
    assert!(app.editor.dirty);
}

/// A file that changes while a cell is typed into: what is typed is not put in
/// whatever cell is there now.
#[test]
fn a_changed_file_does_not_move_the_cell_being_typed_into() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    let key = |app: &mut App, code| app.handle_sheet_key(KeyEvent::new(code, KeyModifiers::NONE));
    let change = |app: &mut App, text: &str| {
        std::fs::write(&file, text).unwrap();
        app.reload_open_file_after_external_change();
        app.drain_table_asks();
        settle(app);
    };
    key(&mut app, KeyCode::Char('x'));
    change(&mut app, "zero\none\ntwo\n");
    assert!(app.status.contains("changed on disk"), "{}", app.status);
    assert_eq!(shown(&app).1, ["one", "two"]);
    key(&mut app, KeyCode::Enter);
    app.save();
    assert!(app.status.contains("changed on disk"), "{}", app.status);
    assert!(app.table_asks.is_empty());

    // Without the edit, the new tables come in.
    assert!(app.editor.undo());
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["zero", "one"]);
    assert!(!app.editor.disk_conflict);

    // An editor that was only opened closes with its cell.
    select_row(&mut app, 0);
    key(&mut app, KeyCode::F(2));
    change(&mut app, "");
    key(&mut app, KeyCode::Enter);
    assert!(!app.editor.dirty);
    change(&mut app, "a\nb\n");
    key(&mut app, KeyCode::F(2));
    change(&mut app, "b\nc\n");
    key(&mut app, KeyCode::Enter);
    assert!(!app.editor.dirty);
    assert_eq!(shown(&app).1, ["b", "c"]);
}

/// A file that something else wrote is not overwritten without asking, whether it
/// changed before the save or during it.
#[test]
fn a_changed_file_is_not_overwritten_by_saved_cells() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "ONE");
    std::fs::write(&file, "a\nb\nc\nd\n").unwrap();
    app.save();
    assert!(app.status.contains("changed on disk"), "{}", app.status);
    assert!(app.table_asks.is_empty());

    app.save();
    let ask = &mut app.table_asks[0];
    ask.job = Job::finished(ask.job.wait().expect("an answer"));
    std::fs::write(&file, "still\nmine\n").unwrap();
    settle(&mut app);
    assert!(app.status.contains("meanwhile"), "{}", app.status);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "still\nmine\n");
    assert!(app.editor.dirty);
    let there = std::fs::read_dir(tmp.path()).unwrap().count();
    assert_eq!(there, 1, "what was not used is gone");

    app.save();
    app.save();
    settle(&mut app);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "ONE\nmine\n");
    assert_eq!(shown(&app).1, ["ONE", "mine"]);

    // Reverting drops the edits and shows the file.
    type_cell(&mut app, "two");
    std::fs::write(&file, "new\nlines\n").unwrap();
    app.reload_open_file_after_external_change();
    app.drain_table_asks();
    assert!(app.editor.disk_conflict && app.table_asks.is_empty());
    app.revert_file();
    assert!(!app.editor.dirty && !app.editor.disk_conflict);
    settle(&mut app);
    app.drain_table_asks();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["new", "lines"]);
}

/// Edits kept by hot exit wait for the program, which croft asks by itself.
#[test]
fn unsaved_cells_of_a_program_outlive_a_kill() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, scratch, file) = app_with_program(tmp.path());
    let kept = scratch.path().join("hot-exit");
    app.hot_exit_dir = Some(kept.clone());
    open(&mut app, &file);
    settle(&mut app);
    type_cell(&mut app, "ONE");
    app.table_load_page(1, false);
    settle(&mut app);
    type_cell(&mut app, "THREE");
    app.handle_sheet_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let backup = app.capture_hot_exit();
    let tab = backup.buffers[0].tab.clone();
    assert_eq!(tab.table_viewer.as_deref(), Some("lines/tables"));
    let cell = |row, value: &str| (String::from("lines"), row, 0, String::from(value));
    assert_eq!(
        tab.sheet_cells,
        [cell(0, "ONE"), cell(2, "THREE"), cell(3, "x")]
    );

    // Of a table that is gone since, whose cell stays kept.
    let mut tab = tab;
    let gone = (String::from("gone"), 0, 0, String::from("lost"));
    tab.sheet_cells.push(gone.clone());
    let (mut next, _other, _) = app_with_program(tmp.path());
    next.hot_exit_dir = Some(kept.clone());
    assert!(next.wait_for_tables(&tab, backup.buffers[0].disk_stamp));
    settle(&mut next);
    settle(&mut next);
    assert!(next.editor.dirty);
    let why = "1 of its unsaved cells have no place in it now; they are kept";
    assert!(next.status.contains(why), "{}", next.status);
    let left = crate::hot_exit::orphaned(&kept, next.workspace_root());
    let left = left
        .iter()
        .filter(|at| !next.hot_exit_consumed.contains(at));
    let left: Vec<_> = left
        .map(|at| crate::hot_exit::Backup::load(at).unwrap())
        .collect();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].buffers[0].tab.sheet_cells, [gone]);
    assert_eq!(shown(&next).1, ["ONE", "two"]);
    assert_eq!(next.hot_exit_consumed.len(), 1);
    // The second app wrote the file anew, so saving asks first.
    assert!(next.status.contains("changed on disk"), "{}", next.status);
    next.save();
    assert!(next.table_asks.is_empty(), "{}", next.status);
    next.save();
    settle(&mut next);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "ONE\ntwo\nTHREE\nx\nfive\n"
    );
}

/// The cells of a workbook that a croft before 0.2.354 kept, by their place in
/// the file, wait for the extension that reads it now. One without a place in the
/// table stays kept.
#[test]
fn a_workbooks_unsaved_cells_outlive_the_move_to_its_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, scratch, _) = app_with_program(tmp.path());
    let kept = scratch.path().join("hot-exit");
    app.hot_exit_dir = Some(kept.clone());
    let file = tmp.path().join("stock.xlsx");
    std::fs::write(&file, "PK\x03\x04\none\ntwo\nthree\n").unwrap();
    // As it was written then.
    let mut tab: crate::session_state::OpenTabState = serde_json::from_value(serde_json::json!({
        "path": file, "cursor_row": 0, "cursor_col": 0, "scroll": 0, "scroll_col": 0,
        "dirty": true, "unsaved_text": null, "workbook_coordinates": true,
        "sheet_cells": [["lines", 4, 2, "ONE"], ["lines", 1, 2, "above"], ["gone", 5, 2, "x"],
            ["lines", 6, 2, "THREE"], ["lines", 7, 2, "below"], ["lines", 3, 4, "beside"]],
    }))
    .unwrap();
    assert!(app.wait_for_tables(&tab, Editor::disk_stamp_with_wal(&file, true)));
    app.coloring_due = false;
    app.drain_table_asks();
    assert!(app.table_asks.is_empty());
    assert_eq!(app.editor.path.as_ref(), Some(&file));
    assert!(app.editor.wanted_viewer.is_some(), "its tab asks for it");

    // The table starts at the file's fourth row and third column, and has four rows
    // on two pages now.
    let starts = r#"\"name\":\"lines\",\"starts\":[3,2],\"size\":[4,2],"#;
    let script = LINES
        .replace(r#"\"name\":\"lines\","#, starts)
        .replace("p\" \"$file\" |", "p\" \"$file\" | tr -dc 'a-zA-Z\\n' |");
    assert!(script.contains("starts") && script.contains("tr -dc"));
    add_program(&mut app, "spreadsheets", &script);
    allow(&mut app, "spreadsheets");
    app.refresh_extensions();
    app.ask_wanted_viewer_again("spreadsheets");
    app.drain_table_asks();
    settle(&mut app);
    assert!(app.editor.dirty, "{}", app.status);
    assert_eq!(shown(&app).1[1], "ONE");
    assert!(
        app.status.contains("4 of its unsaved cells"),
        "{}",
        app.status
    );
    let left = crate::hot_exit::orphaned(&kept, app.workspace_root());
    let left: Vec<_> = (left.iter())
        .filter(|at| !app.hot_exit_consumed.contains(at))
        .map(|at| crate::hot_exit::Backup::load(at).unwrap())
        .collect();
    tab.sheet_cells.remove(3);
    tab.sheet_cells.remove(0);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].buffers[0].tab.sheet_cells, tab.sheet_cells);

    // A program that does not say where its tables start gets none of them: they
    // would land in other cells.
    let script = script.replace(starts, r#"\"name\":\"lines\","#);
    add_program(&mut app, "spreadsheets", &script);
    allow(&mut app, "spreadsheets");
    app.refresh_extensions();
    app.editor = Default::default();
    assert!(app.wait_for_tables(&tab, None));
    app.drain_table_asks();
    settle(&mut app);
    assert!(app.editor.sheet.is_some() && !app.editor.dirty);
    let why = "4 of its unsaved cells need a newer version of the extension; they are kept";
    assert!(app.status.contains(why), "{}", app.status);

    // A formula put back by an undo is nothing the program can write.
    let formula = crate::session_state::SavedFormula {
        attrs: Vec::new(),
        text: String::from("A1*2"),
    };
    tab.sheet_formulas = vec![(String::from("lines"), 1, 2, formula)];
    assert!(!app.wait_for_tables(&tab, None));
}

/// A read-only file is saved when the reader has said yes to that, for the cells
/// they had edited then, and stays read-only.
#[cfg(unix)]
#[test]
fn a_write_protected_table_is_saved_once_confirmed() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    open(&mut app, &file);
    settle(&mut app);
    assert!(app.editor.write_protected);
    let refused = |app: &mut App| {
        app.save();
        assert!(app.table_asks.is_empty());
        assert!(app.status.contains("write-protected"), "{}", app.status);
        assert!(app.editor.dirty);
    };
    type_cell(&mut app, "ONE");
    // Save All neither asks for consent nor uses it.
    app.save_all();
    assert!(!app.editor.overwrite_protected_armed);
    refused(&mut app);
    type_cell(&mut app, "TWO");
    refused(&mut app);
    app.save();
    settle(&mut app);
    assert!(!app.editor.dirty && !app.editor.overwrite_protected_armed);
    let saved = std::fs::read_to_string(&file).unwrap();
    assert_eq!(saved, "ONE\nTWO\nthree\nfour\nfive\n");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o444);
}

/// An app whose folder has a SQLite file with the rows `one`, `two` and `three`,
/// as far as the program that [`add_sqlite`] installs is concerned.
fn app_with_database(tmp: &Path) -> (App, tempfile::TempDir, PathBuf) {
    let (scratch, croft) = scratch_config(&[]);
    let file = tmp.join("shop.db");
    std::fs::write(&file, "SQLite format 3\0\none\ntwo\nthree\n").unwrap();
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.config_dir = croft;
    app.ext_programs = crate::ext_host::Programs::new(scratch.path().join("store"));
    app.ext_index_refresh = None;
    app.refresh_extensions();
    (app, scratch, file)
}

fn add_sqlite(app: &mut App) {
    let rows = |command: &str, from: &str| LINES.replace(command, from);
    let script = rows("sed -n \"$((2", "tail -n +2 \"$file\" | sed -n \"$((2")
        .replace("p\" \"$file\" | sed", "p\" | sed")
        .replace("grep -c '' \"$file\"", "tail -n +2 \"$file\" | grep -c ''");
    add_program(app, "sqlite", &script);
}

fn add_program(app: &mut App, id: &str, script: &str) {
    crate::ext_host::install_script_for_test(&app.ext_programs.store, id, script);
    let folder = app.extensions_dir().join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let manifest = crate::ext_host::script_manifest_for_test(id);
    std::fs::write(folder.join("extension.toml"), manifest).unwrap();
}

/// Croft reads no SQLite file itself: it shows the bytes and offers the
/// extension, once. Added and allowed, that shows the tables in the same tab.
#[test]
fn a_file_only_an_extension_reads_has_it_offered() {
    let cache = tempfile::tempdir().unwrap();
    let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
    let manifest = crate::ext_host::script_manifest_for_test("sqlite");
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_database(tmp.path());

    app.editor.open_preview(&file).unwrap();
    assert!(app.editor.hex.is_some());
    assert!(!app.drain_table_asks() || app.input_prompt.is_none());
    app.coloring_due = false;
    app.drain_table_asks();
    assert!(app.input_prompt.is_none(), "there is nothing to offer");
    assert!(app.status.contains("not on offer here"), "{}", app.status);

    crate::mcp::registry_index::cache_index_for_test(&[&manifest]);
    let other = tmp.path().join("other.sqlite");
    std::fs::copy(&file, &other).unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.drain_table_asks();
    let asked = app.input_prompt.take().expect("the offer");
    assert!(asked.title.contains("'sqlite'"), "{}", asked.title);
    app.drain_table_asks();
    app.editor.open_pinned(&file).unwrap();
    app.drain_table_asks();
    assert!(app.input_prompt.is_none(), "it is offered once");

    // The download ends.
    add_sqlite(&mut app);
    app.ext_adds.push(super::extensions::extension_add(
        "sqlite",
        false,
        Job::finished(Ok(())),
    ));
    app.drain_extension_adds();
    app.drain_table_asks();
    say_yes(&mut app);
    let tabs = app.editor.editors.len();
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
    assert_eq!(app.editor.path.as_deref(), Some(file.as_path()));
    assert_eq!(app.editor.editors.len(), tabs, "in the tab that was there");

    // The other tab needs no more questions, once it is looked at.
    app.editor.open_pinned(&other).unwrap();
    assert!(app.editor.hex.is_some());
    app.drain_table_asks();
    assert!(app.input_prompt.is_none());
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
}

/// Someone who reads on while the program works is left where they are.
#[test]
fn tables_land_in_the_tab_that_waits_for_them_or_nowhere() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_database(tmp.path());
    add_sqlite(&mut app);
    allow(&mut app, "sqlite");
    app.refresh_extensions();
    app.coloring_due = false;
    let text = tmp.path().join("notes.txt");
    std::fs::write(&text, "x\n").unwrap();

    app.editor.open_pinned(&file).unwrap();
    app.drain_table_asks();
    assert_eq!(app.table_asks.len(), 1);
    app.editor.open_pinned(&text).unwrap();
    settle(&mut app);
    assert_eq!(app.editor.path.as_deref(), Some(text.as_path()));
    app.editor.open_pinned(&file).unwrap();
    assert_eq!(shown(&app).1, ["one", "two"]);

    // The preview tab went on to another file before the answer.
    let other = tmp.path().join("other.db");
    std::fs::copy(&file, &other).unwrap();
    app.editor.open_preview(&other).unwrap();
    app.drain_table_asks();
    app.editor.open_preview(&text).unwrap();
    settle(&mut app);
    let shows = |tab: &Editor| tab.path.as_deref() == Some(other.as_path());
    assert!(!app.editor.editors.iter().any(shows));
}

/// A file renamed while the program reads it keeps its tab, and what is typed
/// there, when the answer about the old name comes.
#[test]
fn an_answer_about_an_old_name_does_not_land() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_database(tmp.path());
    add_sqlite(&mut app);
    allow(&mut app, "sqlite");
    app.refresh_extensions();
    app.coloring_due = false;
    app.editor.open_pinned(&file).unwrap();
    app.drain_table_asks();

    let new = tmp.path().join("sold.db");
    std::fs::rename(&file, &new).unwrap();
    app.editor.rename_open_path(&file, &new);
    app.editor.mark_dirty();
    settle(&mut app);
    assert_eq!(app.editor.path.as_deref(), Some(new.as_path()));
    assert!(app.editor.dirty && app.editor.sheet.is_none());
}

/// A table that its program left for later is asked for when the reader comes
/// to it, once, and a changed file leaves the reader on their page of it.
#[test]
fn a_table_left_for_later_is_read_when_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_database(tmp.path());
    // Two tables, neither with a page yet.
    let first = r#"\"first\":$(shown 0)}"#;
    let later = r#"\"first\":{\"columns\":[],\"rows\":[],\"more\":true}}"#;
    let two = format!(r#"{later},{{\"name\":\"more lines\",{later}"#);
    let script = LINES.replace(first, &two);
    assert_ne!(script, LINES);
    add_program(&mut app, "lines", &script);
    allow(&mut app, "lines");
    app.refresh_extensions();
    let file = tmp.path().join("data.tbl");
    std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    open(&mut app, &file);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);

    // One after another.
    app.editor.sheet.as_mut().unwrap().current_sheet = 1;
    app.drain_table_asks();
    assert_eq!(app.table_asks.len(), 1);
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
    app.drain_table_asks();
    assert!(app.table_asks.is_empty());

    for (page, rows, now) in [
        (1, ["three", "four"], "one\ntwo\nthree\nfour\n5\n"),
        (0, ["one", "two"], "one\ntwo\nthree\nfour\n55\n"),
    ] {
        app.table_load_page(page, true);
        settle(&mut app);
        std::fs::write(&file, now).unwrap();
        assert!(app.reload_open_file_after_external_change());
        app.drain_table_asks();
        settle(&mut app);
        app.drain_table_asks();
        assert!(app.table_asks.is_empty(), "not asked for once more");
        let (_, there, cursor) = shown(&app);
        assert_eq!((there, cursor), (rows.map(String::from).to_vec(), (1, 0)));
    }
}

/// Reopen as Hex and Reopen as Text show just that, and a file that is no
/// database is not asked about, whatever its name.
#[test]
fn bytes_and_text_asked_for_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_database(tmp.path());
    add_sqlite(&mut app);
    allow(&mut app, "sqlite");
    app.refresh_extensions();
    app.coloring_due = false;
    app.editor.open_pinned(&file).unwrap();
    app.drain_table_asks();
    settle(&mut app);
    assert!(app.editor.sheet.is_some());

    app.editor.open_hex(&file).unwrap();
    app.drain_table_asks();
    assert!(app.table_asks.is_empty() && app.editor.hex.is_some());

    // Asked for while the program is still reading.
    let other = tmp.path().join("other.db");
    std::fs::copy(&file, &other).unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.drain_table_asks();
    assert!(!app.table_asks.is_empty());
    app.editor.open_hex(&other).unwrap();
    settle(&mut app);
    assert!(app.editor.sheet.is_none() && app.editor.hex.is_some());

    let named = tmp.path().join("notes.db");
    std::fs::write(&named, "just text\n").unwrap();
    app.editor.open_pinned(&named).unwrap();
    app.drain_table_asks();
    assert!(app.table_asks.is_empty());
    assert_eq!(app.editor.lines[0], "just text");
}

/// #1643: a commit in WAL mode lands in the log beside the database, which may
/// be behind a symlink, and leaves the database itself alone. Only a tab with
/// tables has its log watched.
#[test]
fn a_commit_to_the_write_ahead_log_reads_the_tables_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, file) = app_with_program(tmp.path());
    let folder = std::fs::canonicalize(tmp.path()).unwrap().join("real");
    std::fs::create_dir(&folder).unwrap();
    let real = folder.join("app.tbl");
    std::fs::copy(&file, &real).unwrap();
    let link = tmp.path().join("link.tbl");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let text = tmp.path().join("notes.txt");
    std::fs::write(&text, "x\n").unwrap();
    app.editor.open_pinned(&text).unwrap();
    open(&mut app, &link);
    settle(&mut app);

    let log = folder.join("app.tbl-wal");
    assert_eq!(
        crate::widgets::editor::sqlite_wal_path(&link),
        Some(log.clone())
    );
    let polled = app.polled_open_file_paths();
    assert!(
        polled.contains(&log) && polled.contains(&link),
        "{polled:?}"
    );
    let wals = polled
        .iter()
        .filter(|p| p.to_string_lossy().ends_with("-wal"));
    assert_eq!(wals.count(), 1, "{polled:?}");

    assert!(!app.reload_open_file_after_external_change());
    std::fs::write(&log, "a commit").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.drain_table_asks();
    assert_eq!(app.table_asks.len(), 1, "read again");
    settle(&mut app);
    assert_eq!(shown(&app).1, ["one", "two"]);
}

/// Word and OpenDocument texts go to the documents extension, `.doc` files of
/// another kind do not (#1979), and what its program read cannot be saved over
/// the file.
#[test]
fn a_word_file_is_shown_by_its_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_database(tmp.path());
    // Only the letters: an answer holds no raw control bytes.
    let script = LINES.replace(
        "\"$file\" | tr -d '\\n')\n      pictures",
        "\"$file\" | tr -dc a-z)\n      pictures",
    );
    assert_ne!(script, LINES);
    add_program(&mut app, "documents", &script);
    allow(&mut app, "documents");
    app.refresh_extensions();
    app.coloring_due = false;
    let put = |name: &str, bytes: &[u8]| {
        let path = tmp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let zip = b"PK\x03\x04\nhello\n";
    for name in ["memo.docx", "Memo.ODT", "memo.doc"] {
        let file = put(name, zip);
        app.editor.open_preview(&file).unwrap();
        app.drain_table_asks();
        settle(&mut app);
        let view = app.editor.markdown_preview.as_ref().expect(name);
        assert!(view.program.is_some(), "{name}");
        assert!(app.editor.preview, "still the preview tab");
        assert!(app.editor.save_to_disk().is_err());
        assert_eq!(std::fs::read(&file).unwrap(), zip);
    }

    let page = put("page.doc", b"<html><body>Hello</body></html>\n");
    app.editor.open_preview(&page).unwrap();
    app.drain_table_asks();
    assert!(app.table_asks.is_empty());
    assert_eq!(app.editor.lines[0], "<html><body>Hello</body></html>");
}

/// An archive is a tree of what is in it (#179), by its name or its content. The
/// same member of two archives opens in two tabs, each named after its archive
/// (#1063).
#[test]
fn an_archive_is_shown_by_its_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _scratch, _) = app_with_database(tmp.path());
    let nodes = r#"nodes='{"id":"pkg/","label":"pkg"},{"id":"pkg/init.py","label":"init.py","depth":1,"file":true},'"#;
    let old = LINES
        .split_once("nodes=$(")
        .and_then(|(_, rest)| rest.split_once("done)\n"));
    let (listing, _) = old.expect("how the program lists a tree");
    let script = LINES.replace(&format!("nodes=$({listing}done)"), nodes);
    assert_ne!(script, LINES);
    add_program(&mut app, "archives", &script);
    allow(&mut app, "archives");
    app.refresh_extensions();
    app.coloring_due = false;

    let mut copies = Vec::new();
    for name in ["pkg-1.0.whl", "pkg-1.1.whl", "download"] {
        let path = tmp.path().join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("pkg/init.py", options).unwrap();
        zip.finish().unwrap();
        app.editor.open_pinned(&path).unwrap();
        app.drain_table_asks();
        settle(&mut app);
        assert!(app.editor.tree.is_some(), "{name}: {}", app.status);
        for code in [KeyCode::Down, KeyCode::Enter] {
            app.handle_editor_key(key(code, KeyModifiers::NONE));
        }
        settle(&mut app);
        assert_eq!(app.editor.lines, ["text of pkg/init.py"], "{}", app.status);
        copies.push(app.editor.path.clone().unwrap());
    }
    assert_ne!(copies[0], copies[1]);
    let labels = app.editor.tab_display_labels();
    for name in ["pkg-1.0.whl", "pkg-1.1.whl"] {
        let of_member = |l: &&String| l.contains("init.py") && l.contains(name);
        assert_eq!(labels.iter().filter(of_member).count(), 1, "{labels:?}");
    }
}

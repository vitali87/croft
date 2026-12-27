//! Jupyter notebooks and their kernels.

use super::*;

/// #180: an `.ipynb` opens as the rendered view over its JSON text; Reopen as
/// Text shows the raw JSON and sticks across same-path reloads until turned off.
#[test]
fn notebook_opens_rendered_with_reopen_as_text_for_the_json() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("run.ipynb");
    std::fs::write(
        &p,
        r##"{"nbformat":4,"metadata":{"kernelspec":{"language":"python"}},"cells":[
            {"cell_type":"markdown","source":["# Report"]},
            {"cell_type":"code","execution_count":3,"source":["x = 1"],
             "outputs":[{"output_type":"stream","text":["done\n"]}]}]}"##,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    let md = app
        .editor
        .markdown_preview
        .as_ref()
        .expect("notebook opens rendered");
    assert!(md.notebook);
    let all: String = md
        .lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(all.contains("Report"));
    assert!(all.contains("In [3]:"));
    assert!(all.contains("done"));

    // Reopen as Text: the raw JSON, sticky across a same-path reload.
    app.editor.force_text = true;
    app.editor.open(&p).unwrap();
    assert!(app.editor.markdown_preview.is_none());
    assert!(app.editor.lines[0].contains("nbformat"));
    app.editor.open(&p).unwrap();
    assert!(app.editor.markdown_preview.is_none(), "sticky");
    // And back to the render.
    app.editor.force_text = false;
    app.editor.open(&p).unwrap();
    assert!(app.editor.markdown_preview.is_some());
}

const NOTEBOOK_355: &str = "{\n \"cells\": [\n  {\n   \"cell_type\": \"code\",\n   \"execution_count\": null,\n   \"id\": \"c1\",\n   \"metadata\": {},\n   \"outputs\": [],\n   \"source\": [\n    \"print(1+1)\"\n   ]\n  }\n ],\n \"metadata\": {\n  \"kernelspec\": {\n   \"display_name\": \"Python 3\",\n   \"language\": \"python\",\n   \"name\": \"python3\"\n  }\n },\n \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n";

/// Click a notebook cell's run glyph where it is drawn.
fn click_first_cell_glyph(
    app: &mut App,
    term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
) {
    term.draw(|f| app.render(f)).unwrap();
    let md = app
        .editor
        .markdown_preview
        .as_ref()
        .expect("notebook preview open");
    let (x, y) = (
        md.last_area.x,
        md.last_area.y + (md.run_rows[0] - md.scroll as usize) as u16,
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
}

/// The `In [..]` label the rendered view draws on the notebook's first cell.
fn first_cell_label(
    app: &mut App,
    term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
) -> String {
    term.draw(|f| app.render(f)).unwrap();
    let md = app.editor.markdown_preview.as_ref().unwrap();
    md.lines[md.runnables[0].first_line].spans[1]
        .content
        .to_string()
}

/// #355, #878: clicking a cell's run glyph sends its code, shows `In [*]:`
/// while preserving stale output until the kernel is ready, writes output and
/// execution count into the buffer on completion, and updates the status bar
/// kernel/busy indicator only for notebook tabs.
#[test]
fn clicking_a_cells_run_glyph_runs_it_writes_output_and_updates_status_bar() {
    use crate::notebook_kernel::{Event, NotebookRun, Request};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.ipynb");
    let stale = NOTEBOOK_355.replace(
        "\"outputs\": [],",
        "\"outputs\": [{\"output_type\": \"stream\", \"name\": \"stdout\", \"text\": [\"stale\\n\"]}],",
    );
    assert_ne!(stale, NOTEBOOK_355);
    std::fs::write(&path, stale).unwrap();
    std::fs::write(tmp.path().join("other.py"), "x = 1\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    let (run, kernel, requests) = NotebookRun::for_test();
    app.notebook_kernels.insert(path.clone(), run);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        !status_row(&term).contains("kernel:"),
        "no name before the kernel says it is up"
    );

    click_first_cell_glyph(&mut app, &mut term);
    let sent: Vec<_> = requests.try_iter().collect();
    let id = match sent.as_slice() {
        [Request::Execute { id, code }] => {
            assert_eq!(code, "print(1+1)");
            id.clone()
        }
        other => panic!("expected one execute, got {other:?}"),
    };
    assert_eq!(app.editor.notebook_running, [0]);
    assert!(
        app.editor.lines.join("\n").contains("stale"),
        "#878: the old output stays until the kernel is up"
    );
    assert_eq!(first_cell_label(&mut app, &mut term), "In [*]:");

    kernel
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3 (ipykernel)".into(),
        })
        .unwrap();
    kernel
        .send(Event::Output {
            id: id.clone(),
            output: serde_json::json!({"output_type": "stream", "name": "stdout", "text": "2\n"}),
        })
        .unwrap();
    kernel
        .send(Event::Done {
            id,
            execution_count: Some(1),
            status: "ok".into(),
        })
        .unwrap();
    assert!(app.poll_notebook_kernels());
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"][0]["execution_count"], 1);
    assert_eq!(
        doc["cells"][0]["outputs"],
        serde_json::json!([{"output_type": "stream", "name": "stdout", "text": ["2\n"]}]),
        "the run's output replaced the old one"
    );
    assert!(app.editor.notebook_running.is_empty());
    assert!(app.editor.dirty, "outputs are an edit; Save writes them");

    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(row.contains("kernel: Python 3 (ipykernel)"), "{row}");
    assert!(!row.contains("busy"), "{row}");

    // Running again with a live kernel shows the busy indicator in the status bar.
    click_first_cell_glyph(&mut app, &mut term);
    term.draw(|f| app.render(f)).unwrap();
    assert!(status_row(&term).contains("kernel: Python 3 (ipykernel) · busy"));

    // Another file in the editor has no kernel to name.
    app.editor.open(&tmp.path().join("other.py")).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(!status_row(&term).contains("kernel:"));
}

/// The kernel bridges a test App starts through Select Kernel (#1377), by
/// kernel name, with the test speaking for each.
type StartedKernels = std::rc::Rc<
    std::cell::RefCell<
        Vec<(
            String,
            std::sync::mpsc::Sender<crate::notebook_kernel::Event>,
            std::sync::mpsc::Receiver<crate::notebook_kernel::Request>,
        )>,
    >,
>;

/// A notebook naming `kernel` open in its rendered view, with the test as
/// its kernel and as every kernel started after it.
fn notebook_with_kernel(
    kernel: &str,
) -> (
    tempfile::TempDir,
    App,
    PathBuf,
    std::sync::mpsc::Sender<crate::notebook_kernel::Event>,
    StartedKernels,
) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("shared.ipynb");
    std::fs::write(
        &path,
        NOTEBOOK_355.replace("\"name\": \"python3\"", &format!("\"name\": \"{kernel}\"")),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 100, 30);
    let (run, kernel_tx, _requests) = crate::notebook_kernel::NotebookRun::for_test();
    app.notebook_kernels.insert(path.clone(), run);
    let started: StartedKernels = Default::default();
    let record = started.clone();
    app.kernel_start_override = Some(Box::new(move |name| {
        let (session, events, requests) = crate::notebook_kernel::KernelSession::for_test();
        record
            .borrow_mut()
            .push((name.to_string(), events, requests));
        session
    }));
    (tmp, app, path, kernel_tx, started)
}

/// #971: a flood is split across ticks, but Save, a raw edit and the
/// rendered view all agree on the output already received.
#[test]
fn notebook_streams_in_bounded_batches_and_saves_between_them() {
    use crate::notebook_kernel::{Event, code_cells};
    let (_tmp, mut app, path, kernel, _started) = notebook_with_kernel("python3");
    app.run_notebook_cells(code_cells(NOTEBOOK_355));
    kernel
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3".into(),
        })
        .unwrap();
    for n in 0..5_000 {
        kernel.send(Event::Output {
            id: "0-1".into(),
            output: serde_json::json!({"output_type":"stream","name":"stdout","text":format!("{n}\n")}),
        }).unwrap();
    }
    kernel
        .send(Event::Done {
            id: "0-1".into(),
            execution_count: Some(1),
            status: "ok".into(),
        })
        .unwrap();
    let before = app.editor.edit_seq;
    assert!(app.poll_notebook_kernels());
    assert_eq!(app.editor.edit_seq, before + 1, "one edit for a burst");
    assert_eq!(app.editor.notebook_running, [0]);
    let preview = app.editor.markdown_preview.as_ref().unwrap();
    assert_eq!(preview.built_seq, app.editor.edit_seq);
    assert!(
        preview.lines.len() < 550,
        "rendering is capped independently of storage"
    );
    app.save();
    let mut mid: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let partial = mid["cells"][0]["outputs"][0]["text"]
        .as_array()
        .unwrap()
        .len();
    assert!((1..5_000).contains(&partial));
    // Change the buffer while more results are queued. Reusing the old
    // parsed JSON here would silently undo this edit.
    app.editor.markdown_preview = None;
    mid["metadata"]["owner"] = serde_json::json!("Ada");
    app.editor.replace_all_lines(vec![mid.to_string()]);
    for _ in 0..10 {
        if app.editor.notebook_running.is_empty() {
            break;
        }
        assert!(app.poll_notebook_kernels());
    }
    assert!(app.editor.notebook_running.is_empty());
    assert!(app.editor.markdown_preview.is_none(), "raw view stays raw");
    app.save();
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["metadata"]["owner"], "Ada");
    assert_eq!(doc["cells"][0]["execution_count"], 1);
    let outputs = doc["cells"][0]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    let lines = outputs[0]["text"].as_array().unwrap();
    assert_eq!(lines.len(), 5_000);
    for (n, line) in lines.iter().enumerate() {
        assert_eq!(line.as_str().unwrap(), format!("{n}\n"));
    }
}

fn installed_kernels() -> Vec<crate::notebook_kernel::KernelSpec> {
    vec![
        crate::notebook_kernel::KernelSpec {
            name: "ir".into(),
            display: "R".into(),
            language: "R".into(),
            python: None,
        },
        crate::notebook_kernel::KernelSpec {
            name: "python3".into(),
            display: "Python 3 (ipykernel)".into(),
            language: "python".into(),
            python: None,
        },
    ]
}

fn notebook_kernelspec(app: &App) -> serde_json::Value {
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    doc["metadata"]["kernelspec"].clone()
}

/// #1377: missing-kernel Run All opens the picker on the language's kernel
/// (declining stops waiting cells without changing kernelspec; accepting starts
/// the chosen kernel, sends waiting cells, and writes the kernelspec), an
/// installed kernel starts without a picker, and `Notebook: Select Kernel`
/// lists installed kernels and writes the chosen kernelspec for the next run.
#[test]
fn notebook_kernel_picker_handles_missing_declined_installed_and_manual_select() {
    use crate::notebook_kernel::{Event, Request};
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let (_tmp, mut app, path, kernel, started) = notebook_with_kernel("conda-env-ds-py");

    // 1) Missing kernel: declining with Esc clears waiting cells and keeps kernelspec.
    app.run_command(Command::NotebookRunAll);
    assert_eq!(app.editor.notebook_running, [0]);
    kernel
        .send(Event::Missing {
            kernel: "conda-env-ds-py".into(),
            specs: installed_kernels(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    let picker = app.list_picker.as_ref().expect("the kernel picker opens");
    assert_eq!(picker.purpose, ListPurpose::NotebookKernel);
    assert!(picker.title.contains("conda-env-ds-py"), "{}", picker.title);
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some("python3"),
        "the Python notebook's picker opens on the Python kernel"
    );
    assert_eq!(app.editor.notebook_running, [0], "the cell waits");

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert!(app.editor.notebook_running.is_empty());
    assert!(!app.notebook_kernels.contains_key(&path));
    assert!(started.borrow().is_empty(), "no kernel was started");
    assert_eq!(notebook_kernelspec(&app)["name"], "conda-env-ds-py");
    assert!(
        app.status.contains("Notebook: Select Kernel"),
        "{}",
        app.status
    );

    // 2) Missing kernel accepted: starts chosen kernel, runs waiting cell, updates kernelspec.
    app.run_command(Command::NotebookRunAll);
    started.borrow()[0]
        .1
        .send(Event::Missing {
            kernel: "conda-env-ds-py".into(),
            specs: installed_kernels(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    {
        let started = started.borrow();
        assert_eq!(started.len(), 2, "missing probe + chosen kernel");
        let (name, _, requests) = &started[1];
        assert_eq!(name, "python3");
        match requests.try_iter().collect::<Vec<_>>().as_slice() {
            [Request::Execute { code, .. }] => assert_eq!(code, "print(1+1)"),
            other => panic!("the waiting cell goes to the chosen kernel: {other:?}"),
        }
    }
    let ks = notebook_kernelspec(&app);
    assert_eq!(ks["name"], "python3");
    assert_eq!(ks["display_name"], "Python 3 (ipykernel)");
    assert!(app.editor.dirty, "Save writes the new kernel into the file");
    assert_eq!(app.status, "Starting kernel Python 3 (ipykernel)…");

    // 3) Installed kernel becoming Ready opens no picker.
    started.borrow()[1]
        .1
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3 (ipykernel)".into(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    assert!(app.list_picker.is_none());
    assert_eq!(started.borrow().len(), 2);
    assert_eq!(app.editor.notebook_running, [0]);

    // 4) Manual `Notebook: Select Kernel` lists specs and switches without starting yet.
    app.notebook_kernels.remove(&path);
    started.borrow_mut().clear();
    app.run_command(Command::NotebookSelectKernel);
    {
        let started = started.borrow();
        let [(name, events, _)] = started.as_slice() else {
            panic!("one listing: {:?}", started.len());
        };
        assert_eq!(name, crate::notebook_kernel::LIST_KERNELS);
        events
            .send(Event::Specs {
                specs: installed_kernels(),
            })
            .unwrap();
    }
    assert!(app.list_picker.is_none(), "the picker waits for the list");
    app.poll_notebook_kernels();
    let picker = app.list_picker.as_ref().expect("the kernel picker opens");
    assert_eq!(picker.title, "Select Kernel");
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some("python3")
    );
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let ks = notebook_kernelspec(&app);
    assert_eq!(ks["name"], "ir");
    assert_eq!(ks["language"], "R");
    assert_eq!(app.status, "Kernel: R (starts on the next run)");
    assert_eq!(started.borrow().len(), 1, "no kernel starts until a run");
    assert_eq!(
        crate::notebook_kernel::kernel_name(&app.editor.lines.join("\n")),
        "ir"
    );
}

#[test]
fn notebook_missing_ipykernel_offers_only_the_current_env_and_keeps_the_cell() {
    use crate::notebook_kernel::Event;
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let (tmp, mut app, path, kernel, _) = notebook_with_kernel("python3");
    let root = tmp.path();
    let py = make_venv(root, ".venv");
    std::fs::write(root.join(".venv/pyvenv.cfg"), "version = 3.13\n").unwrap();
    let before = app.editor.lines.join("\n");
    let terminals = app.terminals.len();
    app.run_command(Command::NotebookRunAll);
    kernel
        .send(Event::NeedsIpykernel { python: py.clone() })
        .unwrap();
    kernel.send(Event::Exited).unwrap();
    app.poll_notebook_kernels();
    assert!(!app.notebook_kernels.contains_key(&path));
    assert_eq!(app.editor.lines.join("\n"), before);
    assert!(app.editor.notebook_running.is_empty());
    assert!(!app.editor.dirty);
    let picker = app.list_picker.as_ref().expect("a setup choice");
    assert_eq!(picker.purpose, ListPurpose::NotebookSetup);
    assert!(picker.title.contains("Missing ipykernel"));
    assert!(picker.title.contains(".venv/bin/python"));
    assert_eq!(picker.selected_row().unwrap().id, "choose");
    assert_eq!(picker.rows[1].id, "install");
    assert!(picker.rows[1].label.contains(py.to_str().unwrap()));
    assert_eq!(app.terminals.len(), terminals);
    // Losing the environment after the offer cannot install elsewhere.
    std::fs::remove_file(py).unwrap();
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("environment changed"));
    assert!(app.notebook_install.is_none());
    assert_eq!(app.terminals.len(), terminals);
}

#[test]
fn notebook_system_python_only_offers_the_interpreter_picker_and_escape_is_safe() {
    use crate::notebook_kernel::Event;
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;
    for keycode in [KeyCode::Esc, KeyCode::Enter] {
        let (_tmp, mut app, _, kernel, _) = notebook_with_kernel("python3");
        app.run_command(Command::NotebookRunAll);
        kernel
            .send(Event::NeedsIpykernel {
                python: PathBuf::from("python3"),
            })
            .unwrap();
        app.poll_notebook_kernels();
        assert!(app.notebook_install.is_none());
        assert_eq!(app.list_picker.as_ref().unwrap().rows.len(), 1);
        app.handle_key(key(keycode, KeyModifiers::NONE)).unwrap();
        if keycode == KeyCode::Esc {
            assert!(app.list_picker.is_none());
        } else {
            assert_eq!(
                app.list_picker.as_ref().unwrap().purpose,
                ListPurpose::PythonInterpreter
            );
        }
        assert!(!app.editor.dirty);
    }
}

#[test]
fn notebook_python_restart_resolves_the_interpreter_in_a_new_session() {
    use crate::notebook_kernel::Event;
    use crate::widgets::command_palette::Command;
    let (tmp, mut app, path, kernel, started) = notebook_with_kernel("python3");
    let py = tmp.path().join(".venv/bin/python");
    kernel
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python".into(),
        })
        .unwrap();
    kernel.send(Event::Interpreter { path: py }).unwrap();
    app.poll_notebook_kernels();
    assert_eq!(
        app.notebook_kernel_chip().as_deref(),
        Some(" kernel: .venv/bin/python ")
    );
    app.run_command(Command::NotebookRestart);
    assert_eq!(started.borrow().len(), 1);
    assert!(app.notebook_kernels[&path].interpreter.is_none());
}

/// #878: a kernel that fails to start leaves saved outputs and count untouched
/// and is forgotten for the next run; Restart sends `Restart` to a live kernel
/// and spawns a new kernel once its bridge is gone; and an unexpected bridge
/// exit clears waiting cells so the next run starts a fresh kernel.
#[test]
fn notebook_kernel_recovers_from_start_error_exit_and_restart() {
    use crate::notebook_kernel::{Event, Request};
    use crate::widgets::command_palette::Command;

    let (_tmp, mut app, path, _kernel, started) = notebook_with_kernel("python3");
    app.notebook_kernels.remove(&path);
    let saved = NOTEBOOK_355
        .replace("\"execution_count\": null", "\"execution_count\": 7")
        .replace(
            "\"outputs\": [],",
            "\"outputs\": [{\"output_type\": \"stream\", \"name\": \"stdout\", \"text\": [\"hello\\n\"]}],",
        );
    std::fs::write(&path, &saved).unwrap();
    app.editor.open(&path).unwrap();
    let before = app.editor.lines.join("\n");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    assert_eq!(first_cell_label(&mut app, &mut term), "In [7]:");

    // 1) Failed kernel start keeps saved outputs/count byte-identical and clean.
    app.run_command(Command::NotebookRunAll);
    assert_eq!(app.status, "Starting kernel…");
    assert_eq!(first_cell_label(&mut app, &mut term), "In [*]:");
    started.borrow()[0]
        .1
        .send(Event::Error {
            message: "no Python with jupyter_client and ipykernel found".into(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    assert_eq!(
        app.editor.lines.join("\n"),
        before,
        "outputs and count kept"
    );
    assert!(!app.editor.dirty, "nothing for Save to write");
    assert!(app.editor.notebook_running.is_empty());
    assert_eq!(first_cell_label(&mut app, &mut term), "In [7]:");
    assert_eq!(
        app.status,
        "Kernel: no Python with jupyter_client and ipykernel found"
    );
    assert!(!app.notebook_kernels.contains_key(&path));

    // 2) Next Run All starts a fresh kernel; Restart forwards to a live kernel,
    // and spawns a replacement once the bridge's request channel is dropped.
    app.run_command(Command::NotebookRunAll);
    {
        let started = started.borrow();
        assert_eq!(started.len(), 2, "the second run starts a new kernel");
        match started[1].2.try_iter().collect::<Vec<_>>().as_slice() {
            [Request::Execute { code, .. }] => assert_eq!(code, "print(1+1)"),
            other => panic!("the cell goes to the new kernel: {other:?}"),
        }
    }
    assert_eq!(app.status, "Starting kernel…");

    started.borrow()[1]
        .1
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3".into(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    assert_eq!(app.editor.notebook_running, [0]);
    app.run_command(Command::NotebookRestart);
    assert!(
        started.borrow()[1]
            .2
            .try_iter()
            .any(|r| matches!(r, Request::Restart)),
        "a live kernel gets the restart"
    );
    assert_eq!(started.borrow().len(), 2);

    let (_, _keep_events, requests) = started.borrow_mut().pop().unwrap();
    drop(requests);
    app.run_command(Command::NotebookRestart);
    assert_eq!(started.borrow().len(), 2, "a new kernel starts");
    assert_eq!(app.status, "Starting kernel…");

    // 3) Unexpected bridge exit after Ready forgets the kernel and frees cells.
    started.borrow()[1]
        .1
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3".into(),
        })
        .unwrap();
    app.poll_notebook_kernels();
    assert!(app.editor.notebook_running.is_empty());
    app.run_command(Command::NotebookRunAll);
    assert_eq!(app.editor.notebook_running, [0]);
    started.borrow()[1].1.send(Event::Exited).unwrap();
    app.poll_notebook_kernels();
    assert!(app.editor.notebook_running.is_empty());
    assert!(!app.notebook_kernels.contains_key(&path));
    assert_eq!(app.status, "Kernel exited: the next run starts a new one");
    app.run_command(Command::NotebookRunAll);
    assert_eq!(
        started.borrow().len(),
        3,
        "the next run starts a new kernel"
    );
}

/// Acceptance for #355 against a real kernel: `print(1+1)` shows `2`, and
/// after Save the file holds the output in the standard format. Set
/// `CROFT_TEST_JUPYTER_PYTHON` to a venv python with ipykernel.
#[test]
#[ignore = "needs a Python with ipykernel; set CROFT_TEST_JUPYTER_PYTHON"]
fn a_real_kernel_runs_a_cell_and_save_persists_the_output() {
    let python = std::path::PathBuf::from(std::env::var("CROFT_TEST_JUPYTER_PYTHON").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let venv = python.parent().and_then(Path::parent).unwrap();
    std::os::unix::fs::symlink(venv, tmp.path().join(".venv")).unwrap();
    let path = tmp.path().join("t.ipynb");
    std::fs::write(&path, NOTEBOOK_355).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    click_first_cell_glyph(&mut app, &mut term);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app
        .editor
        .lines
        .join("\n")
        .contains("\"execution_count\": 1")
    {
        assert!(std::time::Instant::now() < end, "status: {}", app.status);
        app.poll_notebook_kernels();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    app.save();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["cells"][0]["outputs"][0]["output_type"], "stream");
    assert_eq!(saved["cells"][0]["outputs"][0]["text"][0], "2\n");
}

/// Acceptance for #355's figure criterion against a real kernel: a
/// matplotlib plot arrives as an `image/png` display, is saved in the file,
/// and the preview places it as an image block, the path Kitty and iTerm2
/// hosts draw. Needs matplotlib next to ipykernel.
#[test]
#[ignore = "needs a Python with ipykernel and matplotlib; set CROFT_TEST_JUPYTER_PYTHON"]
fn a_real_kernel_matplotlib_figure_becomes_an_inline_image() {
    let python = std::path::PathBuf::from(std::env::var("CROFT_TEST_JUPYTER_PYTHON").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let venv = python.parent().and_then(Path::parent).unwrap();
    std::os::unix::fs::symlink(venv, tmp.path().join(".venv")).unwrap();
    let path = tmp.path().join("plot.ipynb");
    std::fs::write(
        &path,
        NOTEBOOK_355.replace(
            "\"print(1+1)\"",
            "\"import matplotlib.pyplot as plt\\n\", \"plt.plot([1, 3, 2])\\n\", \"plt.show()\"",
        ),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
    click_first_cell_glyph(&mut app, &mut term);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !app
        .editor
        .lines
        .join("\n")
        .contains("\"execution_count\": 1")
    {
        assert!(std::time::Instant::now() < end, "status: {}", app.status);
        app.poll_notebook_kernels();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    term.draw(|f| app.render(f)).unwrap();
    let images = &app.editor.markdown_preview.as_ref().unwrap().images;
    assert_eq!(images.len(), 1, "the figure is one image block");
    let bytes = std::fs::read(&images[0].path).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "a PNG in scratch");
    app.save();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let outputs = saved["cells"][0]["outputs"].as_array().unwrap();
    assert!(
        outputs
            .iter()
            .any(|o| o["output_type"] == "display_data" && o["data"]["image/png"].is_string()),
        "{outputs:?}"
    );
}

/// #972: notebook `input()` / `getpass()` open croft's input prompt (masked
/// for passwords), submit `Request::InputReply` (including blank answers), and
/// Esc sends `Request::Interrupt` so the cell never hangs; `\r` progress
/// updates coalesce into a single stream output and line.
#[test]
fn notebook_stdin_prompt_and_carriage_return_progress_coalesce() {
    use crate::notebook_kernel::{Event, NotebookRun, Request};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("nb.ipynb");
    std::fs::write(&path, NOTEBOOK_355).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    let (run, kernel, requests) = NotebookRun::for_test();
    app.notebook_kernels.insert(path.clone(), run);

    kernel
        .send(Event::Ready {
            kernel: "python3".into(),
            display: "Python 3".into(),
        })
        .unwrap();
    app.poll_notebook_kernels();

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    click_first_cell_glyph(&mut app, &mut term);

    let cell_id = match requests.try_recv().expect("execute request") {
        Request::Execute { id, .. } => id,
        other => panic!("expected Execute, got {other:?}"),
    };

    // 1) Progress loop emits 5 `\r` stream chunks + trailing `\n`.
    for p in [0, 25, 50, 75, 100] {
        kernel
            .send(Event::Output {
                id: cell_id.clone(),
                output: serde_json::json!({
                    "output_type": "stream",
                    "name": "stdout",
                    "text": format!("\rprogress {p}%"),
                }),
            })
            .unwrap();
    }
    kernel
        .send(Event::Output {
            id: cell_id.clone(),
            output: serde_json::json!({
                "output_type": "stream",
                "name": "stdout",
                "text": "\n",
            }),
        })
        .unwrap();

    // 2) Kernel asks for plain `input('your name? ')`.
    kernel
        .send(Event::Input {
            id: cell_id.clone(),
            prompt: String::from("your name? "),
            password: false,
        })
        .unwrap();
    app.poll_notebook_kernels();

    let prompt = app.input_prompt.as_ref().expect("input prompt opened");
    assert_eq!(prompt.title, "Notebook input · your name?");
    assert!(!prompt.masked);
    for c in "alice".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    match requests.try_recv().expect("input_reply sent") {
        Request::InputReply { id, value } => {
            assert_eq!(id, cell_id);
            assert_eq!(value, "alice");
        }
        other => panic!("expected InputReply, got {other:?}"),
    }

    // Do not replace another open dialog. With no new events, the
    // next tick after closing it must still present the waiting request.
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    app.open_input_prompt(InputPrompt::new(InputPurpose::GoToLine, "Jump", ""));
    let ask = || Event::Input {
        id: cell_id.clone(),
        prompt: "Again".into(),
        password: false,
    };
    kernel.send(ask()).unwrap();
    app.poll_notebook_kernels();
    assert_eq!(app.input_prompt.as_ref().unwrap().title, "Jump");
    app.close_input_prompt();
    assert!(app.poll_notebook_kernels());
    app.submit_input_prompt();
    assert!(
        matches!(requests.try_recv().unwrap(),Request::InputReply {value,..} if value.is_empty())
    );
    kernel.send(ask()).unwrap();
    app.poll_notebook_kernels();
    app.input_prompt.as_mut().unwrap().push_str(" hello ");
    app.submit_input_prompt();
    assert!(
        matches!(requests.try_recv().unwrap(),Request::InputReply {value,..} if value == " hello ")
    );

    // 3) Kernel asks for password (`getpass()`), and Esc interrupts instead of hanging.
    kernel
        .send(Event::Input {
            id: cell_id.clone(),
            prompt: String::from("Password: "),
            password: true,
        })
        .unwrap();
    app.poll_notebook_kernels();
    let pw = app.input_prompt.as_ref().expect("password prompt opened");
    assert_eq!(pw.title, "Notebook input · Password:");
    assert!(pw.masked, "password prompt must mask input");
    assert!(app.screencast_hides_typing());
    app.focus_pane(Pane::Editor);
    app.start_macro_recording(None);
    for c in "sample-secret".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.input_prompt.as_ref().unwrap().value, "sample-secret");
    assert!(
        app.macro_recording
            .as_ref()
            .unwrap()
            .recorded
            .key_events()
            .is_empty()
    );
    app.stop_macro_recording();
    let frame = draw_terminal(&mut app, 120, 30);
    assert!(find_painted(&frame, "sample-secret", 0..120).is_none());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(
        matches!(requests.try_recv(), Ok(Request::Interrupt)),
        "Esc on notebook input must interrupt the kernel instead of leaving the cell hung"
    );

    kernel.send(ask()).unwrap();
    app.poll_notebook_kernels();
    draw(&mut app, 120, 30);
    left_click(&mut app, 0, 0);
    assert!(app.input_prompt.is_none());
    assert!(matches!(requests.try_recv(), Ok(Request::Interrupt)));

    // 4) Cell finishes -> saved `.ipynb` has ONE merged stream output with `progress 100%\n`.
    kernel
        .send(Event::Done {
            id: cell_id.clone(),
            execution_count: Some(1),
            status: String::from("ok"),
        })
        .unwrap();
    app.poll_notebook_kernels();
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    let outputs = doc["cells"][0]["outputs"].as_array().unwrap();
    assert_eq!(
        outputs.len(),
        1,
        "consecutive stdout progress chunks must collapse to one output: {outputs:?}"
    );
    assert_eq!(outputs[0]["text"], serde_json::json!(["progress 100%\n"]));
    // A delayed input event for a completed run must not prompt again.
    kernel
        .send(Event::Input {
            id: cell_id,
            prompt: "old".into(),
            password: false,
        })
        .unwrap();
    app.poll_notebook_kernels();
    assert!(app.input_prompt.is_none());
}

/// #1048: Enter on a notebook cell edits its source in place; Esc commits it
/// back into the `.ipynb` JSON as one undoable edit so Cmd+Z undoes it and
/// Cmd+S writes valid nbformat to disk.
#[test]
fn notebook_inline_cell_edit_commits_undoes_and_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("edit.ipynb");
    std::fs::write(&path, NOTEBOOK_355).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);

    // Command mode: unrecognized printable key shows a guidance hint instead
    // of silently dropping the keystroke.
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status.contains("Enter"),
        "expected hint to press Enter, got: {:?}",
        app.status
    );

    // Enter opens inline editing on cell 0 (`print(1+1)`).
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .is_some()
    );
    type_keys(&mut app, "  # edited");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "print(42)");
    // Esc commits back into the `.ipynb` JSON buffer as one undoable edit.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .is_none()
    );
    assert!(app.editor.dirty);
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(
        doc["cells"][0]["source"],
        serde_json::json!(["print(1+1)  # edited\n", "print(42)"])
    );

    // Cmd+S saves the updated valid nbformat JSON to disk.
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty);
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        on_disk["cells"][0]["source"],
        serde_json::json!(["print(1+1)  # edited\n", "print(42)"])
    );

    // Cmd+Z in command mode undoes the whole committed cell edit in one step.
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::SUPER))
        .unwrap();
    let undone: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(
        undone["cells"][0]["source"],
        serde_json::json!(["print(1+1)"])
    );
}

/// #1048: Shift+Enter while editing a code cell commits the new code and runs
/// it in the kernel immediately (the core "change a cell and re-run it" loop).
#[test]
fn notebook_shift_enter_commits_and_runs_updated_cell_in_kernel() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("rerun.ipynb");
    std::fs::write(&path, NOTEBOOK_355).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);
    let (run, _kernel, requests) = crate::notebook_kernel::NotebookRun::for_test();
    app.notebook_kernels.insert(path.clone(), run);

    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, " # v2");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT))
        .unwrap();

    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .is_none(),
        "Shift+Enter must commit and exit cell edit mode"
    );
    let sent: Vec<_> = requests.try_iter().collect();
    match sent.as_slice() {
        [crate::notebook_kernel::Request::Execute { code, .. }] => {
            assert_eq!(code, "print(1+1) # v2");
        }
        other => panic!("expected updated cell to run, got {other:?}"),
    }
}

/// #1048: Jupyter command-mode keys (`a`, `b`, `dd`, `m`, `y`, `Alt+Up`/`Down`,
/// `c`) and palette commands add, delete, reorder, convert, and clear cells.
#[test]
fn notebook_cell_structure_shortcuts_and_palette_commands_work() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("struct.ipynb");
    let with_output = NOTEBOOK_355.replace(
        "\"outputs\": [],",
        "\"outputs\": [{\"output_type\": \"stream\", \"name\": \"stdout\", \"text\": [\"2\\n\"]}],",
    );
    std::fs::write(&path, with_output).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);

    // `c` clears outputs on selected cell 0.
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE))
        .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert!(doc["cells"][0]["outputs"].as_array().unwrap().is_empty());

    // `b` inserts a new code cell below (now index 1, selected).
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        crate::notebook_edit::cell_count(&app.editor.lines.join("\n")),
        Some(2)
    );
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_selected,
        1
    );

    // `m` switches cell 1 to Markdown; `Alt+Up` moves it above cell 0.
    app.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Up, KeyModifiers::ALT)).unwrap();
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_selected,
        0
    );
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"][0]["cell_type"], "markdown");
    assert_eq!(doc["cells"][1]["cell_type"], "code");

    // `y` converts cell 0 back to code; `a` inserts a cell above (now 3 cells).
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        crate::notebook_edit::cell_count(&app.editor.lines.join("\n")),
        Some(3)
    );

    // `dd` deletes the selected cell (back to 2 cells).
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        crate::notebook_edit::cell_count(&app.editor.lines.join("\n")),
        Some(2)
    );

    // Palette command inserts a Markdown cell below.
    app.run_command(crate::widgets::command_palette::Command::NotebookInsertMarkdownBelow);
    let doc: serde_json::Value = serde_json::from_str(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"].as_array().unwrap().len(), 3);
    assert_eq!(doc["cells"][1]["cell_type"], "markdown");
}

/// #1048: Cmd+S pressed while still typing inside an inline notebook cell
/// commits the cell edit into the `.ipynb` JSON before writing to disk.
#[test]
fn notebook_save_while_editing_cell_commits_edit_to_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("save_mid_edit.ipynb");
    std::fs::write(&path, NOTEBOOK_355).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);

    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, " + 10");
    // Save directly without pressing Esc first.
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty);
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        on_disk["cells"][0]["source"],
        serde_json::json!(["print(1+1) + 10"])
    );
}

#[test]
fn notebook_cell_recovery_save_all_and_close_include_the_open_edit() {
    use crate::widgets::command_palette::Command;
    let (_tmp, mut app, path, _kernel, _) = notebook_with_kernel("python3");
    app.run_command(Command::NotebookEditCell);
    app.handle_paste("\r\nprint('世界')");
    assert!(app.editor.dirty && !app.editor.preview);
    assert_eq!(app.unsaved_count(), 1);
    let session = app.capture_session_state_with(false);
    let tab = &session.tabs[session.active_tab];
    let text = tab
        .unsaved_text
        .as_ref()
        .expect("unsaved edit is recoverable");
    assert_eq!(
        crate::notebook::parse(text).unwrap()["cells"][0]["source"][1],
        "print('世界')"
    );
    app.run_command(Command::ReopenAsText);
    assert!(app.is_notebook_view());
    assert!(app.status.contains("Save or revert"));
    app.run_command(Command::Undo);
    assert!(!app.editor.dirty);
    app.run_command(Command::Redo);
    app.save_all();
    assert!(!app.editor.dirty);
    assert!(text.ends_with('}'));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{text}\n"));
    app.run_command(Command::NotebookEditCell);
    app.handle_paste(" # close");
    app.request_close_tab(app.editor.active_index());
    assert!(app.pending_unsaved.is_some());
    app.answer_unsaved(true);
    assert!(std::fs::read_to_string(&path).unwrap().contains(" # close"));
}

#[test]
fn notebook_output_during_cell_edit_keeps_both_changes_undoable() {
    use crate::notebook_kernel::{Event, code_cells};
    let (_tmp, mut app, _, kernel, _) = notebook_with_kernel("python3");
    app.run_notebook_cells(code_cells(NOTEBOOK_355));
    app.notebook_start_edit(None);
    let seq = app.editor.edit_seq;
    type_keys(&mut app, " # new");
    assert_eq!(
        seq, app.editor.edit_seq,
        "typing should not reserialize the file"
    );
    app.notebook_delete_cell();
    assert!(app.status.contains("queued cells"));

    kernel
        .send(Event::Output {
            id: "0-1".into(),
            output: serde_json::json!({"output_type":"stream","name":"stdout","text":"2\n"}),
        })
        .unwrap();
    kernel
        .send(Event::Done {
            id: "0-1".into(),
            execution_count: Some(1),
            status: "ok".into(),
        })
        .unwrap();
    assert!(app.poll_notebook_kernels());
    draw(&mut app, 100, 24);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    let first = |app: &App| {
        crate::notebook::parse(&app.editor.lines.join("\n")).unwrap()["cells"][0].clone()
    };
    assert_eq!(first(&app)["source"][0], "print(1+1) # new");
    assert_eq!(first(&app)["outputs"][0]["text"][0], "2\n");
    app.notebook_history(false);
    assert_eq!(first(&app)["source"][0], "print(1+1)");
    assert_eq!(first(&app)["outputs"][0]["text"][0], "2\n");
    app.notebook_history(true);
    assert_eq!(first(&app)["source"][0], "print(1+1) # new");
}

#[test]
fn notebook_double_click_unicode_hit_testing_and_long_cell_caret() {
    let (_tmp, mut app, _, _kernel, _) = notebook_with_kernel("python3");
    let md = app.editor.markdown_preview.as_ref().unwrap();
    let (x, y) = (md.last_area.x + 5, md.last_area.y + 1);
    assert!(app.begin_preview_selection(x, y));
    assert!(app.begin_preview_selection(x, y));
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .is_some()
    );
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_paste("界x");
    draw(&mut app, 100, 26);
    let md = app.editor.markdown_preview.as_ref().unwrap();
    let (x, y) = md.notebook_caret_screen_pos().unwrap();
    assert_eq!(x, md.last_area.x + 5);
    assert!(app.begin_preview_selection(x - 1, y));
    app.handle_paste("!");
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .text(),
        "界!x"
    );
    app.handle_paste(&format!("{}\n{}", "\nrow".repeat(60), "abc界".repeat(38)));
    draw(&mut app, 80, 18);
    let md = app.editor.markdown_preview.as_ref().unwrap();
    let (x, y) = md.notebook_caret_screen_pos().unwrap();
    assert!(md.scroll > 0 && x < md.last_area.right() && y < md.last_area.bottom());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.lines.join("\n").contains("界!"));
}

#[test]
fn notebook_inline_tab_wrapped_reveal_sudo_save_hot_exit_and_autosave() {
    let (_tmp, mut app, path, _kernel, _) = notebook_with_kernel("python3");
    // Seed a notebook with a long wrapped cell 0 followed by cell 1 so cell 1
    // sits well below built-line indices once wrapped at width 40.
    let long_md = "wrapped prose ".repeat(40);
    let nb = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 4,
        "metadata": { "kernelspec": { "name": "python3", "language": "python" } },
        "cells": [
            { "cell_type": "markdown", "metadata": {}, "source": [long_md] },
            { "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["x = 1"] }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&nb).unwrap()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 40, 12);

    // 1. Selecting cell 1 after wrapped cell 0 defers reveal until row_of_line
    //    is computed on render, placing cell 1's visual row in view.
    app.notebook_select_cell(1);
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_pending_reveal,
        Some(1)
    );
    draw(&mut app, 40, 12);
    let md = app.editor.markdown_preview.as_ref().unwrap();
    assert_eq!(md.notebook_pending_reveal, None);
    let cell1_visual_row = md.row_of_line[md.notebook_cells[1].0];
    assert!(
        cell1_visual_row >= usize::from(md.scroll)
            && cell1_visual_row < usize::from(md.scroll) + usize::from(md.last_area.height),
        "cell 1 visual row {cell1_visual_row} should be inside scroll {}..{}",
        md.scroll,
        md.scroll + md.last_area.height
    );

    // 2. Unmodified Tab in inline edit inserts indentation (not preview link nav).
    app.notebook_start_edit(Some(1));
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(
        !app.status.contains("No links"),
        "Tab must not hit preview link navigation while editing: {}",
        app.status
    );
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .text(),
        "    x = 1"
    );

    // 3. Hot exit fingerprint and edit time advance on further inline edits
    //    without bumping backing edit_seq, and auto-save deadline stays None.
    let stamp1 = app.unsaved_stamp();
    let t1 = app.newest_unsaved_edit();
    assert!(stamp1.is_some() && t1.is_some());
    app.auto_save = true;
    assert!(
        app.next_auto_save_deadline().is_none(),
        "auto-save must not schedule a deadline while inline cell editing is open"
    );
    let seq_before = app.editor.edit_seq;
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, " + 2");
    assert_eq!(seq_before, app.editor.edit_seq);
    assert_ne!(
        stamp1,
        app.unsaved_stamp(),
        "subsequent inline typing must change unsaved_stamp for hot exit"
    );

    // 4. Split with identical backing lines but no pending inline edit must NOT
    //    suppress the unsaved close prompt on the split with the pending edit.
    let mut clone_ed = crate::widgets::editor::Editor::new();
    clone_ed.open(&path).unwrap();
    clone_ed.lines = app.editor.lines.clone();
    clone_ed.dirty = true;
    app.editor.editors.push(clone_ed);
    assert!(
        app.tab_would_lose_edits(0),
        "closing a tab with distinct pending notebook edit must still warn"
    );
    app.editor.editors.pop();

    // 5. prepare_bytes_for_save (File: Save with Sudo) commits pending edits.
    let bytes = app
        .editor
        .prepare_bytes_for_save()
        .expect("sudo save bytes");
    let saved = String::from_utf8(bytes).unwrap();
    assert!(
        saved.contains("    x = 1 + 2"),
        "prepare_bytes_for_save must commit pending inline notebook edit: {saved}"
    );
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .is_none()
    );
}

#[test]
fn notebook_pending_undo_guard_finished_display_remap_and_kernel_dirty() {
    use crate::notebook_kernel::{Event, KernelSpec, code_cells};
    let (_tmp, mut app, path, kernel, _) = notebook_with_kernel("python3");
    let nb = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 4,
        "metadata": { "kernelspec": { "name": "python3", "language": "python" } },
        "cells": [
            {
                "cell_type": "code",
                "execution_count": null,
                "metadata": {},
                "outputs": [],
                "source": ["display('A')"]
            },
            {
                "cell_type": "code",
                "execution_count": null,
                "metadata": {},
                "outputs": [],
                "source": ["display('B')"]
            }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&nb).unwrap()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 90, 24);

    // 1. Run cell 0 and cell 1 to completion with display_data outputs.
    let cells = code_cells(&app.editor.lines.join("\n"));
    app.run_notebook_cells(cells);
    for (id, label) in [("0-1", "A1"), ("1-2", "B1")] {
        kernel
            .send(Event::Output {
                id: id.into(),
                output: serde_json::json!({
                    "output_type": "display_data",
                    "data": { "text/plain": [label] },
                    "metadata": {}
                }),
            })
            .unwrap();
        kernel
            .send(Event::Done {
                id: id.into(),
                execution_count: Some(1),
                status: "ok".into(),
            })
            .unwrap();
    }
    assert!(app.poll_notebook_kernels());

    // 2. Move cell 0 below cell 1 (swap 0 <-> 1) in this ID-less notebook.
    //    A later update_display_data for run "0-1" must land on cell 1 (A),
    //    never overwriting cell 0 (B).
    app.notebook_select_cell(0);
    app.notebook_move_cell(1);
    kernel
        .send(Event::Update {
            id: "0-1".into(),
            index: 0,
            output: serde_json::json!({
                "output_type": "display_data",
                "data": { "text/plain": ["A2"] },
                "metadata": {}
            }),
        })
        .unwrap();
    assert!(app.poll_notebook_kernels());
    let doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"][0]["source"][0], "display('B')");
    assert_eq!(doc["cells"][0]["outputs"][0]["data"]["text/plain"][0], "B1");
    assert_eq!(doc["cells"][1]["source"][0], "display('A')");
    assert_eq!(doc["cells"][1]["outputs"][0]["data"]["text/plain"][0], "A2");

    // 3. Queue a run while kernel is busy: document Undo must be blocked so
    //    it cannot reorder cells under pending runs, while local inline edit
    //    undo remains unrestricted.
    let cell0 = crate::notebook_kernel::code_cell(&app.editor.lines.join("\n"), 0).unwrap();
    app.run_notebook_cells(vec![cell0]);
    let before_undo = app.editor.lines.clone();
    app.notebook_history(false);
    assert_eq!(app.editor.lines, before_undo);
    assert!(app.status.contains("queued cells"));
    app.notebook_start_edit(Some(0));
    app.handle_paste(" # tmp");
    app.notebook_history(false);
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .text(),
        "display('B')"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();

    // Finish the queued run and verify kernelspec selection while inline
    // editing keeps the tab dirty even if the inline draft reverts to original.
    kernel
        .send(Event::Done {
            id: "0-3".into(),
            execution_count: Some(2),
            status: "ok".into(),
        })
        .unwrap();
    assert!(app.poll_notebook_kernels());
    app.save_all();
    assert!(!app.editor.dirty);
    app.notebook_start_edit(Some(0));
    app.handle_paste(" # edit");
    app.kernel_choice = Some((
        path.clone(),
        vec![KernelSpec {
            name: String::from("py312"),
            display: String::from("Python 3.12"),
            language: String::from("python"),
            python: Some(PathBuf::from("python3")),
        }],
        None,
    ));
    app.choose_notebook_kernel("py312");
    // #1373: later starts stay on the Python it was found with, too.
    assert_eq!(
        app.picked_kernel_host(&path, "py312"),
        Some(Path::new("python3"))
    );
    assert_eq!(app.picked_kernel_host(&path, "ir"), None);
    // Revert inline draft back to original source: kernelspec change must
    // keep the tab dirty!
    app.notebook_history(false);
    assert!(
        !app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .dirty
    );
    assert!(
        app.editor.dirty,
        "reverting inline draft must not mark tab clean after kernelspec change"
    );
}

#[test]
fn notebook_inline_editor_reconciles_remote_insert_and_delete() {
    let (_tmp, mut app, path, _kernel, _) = notebook_with_kernel("python3");
    let nb = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": { "kernelspec": { "name": "python3", "language": "python" } },
        "cells": [
            { "id": "c-0", "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["a = 1"] },
            { "id": "c-1", "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["b = 2"] }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&nb).unwrap()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 90, 24);

    // Start editing c-1 (index 1) and make a local edit.
    app.notebook_start_edit(Some(1));
    type_keys(&mut app, " + 10");

    // Simulate a remote peer inserting a cell at index 0.
    let (shifted, _) = crate::notebook_edit::insert_cell(
        &app.editor.lines.join("\n"),
        0,
        crate::notebook_edit::CellKind::Code,
    )
    .unwrap();
    app.editor
        .replace_all_lines(shifted.lines().map(str::to_string).collect());
    draw(&mut app, 90, 24);
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .cell_index,
        2,
        "inline editor must follow cell c-1 after remote insert at 0"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    let doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"][1]["source"][0], "a = 1");
    assert_eq!(doc["cells"][2]["id"], "c-1");
    assert_eq!(doc["cells"][2]["source"][0], "b = 2 + 10");

    // Now edit c-1 again, and have a remote peer delete c-1 while our draft is
    // dirty. Our draft must NOT be dropped and must NOT overwrite a neighbour.
    app.notebook_start_edit(Some(2));
    type_keys(&mut app, " + 20");
    let (deleted, _) = crate::notebook_edit::delete_cell(&app.editor.lines.join("\n"), 2).unwrap();
    app.editor
        .replace_all_lines(deleted.lines().map(str::to_string).collect());
    draw(&mut app, 90, 24);
    let ed = app
        .editor
        .markdown_preview
        .as_ref()
        .unwrap()
        .notebook_editing
        .as_ref()
        .expect("dirty draft must survive remote deletion of its cell");
    assert!(ed.detached);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    let doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"].as_array().unwrap().len(), 3);
    assert_eq!(doc["cells"][1]["source"][0], "a = 1");
    assert_eq!(doc["cells"][2]["source"][0], "b = 2 + 10 + 20");
}

#[test]
fn notebook_followup_duplicate_delete_invalid_json_collab_and_split_guards() {
    let (_tmp, mut app, path, _kernel, _) = notebook_with_kernel("python3");
    let nb = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 4,
        "metadata": { "kernelspec": { "name": "python3", "language": "python" } },
        "cells": [
            { "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["dup = 1"] },
            { "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["dup = 1"] }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&nb).unwrap()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 90, 24);

    // 1. Deleting cell 1 of two identical ID-less cells remotely must detach
    //    the dirty draft instead of overwriting surviving cell 0.
    app.notebook_start_edit(Some(1));
    app.handle_paste(" + 9");
    let (deleted, _) = crate::notebook_edit::delete_cell(&app.editor.lines.join("\n"), 1).unwrap();
    app.editor
        .replace_all_lines(deleted.lines().map(str::to_string).collect());
    draw(&mut app, 90, 24);
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .notebook_editing
            .as_ref()
            .unwrap()
            .detached,
        "deleting one of two identical cells must detach rather than target survivor"
    );

    // 2. Clicking a runnable glyph when commit re-inserts a detached draft
    //    must abort the stale-index run with a status notice.
    let run_idx = 0;
    app.run_markdown_block(run_idx);
    assert!(
        app.status.contains("notebook changed"),
        "detached re-insert must stop stale-index click run: {}",
        app.status
    );
    let doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(doc["cells"][0]["source"][0], "dup = 1");
    assert_eq!(doc["cells"][1]["source"][0], "dup = 1 + 9");

    // 3. Peer collab span edit while inline editing sets backing_dirty so
    //    reverting the draft never marks the tab clean.
    app.save_all();
    assert!(!app.editor.dirty);
    app.notebook_start_edit(Some(0));
    app.handle_paste(" # draft");
    let edit = crate::widgets::editor::TextSpanEdit {
        start: (0, 0),
        end: (0, 0),
        new_text: String::from(" "),
        utf16: false,
    };
    assert_eq!(app.editor.apply_peer_span_edit(&edit), 1);
    app.notebook_history(false);
    assert!(
        app.editor.dirty,
        "reverting inline draft after peer span edit must keep tab dirty"
    );

    // 4. Temporarily invalid backing JSON preserves dirty draft separately in
    //    session capture rather than dropping pending source.
    app.handle_paste(" # precious");
    app.editor.lines = vec![String::from("{not valid json")];
    let session = app.capture_session_state_with(false);
    assert!(
        session.tabs.iter().any(|t| {
            t.path.is_none()
                && t.unsaved_text
                    .as_deref()
                    .is_some_and(|s| s.contains("# precious"))
        }),
        "session capture must preserve unapplied dirty notebook draft separately"
    );

    // 5. Path-owned NotebookRun blocks reorder in a split whose local
    //    `notebook_running` vector is empty.
    app.editor.open(&path).unwrap();
    let cell0 = crate::notebook_kernel::code_cell(&app.editor.lines.join("\n"), 0).unwrap();
    app.run_notebook_cells(vec![cell0]);
    app.editor.notebook_running.clear();
    let before = app.editor.lines.clone();
    app.notebook_move_cell(1);
    assert_eq!(app.editor.lines, before);
    assert!(app.status.contains("queued cells"));
}

#[test]
fn notebook_split_committed_dirty_edit_is_preserved_and_retires_positional_targets() {
    use crate::notebook_kernel::{Event, code_cells};
    let (_tmp, mut app, path, kernel, _) = notebook_with_kernel("python3");
    let nb = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 4,
        "metadata": { "kernelspec": { "name": "python3", "language": "python" } },
        "cells": [
            { "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["display('A')"] },
            { "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["display('B')"] }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&nb).unwrap()).unwrap();
    app.editor.open(&path).unwrap();
    draw(&mut app, 90, 24);

    // Run cell 0 to completion so NotebookRun retains a positional finished target ("0-1" -> 0).
    let cells = code_cells(&app.editor.lines.join("\n"));
    app.run_notebook_cells(vec![cells[0].clone()]);
    kernel
        .send(Event::Output {
            id: "0-1".into(),
            output: serde_json::json!({
                "output_type": "display_data",
                "data": { "text/plain": ["A1"] },
                "metadata": {}
            }),
        })
        .unwrap();
    kernel
        .send(Event::Done {
            id: "0-1".into(),
            execution_count: Some(1),
            status: "ok".into(),
        })
        .unwrap();
    assert!(app.poll_notebook_kernels());
    app.save_all();

    // Open a second rendered split, edit cell 0 there, and commit with Esc
    // (dirty backing buffer, no active inline editor).
    app.split_editor();
    draw(&mut app, 90, 24);
    app.notebook_start_edit(Some(0));
    app.handle_paste(" # split-b");
    app.editor.commit_notebook_edit();
    assert!(app.editor.dirty);
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .and_then(|m| m.notebook_editing.as_ref())
            .is_none()
    );
    let split_b_before = app.editor.lines.clone();

    // Switch back to Split A and move cell 0 down. Split B's committed unsaved
    // edit must remain untouched, and positional finished targets must be retired.
    app.focus_editor_group(true);
    app.notebook_select_cell(0);
    app.notebook_move_cell(1);

    app.focus_editor_group(false);
    assert_eq!(
        app.editor.lines, split_b_before,
        "divergent committed dirty rendered split must not be overwritten"
    );

    // A delayed update_display_data for "0-1" must be dropped after positional
    // targets were retired, leaving Split B's cell 0 and Split A's cell 1 clean.
    kernel
        .send(Event::Update {
            id: "0-1".into(),
            index: 0,
            output: serde_json::json!({
                "output_type": "display_data",
                "data": { "text/plain": ["A2-stale"] },
                "metadata": {}
            }),
        })
        .unwrap();
    let _ = app.poll_notebook_kernels();
    let split_b_doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(
        split_b_doc["cells"][0]["source"][0],
        "display('A') # split-b"
    );
    assert_eq!(
        split_b_doc["cells"][0]["outputs"][0]["data"]["text/plain"][0],
        "A1"
    );
    app.focus_editor_group(true);
    let split_a_doc = crate::notebook::parse(&app.editor.lines.join("\n")).unwrap();
    assert_eq!(split_a_doc["cells"][1]["source"][0], "display('A')");
    assert_eq!(
        split_a_doc["cells"][1]["outputs"][0]["data"]["text/plain"][0],
        "A1"
    );

    // Clean inline editor in Split B synced from an unsaved structural edit in
    // Split A must update `backing_dirty` so cursor movement never clears `dirty`.
    app.save_all();
    app.focus_editor_group(false);
    app.editor.open(&path).unwrap();
    draw(&mut app, 90, 24);
    app.notebook_start_edit(Some(0));
    assert!(!app.editor.dirty);

    app.focus_editor_group(true);
    app.notebook_insert_cell(false, crate::notebook_edit::CellKind::Code);
    assert!(app.editor.dirty);

    app.focus_editor_group(false);
    assert!(app.editor.dirty);
    app.editor.refresh_notebook_edit();
    assert!(
        app.editor.dirty,
        "clean inline editor synced with an unsaved split edit must remain dirty"
    );
}

/// #1373: a notebook runs on the Python of the workspace folder it is in, not
/// the primary one's.
#[test]
fn a_notebook_belongs_to_its_own_workspace_folder() {
    let primary = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let folder = second.path().canonicalize().unwrap();
    let mut app = App::new(primary.path().to_path_buf()).unwrap();
    app.add_workspace_folder(folder.clone());
    app.settle_workspace_load();
    assert_eq!(app.notebook_root(&folder.join("sub/a.ipynb")), folder);
    let elsewhere = Path::new("/elsewhere/a.ipynb");
    assert_eq!(app.notebook_root(elsewhere), app.workspace_root());
}

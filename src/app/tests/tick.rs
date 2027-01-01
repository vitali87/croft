//! The main loop's background pass (#2062), called the way the loop calls it.

use super::*;

/// Every poll and drain the background pass calls on the app, in order, its
/// steps included. The order is part of what the pass does: a crash notice
/// comes before the polls that settle its task (#2609), the language servers
/// are synced before the outline reads their edit count, a run's failure is
/// announced after the Testing panel takes its results, and so on. A call added to the pass is
/// added here where it runs; moving calls between steps keeps this list as
/// it is.
const BACKGROUND_PASS_CALLS: &[&str] = &[
    "app.sync_symbol_views",
    "app.poll_background_panic",
    "app.drain_fs_events",
    "crate::startup_trace::mark",
    "app.peek_terminals_dirty",
    "app.cursor_visible_phase",
    "app.update_spinner_phase",
    "app.mcp_spinner_phase",
    "app.problems_fix_spinner_phase",
    "app.live_clock_phase",
    "app.drain_ext_index_refresh",
    "app.drain_extension_adds",
    "app.drain_table_asks",
    "app.drain_codeql_run",
    "app.drain_codeql_ast",
    "app.drain_codeql_model",
    "app.drain_codeql_doc",
    "app.drain_codeql_upgrade",
    "app.drain_codeql_version",
    "app.drain_codeql_log_summary",
    "app.drain_codeql_log_viewer",
    "app.drain_codeql_perf_compare",
    "app.drain_codeql_query_help",
    "app.drain_codeql_pack_job",
    "app.drain_codeql_db_job",
    "app.drain_codeql_cli_download",
    "app.drain_codeql_cli_check",
    "app.drain_codeql_code_search",
    "app.drain_codeql_variant_submit",
    "app.poll_codeql_variant_runs",
    "app.drain_codeql_variant_results",
    "app.drain_codeql_variant_export",
    "app.drain_codeql_queries",
    "app.drain_search_results",
    "app.poll_search_refresh",
    "app.poll_log_index",
    "app.refresh_remote_if_config_changed",
    "app.drain_remote_pulls",
    "app.drain_relay_copies",
    "app.sync_file_finder_open_lines",
    "app.poll_file_finder_paths",
    "app.file_finder.as_mut",
    "app.drain_view_requests",
    "app.drain_hook_requests",
    "app.poll_pr_gh",
    "app.poll_pr_checkout",
    "app.poll_code_scanning",
    "crate::startup_trace::mark",
    "app.sync_approval_check",
    "app.persist_agent_ledger",
    "app.poll_notebook_kernels",
    "app.poll_python_interpreters",
    "app.drain_ports_and_poll",
    "app.poll_web_preview",
    "app.poll_session_presence",
    "app.poll_session_typing",
    "app.poll_collab",
    "crate::startup_trace::mark",
    "app.sync_symbol_views",
    "app.sync_active_diff_buffer",
    "app.drain_terminal_bells",
    "app.settle_block_captures",
    "app.publish_block_outputs",
    "app.refresh_terminal_labels",
    "app.drain_agent_events",
    "app.drain_fleet_results",
    "app.flush_terminal_session",
    "app.poll_recent_saver",
    "app.tick_auto_save",
    "app.tick_hot_exit",
    "app.sync_output_panel",
    "crate::startup_trace::mark",
    "app.poll_highlights",
    "app.poll_chrome_bake",
    "app.poll_welcome_bake",
    "app.poll_saved_session",
    "app.poll_pdf_previews",
    "app.settle_bookmarks",
    "app.flush_due_marks_save",
    "crate::startup_trace::mark",
    "app.tick_live_run",
    "app.sync_markdown_side_previews",
    "app.sync_markdown_scroll",
    "app.tick_minimap",
    "app.tick_code_lens",
    "app.tick_config_watch",
    "app.drain_lsp_code_lens",
    "app.drain_search_editor",
    "app.tick_inline_complete",
    "app.drain_review_ops",
    "app.poll_connect_dialog",
    "app.drain_scrub_views",
    "app.poll_install_session",
    "app.poll_update_watch",
    "app.drain_http_responses",
    "app.tick_redaction_reveal",
    "crate::startup_trace::mark",
    "app.sync_lsp",
    "app.send_due_completion_ask",
    "app.send_due_completion_reask",
    "crate::startup_trace::mark",
    "app.sync_markdown_lint",
    "app.sync_sarif_diagnostics",
    "app.sync_sarif_selection_to_cursor",
    "app.sync_sarif_step_marks",
    "app.refresh_sarif_preview",
    "app.poll_sarif_download",
    "app.sync_git_gutters",
    "app.sync_blame",
    "app.sync_provenance",
    "app.drain_blame",
    "app.drain_git_net",
    "app.drain_git_view",
    "app.drain_git_file_lookup",
    "crate::startup_trace::mark",
    "app.sync_outline",
    "app.drain_lsp_document_symbols",
    "app.workspace_symbols_dispatch_due",
    "app.drain_lsp_workspace_symbols",
    "app.sync_explorer_panels",
    "crate::startup_trace::mark",
    "app.refresh_semantic_tokens_if_requested",
    "app.refresh_inlay_hints_if_requested",
    "app.refresh_workspace_diagnostics_if_requested",
    "app.drain_lsp_completion",
    "app.refresh_signature_help_if_moved",
    "app.drain_lsp_signature_help",
    "app.poll_hover",
    "app.drain_lsp_hover",
    "app.drain_lsp_rust_analyzer",
    "app.drain_blame_hover",
    "app.poll_tab_hover",
    "app.poll_ui_tooltip",
    "app.drain_lsp_definition",
    "app.drain_lsp_declaration",
    "app.drain_lsp_type_definition",
    "app.drain_lsp_implementation",
    "app.drain_lsp_references",
    "app.drain_lsp_call_hierarchy",
    "app.tick_sidebar_auto_hide",
    "app.tick_occurrences",
    "app.tick_linked_editing",
    "app.drain_lsp_linked_editing",
    "app.tick_on_type_formatting",
    "app.drain_lsp_on_type_format",
    "app.drain_lsp_prepare_rename",
    "app.drain_lsp_document_highlights",
    "app.drain_lsp_rename",
    "app.tick_file_moves",
    "app.drain_lsp_format",
    "app.drain_prettier_format",
    "app.drain_lsp_code_actions",
    "app.drain_lsp_semantic_tokens",
    "app.drain_lsp_inlay_hints",
    "app.drain_lsp_document_links",
    "app.drain_lsp_folding_ranges",
    "app.drain_lsp_selection_ranges",
    "app.drain_lsp_document_colors",
    "app.drain_lsp_color_presentations",
    "app.drain_lsp_diagnostics",
    "app.drain_lsp_progress",
    "crate::startup_trace::mark",
    "app.poll_dap",
    "app.poll_debug_build",
    "app.poll_debug_setups",
    "app.test_worker.drain",
    "app.drain_pending_test_debug",
    "app.drain_pending_program_launch",
    "app.say_why_test_runs_ended",
    "app.sync_coverage",
    "app.tick_test_watch",
    "app.testing.take_failed_run",
    "app.testing.counts",
    "app.notifier.emit",
    "app.testing.run_reported_failed",
    "app.roots.primary",
    "crate::startup_trace::mark",
    "app.poll_mcp",
    "app.maybe_seat_navigator",
    "app.recheck_inline_model",
    "app.poll_pair",
    "app.tick_proactive_navigator",
    "app.poll_navigator_models",
    "crate::startup_trace::mark",
    "app.drain_voice",
    "app.expire_zen_hint",
    "app.expire_cmd_k",
    "app.screencast.expire",
    "app.poll_zoxide_install",
    "app.poll_zoxide_paths",
    "app.poll_zoxide_path_check",
    "app.poll_workspace_load",
    "crate::lsp::install::take_status",
    "crate::lsp::install::take_just_installed",
    "app.lsp.manager.as_ref",
    "app.editor_layout.all_groups",
    "app.lsp.last_seen.retain",
];

/// The `app.` and `crate::` calls the background pass makes, in the order it
/// makes them: the body of `tick_background`, with each of its steps (a
/// function of `tick.rs` handed the app) read in where it is called.
/// Comments are left out.
fn background_pass_calls() -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app/tick.rs");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut calls = Vec::new();
    read_pass_calls(&text, "tick_background", &mut calls);
    calls
}

/// Append the calls in the body of `tick.rs`'s function `name` to `calls`,
/// reading a step's calls in where the body calls the step.
fn read_pass_calls(text: &str, name: &str, calls: &mut Vec<String>) {
    let signature = format!("fn {name}(");
    let start = text
        .find(&signature)
        .unwrap_or_else(|| panic!("tick.rs defines {name}"));
    let open = start
        + text[start..]
            .find("{\n")
            .unwrap_or_else(|| panic!("{name} has a body"));
    let end = open
        + text[open..]
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{name} ends"));
    let body: String = text[open..end]
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let call = regex::Regex::new(
        r"\b(?:app|crate)(?:\s*(?:\.|::)\s*[a-z_][a-z0-9_]*)+\s*\(|\b([a-z_][a-z0-9_]*)\s*\(\s*app\b",
    )
    .expect("call pattern");
    for found in call.captures_iter(&body) {
        match found.get(1) {
            Some(step) => read_pass_calls(text, step.as_str(), calls),
            None => calls.push(
                found[0]
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != '(')
                    .collect(),
            ),
        }
    }
}

/// The background pass runs every poll and drain in its pinned order.
#[test]
fn the_background_pass_keeps_its_order() {
    let expected: Vec<String> = BACKGROUND_PASS_CALLS
        .iter()
        .map(|c| c.to_string())
        .collect();
    pretty_assertions::assert_eq!(background_pass_calls(), expected);
}

/// Run passes until startup's own background work has landed. Each lands in
/// a pass that asks for a redraw: the file watcher's install, Go to File's
/// index, and the terminal pane's first label lookup, which starts one label
/// interval (1.5 s) after startup. A single quiet pass is not enough to say
/// it has all landed: the label lookup comes well after the others.
fn let_startup_land(app: &mut App) {
    let started = app.last_label_refresh;
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "startup's background work to land",
        || {
            let quiet = !tick_background(app).changed;
            quiet
                && !app.fs_watch.installing()
                && app.file_finder_index.is_some()
                && app.last_label_refresh > started
                && app.label_pass.is_none()
        },
    );
}

/// An idle croft draws nothing: once startup's background work has landed, a
/// pass that finds nothing new asks for no redraw. A poll that reported a
/// change on every pass would redraw the whole screen on every tick, 125
/// times a second, and over SSH send it all each time.
#[test]
fn an_idle_background_pass_asks_for_no_redraw() {
    // A pass takes any crash notice waiting in the process-wide slot: the
    // tests that put one there on purpose must not lose it to this one, nor
    // this one see theirs.
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let_startup_land(&mut app);
    for pass in 1..=20 {
        std::thread::sleep(std::time::Duration::from_millis(8));
        assert!(
            !tick_background(&mut app).changed,
            "idle pass {pass} asked for a redraw"
        );
    }
}

/// A pass that restores who typed each line of an open file asks for a
/// redraw (#2925 review). A save's record is read a pass after its worker
/// says it is done; when the file shows in a split beside the one being
/// worked in, nothing else on that pass draws, and a restore that did not
/// say so left the split's marks off screen until something else drew.
#[test]
fn a_pass_that_restores_who_typed_each_line_asks_for_a_redraw() {
    use crate::provenance::Seat;
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    let other = tmp.path().join("other.txt");
    std::fs::write(&f, "one\n").unwrap();
    std::fs::write(&other, "two\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open(&f).unwrap();
    // note.txt in a split, and the group being worked in on another file.
    app.split_editor();
    app.editor.open_pinned(&other).unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    let_startup_land(&mut app);
    // A save's worker records the snapshot and who typed it, then says so.
    let mut seats = crate::provenance::Provenance::new();
    seats.record(0..1, Seat::Navigator);
    crate::history::record_with_seats_in(
        hist.path(),
        &f,
        &std::fs::read(&f).unwrap(),
        1_000,
        &seats,
    )
    .unwrap();
    app.history_done_tx.send(f.clone()).unwrap();
    let split_has_marks = |app: &App| {
        app.editor_layout.inactive_groups().any(|g| {
            g.editors
                .iter()
                .any(|ed| ed.path.as_deref() == Some(f.as_path()) && ed.provenance == seats)
        })
    };
    let restoring_pass = (1..=3).find_map(|_| {
        let changed = tick_background(&mut app).changed;
        split_has_marks(&app).then_some(changed)
    });
    assert_eq!(
        restoring_pass,
        Some(true),
        "the pass that restored the split's marks asks for a redraw"
    );
}

/// The allocations croft may make, at most, in an idle background pass and
/// in one frame (#2062): the counts of today's code, which can only go down.
/// A change that makes croft allocate less fails
/// `the_idle_loop_and_a_frame_keep_to_their_allocation_budgets` until its
/// number here is lowered to match; raising one is a review decision, made
/// here with the reason.
mod budget {
    /// An idle pass with no file open: nothing. Each step finds it has no
    /// work by comparing in place, so any allocation here is new work done
    /// for nothing on every pass.
    pub(super) const IDLE_PASS: u64 = 0;
    /// An idle pass with a 2,000-line file open: nothing, likewise.
    pub(super) const IDLE_PASS_WITH_FILE: u64 = 0;
    /// A redraw of the welcome page, with two release notes.
    pub(super) const FRAME_WELCOME: u64 = 6;
    /// A redraw with a 2,000-line file open.
    pub(super) const FRAME_WITH_FILE: u64 = 6;
}

/// Hold a measured count to its budget: over it fails, and so does a count
/// well under it, which asks for the lower budget, so a budget only goes
/// down. "Well under" leaves room for the odd allocation one run makes and
/// another does not (2%, at least 2).
fn within_budget(what: &str, made: u64, budget: u64) -> Option<String> {
    let slack = (budget / 50).max(2);
    if made > budget {
        Some(format!(
            "{what} made {made} allocations, over its budget of {budget}: find the new allocation, \
             or raise the budget in `budget` with the reason"
        ))
    } else if made + slack < budget {
        Some(format!(
            "{what} made {made} allocations, under its budget of {budget}: lower the budget in `budget` to {made}"
        ))
    } else {
        None
    }
}

/// The fewest allocations any of `runs` calls of `f` made: an idle pass now
/// and then collects a timer's or a background job's result, which is not
/// what the budget holds.
fn fewest_allocations(runs: usize, mut f: impl FnMut()) -> u64 {
    (0..runs)
        .map(|_| crate::alloc_count::allocations_in(&mut f).1)
        .min()
        .unwrap_or(0)
}

/// The most allocations any of `runs` calls of `f` made. Frames are held by
/// their worst: each one redraws the same screen, so a frame that allocates
/// where another did not (every other frame, or a cache refilled now and
/// then) is what the budget is there to catch.
fn most_allocations(runs: usize, mut f: impl FnMut()) -> u64 {
    (0..runs)
        .map(|_| crate::alloc_count::allocations_in(&mut f).1)
        .max()
        .unwrap_or(0)
}

/// An idle croft allocates on every pass of its loop, 125 a second, and on
/// every frame; nothing measured it, so any change could add to it unseen
/// (#2062). Each count is held to its budget in `budget`.
#[test]
fn the_idle_loop_and_a_frame_keep_to_their_allocation_budgets() {
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("budget.rs");
    let text: String = (0..2000)
        .map(|i| format!("fn f{i}(x: u32) -> u32 {{ x + {i} }} // line {i}\n"))
        .collect();
    std::fs::write(&file, text).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Disable the Rust language server so whether `rust-analyzer` is installed
    // (and when its async `documentSymbol` / `$/progress` replies arrive) does
    // not race the steady-state frame caches. Keep `LspManager` itself live so
    // `sync_lsp`'s idle path stays under the zero-allocation idle budget.
    let disabled = std::collections::BTreeSet::from([String::from("lsp-rust")]);
    app.lsp.manager = Some(
        crate::lsp::LspManager::new_with_disabled(tmp.path().to_path_buf(), &disabled, false)
            .unwrap(),
    );
    // The welcome page shows the release notes built into the binary, which
    // every change adds to; fixed ones keep its count to the page's own.
    app.welcome.set_test_notes(vec![
        crate::release_notes::ReleaseNote {
            kind: crate::release_notes::NoteKind::Feature,
            summary: "Allocation budgets hold **every frame** to a count",
        },
        crate::release_notes::ReleaseNote {
            kind: crate::release_notes::NoteKind::Fix,
            summary: "An idle pass makes `no` allocations",
        },
    ]);
    let_startup_land(&mut app);
    // The panel's pane runs the machine's own shell, whose name, prompt and
    // timing differ from machine to machine: a pane that runs a silent
    // program in its place keeps the count the same everywhere.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 600")],
        tmp.path(),
    )
    .unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 48)).unwrap();
    let mut over = Vec::new();

    let pass = fewest_allocations(30, || {
        tick_background(&mut app);
    });
    over.extend(within_budget("an idle pass", pass, budget::IDLE_PASS));
    // Frames are drawn the way the main loop draws them: the screen, then
    // the fit to the terminal's colours.
    term.draw(|f| app.render_for_terminal(f)).unwrap();
    let frame = most_allocations(5, || {
        term.draw(|f| app.render_for_terminal(f)).unwrap();
    });
    over.extend(within_budget(
        "a frame of the welcome page",
        frame,
        budget::FRAME_WELCOME,
    ));

    app.editor.open_pinned(&file).unwrap();
    // Wait for the background outline parse of the 2,000-line file to land
    // before sampling steady-state frames: otherwise fast machines measure
    // before the symbol breadcrumb appears while slower/CI runners measure
    // after it lands, shifting the count by 5 allocations.
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "opened file's background outline to land",
        || {
            tick_background(&mut app);
            app.outline.path() == Some(file.as_path())
                && !app.outline.symbols().is_empty()
                && app.outline_parse.is_none()
        },
    );
    app.status = String::from("Ready");
    for _ in 0..10 {
        tick_background(&mut app);
        term.draw(|f| app.render_for_terminal(f)).unwrap();
    }
    let pass = fewest_allocations(30, || {
        tick_background(&mut app);
    });
    over.extend(within_budget(
        "an idle pass with a file open",
        pass,
        budget::IDLE_PASS_WITH_FILE,
    ));
    let frame = most_allocations(5, || {
        term.draw(|f| app.render_for_terminal(f)).unwrap();
    });
    over.extend(within_budget(
        "a frame with a file open",
        frame,
        budget::FRAME_WITH_FILE,
    ));
    assert!(over.is_empty(), "{}", over.join("\n"));
}

/// OUTPUT follows its channel while it is on screen (#2861): a line written
/// there asks the next pass for a redraw, and that frame shows it. The view
/// used to refresh only when focus moved, so a log being written stood still
/// on screen until the next click elsewhere. A push to a channel the view is
/// not showing asks for nothing: other tests write to the process-wide bus
/// all the while, and the idle passes above stay quiet.
#[test]
fn a_line_written_to_the_shown_output_channel_redraws_with_it() {
    use crate::output::OutputLevel;
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let channel = "Live Follow 2861";
    crate::output::push(channel, OutputLevel::Info, "the first line");
    app.output.sync();
    assert!(app.output.select_by_name(channel));
    app.bottom_panel_tab = BottomPanelTab::Output;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    let screen = |term: &mut ratatui::Terminal<ratatui::backend::TestBackend>, app: &mut App| {
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer();
        let area = buf.area;
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };
    assert!(screen(&mut term, &mut app).contains("the first line"));
    let_startup_land(&mut app);

    crate::output::push(
        "Live Follow 2861 (elsewhere)",
        OutputLevel::Info,
        "not shown",
    );
    assert!(
        !tick_background(&mut app).changed,
        "a line in a channel OUTPUT is not showing asks for no redraw"
    );
    crate::output::push(channel, OutputLevel::Info, "the second line");
    assert!(
        tick_background(&mut app).changed,
        "a line written to the channel OUTPUT shows asks for a redraw"
    );
    assert!(
        screen(&mut term, &mut app).contains("the second line"),
        "the redrawn OUTPUT shows the line"
    );
}

#[test]
fn synchronous_diagnostic_hover_marks_background_pass_changed() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("punct.rs");
    std::fs::write(&file, "let x = ();\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.path = Some(file.clone());
    app.editor.lines = vec![String::from("let x = ();")];
    app.editor.last_inner = ratatui::layout::Rect::new(0, 0, 80, 25);
    app.editor.last_gutter_width = 2;
    app.focus_pane(Pane::Editor);
    let_startup_land(&mut app);

    // Attach a diagnostic over punctuation `()` (chars 8..10) so hover_at
    // opens the popup synchronously without sending an LSP request.
    app.editor.apply_diagnostics(
        file,
        vec![Diagnostic {
            start_line: 0,
            start_char: 8,
            end_line: 0,
            end_char: 10,
            severity: DiagnosticSeverity::Error,
            message: String::from("unexpected unit"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
    // text_x = last_gutter_width(2) + 1 = 3, so screen col 11 is char 8 (`(`).
    let past = std::time::Instant::now() - HOVER_DELAY * 2;
    app.hover.dwell.on_move(past, 11, 0);

    let pass = tick_background(&mut app);
    assert!(
        pass.changed,
        "synchronous diagnostic hover must request a redraw even without software blink"
    );
    let popup = app.hover.popup.as_ref().expect("hover popup opened");
    assert!(
        popup.lines.iter().any(|l| l.contains("unexpected unit")),
        "unexpected hover lines: {:?}",
        popup.lines
    );
}

#[test]
fn live_clock_phase_advances_only_for_active_codeql_or_recording() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(app.live_clock_phase(), 0, "idle app has zero clock phase");

    let (_tx, rx) = std::sync::mpsc::channel();
    let t0 = std::time::Instant::now() - std::time::Duration::from_secs(2);
    app.codeql_jobs.run = Some((rx, t0));
    let p1 = app.live_clock_phase();
    assert_ne!(p1, 0);

    let (_tx2, rx2) = std::sync::mpsc::channel();
    let t1 = std::time::Instant::now() - std::time::Duration::from_secs(5);
    app.codeql_jobs.run = Some((rx2, t1));
    let p2 = app.live_clock_phase();
    assert_ne!(p2, p1, "elapsed CodeQL seconds must advance clock phase");

    app.codeql_jobs.run = None;
    assert_eq!(app.live_clock_phase(), 0);

    // Auto-approval countdown ticks every second and returns to 0 when cleared.
    app.auto_approve = Some((
        String::from("claude"),
        std::time::Instant::now() + std::time::Duration::from_secs(120),
    ));
    let a1 = app.live_clock_phase();
    assert_ne!(a1, 0);
    app.auto_approve = Some((
        String::from("claude"),
        std::time::Instant::now() + std::time::Duration::from_secs(60),
    ));
    let a2 = app.live_clock_phase();
    assert_ne!(a2, a1, "auto-approval countdown must advance clock phase");
    app.auto_approve = None;
    assert_eq!(app.live_clock_phase(), 0);

    // Unanswered approval check flips once when crossing CHECK_PATIENCE.
    let now = std::time::Instant::now();
    app.approval_check = Some(crate::agent_approval::ProposalCheck {
        arrived: now,
        started: now,
        path: tmp.path().join("a.rs"),
        opened: true,
        by_server: Default::default(),
    });
    let w1 = app.live_clock_phase();
    assert_ne!(w1, 0);
    app.approval_check.as_mut().unwrap().started =
        now - crate::agent_approval::CHECK_PATIENCE - std::time::Duration::from_secs(1);
    assert_eq!(
        app.live_clock_phase(),
        0,
        "crossing CHECK_PATIENCE must flip phase once and then stay idle"
    );
    app.approval_check = None;

    // Active remote connect dialog ticks while non-terminal, stops when failed.
    let mut dlg = crate::widgets::connect_dialog::ConnectDialog::new(String::from("box"));
    dlg.phase = crate::widgets::connect_dialog::DialogPhase::Installing;
    app.connect_dialog = Some(dlg);
    assert_ne!(app.live_clock_phase(), 0);
    app.connect_dialog.as_mut().unwrap().phase =
        crate::widgets::connect_dialog::DialogPhase::Failed;
    assert_eq!(app.live_clock_phase(), 0);
    app.connect_dialog = None;

    // Visible terminal pane with OSC 9;4 indeterminate progress (state 3)
    // ticks; hiding the terminal stops wakeups.
    app.terminals[0].set_progress_for_test(Some((3, 0)));
    app.show_terminal = true;
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    assert_ne!(app.live_clock_phase(), 0);
    app.show_terminal = false;
    assert_eq!(app.live_clock_phase(), 0);
    app.terminals[0].set_progress_for_test(None);

    // Active SSH workspace offer flips once when crossing SSH_OFFER_TTL.
    app.ssh_offer = Some(SshOffer {
        pane: app.terminals[0].uid(),
        host: String::from("devbox"),
        since: now,
        cwd_at_offer: None,
    });
    assert_ne!(app.live_clock_phase(), 0);
    app.ssh_offer.as_mut().unwrap().since = now - SSH_OFFER_TTL - std::time::Duration::from_secs(1);
    assert_eq!(
        app.live_clock_phase(),
        0,
        "crossing SSH_OFFER_TTL must flip phase once so render expires the offer"
    );
    app.ssh_offer = None;

    // Visible performance HUD advances phase on each 1-second sample and
    // returns to 0 when hidden.
    app.perf.toggle();
    let h1 = app.live_clock_phase();
    assert_ne!(h1, 0);
    app.perf.record_window(1, 0, 25, 100, 40_000);
    let h2 = app.live_clock_phase();
    assert_ne!(h2, h1, "perf HUD sample must advance live_clock_phase");
    app.perf.toggle();
    assert_eq!(app.live_clock_phase(), 0);
}

#[test]
fn failed_sarif_download_marks_background_pass_changed() {
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let_startup_land(&mut app);

    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(SarifDownload {
        uri: String::from("https://example.invalid/src/lib.rs"),
        line: 1,
        col: 1,
        body: Err(String::from("connection refused")),
    })
    .unwrap();
    app.sarif_download = Some(rx);

    let pass = tick_background(&mut app);
    assert!(
        pass.changed,
        "failed SARIF download must request a redraw so the status error paints"
    );
    assert!(
        app.status.contains("Could not download"),
        "unexpected status: {}",
        app.status
    );
}

/// `next_idle_wait` must not collapse to `Duration::ZERO` when a watched test
/// rerun is blocked behind an in-flight test run or when an automatic save
/// fails and backs off.
#[test]
fn next_idle_wait_does_not_spin_on_blocked_watch_or_failed_auto_save() {
    let _slot = crash_slot_lock();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let_startup_land(&mut app);

    // 1. Blocked test-watch rerun: expired watch deadline while runner is busy
    //    must keep the 64 ms busy interval instead of spinning at 0 ms.
    app.testing
        .watch
        .toggle(crate::testing::watch::WatchScope::All);
    app.testing.watch.set_due_at(Some(
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    ));
    app.testing
        .on_busy_started(crate::testing::model::Activity::Running);
    assert!(app.testing.is_busy());
    assert_eq!(
        app.next_idle_wait(0),
        std::time::Duration::from_millis(64),
        "blocked test-watch rerun must not override the 64 ms busy poll wait"
    );
    // Once the runner finishes, the preserved expired deadline wakes immediately.
    app.testing.on_finished(Some(true));
    assert!(!app.testing.is_busy());
    assert_eq!(
        app.next_idle_wait(0),
        std::time::Duration::ZERO,
        "expired watch rerun must fire immediately once the runner is free"
    );
    // 1b. Unavailable test runner: with no recognized runner in the workspace,
    //     tick_test_watch retains the queued rerun and backs off next_idle_wait
    //     so the main loop does not spin at 0 ms re-probing runner manifests.
    assert!(!app.tick_test_watch());
    assert!(
        app.testing.watch.due_at().is_some(),
        "unavailable runner must retain the queued watch rerun"
    );
    let retry = app
        .test_watch_runner_retry_at
        .expect("unavailable runner must schedule a retry backoff");
    assert!(
        retry.saturating_duration_since(std::time::Instant::now())
            >= std::time::Duration::from_millis(100),
        "unavailable runner retry must be backed off into the future"
    );
    let watch_wait = app.next_idle_wait(0);
    assert!(
        watch_wait >= std::time::Duration::from_millis(64),
        "unavailable runner must not spin idle wait at 0 ms (got {watch_wait:?})"
    );
    app.testing.watch.clear();
    assert!(!app.tick_test_watch());
    assert!(app.test_watch_runner_retry_at.is_none());

    // 2. Failed auto-save backoff: point the buffer's path under a regular file
    //    so `create_dir_all` returns `Err(ENOTDIR)` without latching conflict
    //    or write-protection.
    let blocker = tmp.path().join("not_a_dir");
    std::fs::write(&blocker, "blocker\n").unwrap();
    app.editor.open(&file).unwrap();
    app.editor.path = Some(blocker.join("child.txt"));
    app.editor.set_disk_stamp(None);
    app.editor.insert_char('!');
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(10));
    app.auto_save = true;
    app.auto_save_on_focus_change = false;
    assert!(!app.tick_auto_save());
    assert!(app.editor.dirty, "failed save must leave buffer dirty");
    assert!(
        app.auto_save_retry_at.is_some(),
        "failed automatic save must schedule retry backoff"
    );
    let deadline = app
        .next_auto_save_deadline()
        .expect("backed-off auto-save still reports a future retry deadline");
    assert!(
        deadline.saturating_duration_since(std::time::Instant::now())
            >= std::time::Duration::from_millis(100),
        "failed auto-save deadline must be backed off into the future"
    );
    let wait = app.next_idle_wait(0);
    assert!(
        wait >= std::time::Duration::from_millis(64),
        "failed auto-save must not spin idle wait at 0 ms (got {wait:?})"
    );
}

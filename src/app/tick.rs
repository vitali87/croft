//! The main loop's background pass (#2062): what croft's background work has
//! finished since the last tick (file changes, language-server replies, jobs,
//! workers, timers), collected in a fixed order before anything is drawn.
//! The main loop calls it once per tick and decides from its answer whether
//! to draw; a test calls it to run one real pass. The pass runs in named
//! steps, one per group of the startup trace, each saying whether it changed
//! anything on screen.

use super::*;

/// What one background pass found, for the main loop's redraw decision.
pub(super) struct BackgroundTick {
    /// Something the pass collected changed what is on screen.
    pub(super) changed: bool,
    /// A terminal pane has shell output not drawn yet. Read where the shell
    /// check has always sat in the pass, so a noisy shell redraws on the same
    /// ticks as before.
    pub(super) pty_pending: bool,
    /// Whether the caret is in the shown half of its blink, read at the same
    /// point of the pass; the loop compares it with the value it last drew.
    pub(super) blink_visible: bool,
    /// The spinners' phase, read at the same point; the loop compares it with
    /// the value it last drew.
    pub(super) spinner_phase: u128,
}

/// Zero-allocation FNV-1a fingerprint of the status line so `tick_background`
/// catches any background step that updates `app.status` without setting its
/// own dirty return flag.
fn status_fingerprint(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^ (s.len() as u64)
}

/// Run one background pass: every poll and drain, in the order the main loop
/// has always run them. Each call's own effects (the status line, a panel's
/// state) happen here; the answer says only whether the screen needs drawing.
#[inline(never)]
pub(super) fn tick_background(app: &mut App) -> BackgroundTick {
    let status_before = status_fingerprint(&app.status);
    let (mut changed, symbol_views_settled) = tick_file_changes(app);
    // Peek without clearing so we can coalesce PTY-only redraws without
    // losing bytes that the reader thread has already advanced into the
    // terminal grid.
    let pty_pending = app.peek_terminals_dirty();
    let blink_visible = app.cursor_visible_phase();
    // Any active spinner or elapsed-second clock advancing must wake a redraw;
    // all stay 0 when idle.
    let spinner_phase = app.update_spinner_phase()
        + app.mcp_spinner_phase()
        + app.problems_fix_spinner_phase()
        + app.live_clock_phase();
    changed |= tick_background_results(app);
    changed |= tick_agents_and_collaborators(app);
    changed |= tick_panes_and_saves(app, symbol_views_settled);
    changed |= tick_highlights_and_pictures(app);
    changed |= tick_watchers_and_dialogs(app);
    sync_language_servers(app);
    changed |= tick_lint_gutters_and_blame(app);
    changed |= tick_outline_and_explorer(app);
    changed |= tick_language_server_replies(app);
    changed |= tick_debugger_and_tests(app);
    changed |= tick_ai_tools(app);
    changed |= tick_timers_and_installs(app);
    changed |= status_fingerprint(&app.status) != status_before;
    BackgroundTick {
        changed,
        pty_pending,
        blink_visible,
        spinner_phase,
    }
}

/// Same-file tabs agree, the crash notice is read, and the file watcher's
/// events come in: what croft shows of the disk. Also says whether the tabs
/// were already settled, which the terminal-pane step reads.
fn tick_file_changes(app: &mut App) -> (bool, bool) {
    // Same-file tabs agree before the watcher is read: a save from one
    // symbol tab leaves its siblings holding the saved text, so the
    // change event reads as their own write, not a conflict (#369).
    let symbol_views_settled = app.sync_symbol_views();
    // A background task's crash notice comes before the polls that
    // settle the task, so a task that says what its crash cost, or how
    // to start it again, has the status line after it (#2609).
    let panic_changed = app.poll_background_panic();
    // Pull in any filesystem-watcher events first so the tree reflects
    // disk reality on the very next frame.
    let fs_changed = app.drain_fs_events();
    crate::startup_trace::mark("file changes read");
    (panic_changed || fs_changed, symbol_views_settled)
}

/// The results background work has finished: the extension index,
/// CodeQL's jobs, search hits, the log index, remote config, pulls and relay
/// copies, Go to File's line checks, view and hook requests, and the
/// pull-request and code-scanning polls.
#[inline(never)]
fn tick_background_results(app: &mut App) -> bool {
    let ext_index_changed =
        app.drain_ext_index_refresh() | app.drain_extension_adds() | app.drain_table_asks();
    let codeql_changed = app.drain_codeql_run()
        | app.drain_codeql_ast()
        | app.drain_codeql_model()
        | app.drain_codeql_doc()
        | app.drain_codeql_upgrade()
        | app.drain_codeql_version()
        | app.drain_codeql_log_summary()
        | app.drain_codeql_log_viewer()
        | app.drain_codeql_perf_compare()
        | app.drain_codeql_query_help()
        | app.drain_codeql_pack_job()
        | app.drain_codeql_db_job()
        | app.drain_codeql_cli_download()
        | app.drain_codeql_cli_check()
        | app.drain_codeql_code_search()
        | app.drain_codeql_variant_submit()
        | app.poll_codeql_variant_runs()
        | app.drain_codeql_variant_results()
        | app.drain_codeql_variant_export()
        | app.drain_codeql_queries();
    let search_changed = app.drain_search_results() | app.poll_search_refresh();
    let log_index_changed = app.poll_log_index();
    let remote_changed = app.refresh_remote_if_config_changed();
    let pulls_changed = app.drain_remote_pulls() | app.drain_relay_copies();
    let finder_changed = app.sync_file_finder_open_lines()
        | app.poll_file_finder_paths()
        | app
            .file_finder
            .as_mut()
            .is_some_and(|f| f.poll_line_check());
    let view_changed = app.drain_view_requests();
    let hook_changed = app.drain_hook_requests()
        | app.poll_pr_gh()
        | app.poll_pr_checkout()
        | app.poll_code_scanning();
    crate::startup_trace::mark("background results collected");
    ext_index_changed
        || codeql_changed
        || search_changed
        || log_index_changed
        || remote_changed
        || pulls_changed
        || finder_changed
        || view_changed
        || hook_changed
}

/// Agent approvals and their ledger, notebook kernels, forwarded ports,
/// and the people in a shared session.
#[inline(never)]
fn tick_agents_and_collaborators(app: &mut App) -> bool {
    app.sync_approval_check();
    app.persist_agent_ledger(false);
    let kernel_changed = app.poll_notebook_kernels();
    let python_changed = app.poll_python_interpreters();
    let ports_changed = app.drain_ports_and_poll();
    let preview_changed = app.poll_web_preview();
    let session_presence_changed = app.poll_session_presence();
    let session_typing_changed = app.poll_session_typing();
    let collab_changed = app.poll_collab();
    crate::startup_trace::mark("agents, ports and collaborators polled");
    kernel_changed
        || python_changed
        || ports_changed
        || preview_changed
        || session_presence_changed
        || session_typing_changed
        || collab_changed
}

/// Same-file tabs again, terminal bells, finished blocks and their
/// outputs, pane labels, agent and fleet events, the terminal session, auto
/// save and hot exit.
#[inline(never)]
fn tick_panes_and_saves(app: &mut App, symbol_views_settled: bool) -> bool {
    let symbol_views_changed =
        app.sync_symbol_views() | symbol_views_settled | app.sync_active_diff_buffer();
    let bells_changed = app.drain_terminal_bells();
    // A block whose command has finished gets its output box (#354).
    let captures_changed = app.settle_block_captures();
    // Every tick, not only when a capture settles: this is what notices
    // the editor has moved to another document (#354 review).
    app.publish_block_outputs();
    let labels_changed =
        app.refresh_terminal_labels() | app.drain_agent_events() | app.drain_fleet_results();
    app.flush_terminal_session();
    app.poll_recent_saver();
    let auto_save_changed = app.tick_auto_save();
    let hot_exit_changed = app.tick_hot_exit(std::time::Instant::now());
    // OUTPUT follows its channel while on screen (#2861).
    let output_changed = app.sync_output_panel();
    crate::startup_trace::mark("terminal panes and saves ticked");
    symbol_views_changed
        || bells_changed
        || captures_changed
        || labels_changed
        || auto_save_changed
        || hot_exit_changed
        || output_changed
}

/// Highlighting, pictures baked off the UI thread, and the bookmarks of
/// closed tabs.
#[inline(never)]
fn tick_highlights_and_pictures(app: &mut App) -> bool {
    let highlights_changed = app.poll_highlights();
    // Pictures baked off the UI thread (#1973) go up as they land.
    let images_changed = app.poll_chrome_bake()
        | app.poll_welcome_bake()
        | app.poll_saved_session()
        | app.poll_pdf_previews();
    // A closed tab's bookmarks are kept, and come back with its file.
    let bookmarks_changed = app.settle_bookmarks();
    app.flush_due_marks_save();
    crate::startup_trace::mark("highlights and pictures polled");
    highlights_changed || images_changed || bookmarks_changed
}

/// Live Run, Markdown previews and the minimap, code lenses, the config
/// watcher, inline suggestions, review jobs, the connect and install dialogs,
/// update checks, HTTP replies and redaction reveals.
#[inline(never)]
fn tick_watchers_and_dialogs(app: &mut App) -> bool {
    let live_run_changed = app.tick_live_run()
        | app.sync_markdown_side_previews()
        | app.sync_markdown_scroll()
        | app.tick_minimap();
    app.tick_code_lens();
    let code_lens_changed = app.tick_config_watch()
        | app.drain_lsp_code_lens()
        | app.drain_search_editor()
        | app.tick_inline_complete()
        | app.drain_review_ops();
    let connect_changed = app.poll_connect_dialog() | app.drain_scrub_views();
    let install_changed = app.poll_install_session();
    let update_changed = app.poll_update_watch();
    let http_changed = app.drain_http_responses();
    let reveal_changed = app.tick_redaction_reveal();
    crate::startup_trace::mark("watchers and dialogs polled");
    live_run_changed
        || code_lens_changed
        || connect_changed
        || install_changed
        || update_changed
        || http_changed
        || reveal_changed
}

/// The language servers are told what changed, and due completion
/// requests are sent.
fn sync_language_servers(app: &mut App) {
    app.sync_lsp();
    app.send_due_completion_ask();
    app.send_due_completion_reask();
    crate::startup_trace::mark("language servers synced");
}

/// Markdown lint, SARIF results and their marks, git gutters, blame and
/// provenance.
#[inline(never)]
fn tick_lint_gutters_and_blame(app: &mut App) -> bool {
    let markdown_lint_changed = app.sync_markdown_lint();
    let sarif_diagnostics_changed = app.sync_sarif_diagnostics();
    app.sync_sarif_selection_to_cursor();
    app.sync_sarif_step_marks();
    app.refresh_sarif_preview();
    let sarif_download_changed = app.poll_sarif_download();
    let gutters_changed = app.sync_git_gutters();
    app.sync_blame();
    let provenance_changed = app.sync_provenance();
    let blame_changed = app.drain_blame()
        | app.drain_git_net()
        | app.drain_git_view()
        | app.drain_git_file_lookup();
    crate::startup_trace::mark("lint, gutters and blame synced");
    markdown_lint_changed
        || sarif_diagnostics_changed
        || sarif_download_changed
        || gutters_changed
        || provenance_changed
        || blame_changed
}

/// The OUTLINE, workspace symbols, and the Explorer's other views.
#[inline(never)]
fn tick_outline_and_explorer(app: &mut App) -> bool {
    // Request/refresh the OUTLINE for the active file (after sync_lsp so the
    // edit-seq it reads is current) and advance follow-cursor.
    let outline_sync_changed = app.sync_outline();
    let outline_changed = app.drain_lsp_document_symbols();
    app.workspace_symbols_dispatch_due();
    let ws_symbols_changed = app.drain_lsp_workspace_symbols();
    // Refresh the Explorer's other stacked sub-views (Open Editors list,
    // Timeline git history, Dependencies) and drain their workers.
    let explorer_panels_changed = app.sync_explorer_panels();
    crate::startup_trace::mark("outline and Explorer views synced");
    outline_sync_changed || outline_changed || ws_symbols_changed || explorer_panels_changed
}

/// The language servers' replies, each to its own feature.
#[inline(never)]
fn tick_language_server_replies(app: &mut App) -> bool {
    app.refresh_semantic_tokens_if_requested();
    app.refresh_inlay_hints_if_requested();
    app.refresh_workspace_diagnostics_if_requested();
    let lsp_changed = app.drain_lsp_completion();
    app.refresh_signature_help_if_moved();
    let sig_help_changed = app.drain_lsp_signature_help();
    let hover_changed = app.poll_hover()
        | app.drain_lsp_hover()
        | app.drain_lsp_rust_analyzer()
        | app.drain_blame_hover();
    let tab_hover_changed = app.poll_tab_hover();
    let ui_tooltip_changed = app.poll_ui_tooltip();
    let definition_changed = app.drain_lsp_definition();
    let declaration_changed = app.drain_lsp_declaration();
    let type_definition_changed = app.drain_lsp_type_definition();
    let implementation_changed = app.drain_lsp_implementation();
    let references_changed = app.drain_lsp_references();
    let call_hierarchy_changed = app.drain_lsp_call_hierarchy();
    let sidebar_hide_changed = app.tick_sidebar_auto_hide();
    let occ_tick_changed = app.tick_occurrences();
    let linked_tick_changed = app.tick_linked_editing();
    let linked_changed = app.drain_lsp_linked_editing();
    app.tick_on_type_formatting();
    let on_type_changed = app.drain_lsp_on_type_format();
    let prepare_rename_changed = app.drain_lsp_prepare_rename();
    let occurrences_changed = app.drain_lsp_document_highlights();
    let rename_changed = app.drain_lsp_rename() | app.tick_file_moves();
    let format_changed = app.drain_lsp_format() | app.drain_prettier_format();
    let code_action_changed = app.drain_lsp_code_actions();
    let semantic_changed = app.drain_lsp_semantic_tokens();
    let inlay_changed = app.drain_lsp_inlay_hints();
    app.drain_lsp_document_links();
    let folds_changed = app.drain_lsp_folding_ranges();
    let selection_ranges_changed = app.drain_lsp_selection_ranges();
    let colors_changed = app.drain_lsp_document_colors();
    let color_pres_changed = app.drain_lsp_color_presentations();
    let diagnostics_changed = app.drain_lsp_diagnostics();
    let progress_changed = app.drain_lsp_progress();
    crate::startup_trace::mark("language server replies read");
    lsp_changed
        || sig_help_changed
        || hover_changed
        || tab_hover_changed
        || ui_tooltip_changed
        || definition_changed
        || declaration_changed
        || type_definition_changed
        || implementation_changed
        || references_changed
        || call_hierarchy_changed
        || sidebar_hide_changed
        || occ_tick_changed
        || linked_tick_changed
        || linked_changed
        || on_type_changed
        || prepare_rename_changed
        || occurrences_changed
        || rename_changed
        || format_changed
        || code_action_changed
        || semantic_changed
        || inlay_changed
        || folds_changed
        || selection_ranges_changed
        || colors_changed
        || color_pres_changed
        || diagnostics_changed
        || progress_changed
}

/// The debugger, the test runner and its coverage and watch, and the
/// notice of a red test run.
#[inline(never)]
fn tick_debugger_and_tests(app: &mut App) -> bool {
    let dap_changed = app.poll_dap() | app.poll_debug_build() | app.poll_debug_setups();
    let tests_changed = app.test_worker.drain(&mut app.testing)
        | app.drain_pending_test_debug()
        | app.drain_pending_program_launch()
        | app.say_why_test_runs_ended();
    // One notification per red run (#358), from the latch the panel
    // sets when a run ends, never per test case.
    let coverage_changed = app.sync_coverage();
    let watch_changed = app.tick_test_watch();
    if app.testing.take_failed_run() {
        let (passed, failed, _) = app.testing.counts();
        app.notifier.emit(
            crate::notifications::Event::TestsFailed {
                failed,
                passed,
                reported: app.testing.run_reported_failed(),
            },
            app.roots.primary(),
            &remote_host_label(),
        );
    }
    crate::startup_trace::mark("debugger and tests polled");
    dap_changed || tests_changed || coverage_changed || watch_changed
}

/// MCP servers and the pair navigator.
#[inline(never)]
fn tick_ai_tools(app: &mut App) -> bool {
    let mcp_changed = app.poll_mcp();
    let pair_changed = app.maybe_seat_navigator()
        | app.recheck_inline_model()
        | app.poll_pair()
        | app.tick_proactive_navigator()
        | app.poll_navigator_models();
    crate::startup_trace::mark("AI tools polled");
    mcp_changed || pair_changed
}

/// Voice input, hints and Screencast Mode that expire, the zoxide
/// install, the jump popup's folder listing and typed-path check, and
/// language-server installs.
#[inline(never)]
fn tick_timers_and_installs(app: &mut App) -> bool {
    let voice_changed = app.drain_voice();
    let zen_hint_changed = app.expire_zen_hint(std::time::Instant::now());
    let cmd_k_changed = app.expire_cmd_k(std::time::Instant::now());
    let screencast_changed = app.screencast.expire(std::time::Instant::now());
    let zoxide_changed = app.poll_zoxide_install()
        | app.poll_zoxide_paths()
        | app.poll_zoxide_path_check()
        | app.poll_workspace_load();
    // Surface managed language-server install progress in the status bar so
    // the background work (which can take a few seconds) is visible.
    let install_status_changed = match crate::lsp::install::take_status() {
        Some(msg) => {
            app.status = msg;
            true
        }
        None => false,
    };
    // When a managed install finishes, re-probe any missing servers on the
    // live roots of that language and of every other language its server
    // serves (#1119) — including when a sibling server (such as ruff
    // alongside ty) is already running — and forget sync state for open docs
    // of that language so tabs that opened while zero servers were running
    // get `didOpen` too.
    let just_installed = crate::lsp::install::take_just_installed();
    let installed_changed = !just_installed.is_empty();
    if installed_changed {
        if let Some(lsp) = app.lsp.manager.as_ref() {
            for &lang in &just_installed {
                lsp.probe_installed_servers(lang);
            }
        }
        let covered_open: std::collections::HashSet<PathBuf> = app
            .editor_layout
            .all_groups(&app.editor)
            .flat_map(|g| g.iter_tabs())
            .filter_map(|tab| {
                let path = tab.path.as_ref()?;
                let lang = tab_lsp_language(tab)?;
                just_installed_covers_lang(&just_installed, lang).then(|| path.clone())
            })
            .collect();
        app.lsp.last_seen.retain(|path, _| {
            !covered_open.contains(path) && !just_installed_covers_path(&just_installed, path)
        });
    }
    voice_changed
        || zen_hint_changed
        || cmd_k_changed
        || screencast_changed
        || zoxide_changed
        || install_status_changed
        || installed_changed
}

impl App {
    /// Timer/animation phase for live UI elements that otherwise depended on
    /// software cursor-blink redraws:
    /// - active CodeQL query runs (`M:SS` elapsed clock)
    /// - active terminal asciicast recordings (`M:SS` elapsed clock)
    /// - agent auto-approval countdowns (`M:SS` remaining)
    /// - elapsed time for an in-flight HTTP request (one second)
    /// - visible performance HUD 1-second samples
    /// - unanswered manual approval checks crossing `CHECK_PATIENCE` (one-shot)
    /// - active SSH workspace offers crossing `SSH_OFFER_TTL` (one-shot)
    /// - collaborator caret name fadeouts (`CARET_LABEL_FADE`, one-shot)
    /// - active remote connect/install dialogs (90 ms spinner + elapsed clock)
    /// - visible terminal panes with indeterminate OSC `9;4` progress (80 ms)
    ///
    /// Returns `0` while none are active, adding zero wakeups when idle.
    pub(super) fn live_clock_phase(&self) -> u128 {
        let now = std::time::Instant::now();
        let codeql = self.codeql_jobs.run.as_ref().map_or(0u128, |(_, since)| {
            u128::from(since.elapsed().as_secs()) + 1
        });
        let http = self
            .http_run
            .as_ref()
            .map_or(0u128, |run| u128::from(run.started.elapsed().as_secs()) + 1);
        let cast = self
            .recording
            .as_ref()
            .map_or(0u128, |r| u128::from(r.started.elapsed().as_secs()) + 1);
        let auto_approve = self.auto_approve.as_ref().map_or(0u128, |(_, until)| {
            u128::from(until.saturating_duration_since(now).as_secs()) + 1
        });
        let perf_seq = u128::from(self.perf.visible_sample_seq());
        let approval_waiting = u128::from(self.approval_check.as_ref().is_some_and(|c| {
            !c.heard() && now.duration_since(c.started) < crate::agent_approval::CHECK_PATIENCE
        }));
        let ssh_offer_live = u128::from(
            self.ssh_offer
                .as_ref()
                .is_some_and(|o| now.duration_since(o.since) <= SSH_OFFER_TTL),
        );
        let collab_labels = self
            .collab
            .carets
            .values()
            .filter(|c| !c.name.is_empty() && now.duration_since(c.last_moved) < CARET_LABEL_FADE)
            .count() as u128;
        let connect_active = self
            .connect_dialog
            .as_ref()
            .is_some_and(|d| !d.phase.is_terminal());
        let indeterminate_progress = self.show_terminal
            && self.bottom_panel_tab == BottomPanelTab::Terminal
            && if self.terminal_pane_maximized {
                self.terminals
                    .get(self.active_terminal)
                    .is_some_and(|t| t.has_indeterminate_progress())
            } else {
                self.terminals
                    .iter()
                    .any(|t| !t.collapsed && t.has_indeterminate_progress())
            };
        let (connect_tick, progress_tick) = if connect_active || indeterminate_progress {
            let wall_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let ct = if connect_active {
                ((wall_ms / 90) % 0xffff) + 1
            } else {
                0
            };
            let pt = if indeterminate_progress {
                ((wall_ms / 80) % 0xffff) + 1
            } else {
                0
            };
            (ct, pt)
        } else {
            (0, 0)
        };
        ((codeql & 0xf_ffff) << 108)
            | ((cast & 0xf_ffff) << 88)
            | ((auto_approve & 0xffff) << 72)
            | ((perf_seq & 0xfff) << 60)
            | (approval_waiting << 59)
            | (ssh_offer_live << 58)
            | ((collab_labels & 0x3f) << 52)
            | ((progress_tick & 0xffff) << 36)
            | ((connect_tick & 0xffff) << 20)
            | (http & 0xf_ffff)
    }
}

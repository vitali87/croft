//! The worker loop: the manager's thread that takes each command and routes it to the
//! servers.

use super::*;

// Every flag and channel here is an independent worker input, the same shape
// `LspClient::spawn` carries: bundling them behind one struct would add a
// layer of indirection without making any call site clearer. `ResultSenders`
// already bundles the part that grows per REQUEST KIND; these do not grow
// that way.
#[allow(clippy::too_many_arguments)]
pub(super) async fn worker_loop(
    workspace_root: PathBuf,
    registry: ServerRegistry,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<Cmd>,
    worker: tokio_mpsc::WeakUnboundedSender<Cmd>,
    tx: ResultSenders,
    capability_support: CapabilitySupport,
    semantic_refresh: Arc<AtomicBool>,
    inlay_refresh: Arc<AtomicBool>,
    diagnostic_refresh: Arc<AtomicBool>,
    servers_restarted: Arc<AtomicBool>,
) {
    let mut state = WorkerState {
        eslint: eslint::Projects::new(worker),
        settings: Default::default(),
        workspace_root,
        extra_roots: Vec::new(),
        registry,
        clients: HashMap::new(),
        docs: HashMap::new(),
        picked_languages: HashMap::new(),
        sent_languages: HashMap::new(),
        capability_support,
        semantic_refresh,
        inlay_refresh,
        diagnostic_refresh,
        diagnostics_tx: tx.diagnostics.clone(),
        workspace_report_tx: tx.workspace_report.clone(),
        progress_tx: tx.progress.clone(),
        restarts: ServerRestarts::reporting_to(servers_restarted),
        in_flight_decorations: HashMap::new(),
    };
    while let Some(cmd) = cmd_rx.recv().await {
        // Before any command touches a server: one the kernel killed, or
        // that crashed, comes back here rather than staying down (#694).
        if !matches!(cmd, Cmd::Shutdown { .. }) {
            state.restart_dead_servers().await;
        }
        match cmd {
            Cmd::Shutdown { done } => {
                for (_, handle) in state.in_flight_decorations.drain() {
                    handle.abort();
                }
                state.shutdown_all().await;
                let _ = done.send(());
                return;
            }
            Cmd::OpenDoc {
                path,
                text,
                language,
                edit_seq,
                epoch,
                cache_generation,
            } => {
                state
                    .open_doc_with_seq(
                        path,
                        text,
                        language,
                        edit_seq,
                        epoch,
                        cache_generation.map(|generation| (generation, &tx.semantic_tokens)),
                    )
                    .await
            }
            Cmd::RestartLanguage { language } => {
                state.restart_servers_for_language(language).await;
            }
            Cmd::RestartServersFor { path } => state.restart_servers_for(&path).await,
            Cmd::AllowEslint { project, lang } => {
                state.enable_eslint(project, lang).await;
            }
            Cmd::Configure(settings) => {
                if settings != state.settings {
                    // ty 0.0.82 asks for its diagnostic mode once, at startup.
                    // Restart only keys served by ty when that mode changes.
                    // The existing restart path reopens unsaved documents.
                    let restart_ty = crate::lsp::settings::ty_diagnostic_mode(&settings)
                        != crate::lsp::settings::ty_diagnostic_mode(&state.settings);
                    state.settings = settings;
                    state.reconcile_eslint().await;
                    let mut restart = Vec::new();
                    for (key, clients) in &state.clients {
                        if restart_ty && clients.iter().any(|c| c.name == "ty") {
                            restart.push(key.clone());
                            continue;
                        }
                        for client in clients {
                            let next = state.settings.get(client.name.as_str());
                            if let Err(e) = client.client.lock().await.configure(next) {
                                log_file::log(&format!(
                                    "lsp[{}] configuration failed: {e}",
                                    client.name
                                ));
                            }
                        }
                    }
                    for key in restart {
                        state.restart_key(key).await;
                    }
                    // Pull-only diagnostics also depend on schema associations.
                    state.diagnostic_refresh.store(true, Ordering::Relaxed);
                }
            }
            Cmd::ReplaceRegistry { registry } => state.replace_registry(registry).await,
            Cmd::ProbeInstalledServers { lang } => state.probe_installed_servers(lang).await,
            Cmd::PrewarmWorkspace => state.prewarm_workspace().await,
            Cmd::SetExtraRoots { roots } => {
                // Known before it is prewarmed: which servers a folder gets
                // depends on where its workspace root is (#2276).
                let before = std::mem::replace(&mut state.extra_roots, roots.clone());
                for root in &roots {
                    if !before.contains(root) {
                        state.prewarm_root(root.clone()).await;
                    }
                }
                // Retire clients whose project root lives under a REMOVED
                // workspace root and serves no open document (#148 review):
                // without this, repeated add/remove cycles accumulate live
                // server processes and workspace-symbol fan-outs keep
                // querying folders the user closed. A client still serving
                // an open doc survives — the file became out-of-workspace,
                // not closed.
                let removed: Vec<PathBuf> = before
                    .into_iter()
                    .filter(|old_root| !roots.contains(old_root))
                    .collect();
                if !removed.is_empty() {
                    let doomed: Vec<ClientKey> = state
                        .clients
                        .keys()
                        .filter(|(_, project_root)| {
                            removed.iter().any(|r| project_root.starts_with(r))
                                && !state.docs.values().any(|d| &d.project_root == project_root)
                        })
                        .cloned()
                        .collect();
                    for key in doomed {
                        if let Some(clients) = state.clients.remove(&key) {
                            for managed in clients {
                                let mut client = managed.client.lock().await;
                                // Graceful LSP shutdown+exit; the transport's
                                // kill_on_drop reaps a server that ignores it.
                                // Bounded: a server that never answers
                                // `shutdown` must not wedge the worker loop.
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(3),
                                    client.shutdown(),
                                )
                                .await;
                                log_file::log(&format!(
                                    "lsp retire: {} for removed workspace folder {}",
                                    managed.name,
                                    key.1.display()
                                ));
                            }
                        }
                    }
                    state.publish_running_servers();
                }
                state.reconcile_eslint().await;
            }
            Cmd::RequestWorkspaceDiagnostics => state.request_workspace_diagnostics(),
            Cmd::RequestSemanticTokens {
                path,
                seq,
                generation,
            } => {
                state
                    .request_semantic_tokens(path, seq, generation, &tx.semantic_tokens)
                    .await
            }
            Cmd::RequestSemanticTokensRange {
                path,
                start_line,
                end,
                seq,
                generation,
            } => {
                state
                    .request_semantic_tokens_range(
                        path,
                        start_line,
                        end,
                        seq,
                        generation,
                        &tx.semantic_tokens,
                    )
                    .await
            }
            Cmd::StoreSemanticCache {
                path,
                seq,
                legend,
                data,
            } => state.store_semantic_cache(path, seq, legend, data),
            Cmd::RequestInlayHints {
                path,
                start_line,
                end,
                seq,
                partial,
            } => {
                state
                    .request_inlay_hints_range(path, start_line, end, seq, partial, &tx.inlay_hints)
                    .await
            }
            Cmd::RequestCodeLens { path, seq } => {
                state.request_code_lens(path, seq, &tx.code_lens).await
            }
            Cmd::RequestDocumentLinks { path, seq } => {
                state
                    .request_document_links(path, seq, &tx.document_links)
                    .await
            }
            Cmd::RequestFoldingRanges { path, seq } => {
                state
                    .request_folding_ranges(path, seq, &tx.folding_ranges)
                    .await
            }
            Cmd::RequestDocumentColors { path, seq } => {
                state
                    .request_document_colors(path, seq, &tx.document_colors)
                    .await
            }
            Cmd::RequestColorPresentations {
                request_id,
                path,
                color,
                start,
                end,
            } => {
                state
                    .request_color_presentations(
                        request_id,
                        path,
                        color,
                        start,
                        end,
                        &tx.color_presentations,
                    )
                    .await
            }
            Cmd::ChangeDoc {
                path,
                text,
                edit_seq,
                epoch,
            } => state.change_doc_with_seq(path, text, edit_seq, epoch).await,
            Cmd::ChangeDocLine {
                path,
                row,
                line,
                edit_seq,
                epoch,
            } => {
                state
                    .change_doc_line_with_seq(path, row, line, edit_seq, epoch)
                    .await
            }
            Cmd::SaveDoc { path, text } => state.save_doc(path, text).await,
            Cmd::CloseDoc { path } => {
                state.picked_languages.remove(&path);
                state.sent_languages.remove(&path);
                state.close_doc(path).await;
            }
            Cmd::RequestCompletion {
                request_id,
                path,
                line,
                character,
                trigger,
            } => {
                state
                    .request_completion(request_id, path, line, character, trigger, &tx.completion)
                    .await
            }
            Cmd::ResolveCompletion {
                request_id,
                path,
                item,
            } => {
                state
                    .resolve_completion(request_id, path, item, &tx.completion)
                    .await
            }
            Cmd::RequestSignatureHelp {
                request_id,
                path,
                line,
                character,
                previous,
            } => {
                state
                    .request_signature_help(
                        request_id,
                        path,
                        line,
                        character,
                        previous,
                        &tx.signature_help,
                    )
                    .await
            }
            Cmd::RequestHover {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_hover(request_id, path, line, character, &tx.hover)
                    .await
            }
            Cmd::RustAnalyzer {
                request_id,
                path,
                request,
                line,
                character,
            } => {
                state
                    .request_rust_analyzer(
                        request_id,
                        path,
                        request,
                        (line, character),
                        &tx.rust_analyzer,
                    )
                    .await
            }
            Cmd::RequestDefinition {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_definition(request_id, path, line, character, &tx.definition)
                    .await
            }
            Cmd::RequestDocumentSymbols { path, seq } => {
                state
                    .request_document_symbols(path, seq, &tx.document_symbols)
                    .await
            }
            Cmd::RequestDeclaration {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_declaration(request_id, path, line, character, &tx.declaration)
                    .await
            }
            Cmd::RequestTypeDefinition {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_type_definition(request_id, path, line, character, &tx.type_definition)
                    .await
            }
            Cmd::RequestImplementation {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_implementation(request_id, path, line, character, &tx.implementation)
                    .await
            }
            Cmd::RequestWorkspaceSymbols { request_id, query } => {
                state
                    .request_workspace_symbols(request_id, query, &tx.workspace_symbols)
                    .await
            }
            Cmd::RequestReferences {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_references(request_id, path, line, character, &tx.references)
                    .await
            }
            Cmd::RequestDocumentHighlights {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_document_highlights(
                        request_id,
                        path,
                        line,
                        character,
                        &tx.document_highlights,
                    )
                    .await
            }
            Cmd::RequestLinkedEditing {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_linked_editing(request_id, path, line, character, &tx.linked_editing)
                    .await
            }
            Cmd::RequestInlineCompletion {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_inline_completion(
                        request_id,
                        path,
                        line,
                        character,
                        &tx.inline_completion,
                    )
                    .await
            }
            Cmd::RequestSelectionRanges {
                request_id,
                path,
                positions,
            } => {
                state
                    .request_selection_ranges(request_id, path, positions, &tx.selection_ranges)
                    .await
            }
            Cmd::RequestCallHierarchy {
                request_id,
                path,
                line,
                character,
                incoming,
            } => {
                state
                    .request_call_hierarchy(
                        request_id,
                        path,
                        line,
                        character,
                        incoming,
                        &tx.call_hierarchy,
                    )
                    .await
            }
            Cmd::RequestTypeHierarchy {
                request_id,
                path,
                line,
                character,
                supertypes,
            } => {
                state
                    .request_type_hierarchy(
                        request_id,
                        path,
                        line,
                        character,
                        supertypes,
                        &tx.call_hierarchy,
                    )
                    .await
            }
            Cmd::RequestRename {
                request_id,
                path,
                line,
                character,
                new_name,
            } => {
                state
                    .request_rename(request_id, path, line, character, new_name, &tx.rename)
                    .await
            }
            Cmd::RequestWillRenameFiles {
                request_id,
                renames,
            } => state.request_will_rename_files(request_id, renames, &tx.will_rename_files),
            Cmd::DidRenameFiles { renames } => state.did_rename_files(renames),
            Cmd::DidChangeWatchedFiles { changes } => state.did_change_watched_files(changes),
            Cmd::RequestPrepareRename {
                request_id,
                path,
                line,
                character,
            } => {
                state
                    .request_prepare_rename(request_id, path, line, character, &tx.prepare_rename)
                    .await
            }
            Cmd::RequestFormatting {
                request_id,
                path,
                tab_size,
                insert_spaces,
            } => {
                state
                    .request_formatting(request_id, path, tab_size, insert_spaces, &tx.formatting)
                    .await
            }
            Cmd::RequestOnTypeFormatting {
                request_id,
                path,
                line,
                character,
                ch,
                tab_size,
                insert_spaces,
            } => {
                state
                    .request_on_type_formatting(
                        request_id,
                        path,
                        line,
                        character,
                        ch,
                        tab_size,
                        insert_spaces,
                        &tx.on_type_formatting,
                    )
                    .await
            }
            Cmd::RequestRangeFormatting {
                request_id,
                path,
                start,
                end,
                tab_size,
                insert_spaces,
            } => {
                state
                    .request_range_formatting(
                        request_id,
                        path,
                        start,
                        end,
                        tab_size,
                        insert_spaces,
                        &tx.formatting,
                    )
                    .await
            }
            Cmd::RequestCodeAction {
                request_id,
                path,
                start_line,
                start_char,
                end_line,
                end_char,
                diagnostics,
                only,
            } => {
                state
                    .request_code_action(
                        request_id,
                        path,
                        start_line,
                        start_char,
                        end_line,
                        end_char,
                        diagnostics,
                        only,
                        &tx.code_action,
                    )
                    .await
            }
            Cmd::ResolveCodeAction {
                request_id,
                path,
                server,
                action,
            } => {
                state
                    .resolve_code_action(request_id, path, server, action, &tx.code_action)
                    .await
            }
            Cmd::ExecuteCommand {
                path,
                server,
                command,
                arguments,
            } => {
                state
                    .execute_command(path, server, command, arguments)
                    .await
            }
        }
    }
}

impl WorkerState {
    /// Spawn a latest-wins background decoration task for `(path, kind)`,
    /// immediately aborting any prior in-flight task for the same key so
    /// `async-lsp` drops its request future and sends `$/cancelRequest`.
    pub(super) fn spawn_latest_decoration<F>(&mut self, path: PathBuf, kind: &'static str, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(fut);
        if let Some(prev) = self.in_flight_decorations.insert((path, kind), handle) {
            prev.abort();
        }
    }

    /// Abort every in-flight decoration task belonging to `path` (e.g. on
    /// `didClose` so servers stop computing overlays for closed files).
    pub(super) fn abort_decorations_for(&mut self, path: &Path) {
        self.in_flight_decorations.retain(|(p, _), handle| {
            if p == path {
                handle.abort();
                false
            } else {
                true
            }
        });
    }
}

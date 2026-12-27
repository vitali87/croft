//! Semantic tokens: whole-document and range requests, the server's legend, and turning
//! its token stream into the editor's batches.

use super::*;
use crate::idle_wait::SendToUi;

/// A fresh batch of semantic tokens for a document, pushed to the editor
/// to overlay on the tree-sitter highlights. Unlike the navigation
/// requests this carries no `request_id`: it is keyed by `path` + `seq`,
/// and the latest batch for the CURRENT text always wins. `data` is the raw relative-encoded LSP
/// array; the editor decodes it against its own buffer (where the text
/// lives) so UTF-16 columns convert to byte offsets correctly. `legend`
/// maps token-type indices to names.
#[derive(Debug)]
pub struct SemanticTokensUpdate {
    pub path: PathBuf,
    /// Echoes the edit sequence the request was fired for. The app drops a
    /// reply whose seq no longer matches the buffer — an external reload
    /// swaps the whole text while a request is still in the retry backoff,
    /// and decoding that batch over the new lines paints the old file's
    /// colours at the wrong offsets (and would poison the on-disk cache
    /// under the NEW content's key). Same guard as `InlayHintsUpdate`.
    pub seq: u64,
    /// Monotonic per-request stamp; the app drops a reply older than the
    /// newest one already applied for this path (see `semantic_generation`).
    pub generation: u64,
    pub data: Vec<u32>,
    pub legend: Arc<Vec<String>>,
    /// `true` for a whole-document `semanticTokens/full` batch, `false` for a
    /// viewport-only `semanticTokens/range` batch. The editor refuses to let a
    /// range batch overwrite a full one for the same file, so a range reply
    /// that arrives after the full document can never erase off-screen colour.
    pub is_full: bool,
    /// `true` when loaded from the on-disk semantic-token cache rather than a
    /// live server reply, so the app skips writing an already-cached batch back
    /// to disk.
    pub from_cache: bool,
}

impl LspManager {
    /// Ask the server for the whole document's semantic tokens. Fire this
    /// on open and (debounced) after edits. The reply carries two stamps and
    /// the app needs both: `seq` identifies the document CONTENT the batch
    /// was computed against (so a reply that outlived an external reload is
    /// dropped), while `generation` orders overlapping requests for the same
    /// path (two can be in flight at one `seq`, and the retry loop emits an
    /// empty batch once its backoff runs out, so the loser must not win).
    /// A no-op for languages whose server advertises no
    /// `semanticTokensProvider`.
    pub fn request_semantic_tokens(&self, path: PathBuf, seq: u64) {
        let generation = self.next_semantic_generation();
        let _ = self.cmd_tx.send(Cmd::RequestSemanticTokens {
            path,
            seq,
            generation,
        });
    }

    pub(super) fn next_semantic_generation(&self) -> u64 {
        self.semantic_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Ask the server for semantic tokens covering only `start_line` up to
    /// `end` (zero-based, end exclusive; see [`rows_end`]). Fire this on open
    /// with the editor's viewport so the visible code colours immediately,
    /// ahead of the whole-file request.
    pub fn request_semantic_tokens_range(
        &self,
        path: PathBuf,
        start_line: u32,
        end: Position,
        seq: u64,
    ) {
        let generation = self.next_semantic_generation();
        let _ = self.cmd_tx.send(Cmd::RequestSemanticTokensRange {
            path,
            start_line,
            end,
            seq,
            generation,
        });
    }

    pub fn drain_semantic_tokens(&self) -> Option<SemanticTokensUpdate> {
        self.replies.semantic_tokens.try_recv().ok()
    }

    /// Returns and clears the "a server asked us to re-pull semantic tokens"
    /// flag, set by any client that received `workspace/semanticTokens/refresh`
    /// (rust-analyzer does this once its analysis upgrades the token set). The
    /// app re-requests tokens for the visible editor(s) when this is true.
    pub fn take_semantic_refresh(&self) -> bool {
        self.semantic_refresh.swap(false, Ordering::Relaxed)
    }
}

impl WorkerState {
    pub(super) async fn request_semantic_tokens(
        &mut self,
        path: PathBuf,
        seq: u64,
        generation: u64,
        tx: &std_mpsc::Sender<SemanticTokensUpdate>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        let Some(clients) = self.clients_for(&path, &key) else {
            return;
        };
        // Prefer a range-capable semantic-token provider (ty answers in tens
        // of ms even on a huge cold workspace and is a purpose-built
        // incremental highlighter) over a full-only one (basedpyright, which
        // pays a slow whole-tree enumeration before its first response). Fall
        // back to any server with a legend so single-server languages and
        // setups without ty still get tokens.
        let pick = |c: &ManagedClient| {
            c.semantic_legend.clone().map(|leg| {
                (
                    c.name.clone(),
                    c.client.clone(),
                    leg,
                    c.semantic_supports_delta,
                    c.semantic_prev.clone(),
                )
            })
        };
        let picked = clients
            .iter()
            .copied()
            .filter(|c| c.semantic_supports_range)
            .find_map(&pick)
            .or_else(|| clients.iter().copied().find_map(&pick));
        let Some((server_name, client_arc, legend, supports_delta, semantic_prev)) = picked else {
            return;
        };
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let tx = tx.clone();
        let path_clone = path.clone();
        self.spawn_latest_decoration(path, "semantic_tokens_full", async move {
            // Fast path: when the server supports `semanticTokens/full/delta`
            // and we hold a prior `(result_id, data)` for this document, ask
            // for an incremental edit slice instead of a full token dump.
            if supports_delta {
                let cached = semantic_prev.lock().await.get(&path_clone).cloned();
                if let Some((prev_id, prev_data)) = cached {
                    let mut client = client_arc.lock().await.requests();
                    let resp = client
                        .semantic_tokens_full_delta(uri.clone(), prev_id)
                        .await;
                    drop(client);
                    match resp {
                        Ok(Some(lsp_types::SemanticTokensFullDeltaResult::TokensDelta(delta))) => {
                            if let Some(merged) = apply_semantic_token_edits(&prev_data, &delta.edits) {
                                let mut guard = semantic_prev.lock().await;
                                if let Some(new_id) = delta.result_id {
                                    guard.insert(path_clone.clone(), (new_id, merged.clone()));
                                } else {
                                    guard.remove(&path_clone);
                                }
                                drop(guard);
                                log_file::log(&format!(
                                    "semantic_tokens delta response server={server_name} path={} edits={} tokens={}",
                                    path_clone.display(),
                                    delta.edits.len(),
                                    merged.len() / 5
                                ));
                                let _ = tx.send_to_ui(SemanticTokensUpdate {
                                    path: path_clone,
                                    seq,
                                    generation,
                                    data: merged,
                                    legend,
                                    is_full: true,
                                    from_cache: false,
                                });
                                return;
                            }
                            semantic_prev.lock().await.remove(&path_clone);
                        }
                        Ok(Some(lsp_types::SemanticTokensFullDeltaResult::Tokens(full))) => {
                            let data = flatten_semantic_tokens(&full.data);
                            let mut guard = semantic_prev.lock().await;
                            if let Some(new_id) = full.result_id {
                                guard.insert(path_clone.clone(), (new_id, data.clone()));
                            } else {
                                guard.remove(&path_clone);
                            }
                            drop(guard);
                            if !data.is_empty() {
                                log_file::log(&format!(
                                    "semantic_tokens delta->full response server={server_name} path={} tokens={}",
                                    path_clone.display(),
                                    data.len() / 5
                                ));
                                let _ = tx.send_to_ui(SemanticTokensUpdate {
                                    path: path_clone,
                                    seq,
                                    generation,
                                    data,
                                    legend,
                                    is_full: true,
                                    from_cache: false,
                                });
                                return;
                            }
                        }
                        Ok(Some(lsp_types::SemanticTokensFullDeltaResult::PartialTokensDelta {
                            edits,
                        })) => {
                            if let Some(merged) = apply_semantic_token_edits(&prev_data, &edits) {
                                semantic_prev.lock().await.remove(&path_clone);
                                let _ = tx.send_to_ui(SemanticTokensUpdate {
                                    path: path_clone,
                                    seq,
                                    generation,
                                    data: merged,
                                    legend,
                                    is_full: true,
                                    from_cache: false,
                                });
                                return;
                            }
                            semantic_prev.lock().await.remove(&path_clone);
                        }
                        Ok(None) => {
                            semantic_prev.lock().await.remove(&path_clone);
                        }
                        Err(e) => {
                            log_file::log(&format!(
                                "lsp[{server_name}] semantic_tokens_full_delta error (falling back to full): {e}"
                            ));
                            semantic_prev.lock().await.remove(&path_clone);
                        }
                    }
                }
            }
            // A server freshly spawned for a cold root can answer the very
            // first `semanticTokens/full` (fired microseconds after didOpen)
            // with an empty set before its analysis is ready, then have the
            // real tokens available a beat later. ty does NOT send
            // `workspace/semanticTokens/refresh` to prompt a re-pull (verified
            // empirically), and the doc-sync loop only re-requests on an edit,
            // so without this retry an unedited file would stay uncoloured for
            // seconds. Retry on empty with a short bounded backoff; stop at the
            // first non-empty batch (or after the last attempt, emitting empty
            // so a genuinely token-free file still resolves).
            const BACKOFF_MS: [u64; 5] = [0, 80, 160, 320, 640];
            let mut data: Vec<u32> = Vec::new();
            let mut result_id: Option<String> = None;
            for (attempt, delay) in BACKOFF_MS.iter().enumerate() {
                if *delay > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(*delay)).await;
                }
                let mut client = client_arc.lock().await.requests();
                let resp = client.semantic_tokens_full(uri.clone()).await;
                drop(client);
                match resp {
                    Ok(Some(SemanticTokensResult::Tokens(t))) => {
                        result_id = t.result_id;
                        data = flatten_semantic_tokens(&t.data);
                    }
                    Ok(Some(SemanticTokensResult::Partial(p))) => {
                        result_id = None;
                        data = flatten_semantic_tokens(&p.data);
                    }
                    Ok(None) => {
                        result_id = None;
                        data = Vec::new();
                    }
                    Err(e) => {
                        log_file::log(&format!("lsp[{server_name}] semantic_tokens error: {e}"));
                        result_id = None;
                        data = Vec::new();
                    }
                }
                if !data.is_empty() {
                    if attempt > 0 {
                        log_file::log(&format!(
                            "semantic_tokens server={server_name} resolved on retry #{attempt} for {}",
                            path_clone.display()
                        ));
                    }
                    break;
                }
            }
            if supports_delta {
                let mut guard = semantic_prev.lock().await;
                if let Some(id) = result_id {
                    guard.insert(path_clone.clone(), (id, data.clone()));
                } else {
                    guard.remove(&path_clone);
                }
            }
            log_file::log(&format!(
                "semantic_tokens response server={server_name} path={} tokens={}",
                path_clone.display(),
                data.len() / 5
            ));
            let _ = tx.send_to_ui(SemanticTokensUpdate {
                path: path_clone,
                seq,
                generation,
                data,
                legend,
                is_full: true,
                from_cache: false,
            });
        });
    }

    pub(super) async fn request_semantic_tokens_range(
        &mut self,
        path: PathBuf,
        start_line: u32,
        end: Position,
        seq: u64,
        generation: u64,
        tx: &std_mpsc::Sender<SemanticTokensUpdate>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        let Some(clients) = self.clients_for(&path, &key) else {
            return;
        };
        // A range request only makes sense to a server that actually advertises
        // `semanticTokens/range`; there is no full-only fallback here because
        // the whole-document `request_semantic_tokens` covers those servers.
        let picked = clients
            .iter()
            .filter(|c| c.semantic_supports_range)
            .find_map(|c| {
                c.semantic_legend
                    .clone()
                    .map(|leg| (c.name.clone(), c.client.clone(), leg))
            });
        let Some((server_name, client_arc, legend)) = picked else {
            return;
        };
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let tx = tx.clone();
        let path_clone = path.clone();
        self.spawn_latest_decoration(path, "semantic_tokens_range", async move {
            let mut client = client_arc.lock().await.requests();
            let resp = client.semantic_tokens_range(uri, start_line, end).await;
            drop(client);
            let data: Vec<u32> = match resp {
                Ok(Some(SemanticTokensRangeResult::Tokens(t))) => flatten_semantic_tokens(&t.data),
                Ok(Some(SemanticTokensRangeResult::Partial(p))) => flatten_semantic_tokens(&p.data),
                Ok(None) => Vec::new(),
                Err(e) => {
                    log_file::log(&format!(
                        "lsp[{server_name}] semantic_tokens_range error: {e}"
                    ));
                    Vec::new()
                }
            };
            log_file::log(&format!(
                "semantic_tokens range response server={server_name} path={} lines={start_line}..{} tokens={}",
                path_clone.display(),
                end.line,
                data.len() / 5
            ));
            let _ = tx.send_to_ui(SemanticTokensUpdate {
                path: path_clone,
                seq,
                generation,
                data,
                legend,
                is_full: false,
                from_cache: false,
            });
        });
    }
}

/// Extract a server's semantic-token legend (token-type names in index
/// order) from its advertised capabilities, but only when it supports
/// full-document requests, since that is the only variant croft issues.
pub(super) fn semantic_legend_of(caps: &ServerCapabilities) -> Option<Vec<String>> {
    let opts = match caps.semantic_tokens_provider.as_ref()? {
        SemanticTokensServerCapabilities::SemanticTokensOptions(o) => o,
        SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(o) => {
            &o.semantic_tokens_options
        }
    };
    let full_ok = matches!(
        opts.full,
        Some(SemanticTokensFullOptions::Bool(true)) | Some(SemanticTokensFullOptions::Delta { .. })
    );
    if !full_ok {
        return None;
    }
    Some(
        opts.legend
            .token_types
            .iter()
            .map(|t| t.as_str().to_string())
            .collect(),
    )
}

/// Whether the server's `semanticTokensProvider` advertises range support
/// (`textDocument/semanticTokens/range`). A server that supports range is a
/// purpose-built incremental highlighter (ty), which is preferred for
/// semantic tokens over a full-only provider (basedpyright) that pays a slow
/// whole-workspace enumeration before its first response.
pub(super) fn semantic_tokens_range_supported(caps: &ServerCapabilities) -> bool {
    let opts = match caps.semantic_tokens_provider.as_ref() {
        Some(SemanticTokensServerCapabilities::SemanticTokensOptions(o)) => o,
        Some(SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(o)) => {
            &o.semantic_tokens_options
        }
        None => return false,
    };
    matches!(opts.range, Some(true))
}

/// Whether the server's `semanticTokensProvider` advertises incremental full
/// deltas (`textDocument/semanticTokens/full/delta`).
pub(super) fn semantic_tokens_delta_supported(caps: &ServerCapabilities) -> bool {
    let opts = match caps.semantic_tokens_provider.as_ref() {
        Some(SemanticTokensServerCapabilities::SemanticTokensOptions(o)) => o,
        Some(SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(o)) => {
            &o.semantic_tokens_options
        }
        None => return false,
    };
    matches!(
        opts.full,
        Some(SemanticTokensFullOptions::Delta { delta: Some(true) })
    )
}

/// Apply LSP `SemanticTokensEdit`s (relative to the original `prev` flat u32
/// stream) in a single O(N) pass. Returns `None` if any edit falls out of
/// bounds or overlaps, prompting the caller to fall back to a full request.
pub(super) fn apply_semantic_token_edits(
    prev: &[u32],
    edits: &[lsp_types::SemanticTokensEdit],
) -> Option<Vec<u32>> {
    if edits.is_empty() {
        return Some(prev.to_vec());
    }
    let mut order: Vec<usize> = (0..edits.len()).collect();
    order.sort_by_key(|&i| edits[i].start);
    let mut out = Vec::with_capacity(prev.len());
    let mut cursor = 0usize;
    for idx in order {
        let edit = &edits[idx];
        let start = edit.start as usize;
        let del = edit.delete_count as usize;
        let end = start.checked_add(del)?;
        if start < cursor || end > prev.len() {
            return None;
        }
        out.extend_from_slice(&prev[cursor..start]);
        if let Some(data) = edit.data.as_ref() {
            out.extend_from_slice(&flatten_semantic_tokens(data));
        }
        cursor = end;
    }
    out.extend_from_slice(&prev[cursor..]);
    Some(out)
}

/// Flatten lsp-types `SemanticToken` structs back into the raw
/// relative-encoded `[deltaLine, deltaStart, length, type, modifiers]`
/// u32 array that `highlight::decode_semantic_tokens` consumes.
pub(super) fn flatten_semantic_tokens(tokens: &[lsp_types::SemanticToken]) -> Vec<u32> {
    let mut out = Vec::with_capacity(tokens.len() * 5);
    for t in tokens {
        out.push(t.delta_line);
        out.push(t.delta_start);
        out.push(t.length);
        out.push(t.token_type);
        out.push(t.token_modifiers_bitset);
    }
    out
}

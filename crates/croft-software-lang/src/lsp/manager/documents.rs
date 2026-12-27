//! Keeping servers in step with open documents: open, change, save and close, the text
//! each server last saw, and the files the workspace watcher reports changed.

use super::*;
use crate::idle_wait::SendToUi;

/// Compute the minimal single LSP `TextDocumentSyncKind::INCREMENTAL` UTF-16
/// range edit transforming `old` into `new`. Returns `None` when `old == new`.
pub(super) fn compute_incremental_change(
    old: &str,
    new: &str,
) -> Option<(lsp_types::Range, String)> {
    if old == new {
        return None;
    }
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let min_len = ob.len().min(nb.len());

    let mut prefix = 0usize;
    while prefix < min_len && ob[prefix] == nb[prefix] {
        prefix += 1;
    }
    while prefix > 0 && !old.is_char_boundary(prefix) {
        prefix -= 1;
    }

    let max_suffix = min_len - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix && ob[ob.len() - 1 - suffix] == nb[nb.len() - 1 - suffix] {
        suffix += 1;
    }
    while suffix > 0
        && (!old.is_char_boundary(ob.len() - suffix) || !new.is_char_boundary(nb.len() - suffix))
    {
        suffix -= 1;
    }

    let old_end = ob.len() - suffix;
    let new_end = nb.len() - suffix;
    let start = position_at_byte(old, prefix);
    let end = advance_position(start, &old[prefix..old_end]);
    Some((
        lsp_types::Range { start, end },
        new[prefix..new_end].to_string(),
    ))
}

/// Locate the byte range `(start, end)` (excluding `\n`) of 0-based logical
/// line `row` in `text`, returning `None` if `row` is out of bounds.
pub(super) fn line_byte_range(text: &str, row: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    if row > 0 {
        let mut iter = memchr::memchr_iter(b'\n', bytes);
        for _ in 0..row {
            start = iter.next()? + 1;
        }
    }
    let end = memchr::memchr(b'\n', &bytes[start..]).map_or(bytes.len(), |off| start + off);
    Some((start, end))
}

/// Compute the minimal single LSP `TextDocumentSyncKind::INCREMENTAL` UTF-16
/// range edit transforming single-line `old_line` into `new_line` on 0-based
/// line `row` in O(line_len). Both inputs must contain no `\n`. Returns `None`
/// when `old_line == new_line`.
pub(super) fn compute_line_incremental_change(
    row: u32,
    old_line: &str,
    new_line: &str,
) -> Option<(lsp_types::Range, String)> {
    if old_line == new_line {
        return None;
    }
    let ob = old_line.as_bytes();
    let nb = new_line.as_bytes();
    let min_len = ob.len().min(nb.len());

    let mut prefix = 0usize;
    while prefix < min_len && ob[prefix] == nb[prefix] {
        prefix += 1;
    }
    while prefix > 0 && !old_line.is_char_boundary(prefix) {
        prefix -= 1;
    }

    let max_suffix = min_len - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix && ob[ob.len() - 1 - suffix] == nb[nb.len() - 1 - suffix] {
        suffix += 1;
    }
    while suffix > 0
        && (!old_line.is_char_boundary(ob.len() - suffix)
            || !new_line.is_char_boundary(nb.len() - suffix))
    {
        suffix -= 1;
    }

    let old_end = ob.len() - suffix;
    let new_end = nb.len() - suffix;
    let head = &old_line[..prefix];
    let start_col = if head.is_ascii() {
        head.len()
    } else {
        head.encode_utf16().count()
    } as u32;
    let replaced = &old_line[prefix..old_end];
    let delta_col = if replaced.is_ascii() {
        replaced.len()
    } else {
        replaced.encode_utf16().count()
    } as u32;
    Some((
        lsp_types::Range {
            start: Position::new(row, start_col),
            end: Position::new(row, start_col + delta_col),
        },
        new_line[prefix..new_end].to_string(),
    ))
}

/// Convert UTF-8 boundary byte offset `byte` in `text` to an LSP UTF-16 `Position`.
fn position_at_byte(text: &str, byte: usize) -> Position {
    let head = &text.as_bytes()[..byte];
    let mut line = 0u32;
    let mut last_nl = None;
    for pos in memchr::memchr_iter(b'\n', head) {
        line += 1;
        last_nl = Some(pos);
    }
    let line_start = last_nl.map_or(0, |p| p + 1);
    let tail = &text[line_start..byte];
    let col = if tail.is_ascii() {
        tail.len()
    } else {
        tail.encode_utf16().count()
    } as u32;
    Position::new(line, col)
}

/// Advance LSP UTF-16 `Position` `start` across `slice`.
fn advance_position(start: Position, slice: &str) -> Position {
    let bytes = slice.as_bytes();
    let mut nl_count = 0u32;
    let mut last_nl = None;
    for pos in memchr::memchr_iter(b'\n', bytes) {
        nl_count += 1;
        last_nl = Some(pos);
    }
    if nl_count == 0 {
        let delta_col = if slice.is_ascii() {
            slice.len()
        } else {
            slice.encode_utf16().count()
        } as u32;
        Position::new(start.line, start.character + delta_col)
    } else {
        let line_start = last_nl.unwrap() + 1;
        let tail = &slice[line_start..];
        let col = if tail.is_ascii() {
            tail.len()
        } else {
            tail.encode_utf16().count()
        } as u32;
        Position::new(start.line + nl_count, col)
    }
}

impl LspManager {
    /// Whether the wire version actually sent for `path` equals `expected` and
    /// represents the editor's current `edit_seq`, with no newer change queued
    /// for the worker (#1001).
    pub fn document_version_matches(&self, path: &Path, expected: i32, edit_seq: u64) -> bool {
        let Ok(support) = self.capability_support.lock() else {
            return false;
        };
        let Some(&state) = support.document_versions.get(path) else {
            return false;
        };
        if state.untracked_epoch.is_some() || state.wire_version != Some(expected) {
            return false;
        }
        if state.queued_seq.is_some_and(|queued| queued != edit_seq) {
            return false;
        }
        state.synced_seq == Some(edit_seq)
    }

    /// True when the UI has queued an `open_doc_seq` or `change_doc_seq` for
    /// `path` that the LSP worker has not yet synced at `edit_seq`, or when a
    /// sequence-less replacement (such as an approval proposal check) holds
    /// the document on the server (#1001).
    pub fn has_pending_doc_sync(&self, path: &Path, edit_seq: u64) -> bool {
        let Ok(support) = self.capability_support.lock() else {
            return false;
        };
        let Some(&state) = support.document_versions.get(path) else {
            return false;
        };
        state.untracked_epoch.is_some()
            || state
                .queued_seq
                .is_some_and(|queued| queued != edit_seq || state.synced_seq != Some(edit_seq))
    }

    /// Test hook: seed the wire version and synced/queued edit sequences for
    /// `path` to exercise in-flight `ChangeDoc` races deterministically.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn seed_document_sync_for_test(
        &self,
        path: PathBuf,
        wire_version: Option<i32>,
        synced_seq: Option<u64>,
        queued_seq: Option<u64>,
    ) {
        if let Ok(mut support) = self.capability_support.lock() {
            support.document_versions.insert(
                path,
                DocumentSyncState {
                    wire_version,
                    synced_seq,
                    queued_seq,
                    queue_epoch: 0,
                    untracked_epoch: None,
                },
            );
        }
    }

    pub fn open_doc(&self, path: PathBuf, text: String) {
        self.open_doc_with_language(path, text, None, None);
    }

    /// Open `path` at editor sequence `edit_seq`, recording it as queued
    /// synchronously so stale server edits cannot slip in before the worker
    /// processes the open (#1001). Also allocates an earlier semantic-token
    /// generation so the worker can asynchronously load cached tokens off the
    /// UI thread while guaranteeing any live server reply supersedes them.
    pub fn open_doc_seq(&self, path: PathBuf, text: String, edit_seq: u64) {
        self.open_doc_with_language(path, text, None, Some(edit_seq));
    }

    /// Queue the document's language override and edit sequence together.
    /// Unpinned documents follow path and first-line detection (#1066).
    /// Record the queue state before dispatch so stale server edits cannot
    /// slip in while the worker is opening this document (#1001).
    pub fn open_doc_with_language(
        &self,
        path: PathBuf,
        text: String,
        language: Option<Language>,
        edit_seq: Option<u64>,
    ) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.record_synced_text(&path, &text);
            if let Ok(mut langs) = self.synced_languages.lock() {
                let resolved =
                    language.or_else(|| path_and_first_line_to_language(&path, Some(&text)));
                langs.insert(path.clone(), resolved);
            }
        }
        let cache_generation =
            (language.is_none() && edit_seq.is_some()).then(|| self.next_semantic_generation());
        let mut epoch = 0;
        if let Ok(mut support) = self.capability_support.lock() {
            let state = support.document_versions.entry(path.clone()).or_default();
            state.queue_epoch = state.queue_epoch.saturating_add(1);
            epoch = state.queue_epoch;
            if let Some(seq) = edit_seq {
                state.queued_seq = Some(seq);
            } else {
                state.synced_seq = None;
                state.untracked_epoch = Some(epoch);
            }
        }
        let _ = self.cmd_tx.send(Cmd::OpenDoc {
            path,
            text,
            language,
            edit_seq,
            epoch,
            cache_generation,
        });
    }

    pub fn change_doc(&self, path: PathBuf, text: String) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.record_synced_text(&path, &text);
        let mut epoch = 0;
        if let Ok(mut support) = self.capability_support.lock() {
            let state = support.document_versions.entry(path.clone()).or_default();
            state.queue_epoch = state.queue_epoch.saturating_add(1);
            epoch = state.queue_epoch;
            state.synced_seq = None;
            state.untracked_epoch = Some(epoch);
        }
        let _ = self.cmd_tx.send(Cmd::ChangeDoc {
            path,
            text,
            edit_seq: None,
            epoch,
        });
    }

    /// Queue a document change at editor sequence `edit_seq`, marking it
    /// pending immediately so a `workspace/applyEdit` for the older wire
    /// version is refused while this change is still in the channel (#1001).
    pub fn change_doc_seq(&self, path: PathBuf, text: String, edit_seq: u64) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.record_synced_text(&path, &text);
        let mut epoch = 0;
        if let Ok(mut support) = self.capability_support.lock() {
            let state = support.document_versions.entry(path.clone()).or_default();
            state.queue_epoch = state.queue_epoch.saturating_add(1);
            epoch = state.queue_epoch;
            state.queued_seq = Some(edit_seq);
        }
        let _ = self.cmd_tx.send(Cmd::ChangeDoc {
            path,
            text,
            edit_seq: Some(edit_seq),
            epoch,
        });
    }

    /// Queue a single-line in-place change at editor sequence `edit_seq`,
    /// avoiding a whole-document join on the UI thread and full-document diff
    /// on the worker.
    pub fn change_doc_line_seq(&self, path: PathBuf, row: usize, line: String, edit_seq: u64) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.record_synced_line(&path, row, &line);
        let mut epoch = 0;
        if let Ok(mut support) = self.capability_support.lock() {
            let state = support.document_versions.entry(path.clone()).or_default();
            state.queue_epoch = state.queue_epoch.saturating_add(1);
            epoch = state.queue_epoch;
            state.queued_seq = Some(edit_seq);
        }
        let _ = self.cmd_tx.send(Cmd::ChangeDocLine {
            path,
            row,
            line,
            edit_seq: Some(edit_seq),
            epoch,
        });
    }

    /// Persist a clean buffer's whole-document semantic tokens to the on-disk
    /// cache off the UI thread using the worker's already-synced text at `seq`.
    pub fn store_semantic_cache(
        &self,
        path: PathBuf,
        seq: u64,
        legend: Arc<Vec<String>>,
        data: Vec<u32>,
    ) {
        if data.is_empty() {
            return;
        }
        let _ = self.cmd_tx.send(Cmd::StoreSemanticCache {
            path,
            seq,
            legend,
            data,
        });
    }

    /// Notify the servers a document was written to disk. rust-analyzer only
    /// re-runs its check-on-save (`cargo check`, the source of most Rust
    /// PROBLEMS entries) on `textDocument/didSave`.
    ///
    /// `text` is the buffer as saved, in the form `change_doc` sends it. Only
    /// a server whose `save` options ask for `includeText` receives it, and
    /// only a server that asked for saves at all is notified (#854).
    pub fn save_doc(&self, path: PathBuf, text: String) {
        let _ = self.cmd_tx.send(Cmd::SaveDoc { path, text });
    }

    pub fn close_doc(&self, path: PathBuf) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Ok(mut langs) = self.synced_languages.lock() {
            langs.remove(&path);
        }
        if let Ok(mut support) = self.capability_support.lock()
            && let Some(state) = support.document_versions.get_mut(&path)
        {
            state.queue_epoch = state.queue_epoch.saturating_add(1);
            state.queued_seq = None;
            state.untracked_epoch = None;
        }
        let _ = self.cmd_tx.send(Cmd::CloseDoc { path });
    }

    /// Test hook: the language the last open sent for `path` (#1066).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn synced_language_for_test(&self, path: &Path) -> Option<Option<Language>> {
        self.synced_languages.lock().ok()?.get(path).copied()
    }

    /// Test hook: the text the last open or change sent for `path`, as
    /// every server on it would read it.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn synced_text_for_test(&self, path: &Path) -> Option<String> {
        self.synced_texts.lock().ok()?.get(path).cloned()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn record_synced_text(&self, path: &Path, text: &str) {
        if let Ok(mut texts) = self.synced_texts.lock() {
            texts.insert(path.to_path_buf(), text.to_string());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn record_synced_line(&self, path: &Path, row: usize, line: &str) {
        if let Ok(mut texts) = self.synced_texts.lock()
            && let Some(doc) = texts.get_mut(path)
            && let Some((start, end)) = line_byte_range(doc, row)
        {
            doc.replace_range(start..end, line);
        }
    }

    /// Tell the servers that watch them that files changed on disk (#908).
    /// A file gone by the time this is sent goes out as deleted.
    pub fn did_change_watched_files(&mut self, changes: Vec<(PathBuf, lsp_types::FileChangeType)>) {
        let _ = self.cmd_tx.send(Cmd::DidChangeWatchedFiles { changes });
    }
}

impl WorkerState {
    pub(super) fn mark_doc_synced(
        capability_support: &CapabilitySupport,
        path: &Path,
        wire_version: Option<i32>,
        edit_seq: Option<u64>,
        epoch: u64,
    ) {
        if let Ok(mut support) = capability_support.lock() {
            let state = support
                .document_versions
                .entry(path.to_path_buf())
                .or_default();
            if let Some(version) = wire_version {
                state.wire_version = Some(version);
            }
            let held_by_newer_untracked = state.untracked_epoch.is_some_and(|held| epoch <= held);
            match edit_seq {
                Some(seq) => {
                    if !held_by_newer_untracked {
                        state.synced_seq = Some(seq);
                        state.untracked_epoch = None;
                    }
                }
                None => {
                    state.synced_seq = None;
                    state.untracked_epoch =
                        Some(state.untracked_epoch.map_or(epoch, |prev| prev.max(epoch)));
                }
            }
        }
    }

    fn invalidate_doc_sync(
        capability_support: &CapabilitySupport,
        path: &Path,
        untracked_epoch: Option<u64>,
    ) {
        if let Ok(mut support) = capability_support.lock() {
            let state = support
                .document_versions
                .entry(path.to_path_buf())
                .or_default();
            state.synced_seq = None;
            if let Some(epoch) = untracked_epoch {
                state.untracked_epoch =
                    Some(state.untracked_epoch.map_or(epoch, |prev| prev.max(epoch)));
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn open_doc(&mut self, path: PathBuf, text: String) {
        self.open_doc_with_language(path, text, None).await;
    }

    #[cfg(test)]
    pub(super) async fn open_doc_with_language(
        &mut self,
        path: PathBuf,
        text: String,
        language: Option<Language>,
    ) {
        self.open_doc_with_seq(path, text, language, None, 0, None)
            .await;
    }

    pub(super) async fn open_doc_with_seq(
        &mut self,
        path: PathBuf,
        text: String,
        language: Option<Language>,
        edit_seq: Option<u64>,
        epoch: u64,
        semantic_cache: Option<(u64, &std_mpsc::Sender<SemanticTokensUpdate>)>,
    ) {
        self.reconcile_eslint().await;
        match language {
            Some(lang) => self.picked_languages.insert(path.clone(), lang),
            None => self.picked_languages.remove(&path),
        };
        let resolved = language.or_else(|| path_and_first_line_to_language(&path, Some(&text)));
        // The app re-sends every tab after a restart (#694). A document whose
        // servers did not restart is still open there, and a second didOpen
        // would break the protocol, so it goes out as a full-text change —
        // UNLESS its language mode changed (#1066), in which case close it on
        // the old server first and re-open it on the new one.
        if let Some(existing) = self.docs.get_mut(&path) {
            if resolved == Some(existing.language) {
                existing.language_by_hand = language.is_some();
                self.change_doc_with_seq(path, text, edit_seq, epoch).await;
                return;
            }
            self.close_doc(path.clone()).await;
        }
        self.open_untracked_doc_with_seq(path, text, language, edit_seq, epoch, semantic_cache)
            .await;
    }

    async fn open_untracked_doc_with_seq(
        &mut self,
        path: PathBuf,
        text: String,
        language: Option<Language>,
        edit_seq: Option<u64>,
        epoch: u64,
        semantic_cache: Option<(u64, &std_mpsc::Sender<SemanticTokensUpdate>)>,
    ) {
        let Some(lang) = language.or_else(|| path_and_first_line_to_language(&path, Some(&text)))
        else {
            self.sent_languages.remove(&path);
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        };
        self.sent_languages.insert(path.clone(), lang);
        // Load cached semantic tokens on Tokio's blocking pool BEFORE
        // `ensure_clients` (which may spend hundreds of ms booting a cold
        // server), keeping disk I/O and hashing off the UI thread while
        // painting cached colours on the very next frame.
        if let (Some(seq), Some((generation, sem_tx))) = (edit_seq, semantic_cache)
            && text.len() <= crate::lsp::semantic_cache::MAX_CACHE_TEXT_BYTES
        {
            let cache_path = path.clone();
            let cache_text = text.clone();
            let sem_tx = sem_tx.clone();
            tokio::task::spawn_blocking(move || {
                if let Some((legend, data)) =
                    crate::lsp::semantic_cache::load(&cache_path, &cache_text)
                {
                    let _ = sem_tx.send_to_ui(SemanticTokensUpdate {
                        path: cache_path,
                        seq,
                        generation,
                        data,
                        legend,
                        is_full: true,
                        from_cache: true,
                    });
                }
            });
        }
        let project_root = self.project_root_for(&path, lang);
        // A configured linter can execute project code. Ask only for an
        // opened file, never as a side effect of prewarming this root.
        self.offer_eslint(lang, &project_root, &path);
        let clients = self.ensure_clients(lang, &project_root).await;
        if clients.is_empty() {
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        }
        let Ok(uri) = Url::from_file_path(&path) else {
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        };
        let key: ClientKey = self.client_key(lang, &project_root);
        let arcs: Vec<(String, Arc<TokioMutex<LspClient>>)> = self
            .clients_for(&path, &key)
            .into_iter()
            .flatten()
            .map(|c| (c.name.clone(), c.client.clone()))
            .collect();
        let version = self
            .capability_support
            .lock()
            .ok()
            .and_then(|support| support.document_next_versions.get(&path).copied())
            .unwrap_or(0);
        let mut all_ok = true;
        for (name, client_arc) in arcs {
            let mut client = client_arc.lock().await;
            if let Err(e) = client.did_open(uri.clone(), lang.lsp_id(), version, text.clone()) {
                all_ok = false;
                log_file::log(&format!("lsp[{name}] did_open failed: {e}"));
            }
        }
        // Pull-mode servers report only when asked (#866); ask at once, since
        // nothing is typed yet to debounce.
        let server_language = key.0;
        let pulls = self
            .clients_for(&path, &key)
            .map(|cs| document_pull_targets(cs.into_iter(), &path, &uri, &self.capability_support))
            .unwrap_or_default();
        spawn_document_pulls(
            pulls,
            self.diagnostics_tx.clone(),
            std::time::Duration::ZERO,
        );
        // Who reports on it (#851): every server open on it, less any retired
        // from document pulls, since those report nothing.
        let reporting: Vec<String> = self
            .clients_for(&path, &key)
            .into_iter()
            .flatten()
            .filter(|c| !c.document_pull_stalled.load(Ordering::Relaxed))
            .map(|c| c.name.clone())
            .collect();
        let open_on: Vec<String> = self
            .clients_for(&path, &key)
            .into_iter()
            .flatten()
            .map(|c| c.name.clone())
            .collect();
        if let Ok(mut support) = self.capability_support.lock() {
            support.document_servers.insert(path.clone(), reporting);
            support.document_clients.insert(path.clone(), open_on);
            support
                .document_roots
                .insert(path.clone(), project_root.clone());
            support.document_languages.insert(path.clone(), lang);
        }
        if all_ok {
            Self::mark_doc_synced(
                &self.capability_support,
                &path,
                Some(version),
                edit_seq,
                epoch,
            );
        } else {
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
        }
        self.docs.insert(
            path,
            DocState {
                language: lang,
                language_by_hand: language.is_some(),
                server_language,
                project_root,
                version,
                last_seq: edit_seq,
                last_text: text,
                force_full_sync: !all_ok,
            },
        );
    }

    #[cfg(test)]
    pub(super) async fn change_doc(&mut self, path: PathBuf, text: String) {
        self.change_doc_with_seq(path, text, None, 0).await;
    }

    /// The language of a file with no `docs` entry: the one it was last sent
    /// under, else what its name gives.
    pub(super) fn last_language(&self, path: &Path) -> Option<Language> {
        let sent = self.sent_languages.get(path).copied();
        sent.or_else(|| path_to_language(path))
    }

    /// Whether a `ChangeDoc` for an untracked `path` should promote to an open:
    /// true when its `(server_language, project_root)` now has running servers,
    /// or when a previous server on that key failed to respawn and still has
    /// restart budget left (so an open tab whose resent `didOpen` also failed
    /// reconnects once the server becomes available without re-probing
    /// languages that never had a server installed) (#1013). `text` is the
    /// document from its first line on, or `None` when the edit left that
    /// line alone, so the language it was last sent under still holds.
    fn should_reopen_missing_doc(&self, path: &Path, text: Option<&str>) -> bool {
        let picked = self.picked_languages.get(path).copied();
        let detected = || match text {
            Some(text) => path_and_first_line_to_language(path, Some(text)),
            None => self.last_language(path),
        };
        let Some(lang) = picked.or_else(detected) else {
            return false;
        };
        let root = self.project_root_for(path, lang);
        let key = self.client_key(lang, &root);
        match self.clients.get(&key) {
            Some(clients) if !clients.is_empty() => true,
            Some(_) => {
                !self.restarts.gave_up.contains(&key) && self.restarts.attempts.contains_key(&key)
            }
            None => false,
        }
    }

    pub(super) async fn change_doc_with_seq(
        &mut self,
        path: PathBuf,
        text: String,
        edit_seq: Option<u64>,
        epoch: u64,
    ) {
        if !self.docs.contains_key(&path) {
            if self.should_reopen_missing_doc(&path, Some(&text)) {
                self.reconcile_eslint().await;
                let picked = self.picked_languages.get(&path).copied();
                self.open_untracked_doc_with_seq(path, text, picked, edit_seq, epoch, None)
                    .await;
                return;
            }
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        }
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let force_full = doc.force_full_sync;
        let incremental = if force_full {
            None
        } else {
            compute_incremental_change(&doc.last_text, &text)
        };
        if !force_full && incremental.is_none() {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.last_seq = edit_seq;
            }
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        }
        let version = doc.version + 1;
        let key: ClientKey = doc.client_key();
        let Ok(uri) = Url::from_file_path(&path) else {
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
            return;
        };
        let arcs: Vec<(String, Arc<TokioMutex<LspClient>>, bool)> =
            match self.clients_for(&path, &key) {
                Some(cs) if !cs.is_empty() => cs
                    .iter()
                    .map(|c| {
                        (
                            c.name.clone(),
                            c.client.clone(),
                            c.supports_incremental_sync,
                        )
                    })
                    .collect(),
                _ => {
                    if let Some(doc) = self.docs.get_mut(&path) {
                        doc.version = version;
                        doc.last_seq = edit_seq;
                        doc.last_text = text;
                        doc.force_full_sync = true;
                    }
                    Self::invalidate_doc_sync(
                        &self.capability_support,
                        &path,
                        edit_seq.is_none().then_some(epoch),
                    );
                    return;
                }
            };
        let mut all_ok = true;
        let mut any_ok = false;
        for (name, client_arc, supports_inc) in arcs {
            let mut client = client_arc.lock().await;
            let res = if !force_full
                && supports_inc
                && let Some((range, ref delta)) = incremental
            {
                client.did_change_incremental(uri.clone(), version, range, delta.clone())
            } else {
                client.did_change_full(uri.clone(), version, text.clone())
            };
            match res {
                Ok(()) => any_ok = true,
                Err(e) => {
                    all_ok = false;
                    log_file::log(&format!("lsp[{name}] did_change failed: {e}"));
                }
            }
        }
        if all_ok {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.version = version;
                doc.last_seq = edit_seq;
                doc.last_text = text;
                doc.force_full_sync = false;
            }
            Self::mark_doc_synced(
                &self.capability_support,
                &path,
                Some(version),
                edit_seq,
                epoch,
            );
        } else {
            if let Some(doc) = self.docs.get_mut(&path) {
                if any_ok {
                    doc.version = version;
                }
                doc.last_seq = edit_seq;
                doc.last_text = text;
                doc.force_full_sync = true;
            }
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
        }
        let pulls = self
            .clients_for(&path, &key)
            .map(|cs| document_pull_targets(cs.into_iter(), &path, &uri, &self.capability_support))
            .unwrap_or_default();
        spawn_document_pulls(pulls, self.diagnostics_tx.clone(), DOCUMENT_PULL_DEBOUNCE);
    }

    pub(super) async fn change_doc_line_with_seq(
        &mut self,
        path: PathBuf,
        row: usize,
        line: String,
        edit_seq: Option<u64>,
        epoch: u64,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            if self.should_reopen_missing_doc(&path, (row == 0).then_some(line.as_str())) {
                self.restarts.restarted.store(true, Ordering::Relaxed);
            }
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        };
        let Some((start, end)) = line_byte_range(&doc.last_text, row) else {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.force_full_sync = true;
                doc.last_seq = None;
            }
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
            return;
        };
        let force_full = doc.force_full_sync;
        let incremental = if force_full {
            None
        } else {
            compute_line_incremental_change(row as u32, &doc.last_text[start..end], &line)
        };
        if !force_full && incremental.is_none() {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.last_seq = edit_seq;
            }
            Self::mark_doc_synced(&self.capability_support, &path, None, edit_seq, epoch);
            return;
        }
        let version = doc.version + 1;
        let key: ClientKey = doc.client_key();
        let Ok(uri) = Url::from_file_path(&path) else {
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
            return;
        };
        let arcs: Vec<(String, Arc<TokioMutex<LspClient>>, bool)> =
            match self.clients_for(&path, &key) {
                Some(cs) if !cs.is_empty() => cs
                    .iter()
                    .map(|c| {
                        (
                            c.name.clone(),
                            c.client.clone(),
                            c.supports_incremental_sync,
                        )
                    })
                    .collect(),
                _ => {
                    if let Some(doc) = self.docs.get_mut(&path) {
                        doc.version = version;
                        doc.last_seq = edit_seq;
                        doc.last_text.replace_range(start..end, &line);
                        doc.force_full_sync = true;
                    }
                    Self::invalidate_doc_sync(
                        &self.capability_support,
                        &path,
                        edit_seq.is_none().then_some(epoch),
                    );
                    return;
                }
            };
        // Update `doc.last_text` in place once, and only clone full text if a
        // server does not support incremental sync or needs a full resync.
        let need_full = force_full || arcs.iter().any(|(_, _, inc)| !inc);
        let full_text = if let Some(doc) = self.docs.get_mut(&path) {
            doc.last_text.replace_range(start..end, &line);
            doc.last_seq = edit_seq;
            need_full.then(|| doc.last_text.clone())
        } else {
            None
        };
        let mut all_ok = true;
        let mut any_ok = false;
        for (name, client_arc, supports_inc) in arcs {
            let mut client = client_arc.lock().await;
            let res = if !force_full
                && supports_inc
                && let Some((range, ref delta)) = incremental
            {
                client.did_change_incremental(uri.clone(), version, range, delta.clone())
            } else if let Some(ref full) = full_text {
                client.did_change_full(uri.clone(), version, full.clone())
            } else {
                continue;
            };
            match res {
                Ok(()) => any_ok = true,
                Err(e) => {
                    all_ok = false;
                    log_file::log(&format!("lsp[{name}] did_change failed: {e}"));
                }
            }
        }
        if all_ok {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.version = version;
                doc.force_full_sync = false;
            }
            Self::mark_doc_synced(
                &self.capability_support,
                &path,
                Some(version),
                edit_seq,
                epoch,
            );
        } else {
            if let Some(doc) = self.docs.get_mut(&path) {
                if any_ok {
                    doc.version = version;
                }
                doc.force_full_sync = true;
            }
            Self::invalidate_doc_sync(
                &self.capability_support,
                &path,
                edit_seq.is_none().then_some(epoch),
            );
        }
        let pulls = self
            .clients_for(&path, &key)
            .map(|cs| document_pull_targets(cs.into_iter(), &path, &uri, &self.capability_support))
            .unwrap_or_default();
        spawn_document_pulls(pulls, self.diagnostics_tx.clone(), DOCUMENT_PULL_DEBOUNCE);
    }

    pub(super) fn store_semantic_cache(
        &self,
        path: PathBuf,
        seq: u64,
        legend: Arc<Vec<String>>,
        data: Vec<u32>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        if doc.language_by_hand
            || doc.last_seq != Some(seq)
            || doc.last_text.len() > crate::lsp::semantic_cache::MAX_CACHE_TEXT_BYTES
        {
            return;
        }
        let text = doc.last_text.clone();
        tokio::task::spawn_blocking(move || {
            crate::lsp::semantic_cache::store(&path, &text, &legend, &data);
        });
    }

    pub(super) async fn save_doc(&mut self, path: PathBuf, text: String) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let key: ClientKey = doc.client_key();
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        // Only the servers that asked for saves (#854): ruff advertises no
        // `save` and warns "no handler" on every notification it is sent.
        let arcs: Vec<(String, Arc<TokioMutex<LspClient>>, SaveNotify)> =
            match self.clients_for(&path, &key) {
                Some(cs) => cs
                    .iter()
                    .filter(|c| c.save_notify != SaveNotify::Never)
                    .map(|c| (c.name.clone(), c.client.clone(), c.save_notify))
                    .collect(),
                None => return,
            };
        // The text is cloned only for a server that asks for it while another
        // still waits after it; the last one gets the buffer itself.
        let mut wanting = arcs
            .iter()
            .filter(|(_, _, notify)| *notify == SaveNotify::WithText)
            .count();
        let mut text = Some(text);
        for (name, client_arc, notify) in arcs {
            let text = if notify == SaveNotify::WithText {
                wanting -= 1;
                if wanting == 0 {
                    text.take()
                } else {
                    text.clone()
                }
            } else {
                None
            };
            let mut client = client_arc.lock().await;
            if let Err(e) = client.did_save(uri.clone(), text) {
                log_file::log(&format!("lsp[{name}] did_save failed: {e}"));
            }
        }
    }

    pub(super) async fn close_doc(&mut self, path: PathBuf) {
        self.abort_decorations_for(&path);
        let Some(doc) = self.docs.remove(&path) else {
            return;
        };
        if let Ok(mut support) = self.capability_support.lock() {
            support.document_servers.remove(&path);
            support.document_clients.remove(&path);
            support.document_roots.remove(&path);
            support
                .document_next_versions
                .insert(path.clone(), doc.version.saturating_add(1));
            if let Some(state) = support.document_versions.get_mut(&path) {
                if state.queued_seq.is_none() && state.untracked_epoch.is_none() {
                    support.document_versions.remove(&path);
                } else {
                    state.wire_version = None;
                    state.synced_seq = None;
                }
            }
            support.document_languages.remove(&path);
        }
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let key: ClientKey = doc.client_key();
        let arcs: Vec<(String, Arc<TokioMutex<LspClient>>)> = match self.clients_for(&path, &key) {
            Some(cs) => cs
                .iter()
                .map(|c| (c.name.clone(), c.client.clone()))
                .collect(),
            None => return,
        };
        for (name, client_arc) in arcs {
            let mut client = client_arc.lock().await;
            if let Err(e) = client.did_close(uri.clone()) {
                log_file::log(&format!("lsp[{name}] did_close failed: {e}"));
            }
        }
        for managed in self.clients_for(&path, &key).into_iter().flatten() {
            managed.semantic_prev.lock().await.remove(&path);
        }
        // A pulled set describes an open buffer (#866): withdraw it, and
        // drop the generation so a pull still in flight stands down. A
        // server that also reports per workspace keeps covering the closed
        // file through that pull, so its rows stay.
        for managed in self.clients_for(&path, &key).into_iter().flatten() {
            if !managed.supports_document_diagnostics {
                continue;
            }
            managed
                .document_pull_generations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&path);
            if !managed.supports_workspace_diagnostics {
                let _ = self.diagnostics_tx.send_to_ui(DiagnosticsUpdate {
                    path: path.clone(),
                    server: managed.name.clone(),
                    diagnostics: Vec::new(),
                    pulled: true,
                });
            }
        }
    }

    /// `workspace/didChangeWatchedFiles` fan-out (#908): each server gets
    /// the changes its watchers cover, less the documents it has open, which
    /// reach it through didChange. Existence is read here, off the UI
    /// thread, so a file that is gone by now goes out as deleted.
    pub(super) fn did_change_watched_files(
        &mut self,
        changes: Vec<(PathBuf, lsp_types::FileChangeType)>,
    ) {
        let changes: Vec<_> = changes
            .into_iter()
            .map(|(path, typ)| match path.exists() {
                true => (path, typ),
                false => (path, lsp_types::FileChangeType::DELETED),
            })
            .collect();
        for ((lang, root), clients) in &self.clients {
            let closed: Arc<Vec<_>> = Arc::new(
                changes
                    .iter()
                    .filter(|(path, _)| {
                        !self
                            .docs
                            .get(path)
                            .is_some_and(|d| d.server_language == *lang && d.project_root == *root)
                    })
                    .cloned()
                    .collect(),
            );
            if closed.is_empty() {
                continue;
            }
            for c in clients {
                let (name, client, closed) = (c.name.clone(), c.client.clone(), closed.clone());
                tokio::spawn(async move {
                    if let Err(e) = client.lock().await.did_change_watched_files(&closed) {
                        log_file::log(&format!("lsp[{name}] didChangeWatchedFiles error: {e}"));
                    }
                });
            }
        }
    }
}

/// Whether a server asked for `textDocument/didSave`, and with the saved
/// text or without it (#854).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SaveNotify {
    /// Not asked for, so not sent: ruff advertises no `save` and warns "no
    /// handler" on every Ctrl+S that reaches it.
    Never,
    /// Sent bare; the server re-reads the file (rust-analyzer's `save: {}`).
    WithoutText,
    /// Sent carrying the text, for `save: { includeText: true }`.
    WithText,
}

/// Read [`SaveNotify`] off a server's `textDocumentSync` capability (#854).
///
/// The options form says it outright: `save` present asks for the
/// notification, absent asks for none ("if omitted the notification should
/// not be sent"), and `includeText` asks for the text. The bare
/// `TextDocumentSyncKind` number predates `save`, and VS Code, Neovim and
/// Helix all read a kind other than `None` as "saves, without the text"
/// (LSP issue #288). croft does the same, so a server that picked the old
/// form keeps hearing about saves as it does in every other editor.
///
/// Dynamic registration is not consulted because croft declares none: with
/// `synchronization.dynamicRegistration` false rust-analyzer advertises
/// `save: {}` here instead of registering it later, which is what keeps its
/// check-on-save running.
pub(super) fn save_notify_of(sync: &Option<lsp_types::TextDocumentSyncCapability>) -> SaveNotify {
    use lsp_types::{TextDocumentSyncCapability as Sync, TextDocumentSyncSaveOptions as Save};
    match sync {
        Some(Sync::Options(options)) => match &options.save {
            Some(Save::SaveOptions(save)) if save.include_text == Some(true) => {
                SaveNotify::WithText
            }
            Some(Save::SaveOptions(_)) | Some(Save::Supported(true)) => SaveNotify::WithoutText,
            Some(Save::Supported(false)) | None => SaveNotify::Never,
        },
        Some(Sync::Kind(kind)) if *kind != lsp_types::TextDocumentSyncKind::NONE => {
            SaveNotify::WithoutText
        }
        Some(Sync::Kind(_)) | None => SaveNotify::Never,
    }
}

#[cfg(test)]
mod incremental_change_tests {
    use super::*;

    fn apply_lsp_edit(old: &str, range: lsp_types::Range, replacement: &str) -> String {
        let pos_to_byte = |text: &str, pos: Position| -> usize {
            let mut cur_line = 0u32;
            let mut line_start = 0usize;
            for (idx, b) in text.bytes().enumerate() {
                if cur_line == pos.line {
                    break;
                }
                if b == b'\n' {
                    cur_line += 1;
                    line_start = idx + 1;
                }
            }
            let mut utf16 = 0u32;
            for (off, ch) in text[line_start..].char_indices() {
                if utf16 == pos.character {
                    return line_start + off;
                }
                utf16 += ch.len_utf16() as u32;
            }
            line_start + text[line_start..].len()
        };
        let s = pos_to_byte(old, range.start);
        let e = pos_to_byte(old, range.end);
        let mut out = String::with_capacity(old.len() - (e - s) + replacement.len());
        out.push_str(&old[..s]);
        out.push_str(replacement);
        out.push_str(&old[e..]);
        out
    }

    #[test]
    fn incremental_noop_returns_none() {
        assert!(compute_incremental_change("hello\nworld", "hello\nworld").is_none());
    }

    #[test]
    fn incremental_single_char_insert_and_delete() {
        let old = "fn main() {\n    let x = 1;\n}\n";
        let new = "fn main() {\n    let xy = 1;\n}\n";
        let (range, text) = compute_incremental_change(old, new).unwrap();
        assert_eq!(range.start, Position::new(1, 9));
        assert_eq!(range.end, Position::new(1, 9));
        assert_eq!(text, "y");
        assert_eq!(apply_lsp_edit(old, range, &text), new);

        let (del_range, del_text) = compute_incremental_change(new, old).unwrap();
        assert_eq!(del_range.start, Position::new(1, 9));
        assert_eq!(del_range.end, Position::new(1, 10));
        assert_eq!(del_text, "");
        assert_eq!(apply_lsp_edit(new, del_range, &del_text), old);
    }

    #[test]
    fn incremental_multiline_replace() {
        let old = "line0\nline1\nline2\nline3\n";
        let new = "line0\nalpha\nbeta\ngamma\nline3\n";
        let (range, text) = compute_incremental_change(old, new).unwrap();
        assert_eq!(apply_lsp_edit(old, range, &text), new);
    }

    #[test]
    fn incremental_utf16_surrogate_pair_positions() {
        let old = "let s = \"🦀a\";\nnext\n";
        let new = "let s = \"🦀b\";\nnext\n";
        let (range, text) = compute_incremental_change(old, new).unwrap();
        // `let s = "` is 9 UTF-16 units; `🦀` is 2 UTF-16 units -> col 11.
        assert_eq!(range.start, Position::new(0, 11));
        assert_eq!(range.end, Position::new(0, 12));
        assert_eq!(text, "b");
        assert_eq!(apply_lsp_edit(old, range, &text), new);

        // Editing the multi-byte emoji itself must align on char boundaries.
        let new_emoji = "let s = \"🚀a\";\nnext\n";
        let (erange, etext) = compute_incremental_change(old, new_emoji).unwrap();
        assert_eq!(erange.start, Position::new(0, 9));
        assert_eq!(erange.end, Position::new(0, 11));
        assert_eq!(etext, "🚀");
        assert_eq!(apply_lsp_edit(old, erange, &etext), new_emoji);
    }

    #[test]
    fn line_incremental_matches_full_diff_across_ascii_and_utf16() {
        let doc = "fn main() {\n    let s = \"🦀a\";\n}\n";
        let (s, e) = line_byte_range(doc, 1).unwrap();
        assert_eq!(&doc[s..e], "    let s = \"🦀a\";");

        let cases = [
            "    let s = \"🦀b\";",
            "    let s = \"🚀a\";",
            "    let s = \"🦀ab\";",
            "",
            "    let s = \"🦀a\"; // comment",
        ];
        for new_line in cases {
            let mut expected = doc.to_string();
            expected.replace_range(s..e, new_line);

            let (line_range, line_text) =
                compute_line_incremental_change(1, &doc[s..e], new_line).unwrap();
            let (full_range, full_text) = compute_incremental_change(doc, &expected).unwrap();
            assert_eq!(line_range, full_range);
            assert_eq!(line_text, full_text);
            assert_eq!(apply_lsp_edit(doc, line_range, &line_text), expected);
        }
        assert!(compute_line_incremental_change(1, &doc[s..e], &doc[s..e]).is_none());
        assert!(line_byte_range(doc, 99).is_none());
    }
}

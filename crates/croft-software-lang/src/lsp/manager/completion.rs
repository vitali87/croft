//! Completion and its kin: completion lists and resolving an item, trigger characters,
//! signature help, and inline (ghost text) completion.

use super::*;
use crate::idle_wait::SendToUi;

#[derive(Debug, Clone, Default)]
pub struct CompletionItem {
    pub label: String,
    pub detail: Option<String>,
    pub insert_text: Option<String>,
    pub filter_text: Option<String>,
    /// Server ordering key, falling back to the label. Local suggestions
    /// leave this empty to retain their proximity or snippet order.
    pub sort_text: Option<String>,
    pub deprecated: bool,
    pub preselect: bool,
    pub kind: Option<CompletionItemKind>,
    /// The `insert_text` is a snippet body (`$1`/`$0` tab stops) rather than
    /// literal text: an LSP item with `insertTextFormat: Snippet`, or a user
    /// snippet injected into the popup. The app expands it through the editor's
    /// snippet engine on accept instead of inserting it verbatim.
    pub is_snippet: bool,
    /// The server's own edit for this item (`textEdit`; for an insert/
    /// replace edit, its insert range), UTF-16 columns. It can reach back
    /// before the typed word (TypeScript's `?.foo` replaces the `.`), which
    /// replacing the word alone got wrong.
    pub text_edit: Option<TextSpanEdit>,
    /// `additionalTextEdits`: an auto-import or `#include` elsewhere in the
    /// file, applied along with the item.
    pub additional_edits: Vec<TextSpanEdit>,
    /// The item's documentation, Markdown or plain text as the server sent
    /// it, for the popup's details pane (#1527).
    pub documentation: Option<lsp_types::MarkupContent>,
    /// The item as the server listed it, `data` and all, when the server
    /// resolves items lazily and the list left its imports out (#928):
    /// vtsls sends an auto-import only from `completionItem/resolve`, which
    /// the accept sends this back for.
    pub resolve: Option<Arc<ListedItem>>,
}

/// A completion item kept whole for `completionItem/resolve` (#928), with
/// the server that listed it. The resolve goes back to that server: a
/// sibling that finished installing after the list opened can sort ahead
/// of it (#1119), and that sibling does not know the item's `data`.
#[derive(Debug, Default)]
pub struct ListedItem {
    pub server: String,
    pub item: lsp_types::CompletionItem,
}

/// A completion reply. A `completionItem/resolve` reply is one too, its
/// single item the resolved one (#928).
#[derive(Debug)]
pub struct CompletionResult {
    pub request_id: u64,
    pub path: PathBuf,
    pub items: Vec<CompletionItem>,
    /// The server capped the list (`isIncomplete`): typing on must ask it
    /// again rather than only filter these items (#1529).
    pub is_incomplete: bool,
}

/// Why a completion is asked for, sent as the request's `context`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionTrigger {
    /// Ctrl+Space, or a word begun with quick suggestions on (#929).
    Invoked,
    /// A character the server lists in `triggerCharacters` was typed
    /// (#929): TypeScript's `"` and `/` in an import path, `.` for members.
    Character(char),
    /// Re-asking because the last list was incomplete (#1529).
    Incomplete,
}

/// One callable signature for the Signature Help popup, normalised off the LSP
/// `SignatureInformation` so the widget never touches lsp-types. `active_param`
/// is the (start, end) char range within `label` to bold (the parameter the
/// caret currently sits in), already resolved against the active signature.
#[derive(Clone, Debug, Default)]
pub struct SignatureInfo {
    pub label: String,
    pub active_param: Option<(usize, usize)>,
    pub parameter_doc: Option<lsp_types::MarkupContent>,
    pub documentation: Option<lsp_types::MarkupContent>,
}

/// The original result is returned to its own server on a retrigger. It
/// carries parameter labels and offsets the abbreviated view does not.
#[derive(Clone, Debug)]
pub struct SignatureSource {
    pub(super) server: String,
    pub(super) help: Arc<lsp_types::SignatureHelp>,
}

impl SignatureSource {
    pub(super) fn context(
        &self,
        server: &str,
        selected: usize,
    ) -> Option<lsp_types::SignatureHelpContext> {
        if self.server != server || selected >= self.help.signatures.len() {
            return None;
        }
        let mut help = (*self.help).clone();
        help.active_signature = Some(selected as u32);
        help.active_parameter = help.signatures[selected]
            .active_parameter
            .or(help.active_parameter);
        Some(lsp_types::SignatureHelpContext {
            trigger_kind: lsp_types::SignatureHelpTriggerKind::CONTENT_CHANGE,
            trigger_character: None,
            is_retrigger: true,
            active_signature_help: Some(help),
        })
    }
}

#[derive(Debug)]
pub struct SignatureHelpResult {
    pub request_id: u64,
    pub path: PathBuf,
    pub signatures: Vec<SignatureInfo>,
    pub active_signature: usize,
    pub source: Option<SignatureSource>,
}

/// One `textDocument/inlineCompletion` answer (LSP 3.18, #607): the
/// server's first suggestion, or `None` when it had nothing or failed.
#[derive(Debug)]
pub struct InlineCompletionResult {
    pub request_id: u64,
    pub item: Option<InlineItem>,
}

/// An inline completion as plain text, and the UTF-16 span
/// `(start_line, start_char, end_line, end_char)` it replaces when the
/// server gave one.
#[derive(Debug, PartialEq, Eq)]
pub struct InlineItem {
    pub text: String,
    pub range: Option<(u32, u32, u32, u32)>,
}

impl LspManager {
    /// Ask for completions at a UTF-16 position, saying why: a re-ask as
    /// the user types into a list the server marked incomplete (#1529), or
    /// a typed trigger character (#929).
    pub fn request_completion(
        &mut self,
        path: PathBuf,
        line: u32,
        character: u32,
        trigger: CompletionTrigger,
    ) -> u64 {
        self.send_request(|request_id| Cmd::RequestCompletion {
            request_id,
            path,
            line,
            character,
            trigger,
        })
    }

    /// Ask the server that listed `item` for the rest of it (#928). The
    /// reply comes through [`Self::drain_completion`] with this id, its one
    /// item the resolved one, or none when the server failed.
    pub fn request_completion_resolve(&mut self, path: PathBuf, item: Arc<ListedItem>) -> u64 {
        self.send_request(|request_id| Cmd::ResolveCompletion {
            request_id,
            path,
            item,
        })
    }

    pub fn drain_completion(&self) -> Option<CompletionResult> {
        self.replies.completion.try_recv().ok()
    }

    pub fn request_signature_help(
        &mut self,
        path: PathBuf,
        line: u32,
        character: u32,
        previous: Option<(SignatureSource, usize)>,
    ) -> u64 {
        self.send_request(|request_id| Cmd::RequestSignatureHelp {
            request_id,
            path,
            line,
            character,
            previous,
        })
    }

    pub fn drain_signature_help(&self) -> Option<SignatureHelpResult> {
        self.replies.signature_help.try_recv().ok()
    }

    /// Ask the server that offers inline completions for ghost text at the
    /// caret (#607). Returns the id the reply echoes; no reply arrives for a
    /// document no such server has.
    pub fn request_inline_completion(&mut self, path: PathBuf, line: u32, character: u32) -> u64 {
        self.send_request(|request_id| Cmd::RequestInlineCompletion {
            request_id,
            path,
            line,
            character,
        })
    }

    pub fn drain_inline_completion(&self) -> Option<InlineCompletionResult> {
        self.replies.inline_completion.try_recv().ok()
    }

    /// Test hook: deliver `result` as if a server had answered.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn push_inline_completion_for_test(&self, result: InlineCompletionResult) {
        let _ = self.reply_test_tx.inline_completion.send(result);
    }

    /// Whether a running server at `path`'s project root offers inline
    /// completions (#607), so the app asks it rather than a model.
    pub fn document_offers_inline_completion(&self, path: &Path) -> bool {
        self.capability_support.lock().is_ok_and(|support| {
            let Some(lang) = support
                .document_languages
                .get(path)
                .copied()
                .or_else(|| path_to_language(path))
            else {
                return false;
            };
            support.document_roots.get(path).is_some_and(|root| {
                support
                    .inline_completion
                    .contains(&(self.server_language(lang), root.clone()))
            })
        })
    }

    /// Test hook: `path` is open at its directory, whose servers offer
    /// inline completions, unstarted.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_inline_completion_for_test(&self, path: &Path) {
        let Some(lang) = path_to_language(path) else {
            return;
        };
        let root = path.parent().unwrap_or(path).to_path_buf();
        if let Ok(mut support) = self.capability_support.lock() {
            support
                .document_roots
                .insert(path.to_path_buf(), root.clone());
            support
                .inline_completion
                .insert((self.server_language(lang), root));
        }
    }

    /// The characters that ask for completions as they are typed in
    /// `path` (#929): the `triggerCharacters` of the completion server at
    /// the file's project root, empty when it lists none. `None` while the
    /// file is open on no running server that completes, where nothing
    /// typed asks.
    pub fn completion_triggers(&self, path: &Path) -> Option<String> {
        let support = self.capability_support.lock().ok()?;
        let lang = support
            .document_languages
            .get(path)
            .copied()
            .or_else(|| path_to_language(path))?;
        let root = support.document_roots.get(path)?.clone();
        support
            .completion_triggers
            .get(&(self.server_language(lang), root))
            .cloned()
    }

    /// Test hook: `path` is open at its directory, whose completion server
    /// lists `triggers`, unstarted.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_completion_triggers_for_test(&self, path: &Path, triggers: &str) {
        let Some(lang) = path_to_language(path) else {
            return;
        };
        let root = path.parent().unwrap_or(path).to_path_buf();
        if let Ok(mut support) = self.capability_support.lock() {
            support
                .document_roots
                .insert(path.to_path_buf(), root.clone());
            support
                .completion_triggers
                .insert((self.server_language(lang), root), triggers.to_string());
        }
    }
}

impl WorkerState {
    pub(super) async fn request_completion(
        &mut self,
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        trigger: CompletionTrigger,
        tx: &std_mpsc::Sender<CompletionResult>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let lang = doc.language;
        let key = doc.client_key();
        // Re-probe so a server installed since the file was opened (e.g. the
        // managed vtsls finishing its lazy background install) is picked up
        // without reopening the file. Cheap once the list is non-empty.
        self.ensure_clients(key.0, &key.1).await;
        let Some(clients) = self.clients.get(&key) else {
            return;
        };
        let servers = select_clients(clients, |c| c.supports_completion)
            .into_iter()
            .map(|c| (c.name.clone(), c.client.clone()))
            .collect::<Vec<_>>();
        if servers.is_empty() {
            log_file::log(&format!(
                "completion request id={request_id} dropped: no client advertises completion_provider for {lang:?}"
            ));
            let _ = tx.send_to_ui(CompletionResult {
                request_id,
                path,
                items: Vec::new(),
                is_incomplete: false,
            });
            return;
        };
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let tx = tx.clone();
        log_file::log(&format!(
            "completion request id={request_id} path={} line={line} char={character} trigger={trigger:?}",
            path.display()
        ));
        tokio::spawn(async move {
            // Each ListedItem keeps its own server for completionItem/resolve.
            // Keep registry order even when the additional server replies first.
            let batches = futures::future::join_all(servers.into_iter().map(|(server_name, client_arc)| {
                let uri = uri.clone();
                async move {
            let (mut client, resolves) = {
                let client = client_arc.lock().await;
                let options = client.capabilities().completion_provider.as_ref();
                let resolves = options.and_then(|o| o.resolve_provider) == Some(true);
                (client.requests(), resolves)
            };
            let resp = client.completion(uri, line, character, trigger).await;
            drop(client);
            let convert = |item| listed_item(item, &server_name, resolves);
            let (is_incomplete, items): (Option<bool>, Vec<CompletionItem>) = match resp {
                Ok(Some(CompletionResponse::Array(items))) => {
                    (None, items.into_iter().map(convert).collect())
                }
                Ok(Some(CompletionResponse::List(list))) => (
                    Some(list.is_incomplete),
                    list.items.into_iter().map(convert).collect(),
                ),
                Ok(None) => (None, Vec::new()),
                Err(e) => {
                    log_file::log(&format!("lsp[{server_name}] completion error: {e}"));
                    (None, Vec::new())
                }
            };
            let preview: Vec<&str> = items.iter().take(200).map(|i| i.label.as_str()).collect();
            let sample: Vec<String> = items
                .iter()
                .take(5)
                .map(|i| {
                    format!(
                        "{{label={:?} kind={:?} detail={:?} filter_text={:?} insert_text={:?}}}",
                        i.label, i.kind, i.detail, i.filter_text, i.insert_text
                    )
                })
                .collect();
            log_file::log(&format!(
                "completion response id={request_id} server={server_name} is_incomplete={is_incomplete:?} count={} labels={:?}",
                items.len(),
                preview
            ));
            if !sample.is_empty() {
                log_file::log(&format!(
                    "completion response id={request_id} server={server_name} sample={sample:?}"
                ));
            }
                    (is_incomplete == Some(true), items)
                }
            })).await;
            let mut items = Vec::new();
            let mut is_incomplete = false;
            for (incomplete, batch) in batches {
                is_incomplete |= incomplete;
                items.extend(batch);
            }
            let _ = tx.send_to_ui(CompletionResult {
                request_id,
                path,
                items,
                is_incomplete,
            });
        });
    }

    /// Send `completionItem/resolve` to the server that listed the item
    /// (#928), and its answer back as a one-item completion reply, with no
    /// item when the server failed. Not the server that completes first now:
    /// a sibling installed since the list opened can sort ahead (#1119).
    pub(super) async fn resolve_completion(
        &mut self,
        request_id: u64,
        path: PathBuf,
        item: Arc<ListedItem>,
        tx: &std_mpsc::Sender<CompletionResult>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let key = doc.client_key();
        let Some(client_arc) = self
            .clients
            .get(&key)
            .and_then(|clients| clients.iter().find(|c| c.name == item.server))
            .map(|c| c.client.clone())
        else {
            log_file::log(&format!(
                "completion_resolve id={request_id} dropped: lsp[{}] that listed the item is not running",
                item.server
            ));
            return;
        };
        let server_name = item.server.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut client = client_arc.lock().await.requests();
            let items = match client.completion_resolve(item.item.clone()).await {
                Ok(item) => vec![into_item(item)],
                Err(e) => {
                    log_file::log(&format!(
                        "lsp[{server_name}] completion_resolve error: {e:#}"
                    ));
                    Vec::new()
                }
            };
            let _ = tx.send_to_ui(CompletionResult {
                request_id,
                path,
                items,
                is_incomplete: false,
            });
        });
    }

    pub(super) async fn request_signature_help(
        &mut self,
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        previous: Option<(SignatureSource, usize)>,
        tx: &std_mpsc::Sender<SignatureHelpResult>,
    ) {
        let Some(doc) = self.docs.get(&path) else {
            return;
        };
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        let Some(clients) = self.clients.get(&key) else {
            return;
        };
        // Every server that advertises the capability, in registration order.
        // Some servers (e.g. Astral's `ty`) advertise `signatureHelpProvider`
        // but return nothing, so we try each in turn and take the FIRST that
        // actually answers, rather than stopping at an empty stub.
        let candidates: Vec<(String, Arc<TokioMutex<LspClient>>)> = clients
            .iter()
            .filter(|c| c.supports_signature_help)
            .map(|c| (c.name.clone(), c.client.clone()))
            .collect();
        if candidates.is_empty() {
            let lang = key.0;
            log_file::log(&format!(
                "signatureHelp request id={request_id} dropped: no client advertises signature_help_provider for {lang:?}"
            ));
            let _ = tx.send_to_ui(SignatureHelpResult {
                request_id,
                path,
                signatures: Vec::new(),
                active_signature: 0,
                source: None,
            });
            return;
        }
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let tx = tx.clone();
        let path_clone = path.clone();
        log_file::log(&format!(
            "signatureHelp request id={request_id} servers={:?} line={line} char={character}",
            candidates
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
        ));
        tokio::spawn(async move {
            let mut signatures = Vec::new();
            let mut active_signature = 0;
            let mut source = None;
            for (name, client_arc) in &candidates {
                let mut client = client_arc.lock().await.requests();
                let context = previous
                    .as_ref()
                    .and_then(|(p, index)| p.context(name, *index));
                let resp = client
                    .signature_help(uri.clone(), line, character, context)
                    .await;
                drop(client);
                let (sigs, active) = match resp {
                    Ok(Some(help)) => {
                        if !help.signatures.is_empty() {
                            source = Some(SignatureSource {
                                server: name.clone(),
                                help: Arc::new(help.clone()),
                            });
                        }
                        normalise_signature_help(help)
                    }
                    Ok(None) => (Vec::new(), 0),
                    Err(e) => {
                        log_file::log(&format!("lsp[{name}] signatureHelp error: {e}"));
                        (Vec::new(), 0)
                    }
                };
                log_file::log(&format!(
                    "signatureHelp response id={request_id} server={name} count={}",
                    sigs.len()
                ));
                if !sigs.is_empty() {
                    signatures = sigs;
                    active_signature = active;
                    break;
                }
            }
            let _ = tx.send_to_ui(SignatureHelpResult {
                request_id,
                path: path_clone,
                signatures,
                active_signature,
                source,
            });
        });
    }

    /// Inline completion at the caret (#607). Silent on every early-out,
    /// like linked editing: the app asks once per caret and edit, and a
    /// request left unanswered is simply replaced by the next one.
    pub(super) async fn request_inline_completion(
        &mut self,
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        tx: &std_mpsc::Sender<InlineCompletionResult>,
    ) {
        let Ok((server_name, client_arc)) = self
            .pick_server(&path, |c| c.supports_inline_completion)
            .await
        else {
            return;
        };
        let Ok(uri) = Url::from_file_path(&path) else {
            return;
        };
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut client = client_arc.lock().await.requests();
            let resp = client.inline_completion(uri, line, character).await;
            drop(client);
            let item = match resp {
                Ok(Some(answer)) => first_inline_item(answer),
                Ok(None) => None,
                Err(e) => {
                    log_file::log(&format!("lsp[{server_name}] inlineCompletion error: {e:#}"));
                    None
                }
            };
            let _ = tx.send_to_ui(InlineCompletionResult { request_id, item });
        });
    }
}

fn doc_content(doc: lsp_types::Documentation) -> lsp_types::MarkupContent {
    match doc {
        lsp_types::Documentation::String(value) => lsp_types::MarkupContent {
            kind: MarkupKind::PlainText,
            value,
        },
        lsp_types::Documentation::MarkupContent(content) => content,
    }
}

pub(super) fn into_item(item: lsp_types::CompletionItem) -> CompletionItem {
    let is_snippet = item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET);
    let text_edit = item.text_edit.as_ref().map(|te| match te {
        lsp_types::CompletionTextEdit::Edit(e) => text_edit_to_span(e),
        lsp_types::CompletionTextEdit::InsertAndReplace(e) => text_edit_to_span(&TextEdit {
            range: e.insert,
            new_text: e.new_text.clone(),
        }),
    });
    let additional_edits = item
        .additional_text_edits
        .iter()
        .flatten()
        .map(text_edit_to_span)
        .collect();
    let documentation = item.documentation.map(doc_content);
    // A server that puts the signature only in `labelDetails` (#1527)
    // still gets it shown: its `detail` (the suffix after the label, often
    // the parameter list) then its `description` (a qualifier), both kept.
    let detail = item.detail.or_else(|| {
        item.label_details.and_then(|l| {
            let parts: Vec<String> = [l.detail, l.description]
                .into_iter()
                .flatten()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        })
    });
    CompletionItem {
        sort_text: Some(item.sort_text.unwrap_or_else(|| item.label.clone())),
        deprecated: item.deprecated == Some(true)
            || item
                .tags
                .as_ref()
                .is_some_and(|tags| tags.contains(&lsp_types::CompletionItemTag::DEPRECATED)),
        preselect: item.preselect == Some(true),
        label: item.label,
        detail,
        documentation,
        insert_text: item.insert_text,
        filter_text: item.filter_text,
        kind: item.kind,
        is_snippet,
        text_edit,
        additional_edits,
        resolve: None,
    }
}

/// [`into_item`] for an item of a list from `server`, kept whole for
/// `completionItem/resolve` when that server `resolves` items and the list
/// left its imports out (#928).
pub(super) fn listed_item(
    item: lsp_types::CompletionItem,
    server: &str,
    resolves: bool,
) -> CompletionItem {
    let imports = item.additional_text_edits.as_ref();
    let resolve = (resolves && imports.is_none_or(Vec::is_empty)).then(|| {
        Arc::new(ListedItem {
            server: server.to_string(),
            item: item.clone(),
        })
    });
    CompletionItem {
        resolve,
        ..into_item(item)
    }
}

/// The first inline completion with any text (#607), as plain text: a
/// snippet's placeholders become their defaults, since ghost text has no
/// tab stops. Its range is kept only when it stays on one line, as the
/// protocol requires.
pub(super) fn first_inline_item(answer: lsp_types::InlineCompletionResponse) -> Option<InlineItem> {
    let items = match answer {
        lsp_types::InlineCompletionResponse::Array(items) => items,
        lsp_types::InlineCompletionResponse::List(list) => list.items,
    };
    items.into_iter().find_map(|item| {
        let text = if item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET) {
            crate::snippets::parse_body(&item.insert_text, &|_| None).text
        } else {
            item.insert_text
        };
        let range = match item.range {
            Some(r) if r.start.line != r.end.line => return None,
            r => r.map(|r| (r.start.line, r.start.character, r.end.line, r.end.character)),
        };
        (!text.trim().is_empty()).then_some(InlineItem { text, range })
    })
}

/// Whether the server advertises `signatureHelpProvider`.
pub(super) fn signature_help_supported(cap: &Option<lsp_types::SignatureHelpOptions>) -> bool {
    cap.is_some()
}

/// The completion `triggerCharacters` a server lists (#929), as one string.
/// The protocol allows a longer trigger, but one key types one character,
/// so `->` is left out rather than read as `-` and `>`.
pub(super) fn completion_triggers_of(caps: &ServerCapabilities) -> String {
    let options = caps.completion_provider.as_ref();
    let triggers = options.and_then(|o| o.trigger_characters.as_deref());
    let single = |t: &&String| t.chars().count() == 1;
    let triggers = triggers.unwrap_or_default().iter().filter(single);
    triggers.map(String::as_str).collect()
}

/// Flatten an LSP `SignatureHelp` into the widget-facing [`SignatureInfo`]
/// list, resolving each parameter label to a (start, end) char range within
/// the signature label so the popup can bold the active parameter. The active
/// parameter is taken per-signature when set, else from the help-level field.
/// Convert offset pairs from UTF-16 before laying out the label.
pub(super) fn normalise_signature_help(
    help: lsp_types::SignatureHelp,
) -> (Vec<SignatureInfo>, usize) {
    use lsp_types::ParameterLabel;
    let help_active_param = help.active_parameter;
    let signatures: Vec<SignatureInfo> = help
        .signatures
        .into_iter()
        .map(|sig| {
            let active_idx = sig.active_parameter.or(help_active_param).unwrap_or(0) as usize;
            let parameter = sig
                .parameters
                .as_ref()
                .and_then(|params| params.get(active_idx));
            let active_param = parameter.and_then(|p| match &p.label {
                ParameterLabel::LabelOffsets([s, e]) => {
                    let start = crate::text_edit::utf16_to_char_col(&sig.label, *s);
                    let end = crate::text_edit::utf16_to_char_col(&sig.label, *e);
                    (start < end).then_some((start, end))
                }
                ParameterLabel::Simple(text) => {
                    // Search from the opening parenthesis, past earlier
                    // parameters so a repeated type or callee cannot win.
                    let mut offset = sig.label.find('(').map_or(0, |i| i + 1);
                    for earlier in sig.parameters.as_ref()?.iter().take(active_idx) {
                        match &earlier.label {
                            ParameterLabel::Simple(name) => {
                                if let Some(pos) = sig.label[offset..].find(name) {
                                    offset += pos + name.len();
                                }
                            }
                            ParameterLabel::LabelOffsets([_, e]) => {
                                let col = crate::text_edit::utf16_to_char_col(&sig.label, *e);
                                offset = crate::text_edit::char_byte(&sig.label, col);
                            }
                        }
                    }
                    let byte = sig.label[offset..]
                        .find(text)
                        .map(|i| i + offset)
                        .or_else(|| sig.label.find(text))?;
                    let start = sig.label[..byte].chars().count();
                    Some((start, start + text.chars().count()))
                }
            });
            SignatureInfo {
                label: sig.label.replace(['\r', '\n', '\t'], " "),
                active_param,
                parameter_doc: parameter
                    .and_then(|p| p.documentation.clone())
                    .map(doc_content),
                documentation: sig.documentation.map(doc_content),
            }
        })
        .collect();
    let active_signature =
        (help.active_signature.unwrap_or(0) as usize).min(signatures.len().saturating_sub(1));
    (signatures, active_signature)
}

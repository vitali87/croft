use super::settings;
use crate::idle_wait::SendToUi;
use std::ops::ControlFlow;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use async_lsp::concurrency::ConcurrencyLayer;
use async_lsp::panic::CatchUnwindLayer;
use async_lsp::router::Router;
use async_lsp::tracing::TracingLayer;
use async_lsp::{MainLoop, ServerSocket};
use lsp_types::DiagnosticSeverity as LspDiagnosticSeverity;
use lsp_types::notification::{LogMessage, Progress, PublishDiagnostics, ShowMessage};
use lsp_types::request::{SemanticTokensRefresh, WorkDoneProgressCreate};
use lsp_types::{
    ClientCapabilities, CodeAction, CodeActionContext, CodeActionParams, CodeActionResponse,
    CompletionContext, CompletionParams, CompletionResponse, CompletionTriggerKind,
    Diagnostic as LspDiagnostic, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DidSaveTextDocumentParams, DocumentFormattingParams,
    DocumentSymbolParams, DocumentSymbolResponse, ExecuteCommandParams, FormattingOptions,
    GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverParams, InitializeParams,
    InitializedParams, Location, PartialResultParams, Position, ProgressParamsValue, Range,
    ReferenceContext, ReferenceParams, RenameParams, SemanticTokensParams,
    SemanticTokensRangeParams, SemanticTokensRangeResult, SemanticTokensResult, ServerCapabilities,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, TextEdit, Url, VersionedTextDocumentIdentifier, WorkDoneProgress,
    WorkDoneProgressParams, WorkspaceEdit, WorkspaceFolder,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tower::ServiceBuilder;

use crate::ext_manifest::config::ServerConfig;
use crate::log_file;
use crate::lsp::manager::{
    CompletionTrigger, Diagnostic, DiagnosticSeverity, DiagnosticsUpdate, ServerEvent,
    ServerUpdate, message_is_shown,
};
use crate::lsp::watched_files::WatchedFiles;
use crate::output::{self, OutputLevel};

/// Map an LSP `window/{show,log}Message` severity to an OUTPUT channel level so
/// the panel colours a server's own messages the way it classified them.
fn msg_level(typ: lsp_types::MessageType) -> OutputLevel {
    use lsp_types::MessageType as MT;
    if typ == MT::ERROR {
        OutputLevel::Error
    } else if typ == MT::WARNING {
        OutputLevel::Warn
    } else if typ == MT::INFO {
        OutputLevel::Info
    } else {
        OutputLevel::Debug
    }
}

/// Classify a language-server stderr line by its tracing level token, so
/// rust-analyzer's WARN/ERROR lines (e.g. "overly long loop turn" during
/// cache priming) reach the OUTPUT panel with their real severity instead of
/// a blanket Info. The token sits near the start of a tracing-formatted line
/// (after an optional timestamp / opening bracket), so only the first few
/// words are inspected; anything unrecognised stays Info.
fn stderr_level(line: &str) -> OutputLevel {
    for word in line.split_whitespace().take(3) {
        match word.trim_matches(|c: char| !c.is_ascii_alphabetic()) {
            "ERROR" => return OutputLevel::Error,
            "WARN" | "WARNING" => return OutputLevel::Warn,
            "INFO" => return OutputLevel::Info,
            "DEBUG" | "TRACE" => return OutputLevel::Debug,
            _ => {}
        }
    }
    OutputLevel::Info
}

struct ClientState {
    name: String,
    // Set when the server sends `workspace/semanticTokens/refresh`. The app
    // polls and clears it, then re-pulls tokens for the visible editor(s).
    // rust-analyzer relies on this: it answers the first request from partial
    // syntax analysis, then sends refresh once the cargo/crate-graph analysis
    // resolves the richer type-aware tokens. (ty/basedpyright never send it.)
    semantic_refresh: Arc<AtomicBool>,
    // Same contract for `workspace/inlayHint/refresh`: the app polls and
    // clears it, then re-requests hints for the visible editor(s).
    inlay_refresh: Arc<AtomicBool>,
    // Same contract for `workspace/diagnostic/refresh` (#533): a server that
    // answers PULL diagnostics sends it when a project-wide change makes what
    // it last reported stale, and the app re-pulls the whole workspace.
    diagnostic_refresh: Arc<AtomicBool>,
    // Server-pushed `textDocument/publishDiagnostics` batches are normalised
    // and forwarded here; the manager owns the receiver and the app drains it.
    diagnostics_tx: std_mpsc::Sender<DiagnosticsUpdate>,
    // Server `$/progress` work-done updates (rust-analyzer indexing, etc.)
    // forwarded here for the status bar, with the `window/*` messages,
    // questions and documents the user should see (#1599).
    progress_tx: std_mpsc::Sender<ServerUpdate>,
    // Begin carries the progress title; Report/End don't, so the title is
    // remembered per progress token to keep the status line meaningful.
    progress_titles: std::collections::HashMap<String, String>,
    // The folder list this client answers `workspace/workspaceFolders`
    // with — the same list initialize carried. A server that saw the
    // workspaceFolders capability may re-query it at any time (LSP 3.6).
    workspace_folders: Vec<WorkspaceFolder>,
    /// Current settings shared with the notification sender.
    configuration: Arc<Mutex<serde_json::Value>>,
    // The globs this server registered for `workspace/didChangeWatchedFiles`
    // (#908), shared with the `LspClient` that forwards file events.
    watched: Arc<Mutex<WatchedFiles>>,
}

/// Join a work-done progress title with its optional message and percentage
/// into one compact status string (e.g. `Indexing 112/340 33%`).
pub fn compose_progress(title: &str, message: Option<&str>, percentage: Option<u32>) -> String {
    let mut out = title.to_string();
    if let Some(m) = message.filter(|m| !m.is_empty()) {
        out.push(' ');
        out.push_str(m);
    }
    if let Some(p) = percentage {
        out.push_str(&format!(" {p}%"));
    }
    out
}

fn progress_token_key(token: &lsp_types::ProgressToken) -> String {
    match token {
        lsp_types::NumberOrString::Number(n) => n.to_string(),
        lsp_types::NumberOrString::String(s) => s.clone(),
    }
}

impl ClientState {
    #[allow(clippy::too_many_arguments)]
    fn router(
        name: String,
        semantic_refresh: Arc<AtomicBool>,
        inlay_refresh: Arc<AtomicBool>,
        diagnostic_refresh: Arc<AtomicBool>,
        diagnostics_tx: std_mpsc::Sender<DiagnosticsUpdate>,
        progress_tx: std_mpsc::Sender<ServerUpdate>,
        workspace_folders: Vec<WorkspaceFolder>,
        watched: Arc<Mutex<WatchedFiles>>,
        configuration: Arc<Mutex<serde_json::Value>>,
    ) -> Router<Self> {
        let mut router = Router::new(ClientState {
            name,
            semantic_refresh,
            inlay_refresh,
            diagnostic_refresh,
            diagnostics_tx,
            progress_tx,
            progress_titles: std::collections::HashMap::new(),
            workspace_folders,
            watched,
            configuration,
        });
        router
            .request::<SemanticTokensRefresh, _>(|this, _params| {
                this.semantic_refresh.store(true, Ordering::Relaxed);
                log_file::log(&format!(
                    "lsp[{}] semanticTokens/refresh -> re-pull queued",
                    this.name
                ));
                std::future::ready(Ok(()))
            })
            // `workspace/inlayHint/refresh`: the server's hints changed for
            // reasons other than an edit (config reload, cross-file analysis);
            // acknowledge and queue a re-request, like the semantic flag above.
            .request::<lsp_types::request::InlayHintRefreshRequest, _>(|this, _params| {
                this.inlay_refresh.store(true, Ordering::Relaxed);
                log_file::log(&format!(
                    "lsp[{}] inlayHint/refresh -> re-request queued",
                    this.name
                ));
                std::future::ready(Ok(()))
            })
            // `workspace/diagnostic/refresh` (#533): the server's PULLED
            // diagnostics went stale for reasons other than an edit, so it
            // asks the client to re-pull the workspace. Acknowledge and raise
            // the flag; declining with METHOD_NOT_FOUND would leave the panel
            // showing the last answer indefinitely.
            .request::<lsp_types::request::WorkspaceDiagnosticRefresh, _>(|this, _params| {
                this.diagnostic_refresh.store(true, Ordering::Relaxed);
                log_file::log(&format!(
                    "lsp[{}] diagnostic/refresh -> workspace re-pull queued",
                    this.name
                ));
                std::future::ready(Ok(()))
            })
            // Servers (rust-analyzer) ask us to create a progress token before
            // streaming `$/progress`. Acknowledge it so the progress flows;
            // declining with METHOD_NOT_FOUND would suppress the indexing UI.
            .request::<WorkDoneProgressCreate, _>(|_this, _params| std::future::ready(Ok(())))
            // LSP 3.6 `workspace/workspaceFolders`: hand back the same
            // folder list initialize carried. Declining this (the old
            // unhandled_request fallback) told folder-aware servers the
            // list was unavailable and legally degraded them to
            // single-root behavior.
            .request::<lsp_types::request::WorkspaceFoldersRequest, _>(|this, _params| {
                std::future::ready(Ok(Some(this.workspace_folders.clone())))
            })
            // Reply in item order, including nulls for absent settings.
            // yaml-language-server requests several sections at startup.
            .request::<lsp_types::request::WorkspaceConfiguration, _>(|this, params| {
                let current = this.configuration.lock().unwrap_or_else(|e| e.into_inner());
                let values = params.items.into_iter()
                    .map(|item| settings::resolve_section(&current, item.section.as_deref()))
                    .collect();
                std::future::ready(Ok(values))
            })
            .request::<settings::SchemaContent, _>(|this, params| {
                let schema = (this.name == settings::JSON_SERVER)
                    .then(|| settings::builtin(&params)).flatten();
                async move {
                    let fail = |reason| async_lsp::ResponseError::new(
                        async_lsp::ErrorCode::REQUEST_FAILED, reason,
                    );
                    let name = schema.ok_or_else(|| fail(String::from("Unknown built-in schema")))?;
                    tokio::task::spawn_blocking(move || settings::fetch_schema(name))
                        .await.map_err(|e| fail(e.to_string()))?
                        .map_err(|e| fail(e.to_string()))
                }
            })
            // Watched files hold registered globs. Configuration changes
            // always reach the server, so registration needs no extra state.
            .request::<lsp_types::request::RegisterCapability, _>(|this, params| {
                let stored = this
                    .watched
                    .lock()
                    .is_ok_and(|mut w| w.register(&params.registrations));
                log_file::log(&format!(
                    "lsp[{}] registerCapability watched_files={stored}",
                    this.name
                ));
                // ESLint registers for folder changes. Each client has one
                // immutable project root, so its folder set never changes.
                let supported = params.registrations.iter().any(|r| matches!(r.method.as_str(),
                    "workspace/didChangeConfiguration" | "workspace/didChangeWorkspaceFolders"
                ));
                std::future::ready(match stored || supported {
                    true => Ok(()),
                    false => Err(async_lsp::ResponseError::new(
                        async_lsp::ErrorCode::METHOD_NOT_FOUND,
                        "only watched files, workspace folders and configuration changes can be registered",
                    )),
                })
            })
            .request::<lsp_types::request::UnregisterCapability, _>(|this, params| {
                if let Ok(mut w) = this.watched.lock() {
                    w.unregister(&params.unregisterations);
                }
                std::future::ready(Ok(()))
            })
            // `window/showMessageRequest` (#1599): the question goes to the
            // app's picker and the pick comes back as the answer. Logged
            // and kept in OUTPUT like a `showMessage`. Answering `null`
            // (dismissed, or the app is gone) is what the spec gives a
            // client that shows no actions.
            .request::<lsp_types::request::ShowMessageRequest, _>(|this, params| {
                log_file::log(&format!(
                    "lsp[{}] asks {:?}: {}",
                    this.name, params.typ, params.message
                ));
                output::push(&this.name, msg_level(params.typ), &params.message);
                let (reply, answer) = tokio::sync::oneshot::channel();
                let _ = this.progress_tx.send_to_ui(ServerUpdate {
                    server: this.name.clone(),
                    event: ServerEvent::Question {
                        text: params.message,
                        actions: params.actions.unwrap_or_default(),
                        reply,
                    },
                });
                async move { Ok(answer.await.ok().flatten()) }
            })
            // `window/showDocument` (#1599): a file to open at a range, or
            // a link for the browser. Success is the app's word that it was
            // shown; an app that is gone, or a file that would not open,
            // answers false. Focus moves unless the server says
            // `takeFocus: false`.
            .request::<lsp_types::request::ShowDocument, _>(|this, params| {
                log_file::log(&format!("lsp[{}] shows {}", this.name, params.uri));
                let (reply, shown) = tokio::sync::oneshot::channel();
                let _ = this.progress_tx.send_to_ui(ServerUpdate {
                    server: this.name.clone(),
                    event: ServerEvent::ShowDocument {
                        uri: params.uri,
                        external: params.external.unwrap_or(false),
                        take_focus: params.take_focus.unwrap_or(true),
                        selection: params.selection,
                        reply,
                    },
                });
                async move {
                    Ok(lsp_types::ShowDocumentResult {
                        success: shown.await.unwrap_or(false),
                    })
                }
            })
            // `workspace/applyEdit` (#1001): vtsls updates imports on file
            // rename and runs command-based refactors ("Move to a new file")
            // through this server-to-client request.
            .request::<lsp_types::request::ApplyWorkspaceEdit, _>(|this, params| {
                log_file::log(&format!(
                    "lsp[{}] workspace/applyEdit label={:?}",
                    this.name, params.label
                ));
                let (reply, applied) = tokio::sync::oneshot::channel();
                let _ = this.progress_tx.send_to_ui(ServerUpdate {
                    server: this.name.clone(),
                    event: ServerEvent::ApplyEdit {
                        label: params.label,
                        edit: params.edit,
                        reply,
                    },
                });
                async move {
                    match applied.await {
                        Ok(Ok(())) => Ok(lsp_types::ApplyWorkspaceEditResponse {
                            applied: true,
                            failure_reason: None,
                            failed_change: None,
                        }),
                        Ok(Err(reason)) => Ok(lsp_types::ApplyWorkspaceEditResponse {
                            applied: false,
                            failure_reason: Some(reason),
                            failed_change: None,
                        }),
                        Err(_) => Ok(lsp_types::ApplyWorkspaceEditResponse {
                            applied: false,
                            failure_reason: Some(String::from("workspace edit cancelled")),
                            failed_change: None,
                        }),
                    }
                }
            })
            .notification::<Progress>(|this, params| {
                let ProgressParamsValue::WorkDone(work) = params.value;
                let key = progress_token_key(&params.token);
                let message = match work {
                    WorkDoneProgress::Begin(b) => {
                        this.progress_titles.insert(key.clone(), b.title.clone());
                        Some(compose_progress(
                            &b.title,
                            b.message.as_deref(),
                            b.percentage,
                        ))
                    }
                    WorkDoneProgress::Report(r) => {
                        let title = this.progress_titles.get(&key).cloned().unwrap_or_default();
                        Some(compose_progress(&title, r.message.as_deref(), r.percentage))
                    }
                    WorkDoneProgress::End(_) => {
                        this.progress_titles.remove(&key);
                        None
                    }
                };
                let _ = this.progress_tx.send_to_ui(ServerUpdate {
                    server: this.name.clone(),
                    event: ServerEvent::Progress(message),
                });
                ControlFlow::Continue(())
            })
            .notification::<PublishDiagnostics>(|this, params| {
                log_file::log(&format!(
                    "lsp[{}] diagnostics for {}: {} item(s)",
                    this.name,
                    params.uri,
                    params.diagnostics.len()
                ));
                // Forward the normalised batch to the app. A non-file URI
                // (e.g. an untitled buffer) has no editor to paint, so skip it.
                if let Ok(path) = params.uri.to_file_path() {
                    let diagnostics = params
                        .diagnostics
                        .iter()
                        .map(|d| convert_diagnostic(&this.name, d))
                        .collect();
                    let _ = this.diagnostics_tx.send_to_ui(DiagnosticsUpdate {
                        path,
                        server: this.name.clone(),
                        diagnostics,
                        pulled: false,
                    });
                }
                ControlFlow::Continue(())
            })
            .notification::<ShowMessage>(|this, params| {
                log_file::log(&format!(
                    "lsp[{}] {:?}: {}",
                    this.name, params.typ, params.message
                ));
                output::push(&this.name, msg_level(params.typ), &params.message);
                if message_is_shown(params.typ, &params.message) {
                    let _ = this.progress_tx.send_to_ui(ServerUpdate {
                        server: this.name.clone(),
                        event: ServerEvent::Message {
                            level: params.typ,
                            text: params.message,
                        },
                    });
                }
                ControlFlow::Continue(())
            })
            .notification::<LogMessage>(|this, params| {
                log_file::log(&format!(
                    "lsp[{}] log {:?}: {}",
                    this.name, params.typ, params.message
                ));
                output::push(&this.name, msg_level(params.typ), &params.message);
                ControlFlow::Continue(())
            });
        router.unhandled_notification(|this, notif| {
            log_file::log(&format!(
                "lsp[{}] ignored notification {}",
                this.name, notif.method
            ));
            ControlFlow::Continue(())
        });
        router.unhandled_request(|this, req| {
            let method = req.method.clone();
            let name = this.name.clone();
            Box::pin(async move {
                log_file::log(&format!(
                    "lsp[{name}] declined unsupported request {method}"
                ));
                Err(async_lsp::ResponseError::new(
                    async_lsp::ErrorCode::METHOD_NOT_FOUND,
                    format!("No such method {method}"),
                ))
            })
        });
        router
    }
}

/// Normalise one LSP wire diagnostic into croft's `Diagnostic`. Severity
/// defaults to `Error` when the server omits it (the LSP spec says the client
/// may pick, and an unclassified problem is most safely shown as an error).
pub fn convert_diagnostic(server: &str, d: &lsp_types::Diagnostic) -> Diagnostic {
    let severity = match d.severity {
        Some(LspDiagnosticSeverity::WARNING) => DiagnosticSeverity::Warning,
        Some(LspDiagnosticSeverity::INFORMATION) => DiagnosticSeverity::Information,
        Some(LspDiagnosticSeverity::HINT) => DiagnosticSeverity::Hint,
        _ => DiagnosticSeverity::Error,
    };
    let tagged = |tag| d.tags.as_ref().is_some_and(|tags| tags.contains(&tag));
    Diagnostic {
        start_line: d.range.start.line,
        start_char: d.range.start.character,
        end_line: d.range.end.line,
        end_char: d.range.end.character,
        severity,
        message: d.message.clone(),
        tags: crate::lsp::manager::DiagnosticTags {
            unnecessary: tagged(lsp_types::DiagnosticTag::UNNECESSARY),
            deprecated: tagged(lsp_types::DiagnosticTag::DEPRECATED),
        },
        code: d
            .code
            .as_ref()
            .map(|code| crate::lsp::manager::DiagnosticCode {
                value: match code {
                    lsp_types::NumberOrString::Number(n) => n.to_string(),
                    lsp_types::NumberOrString::String(s) => s.clone(),
                },
                source: d.source.clone().filter(|s| !s.is_empty()),
                href: d.code_description.as_ref().map(|c| c.href.to_string()),
            }),
        origin: Some(std::sync::Arc::new(crate::lsp::manager::DiagnosticOrigin {
            server: server.to_string(),
            wire: d.clone(),
        })),
    }
}

/// `initialize` sent as raw JSON, so croft can declare the workspace-level
/// diagnostics capability under the name the SPEC gives it (#533).
///
/// `lsp-types` 0.95 names the field `diagnostic`, which serialises to
/// `workspace.diagnostic`. LSP 3.17 names it `workspace.diagnostics` - the
/// PLURAL is not a typo, it is the one capability the spec pluralises, and
/// `vscode-languageserver-node` registers it as
/// `CM.create('workspace.diagnostics.refreshSupport')`. A server that reads
/// the spec name therefore never sees croft's `refreshSupport` and never
/// sends `workspace/diagnostic/refresh`, which is a silent failure: the
/// pulled set simply never refreshes.
///
/// async-lsp's typed `initialize` is a thin wrapper over
/// `ServerSocket::request`, so sending the params as a `Value` costs nothing
/// but the serialise step.
enum RawInitialize {}

impl lsp_types::request::Request for RawInitialize {
    type Params = serde_json::Value;
    // Raw, because `lsp-types` 0.95 has no `typeHierarchyProvider` field and
    // would drop it (#613); the typed result is parsed from this value.
    type Result = serde_json::Value;
    const METHOD: &'static str = "initialize";
}

/// LSP `Color` with `f64` channels instead of `lsp-types` 0.95's `f32`, so
/// JSON numbers like `0.6` or `0.5019607843137255` round-trip verbatim through
/// `textDocument/documentColor` → `textDocument/colorPresentation` without
/// `f32` widening noise (`0.6000000238418579`, #1082).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WireColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}

/// `lsp_types::ColorInformation` with [`WireColor`] (`f64` channels, #1082).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WireColorInformation {
    pub range: Range,
    pub color: WireColor,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireColorPresentationParams {
    text_document: TextDocumentIdentifier,
    color: WireColor,
    range: Range,
}

enum DocumentColorF64 {}

impl lsp_types::request::Request for DocumentColorF64 {
    type Params = lsp_types::DocumentColorParams;
    type Result = Option<Vec<WireColorInformation>>;
    const METHOD: &'static str = "textDocument/documentColor";
}

enum ColorPresentationF64 {}

impl lsp_types::request::Request for ColorPresentationF64 {
    type Params = WireColorPresentationParams;
    type Result = Option<Vec<lsp_types::ColorPresentation>>;
    const METHOD: &'static str = "textDocument/colorPresentation";
}

/// A request `lsp-types` has no type for, sent and answered as raw JSON.
macro_rules! raw_request {
    ($name:ident, $method:literal) => {
        enum $name {}

        impl lsp_types::request::Request for $name {
            type Params = serde_json::Value;
            type Result = serde_json::Value;
            const METHOD: &'static str = $method;
        }
    };
}

raw_request!(RaExpandMacro, "rust-analyzer/expandMacro");
raw_request!(RaParentModule, "experimental/parentModule");
raw_request!(RaOpenCargoToml, "experimental/openCargoToml");
raw_request!(RaRebuildProcMacros, "rust-analyzer/rebuildProcMacros");
raw_request!(RaReloadWorkspace, "rust-analyzer/reloadWorkspace");

/// Whether a raw `initialize` result advertises `typeHierarchyProvider`
/// (#613): `true` or an options object, but not `false` or `null`.
fn advertises_type_hierarchy(init: &serde_json::Value) -> bool {
    match init.pointer("/capabilities/typeHierarchyProvider") {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => false,
        Some(_) => true,
    }
}

/// Declare the workspace diagnostics capability under BOTH names (#533).
///
/// The plural is what the spec and every client generated from its metamodel
/// read; the singular is what `lsp-types` emits and what the Rust servers
/// built on the same crate read. An unknown capability key is ignored by
/// definition, so carrying both costs one duplicated object and covers both
/// populations. Everything else in the params is untouched.
fn with_spec_workspace_diagnostics(mut params: serde_json::Value) -> serde_json::Value {
    let Some(workspace) = params
        .get_mut("capabilities")
        .and_then(|c| c.get_mut("workspace"))
        .and_then(|w| w.as_object_mut())
    else {
        return params;
    };
    if let Some(diagnostic) = workspace.get("diagnostic").cloned() {
        workspace.insert("diagnostics".to_string(), diagnostic);
    }
    params
}

/// The main loop task of a client still being started: aborted on drop
/// unless [`AbortUnlessKept::keep`] hands it to the finished client.
/// Otherwise a start that fails or is abandoned after the loop was spawned
/// drops the loop's `ServerSocket` while the loop runs on, and the loop
/// panics with "Sender is alive" (async-lsp lib.rs:621).
struct AbortUnlessKept(Option<tokio::task::JoinHandle<()>>);

impl AbortUnlessKept {
    fn keep(mut self) -> tokio::task::JoinHandle<()> {
        self.0.take().expect("kept once")
    }
}

impl Drop for AbortUnlessKept {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

pub struct LspClient {
    server: ServerSocket,
    /// A clone of `server` for requests; see [`LspRequests`].
    requests: LspRequests,
    capabilities: ServerCapabilities,
    /// See [`LspClient::supports_type_hierarchy`].
    type_hierarchy: bool,
    // Holds the process so kill_on_drop only fires when this client is
    // dropped, not when spawn() returns. Without this the server is
    // SIGKILLed mid-handshake and the mainloop reader sees EOF.
    child: Child,
    // The async-lsp MainLoop driving this client. Aborted on drop, before
    // `server` (its ServerSocket sender) is dropped, so the loop never polls
    // a closed event channel and panics with "Sender is alive" (lib.rs:553).
    mainloop_task: tokio::task::JoinHandle<()>,
    /// Set when the main loop ends: the server exited, crashed or was
    /// killed (the OOM killer picks language servers first, #694). The
    /// manager restarts the servers of a client that reports it.
    exited: Arc<AtomicBool>,
    name: &'static str,
    settings_base: serde_json::Value,
    configuration: Arc<Mutex<serde_json::Value>>,
    /// The server's registered watchers (#908), filled by the router.
    watched: Arc<Mutex<WatchedFiles>>,
}

/// Resolve a server command before the child starts (#1372):
/// - A path with directory components (absolute or relative) is kept verbatim.
/// - A bare command name is looked up ONLY in `extra_path` and the inherited
///   `PATH`, NEVER in the project's `.venv/bin`, so opening an untrusted
///   workspace with `.venv/bin/ty` cannot hijack a bare `ty` server binary.
///   The hit is made absolute: a relative `PATH` folder is checked from
///   croft's own folder, and the child runs in `workspace_root`, where the
///   same relative path would name another file or none.
fn resolve_server_program(
    command: &str,
    extra_path: &[std::path::PathBuf],
    inherited_path: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let path = Path::new(command);
    if path.is_absolute() || path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    let inherited = inherited_path
        .map(std::env::split_paths)
        .into_iter()
        .flatten();
    crate::proc::find::first_in(command, extra_path.iter().cloned().chain(inherited))
        .and_then(|program| std::path::absolute(program).ok())
}

/// Python language servers analyze against the selected interpreter or
/// local venv. Keep the exact executable path for the pyright family.
fn python_server_env(
    config: &ServerConfig,
    workspace_root: &Path,
) -> Option<crate::python_env::PythonLspEnv> {
    if config.language.lsp_id() != "python" {
        return None;
    }
    crate::python_env::lsp_env_for_root(workspace_root)
}

/// jdtls keeps its project index in a data directory that one process at a
/// time may use, and by default names it after the project folder alone. Two
/// projects both called `api` would share it and the second server would not
/// start, so name it after the whole path, unless the user chose one.
fn data_dir_args(config: &ServerConfig, workspace_root: &Path) -> Vec<std::ffi::OsString> {
    use sha2::Digest;
    use std::os::unix::ffi::OsStrExt;
    let program = Path::new(&config.command).file_name();
    if program != Some("jdtls".as_ref())
        || config
            .args
            .iter()
            .any(|a| a == "-data" || a.starts_with("-data="))
    {
        return Vec::new();
    }
    let key = sha2::Sha256::digest(workspace_root.as_os_str().as_bytes());
    let dir = crate::paths::croft_cache_dir()
        .join("jdtls")
        .join(format!("{key:x}"));
    vec!["-data".into(), dir.into()]
}

/// Environment for a spawned language server:
/// - `extra_path` (e.g. version-manager node dirs for JS/TS servers'
///   shebangs) goes ahead of `PATH`.
/// - The project `venv`, when there is one, is named by `VIRTUAL_ENV`,
///   which `ty` reads (#1372). Its `bin` folder stays OFF `PATH`: the
///   launcher looks programs up by name there (`#!/usr/bin/env node`, a
///   pyenv shim's `bash`), and a workspace's `.venv/bin/node` would run in
///   their place. The type checkers are told the python itself in their
///   settings ([`venv_settings`]).
fn configure_server_env(
    command: &mut Command,
    venv: Option<&Path>,
    extra_path: &[std::path::PathBuf],
) {
    if let Some(venv) = venv {
        command.env("VIRTUAL_ENV", venv);
    }
    if !extra_path.is_empty() {
        command.env("PATH", crate::lsp::install::prepend_paths(extra_path));
    }
}

/// Settings pointing a type checker at the selected Python interpreter
/// (#1372, #1373). ty reads `VIRTUAL_ENV`, but a system Python has none to
/// name, and ty then takes the project's `.venv` over the selection; its own
/// `environment.python` setting comes before both. pyright and basedpyright read `python.pythonPath` and run that
/// interpreter to find its packages; without it they run whichever
/// `python3` is on their `PATH`, which the venv is kept off. Preserve
/// the interpreter in both configuration notifications and pull replies.
fn venv_settings(config: &ServerConfig, python: &Path) -> Option<serde_json::Value> {
    match config.name {
        "pyright" | "basedpyright" => Some(serde_json::json!({
            "python": { "pythonPath": python }
        })),
        "ty" => Some(serde_json::json!({
            "ty": { "configuration": { "environment": { "python": python } } }
        })),
        _ => None,
    }
}

impl LspClient {
    /// True once the server process is gone (exited, crashed or killed),
    /// so nothing sent to this client will be answered.
    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// Shared exit flag flipped to `true` as soon as the main loop finishes,
    /// so snapshots can check live server status without locking the client
    /// or waiting for the worker loop (#694).
    pub fn exited_flag(&self) -> Arc<AtomicBool> {
        self.exited.clone()
    }

    /// OS process id of the language server child, while it is still live.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    // Spawn wiring: each channel/flag is an independent router input;
    // bundling them into a struct would add indirection without clarity.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        config: &ServerConfig,
        workspace_root: &Path,
        client_capabilities: ClientCapabilities,
        configured: Option<&serde_json::Value>,
        server_defaults: Option<serde_json::Value>,
        extra_path: &[std::path::PathBuf],
        semantic_refresh: Arc<AtomicBool>,
        inlay_refresh: Arc<AtomicBool>,
        diagnostic_refresh: Arc<AtomicBool>,
        diagnostics_tx: std_mpsc::Sender<DiagnosticsUpdate>,
        progress_tx: std_mpsc::Sender<ServerUpdate>,
    ) -> Result<Self> {
        let workspace_uri = Url::from_file_path(workspace_root).map_err(|_| {
            anyhow!(
                "workspace root must be absolute: {}",
                workspace_root.display()
            )
        })?;
        let workspace_name = workspace_root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "root".to_string());
        // One folder list serves both initialize and the router's
        // `workspace/workspaceFolders` responder, so the two can never
        // disagree about what the client claimed.
        let workspace_folders = vec![WorkspaceFolder {
            uri: workspace_uri,
            name: workspace_name,
        }];
        let router_folders = workspace_folders.clone();
        let watched = Arc::new(Mutex::new(WatchedFiles::default()));
        let router_watched = watched.clone();

        let program = resolve_server_program(
            &config.command,
            extra_path,
            std::env::var_os("PATH").as_deref(),
        )
        .ok_or_else(|| {
            anyhow!(
                "spawn lsp server `{}`: command not found on PATH",
                config.command
            )
        })?;
        let python = python_server_env(config, workspace_root);
        let mut command = Command::new(&program);
        command
            .args(&config.args)
            .args(data_dir_args(config, workspace_root))
            .current_dir(workspace_root);
        let venv = python.as_ref().and_then(|p| p.virtual_env.as_deref());
        configure_server_env(&mut command, venv, extra_path);
        if python.is_some() {
            if venv.is_none() {
                command.env_remove("VIRTUAL_ENV");
            }
            if let Some(dir) = venv.filter(|v| v.join("conda-meta").is_dir()) {
                command.env("CONDA_PREFIX", dir);
            } else {
                command.env_remove("CONDA_PREFIX");
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawn lsp server `{}`", config.command))?;
        // The kernel reclaims a language server before croft and the shells
        // in its panes when memory runs out (#694): losing a server costs its
        // editor features until relaunch, losing croft costs every shell.
        if let Some(pid) = child.id() {
            crate::oom::prefer_to_reclaim(pid, crate::oom::HELPER_SCORE);
        }

        let stdout = child
            .stdout
            .take()
            .context("server stdout missing")?
            .compat();
        let stdin = child
            .stdin
            .take()
            .context("server stdin missing")?
            .compat_write();
        let stderr = child.stderr.take().context("server stderr missing")?;

        let name = config.name.to_string();
        let settings_base = server_defaults
            .or_else(|| {
                python
                    .as_ref()
                    .and_then(|p| venv_settings(config, &p.python))
            })
            .unwrap_or_else(|| serde_json::json!({}));
        let initial = settings::effective(config.name, &settings_base, configured);
        let configuration = Arc::new(Mutex::new(initial.clone()));
        let router_settings = configuration.clone();
        let router_name = name.clone();
        // async-lsp waits for poll_ready before polling the outstanding
        // requests again. The JSON server asks for all schema references
        // at once (nine in package.json alone). The CPU-count default can
        // deadlock that batch, especially on small machines.
        let concurrency = if config.name == settings::JSON_SERVER {
            ConcurrencyLayer::new(std::num::NonZeroUsize::new(32).unwrap())
        } else {
            ConcurrencyLayer::default()
        };
        let (mainloop, server) = MainLoop::new_client(move |_server_socket| {
            ServiceBuilder::new()
                .layer(TracingLayer::default())
                .layer(CatchUnwindLayer::default())
                .layer(concurrency)
                .service(ClientState::router(
                    router_name,
                    semantic_refresh,
                    inlay_refresh,
                    diagnostic_refresh,
                    diagnostics_tx,
                    progress_tx,
                    router_folders,
                    router_watched,
                    router_settings,
                ))
        });

        let stderr_name = name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log_file::log(&format!("lsp[{stderr_name}] stderr: {line}"));
                output::push(&stderr_name, stderr_level(&line), &line);
            }
        });

        // Tee both directions of the JSON-RPC stream into the server's
        // "<name> (trace)" OUTPUT channel. The tee is inert (one atomic load per
        // chunk) until the OUTPUT panel's RPC toggle turns tracing on.
        let stdout = crate::lsp::trace::TraceRead::new(stdout, name.clone());
        let stdin = crate::lsp::trace::TraceWrite::new(stdin, name.clone());

        let mainloop_name = name;
        let exited = Arc::new(AtomicBool::new(false));
        let exited_for_loop = exited.clone();
        let mainloop_task = tokio::spawn(async move {
            if let Err(e) = mainloop.run_buffered(stdout, stdin).await {
                log_file::log(&format!("lsp[{mainloop_name}] mainloop exited: {e}"));
                output::push(
                    &mainloop_name,
                    OutputLevel::Error,
                    &format!("language server exited: {e}"),
                );
            }
            // Either way the server is gone: an EOF on its stdout ends the
            // loop cleanly, a broken pipe ends it with an error.
            exited_for_loop.store(true, Ordering::Release);
        });
        // Until the client owns the loop, an early return below, or a caller
        // that stops waiting for `initialize` (a late-installed server that
        // never answers, #1119), must abort it before `server` drops, as
        // `Drop for LspClient` does once it exists.
        let mainloop_task = AbortUnlessKept(Some(mainloop_task));

        // `rootUri` and `rootPath` are deprecated for `workspaceFolders` but
        // still sent, as VS Code and Neovim do: `rootUri` is a required
        // field, null there means "no folder is open", and a server that
        // reads it (lua-language-server) then never loads the workspace and
        // answers nothing (#1517).
        #[allow(deprecated)]
        let params = serde_json::to_value(InitializeParams {
            process_id: Some(std::process::id()),
            root_path: Some(workspace_root.display().to_string()),
            root_uri: Some(workspace_folders[0].uri.clone()),
            capabilities: client_capabilities,
            initialization_options: config.initialization_options.clone(),
            workspace_folders: Some(workspace_folders),
            ..InitializeParams::default()
        })
        .context("serialise initialize params")?;
        let init = server
            .request::<RawInitialize>(with_spec_workspace_diagnostics(params))
            .await
            .context("lsp initialize")?;
        let type_hierarchy = advertises_type_hierarchy(&init);
        let init: lsp_types::InitializeResult =
            serde_json::from_value(init).context("parse initialize result")?;
        server
            .notify::<lsp_types::lsp_notification!("initialized")>(InitializedParams {})
            .context("lsp initialized notification")?;
        server
            .notify::<lsp_types::lsp_notification!("workspace/didChangeConfiguration")>(
                lsp_types::DidChangeConfigurationParams { settings: initial },
            )
            .context("lsp initial configuration")?;

        Ok(Self {
            name: config.name,
            settings_base,
            configuration,
            requests: LspRequests {
                server: server.clone(),
            },
            server,
            capabilities: init.capabilities,
            type_hierarchy,
            child,
            mainloop_task: mainloop_task.keep(),
            exited,
            watched,
        })
    }

    /// Set the pull reply before notifying the server, which may ask for
    /// the new sections immediately. Removal restores the launch defaults.
    pub fn configure(&mut self, configured: Option<&serde_json::Value>) -> Result<()> {
        let settings = settings::effective(self.name, &self.settings_base, configured);
        let mut current = self.configuration.lock().unwrap_or_else(|e| e.into_inner());
        if *current != settings {
            self.server
                .notify::<lsp_types::lsp_notification!("workspace/didChangeConfiguration")>(
                    lsp_types::DidChangeConfigurationParams {
                        settings: settings.clone(),
                    },
                )?;
            *current = settings;
        }
        Ok(())
    }

    pub fn capabilities(&self) -> &ServerCapabilities {
        &self.capabilities
    }

    /// Whether the server advertised `typeHierarchyProvider` (#613), which
    /// [`ServerCapabilities`] cannot carry in `lsp-types` 0.95.
    pub fn supports_type_hierarchy(&self) -> bool {
        self.type_hierarchy
    }

    /// A detached handle to the server, for a request whose answer must be
    /// awaited WITHOUT holding this client's lock (#533 regression).
    ///
    /// `ServerSocket` is the sending half of the mainloop's channel, so a
    /// clone talks to the same server and its responses are routed the same
    /// way. A caller that awaits a slow request on the clone leaves the
    /// `LspClient` itself free, which matters for any request the server may
    /// never answer: holding the lock across such an await blocks every other
    /// user of that client, including `open_doc` on the worker loop.
    pub fn detached_server(&self) -> ServerSocket {
        self.server.clone()
    }

    /// The request methods on their own, to await with the client unlocked.
    pub fn requests(&self) -> LspRequests {
        self.requests.clone()
    }

    pub fn did_open(
        &mut self,
        uri: Url,
        language_id: &str,
        version: i32,
        text: String,
    ) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("textDocument/didOpen")>(
                DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri,
                        language_id: language_id.to_string(),
                        version,
                        text,
                    },
                },
            )
            .context("did_open")
    }

    pub fn did_change_full(&mut self, uri: Url, version: i32, text: String) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("textDocument/didChange")>(
                DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier { uri, version },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: None,
                        range_length: None,
                        text,
                    }],
                },
            )
            .context("did_change")
    }

    /// Incremental `textDocument/didChange` carrying only the minimal changed
    /// UTF-16 `range` and replacement `text` for servers advertising
    /// `TextDocumentSyncKind::INCREMENTAL`.
    pub fn did_change_incremental(
        &mut self,
        uri: Url,
        version: i32,
        range: Range,
        text: String,
    ) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("textDocument/didChange")>(
                DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier { uri, version },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: Some(range),
                        range_length: None,
                        text,
                    }],
                },
            )
            .context("did_change_incremental")
    }

    /// `textDocument/didSave`, carrying `text` only for a server whose
    /// `save` options set `includeText` (#854); the caller decides from the
    /// capability, and skips a server that never asked for saves at all.
    pub fn did_save(&mut self, uri: Url, text: Option<String>) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("textDocument/didSave")>(
                DidSaveTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri },
                    text,
                },
            )
            .context("did_save")
    }

    /// `workspace/didChangeWatchedFiles` (#908) for the `changes` this
    /// server's watchers cover. Nothing is sent when none does.
    pub fn did_change_watched_files(
        &mut self,
        changes: &[(std::path::PathBuf, lsp_types::FileChangeType)],
    ) -> Result<()> {
        let events = match self.watched.lock() {
            Ok(w) => w.events_for(changes),
            Err(_) => return Ok(()),
        };
        if events.is_empty() {
            return Ok(());
        }
        self.server
            .notify::<lsp_types::lsp_notification!("workspace/didChangeWatchedFiles")>(
                lsp_types::DidChangeWatchedFilesParams { changes: events },
            )
            .context("did_change_watched_files")
    }

    pub fn did_close(&mut self, uri: Url) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("textDocument/didClose")>(
                DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri },
                },
            )
            .context("did_close")
    }

    /// `textDocument/codeLens` (#608), on a detached server handle so the
    /// client's lock isn't held while the server answers.
    pub async fn code_lens_on(
        server: ServerSocket,
        uri: Url,
    ) -> Result<Option<Vec<lsp_types::CodeLens>>> {
        server
            .request::<lsp_types::lsp_request!("textDocument/codeLens")>(
                lsp_types::CodeLensParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("codeLens")
    }

    /// `codeLens/resolve` (#608): fill in a lens's command, on a detached
    /// server handle.
    pub async fn code_lens_resolve_on(
        server: ServerSocket,
        lens: lsp_types::CodeLens,
    ) -> Result<lsp_types::CodeLens> {
        server
            .request::<lsp_types::lsp_request!("codeLens/resolve")>(lens)
            .await
            .context("codeLens/resolve")
    }

    /// `workspace/didRenameFiles` (#610): tell the server the move happened.
    pub fn did_rename_files(&mut self, files: Vec<lsp_types::FileRename>) -> Result<()> {
        self.server
            .notify::<lsp_types::lsp_notification!("workspace/didRenameFiles")>(
                lsp_types::RenameFilesParams { files },
            )
            .context("didRenameFiles")
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.server
            .request::<lsp_types::lsp_request!("shutdown")>(())
            .await
            .context("lsp shutdown")?;
        self.server
            .notify::<lsp_types::lsp_notification!("exit")>(())
            .context("lsp exit")?;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait()).await;
        Ok(())
    }
}

/// The document and position a positional request is about.
fn position_params(uri: Url, line: u32, character: u32) -> TextDocumentPositionParams {
    TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position: Position { line, character },
    }
}

/// The params of every go-to request. lsp-types aliases the declaration,
/// type-definition and implementation params and responses to the definition
/// ones, so the same params serve all four; only the wire method differs.
fn goto_params(uri: Url, line: u32, character: u32) -> GotoDefinitionParams {
    GotoDefinitionParams {
        text_document_position_params: position_params(uri, line, character),
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    }
}

/// The request half of an [`LspClient`]: a clone of its server socket,
/// cheap to take while the client's lock is held and awaited after it is
/// released. A server may take long to answer, or never answer, and holding
/// the client lock across that await stalled every other user of the client
/// behind it, the document syncs of every language included.
#[derive(Clone)]
pub struct LspRequests {
    server: ServerSocket,
}

impl LspRequests {
    /// `trigger` says why it is asked: a typed trigger character goes with
    /// the character (#929), so a server answers only where it means
    /// something, and a re-ask for a list the server marked `isIncomplete`
    /// (#1529) as `TriggerForIncompleteCompletions`.
    pub async fn completion(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
        trigger: CompletionTrigger,
    ) -> Result<Option<CompletionResponse>> {
        use CompletionTriggerKind as Kind;
        let (trigger_kind, trigger_character) = match trigger {
            CompletionTrigger::Invoked => (Kind::INVOKED, None),
            CompletionTrigger::Character(c) => (Kind::TRIGGER_CHARACTER, Some(c.to_string())),
            CompletionTrigger::Incomplete => (Kind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS, None),
        };
        self.server
            .request::<lsp_types::lsp_request!("textDocument/completion")>(CompletionParams {
                text_document_position: position_params(uri, line, character),
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: Some(CompletionContext {
                    trigger_kind,
                    trigger_character,
                }),
            })
            .await
            .context("completion")
    }

    /// `completionItem/resolve`: the rest of an item the server listed
    /// lazily (#928). vtsls sends an auto-import's `additionalTextEdits`
    /// only here.
    pub async fn completion_resolve(
        &mut self,
        item: lsp_types::CompletionItem,
    ) -> Result<lsp_types::CompletionItem> {
        self.server
            .request::<lsp_types::lsp_request!("completionItem/resolve")>(item)
            .await
            .context("completion_resolve")
    }

    pub async fn signature_help(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
        context: Option<lsp_types::SignatureHelpContext>,
    ) -> Result<Option<lsp_types::SignatureHelp>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/signatureHelp")>(
                lsp_types::SignatureHelpParams {
                    context,
                    text_document_position_params: position_params(uri, line, character),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("signature_help")
    }

    pub async fn hover(&mut self, uri: Url, line: u32, character: u32) -> Result<Option<Hover>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/hover")>(HoverParams {
                text_document_position_params: position_params(uri, line, character),
                work_done_progress_params: WorkDoneProgressParams::default(),
            })
            .await
            .context("hover")
    }

    pub async fn definition(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/definition")>(goto_params(
                uri, line, character,
            ))
            .await
            .context("definition")
    }

    /// Ask the server for the document's symbol tree (`textDocument/
    /// documentSymbol`), the data behind the Outline view. Servers answer with
    /// either the modern `Nested` hierarchy or the legacy `Flat` list; the
    /// worker normalises both. No position: the request covers the whole file.
    pub async fn document_symbol(&mut self, uri: Url) -> Result<Option<DocumentSymbolResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/documentSymbol")>(
                DocumentSymbolParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("document_symbol")
    }

    pub async fn declaration(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/declaration")>(goto_params(
                uri, line, character,
            ))
            .await
            .context("declaration")
    }

    pub async fn type_definition(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/typeDefinition")>(goto_params(
                uri, line, character,
            ))
            .await
            .context("type_definition")
    }

    pub async fn implementation(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<GotoDefinitionResponse>> {
        // This commonly returns an Array of locations (one abstraction, many
        // implementors), which the manager keeps whole (`def_locations`).
        self.server
            .request::<lsp_types::lsp_request!("textDocument/implementation")>(goto_params(
                uri, line, character,
            ))
            .await
            .context("implementation")
    }

    /// LSP 3.17 `workspace/diagnostic`: PULL the whole project's diagnostics
    /// over the existing connection (#533).
    ///
    /// Issued on a socket the CALLER owns rather than on `&mut self`, so the
    /// client lock can be released before the await. That is not a
    /// convenience: a server may accept this request and never answer it
    /// (`ty` 0.0.73 does), and holding the client across such an await blocks
    /// every other user of it — including `open_doc` on the worker loop, which
    /// wedged Go to Definition outright (#533 regression, 0.1.939).
    ///
    /// `identifier` is echoed back from the server's own
    /// `diagnosticProvider.identifier` - a server that registered several
    /// diagnostic sources uses it to tell which one the previous result ids
    /// belong to, so dropping it would invalidate its incrementality.
    /// `previous_result_ids` is what makes the answer incremental: files that
    /// have not moved come back as `Unchanged` instead of a full re-report.
    ///
    /// Only call this on a server whose capability says
    /// `workspaceDiagnostics: true` - one that pulls per document but not per
    /// workspace answers `-32601 Unhandled method`.
    pub async fn workspace_diagnostics_on(
        server: ServerSocket,
        identifier: Option<String>,
        previous_result_ids: Vec<lsp_types::PreviousResultId>,
    ) -> Result<lsp_types::WorkspaceDiagnosticReportResult> {
        server
            .request::<lsp_types::lsp_request!("workspace/diagnostic")>(
                lsp_types::WorkspaceDiagnosticParams {
                    identifier,
                    previous_result_ids,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("workspace/diagnostic")
    }

    /// `textDocument/diagnostic`, the LSP 3.17 PULL of one document's
    /// diagnostics (#866), on a detached socket like
    /// [`Self::workspace_diagnostics_on`] so the client is not held while the
    /// server works. No previous result id is sent, so the answer is always a
    /// full report: croft replaces a server's set for the file wholesale, and
    /// has nothing to reuse an `Unchanged` against.
    pub async fn document_diagnostics_on(
        server: ServerSocket,
        uri: Url,
        identifier: Option<String>,
    ) -> Result<lsp_types::DocumentDiagnosticReportResult> {
        server
            .request::<lsp_types::lsp_request!("textDocument/diagnostic")>(
                lsp_types::DocumentDiagnosticParams {
                    text_document: lsp_types::TextDocumentIdentifier { uri },
                    identifier,
                    previous_result_id: None,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("textDocument/diagnostic")
    }

    /// `workspace/symbol`: server-side fuzzy query over every symbol in the
    /// project. Both response shapes (flat `SymbolInformation` and nested
    /// `WorkspaceSymbol`) are normalised by the manager.
    pub async fn workspace_symbols(
        &mut self,
        query: String,
    ) -> Result<Option<lsp_types::WorkspaceSymbolResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("workspace/symbol")>(
                lsp_types::WorkspaceSymbolParams {
                    query,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("workspace/symbol")
    }

    pub async fn references(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<Vec<Location>>> {
        // `textDocument/references` is the odd one out of the navigation family:
        // it takes `ReferenceParams` (not `GotoDefinitionParams`) and returns a
        // flat `Vec<Location>` rather than a `GotoDefinitionResponse`, so it has
        // its own params and its own `reference_locations` mapper in the manager.
        // `include_declaration: true` matches VS Code's "Go to References", whose
        // peek list includes the declaration site alongside every use.
        self.server
            .request::<lsp_types::lsp_request!("textDocument/references")>(ReferenceParams {
                text_document_position: position_params(uri, line, character),
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: ReferenceContext {
                    include_declaration: true,
                },
            })
            .await
            .context("references")
    }

    /// `textDocument/prepareCallHierarchy`: resolve the symbol at a position
    /// into the item the `callHierarchy/*` expansion requests take.
    pub async fn prepare_call_hierarchy(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<Vec<lsp_types::CallHierarchyItem>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/prepareCallHierarchy")>(
                lsp_types::CallHierarchyPrepareParams {
                    text_document_position_params: position_params(uri, line, character),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("prepareCallHierarchy")
    }

    /// `textDocument/prepareTypeHierarchy` (#613): resolve the type at a
    /// position into the item the `typeHierarchy/*` requests take.
    pub async fn prepare_type_hierarchy(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<Vec<lsp_types::TypeHierarchyItem>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/prepareTypeHierarchy")>(
                lsp_types::TypeHierarchyPrepareParams {
                    text_document_position_params: position_params(uri, line, character),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("prepareTypeHierarchy")
    }

    /// `typeHierarchy/supertypes` or `typeHierarchy/subtypes` of `item`.
    pub async fn type_hierarchy(
        &mut self,
        item: lsp_types::TypeHierarchyItem,
        supertypes: bool,
    ) -> Result<Option<Vec<lsp_types::TypeHierarchyItem>>> {
        if supertypes {
            self.server
                .request::<lsp_types::lsp_request!("typeHierarchy/supertypes")>(
                    lsp_types::TypeHierarchySupertypesParams {
                        item,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                    },
                )
                .await
                .context("typeHierarchy/supertypes")
        } else {
            self.server
                .request::<lsp_types::lsp_request!("typeHierarchy/subtypes")>(
                    lsp_types::TypeHierarchySubtypesParams {
                        item,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                    },
                )
                .await
                .context("typeHierarchy/subtypes")
        }
    }

    /// `callHierarchy/incomingCalls`: everyone who calls `item`.
    pub async fn incoming_calls(
        &mut self,
        item: lsp_types::CallHierarchyItem,
    ) -> Result<Option<Vec<lsp_types::CallHierarchyIncomingCall>>> {
        self.server
            .request::<lsp_types::lsp_request!("callHierarchy/incomingCalls")>(
                lsp_types::CallHierarchyIncomingCallsParams {
                    item,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("incomingCalls")
    }

    /// `callHierarchy/outgoingCalls`: everything `item` calls.
    pub async fn outgoing_calls(
        &mut self,
        item: lsp_types::CallHierarchyItem,
    ) -> Result<Option<Vec<lsp_types::CallHierarchyOutgoingCall>>> {
        self.server
            .request::<lsp_types::lsp_request!("callHierarchy/outgoingCalls")>(
                lsp_types::CallHierarchyOutgoingCallsParams {
                    item,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("outgoingCalls")
    }

    /// `textDocument/documentHighlight`: the read/write occurrences of the
    /// symbol at a position, within this document only. Backs the editor's
    /// occurrences tint (VS Code's word highlight), not any navigation.
    pub async fn document_highlight(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<Vec<lsp_types::DocumentHighlight>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/documentHighlight")>(
                lsp_types::DocumentHighlightParams {
                    text_document_position_params: position_params(uri, line, character),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("document_highlight")
    }

    /// `textDocument/linkedEditingRange`: the equal-content spans that
    /// rename together with the one at the caret (paired HTML/JSX tags,
    /// #254). Backs the editor's live tag mirroring.
    pub async fn linked_editing_range(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<lsp_types::LinkedEditingRanges>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/linkedEditingRange")>(
                lsp_types::LinkedEditingRangeParams {
                    text_document_position_params: position_params(uri, line, character),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("linked_editing_range")
    }

    /// `textDocument/inlineCompletion` (LSP 3.18, #607): ghost text for the
    /// caret. croft asks after a pause in typing, so the trigger is
    /// automatic, and never while the completion list is open.
    pub async fn inline_completion(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<lsp_types::InlineCompletionResponse>> {
        self.server
            .request::<lsp_types::request::InlineCompletionRequest>(
                lsp_types::InlineCompletionParams {
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    text_document_position: position_params(uri, line, character),
                    context: lsp_types::InlineCompletionContext {
                        trigger_kind: lsp_types::InlineCompletionTriggerKind::Automatic,
                        selected_completion_info: None,
                    },
                },
            )
            .await
            .context("inline_completion")
    }

    /// `textDocument/selectionRange`: per-position parent-linked chains of
    /// semantically meaningful ranges — the whole Expand Selection ancestry
    /// in one round trip, one chain per cursor (#254).
    pub async fn selection_ranges(
        &mut self,
        uri: Url,
        positions: Vec<Position>,
    ) -> Result<Option<Vec<lsp_types::SelectionRange>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/selectionRange")>(
                lsp_types::SelectionRangeParams {
                    text_document: TextDocumentIdentifier { uri },
                    positions,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("selection_range")
    }

    /// `textDocument/inlayHint` scoped to `[start_line..end]`. Pass `start_line = 0`
    /// for whole-document requests or a viewport window on large files so the
    /// server only computes type hints around the visible lines.
    pub async fn inlay_hints_range(
        &mut self,
        uri: Url,
        start_line: u32,
        end: Position,
    ) -> Result<Option<Vec<lsp_types::InlayHint>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/inlayHint")>(
                lsp_types::InlayHintParams {
                    text_document: TextDocumentIdentifier { uri },
                    range: Range {
                        start: Position {
                            line: start_line,
                            character: 0,
                        },
                        end,
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("inlay_hint")
    }

    /// `textDocument/documentLink`: the ranges the server considers
    /// clickable links (URLs, import specifiers), with their targets
    /// (#254). Target-less links (which would need a resolve round trip)
    /// are dropped by the caller.
    pub async fn document_links(
        &mut self,
        uri: Url,
    ) -> Result<Option<Vec<lsp_types::DocumentLink>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/documentLink")>(
                lsp_types::DocumentLinkParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("document_link")
    }

    /// `textDocument/foldingRange`: the server's fold spans for the whole
    /// document, with optional kinds (comment / imports / region). Backs
    /// the editor's LSP-first folding (#254); the indentation scan stays
    /// the fallback when the server lacks the provider.
    pub async fn folding_ranges(
        &mut self,
        uri: Url,
    ) -> Result<Option<Vec<lsp_types::FoldingRange>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/foldingRange")>(
                lsp_types::FoldingRangeParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("folding_range")
    }

    /// `textDocument/documentColor`: every color value in the document
    /// (#254) — the swatch decoration's data source.
    /// `textDocument/documentColor` (#254, #1082): parses channels as `f64`
    /// rather than `lsp-types`'s `f32` so alpha values survive the
    /// `colorPresentation` round trip without float32 noise.
    pub async fn document_color(&mut self, uri: Url) -> Result<Vec<WireColorInformation>> {
        self.server
            .request::<DocumentColorF64>(lsp_types::DocumentColorParams {
                text_document: TextDocumentIdentifier { uri },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            })
            .await
            .map(Option::unwrap_or_default)
            .context("document_color")
    }

    /// `textDocument/colorPresentation`: the alternative spellings of one
    /// color value (`#rrggbb`, `rgb()`, …), each carrying the edit that
    /// rewrites the document to it (#254, #1082).
    pub async fn color_presentations(
        &mut self,
        uri: Url,
        color: WireColor,
        start: (u32, u32),
        end: (u32, u32),
    ) -> Result<Vec<lsp_types::ColorPresentation>> {
        self.server
            .request::<ColorPresentationF64>(WireColorPresentationParams {
                text_document: TextDocumentIdentifier { uri },
                color,
                range: Range {
                    start: Position {
                        line: start.0,
                        character: start.1,
                    },
                    end: Position {
                        line: end.0,
                        character: end.1,
                    },
                },
            })
            .await
            .map(Option::unwrap_or_default)
            .context("color_presentation")
    }

    pub async fn rename(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<Option<WorkspaceEdit>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/rename")>(RenameParams {
                text_document_position: position_params(uri, line, character),
                new_name,
                work_done_progress_params: WorkDoneProgressParams::default(),
            })
            .await
            .context("rename")
    }

    /// `workspace/willRenameFiles` (#610): the edit a server wants applied
    /// before `files` move, typically the imports that name them.
    pub async fn will_rename_files(
        &mut self,
        files: Vec<lsp_types::FileRename>,
    ) -> Result<Option<WorkspaceEdit>> {
        self.server
            .request::<lsp_types::lsp_request!("workspace/willRenameFiles")>(
                lsp_types::RenameFilesParams { files },
            )
            .await
            .context("willRenameFiles")
    }

    /// `textDocument/prepareRename`: validate the position and get the
    /// exact renameable range / placeholder before prompting (#254). An
    /// `Err` carries the server's own refusal message — the fail-fast
    /// half of the feature.
    pub async fn prepare_rename(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
    ) -> Result<Option<lsp_types::PrepareRenameResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/prepareRename")>(position_params(
                uri, line, character,
            ))
            .await
            .context("prepare_rename")
    }

    /// `textDocument/codeAction`: ask the server for the quick fixes and
    /// refactors available over `range` (a point selection at the cursor, or a
    /// real selection). `diagnostics` are the diagnostics overlapping the range,
    /// passed as context so the server can offer fixes for them.
    pub async fn code_action(
        &mut self,
        uri: Url,
        range: Range,
        diagnostics: Vec<LspDiagnostic>,
        only: Option<&str>,
    ) -> Result<Option<CodeActionResponse>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/codeAction")>(CodeActionParams {
                text_document: TextDocumentIdentifier { uri },
                range,
                context: CodeActionContext {
                    diagnostics,
                    only: only.map(|kind| vec![lsp_types::CodeActionKind::from(kind.to_owned())]),
                    trigger_kind: None,
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            })
            .await
            .context("code_action")
    }

    /// `codeAction/resolve`: fill in the `edit` for an action the server
    /// returned without one (it carried only `data`). vtsls and rust-analyzer
    /// defer the expensive edit computation to this second round trip.
    pub async fn code_action_resolve(&mut self, action: CodeAction) -> Result<CodeAction> {
        self.server
            .request::<lsp_types::lsp_request!("codeAction/resolve")>(action)
            .await
            .context("code_action_resolve")
    }

    /// One of rust-analyzer's own requests (#1626), raw: `params` from
    /// [`RaRequest::params`], the answer as the server sent it.
    pub async fn rust_analyzer(
        &mut self,
        request: crate::lsp::rust_analyzer::RaRequest,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        use crate::lsp::rust_analyzer::RaRequest;
        let s = &mut self.server;
        match request {
            RaRequest::ExpandMacro => s.request::<RaExpandMacro>(params).await,
            RaRequest::ParentModule => s.request::<RaParentModule>(params).await,
            RaRequest::OpenCargoToml => s.request::<RaOpenCargoToml>(params).await,
            RaRequest::RebuildProcMacros => s.request::<RaRebuildProcMacros>(params).await,
            RaRequest::ReloadWorkspace => s.request::<RaReloadWorkspace>(params).await,
        }
        .context(request.method())
    }

    /// `workspace/executeCommand`: run a command a code action asked for (some
    /// actions perform their effect through a command rather than an edit).
    pub async fn execute_command(
        &mut self,
        command: String,
        arguments: Vec<serde_json::Value>,
    ) -> Result<Option<serde_json::Value>> {
        self.server
            .request::<lsp_types::lsp_request!("workspace/executeCommand")>(ExecuteCommandParams {
                command,
                arguments,
                work_done_progress_params: WorkDoneProgressParams::default(),
            })
            .await
            .context("execute_command")
    }

    /// `textDocument/formatting`: ask the server to reformat the whole
    /// document. Returns the edits to apply (servers usually answer with a
    /// single full-document replacement, but the spec allows many disjoint
    /// edits). `tab_size`/`insert_spaces` carry the editor's indentation
    /// preference; most formatters (rustfmt, ruff, prettier) honour their own
    /// project config and ignore these, but the LSP fields are required.
    pub async fn formatting(
        &mut self,
        uri: Url,
        tab_size: u32,
        insert_spaces: bool,
    ) -> Result<Option<Vec<TextEdit>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/formatting")>(
                DocumentFormattingParams {
                    text_document: TextDocumentIdentifier { uri },
                    options: FormattingOptions {
                        tab_size,
                        insert_spaces,
                        ..FormattingOptions::default()
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("formatting")
    }

    /// `textDocument/rangeFormatting`: format only the given UTF-16 span
    /// ("Format Selection", #254). Same options contract as whole-document
    /// formatting.
    #[allow(clippy::too_many_arguments)]
    pub async fn range_formatting(
        &mut self,
        uri: Url,
        start_line: u32,
        start_character: u32,
        end_line: u32,
        end_character: u32,
        tab_size: u32,
        insert_spaces: bool,
    ) -> Result<Option<Vec<TextEdit>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/rangeFormatting")>(
                lsp_types::DocumentRangeFormattingParams {
                    text_document: TextDocumentIdentifier { uri },
                    range: Range {
                        start: Position {
                            line: start_line,
                            character: start_character,
                        },
                        end: Position {
                            line: end_line,
                            character: end_character,
                        },
                    },
                    options: FormattingOptions {
                        tab_size,
                        insert_spaces,
                        ..FormattingOptions::default()
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .context("range_formatting")
    }

    /// `textDocument/onTypeFormatting`: the server's formatting reaction
    /// to one just-typed trigger character (#254).
    #[allow(clippy::too_many_arguments)]
    pub async fn on_type_formatting(
        &mut self,
        uri: Url,
        line: u32,
        character: u32,
        ch: String,
        tab_size: u32,
        insert_spaces: bool,
    ) -> Result<Option<Vec<TextEdit>>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/onTypeFormatting")>(
                lsp_types::DocumentOnTypeFormattingParams {
                    text_document_position: position_params(uri, line, character),
                    ch,
                    options: FormattingOptions {
                        tab_size,
                        insert_spaces,
                        ..FormattingOptions::default()
                    },
                },
            )
            .await
            .context("on_type_formatting")
    }

    pub async fn semantic_tokens_full(&mut self, uri: Url) -> Result<Option<SemanticTokensResult>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/semanticTokens/full")>(
                SemanticTokensParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("semantic_tokens_full")
    }

    /// Incremental semantic-token delta against a prior `result_id`
    /// (`textDocument/semanticTokens/full/delta`). Servers such as
    /// rust-analyzer, gopls, and clangd return small edit slices instead of
    /// re-transmitting tens of thousands of tokens on every edit.
    pub async fn semantic_tokens_full_delta(
        &mut self,
        uri: Url,
        previous_result_id: String,
    ) -> Result<Option<lsp_types::SemanticTokensFullDeltaResult>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/semanticTokens/full/delta")>(
                lsp_types::SemanticTokensDeltaParams {
                    text_document: TextDocumentIdentifier { uri },
                    previous_result_id,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("semantic_tokens_full_delta")
    }

    /// Semantic tokens for just the visible line range. ty answers a viewport
    /// query in tens of milliseconds even on a cold workspace, so croft fires
    /// this on open to paint on-screen code immediately while the whole-file
    /// `semantic_tokens_full` request fills in the rest behind it (the VS Code
    /// / Zed first-paint model). `start`/`end` are zero-based line numbers.
    pub async fn semantic_tokens_range(
        &mut self,
        uri: Url,
        start: u32,
        end: Position,
    ) -> Result<Option<SemanticTokensRangeResult>> {
        self.server
            .request::<lsp_types::lsp_request!("textDocument/semanticTokens/range")>(
                SemanticTokensRangeParams {
                    text_document: TextDocumentIdentifier { uri },
                    range: Range {
                        start: Position {
                            line: start,
                            character: 0,
                        },
                        end,
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await
            .context("semantic_tokens_range")
    }
}

impl std::ops::Deref for LspClient {
    type Target = LspRequests;
    fn deref(&self) -> &LspRequests {
        &self.requests
    }
}

impl std::ops::DerefMut for LspClient {
    fn deref_mut(&mut self) -> &mut LspRequests {
        &mut self.requests
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        // Mark exited in case this client is dropped (e.g. force-killed after a
        // shutdown timeout) before `mainloop_task` observes EOF.
        self.exited.store(true, Ordering::Release);
        // Abort the MainLoop before `server` (its ServerSocket) drops below.
        // Otherwise the loop polls a closed event channel and panics with
        // "Sender is alive" (async-lsp lib.rs:553). Graceful shutdown() leaves
        // the task already finished, so this is a no-op in that case.
        self.mainloop_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::runtime::LspRuntime;
    use async_lsp::{AnyNotification, LspService};
    use serde_json::json;

    /// #1470: two Java projects whose folders share a name get their own
    /// jdtls data directory; a chosen one is kept, and other servers get none.
    #[test]
    fn each_java_project_has_its_own_data_directory() {
        let java = crate::lsp::registry::ServerRegistry::with_defaults()
            .for_language(crate::ext_manifest::config::Language("java"))[0]
            .clone();
        let first = data_dir_args(&java, Path::new("/work/services/api"));
        let second = data_dir_args(&java, Path::new("/work/examples/api"));
        assert_eq!(first[0], "-data");
        assert_eq!(first.len(), 2);
        assert_ne!(first[1], second[1]);
        assert_eq!(first, data_dir_args(&java, Path::new("/work/services/api")));

        let mut chosen = java.clone();
        chosen.args = vec!["-data".into(), "/tmp/mine".into()];
        assert!(data_dir_args(&chosen, Path::new("/work/services/api")).is_empty());
        let mut other = java;
        other.command = "csharp-ls".into();
        assert!(data_dir_args(&other, Path::new("/work/services/api")).is_empty());
    }

    /// A router for `name` and the receiving end of its update channel.
    fn router_with_updates(name: &str) -> (Router<ClientState>, std_mpsc::Receiver<ServerUpdate>) {
        let (diag_tx, _diag_rx) = std_mpsc::channel();
        let (prog_tx, prog_rx) = std_mpsc::channel();
        let router = ClientState::router(
            name.into(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            diag_tx,
            prog_tx,
            Vec::new(),
            Default::default(),
            Default::default(),
        );
        (router, prog_rx)
    }

    fn notify(router: &mut Router<ClientState>, method: &str, params: serde_json::Value) {
        let notif: AnyNotification =
            serde_json::from_value(json!({ "method": method, "params": params }))
                .expect("AnyNotification deserialization");
        assert!(matches!(router.notify(notif), ControlFlow::Continue(())));
    }

    fn request(
        router: &mut Router<ClientState>,
        method: &str,
        params: serde_json::Value,
    ) -> impl std::future::Future<Output = Result<serde_json::Value, async_lsp::ResponseError>>
    {
        use tower::Service;
        let req: async_lsp::AnyRequest =
            serde_json::from_value(json!({ "id": 7, "method": method, "params": params }))
                .expect("AnyRequest deserialization");
        router.call(req)
    }

    #[test]
    fn a_folder_registration_is_valid_for_an_immutable_project_root() {
        let (mut router, _) = router_with_updates("vscode-eslint-language-server");
        let response = block_on(request(
            &mut router,
            "client/registerCapability",
            json!({"registrations":[{"id":"folders","method":"workspace/didChangeWorkspaceFolders","registerOptions":{}}]}),
        ))
        .unwrap();
        assert_eq!(response, serde_json::Value::Null);
    }

    /// #37: stderr tracing-level tokens map to the matching OUTPUT level, while
    /// words deeper in the line and unstructured chatter stay Info.
    #[test]
    fn stderr_level_reads_the_tracing_level_token() {
        for (line, expected) in [
            (
                "2026-07-02T10:00:00Z WARN rust_analyzer::main_loop: overly long loop turn: 141ms",
                OutputLevel::Warn,
            ),
            (
                "[ERROR rust_analyzer::lsp] request failed",
                OutputLevel::Error,
            ),
            (
                "2026-07-02T10:00:00Z INFO ra: loaded workspace",
                OutputLevel::Info,
            ),
            (
                "2026-07-02T10:00:00Z DEBUG ra: vfs tick",
                OutputLevel::Debug,
            ),
            (
                "loading config a b c d e ERROR handling disabled",
                OutputLevel::Info,
            ),
            ("starting language server", OutputLevel::Info),
        ] {
            assert_eq!(stderr_level(line), expected, "{line}");
        }
    }

    /// `compose_progress` joins title with optional message and percentage.
    #[test]
    fn compose_progress_joins_title_message_and_percentage() {
        for (title, msg, pct, expected) in [
            ("Indexing", None, None, "Indexing"),
            ("Indexing", Some("112/340"), None, "Indexing 112/340"),
            (
                "Indexing",
                Some("112/340"),
                Some(33),
                "Indexing 112/340 33%",
            ),
            ("Roots Scanned", None, Some(100), "Roots Scanned 100%"),
        ] {
            assert_eq!(compose_progress(title, msg, pct), expected);
        }
    }

    /// #533, #613: raw `initialize` duplicates `workspace.diagnostic` under
    /// the spec's plural `workspace.diagnostics` without disturbing unrelated
    /// capabilities, and `advertises_type_hierarchy` reads boolean/object forms.
    #[test]
    fn initialize_capability_transforms_and_type_hierarchy() {
        let caps = |v: serde_json::Value| json!({ "capabilities": v });
        assert!(advertises_type_hierarchy(&caps(
            json!({"typeHierarchyProvider": true})
        )));
        assert!(advertises_type_hierarchy(&caps(
            json!({"typeHierarchyProvider": {}})
        )));
        assert!(!advertises_type_hierarchy(&caps(
            json!({"typeHierarchyProvider": false})
        )));
        assert!(!advertises_type_hierarchy(&caps(json!({}))));

        let params = json!({
            "capabilities": {
                "workspace": {
                    "diagnostic": { "refreshSupport": true },
                    "workspaceFolders": true
                }
            }
        });
        let sent = with_spec_workspace_diagnostics(params);
        assert_eq!(
            sent["capabilities"]["workspace"]["diagnostics"]["refreshSupport"],
            json!(true)
        );
        assert_eq!(
            sent["capabilities"]["workspace"]["diagnostic"]["refreshSupport"],
            json!(true)
        );
        assert_eq!(
            sent["capabilities"]["workspace"]["workspaceFolders"],
            json!(true)
        );

        let bare = json!({"capabilities": {"workspace": {"applyEdit": true}}});
        assert_eq!(with_spec_workspace_diagnostics(bare.clone()), bare);
        assert_eq!(with_spec_workspace_diagnostics(json!({})), json!({}));
    }

    /// #1030, #1540: `convert_diagnostic` maps range, severity (defaulting
    /// missing to Error), tags (ignoring unknown ones), rule code/source/href,
    /// and preserves the server name and wire diagnostic in `origin`.
    #[test]
    fn convert_diagnostic_maps_range_severity_tags_code_and_origin() {
        // Origin keeps server and exact wire diagnostic (#1030).
        let wire = lsp_types::Diagnostic {
            message: "unused".into(),
            data: Some(json!({ "edits": [] })),
            ..Default::default()
        };
        let origin = convert_diagnostic("ruff", &wire)
            .origin
            .expect("a published diagnostic has an origin");
        assert_eq!(origin.server, "ruff");
        assert_eq!(origin.wire, wire);

        // UTF-16 range, explicit severity, and missing-severity fallback to Error.
        let warning = lsp_types::Diagnostic {
            range: Range {
                start: Position {
                    line: 6,
                    character: 25,
                },
                end: Position {
                    line: 6,
                    character: 32,
                },
            },
            severity: Some(LspDiagnosticSeverity::WARNING),
            message: "Property 'capitol' does not exist".into(),
            ..Default::default()
        };
        let d = convert_diagnostic("srv", &warning);
        assert_eq!(
            (d.start_line, d.start_char, d.end_line, d.end_char),
            (6, 25, 6, 32)
        );
        assert_eq!(d.severity, DiagnosticSeverity::Warning);
        assert_eq!(d.message, "Property 'capitol' does not exist");

        let missing_sev = lsp_types::Diagnostic {
            severity: None,
            message: "unclassified".into(),
            ..Default::default()
        };
        assert_eq!(
            convert_diagnostic("srv", &missing_sev).severity,
            DiagnosticSeverity::Error
        );

        // Diagnostic tags: UNNECESSARY, DEPRECATED, both, none, empty, and unknown.
        let with_tags = |tags: Option<Vec<lsp_types::DiagnosticTag>>| {
            convert_diagnostic(
                "srv",
                &lsp_types::Diagnostic {
                    severity: Some(LspDiagnosticSeverity::HINT),
                    message: "m".into(),
                    tags,
                    ..Default::default()
                },
            )
        };
        let unused = with_tags(Some(vec![lsp_types::DiagnosticTag::UNNECESSARY]));
        assert_eq!(unused.severity, DiagnosticSeverity::Hint);
        assert!(unused.tags.unnecessary && !unused.tags.deprecated);
        let old = with_tags(Some(vec![lsp_types::DiagnosticTag::DEPRECATED]));
        assert!(old.tags.deprecated && !old.tags.unnecessary);
        let both = with_tags(Some(vec![
            lsp_types::DiagnosticTag::DEPRECATED,
            lsp_types::DiagnosticTag::UNNECESSARY,
        ]));
        assert!(both.tags.deprecated && both.tags.unnecessary);
        assert!(!with_tags(None).tags.any());
        assert!(!with_tags(Some(Vec::new())).tags.any());
        let unknown: lsp_types::DiagnosticTag = serde_json::from_value(json!(7)).unwrap();
        assert!(!with_tags(Some(vec![unknown])).tags.any());

        // Rule code (string or number), source, href, and missing/empty-source handling (#1540).
        let ruff_wire: lsp_types::Diagnostic = serde_json::from_value(json!({
            "range": { "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 9 } },
            "severity": 2,
            "code": "F401",
            "codeDescription": { "href": "https://docs.astral.sh/ruff/rules/unused-import" },
            "source": "Ruff",
            "message": "`os` imported but unused"
        }))
        .unwrap();
        let code = convert_diagnostic("srv", &ruff_wire)
            .code
            .expect("the code is kept");
        assert_eq!(code.value, "F401");
        assert_eq!(code.source.as_deref(), Some("Ruff"));
        assert_eq!(
            code.href.as_deref(),
            Some("https://docs.astral.sh/ruff/rules/unused-import")
        );
        assert_eq!(code.label("ruff"), "Ruff(F401)");

        let ts_wire: lsp_types::Diagnostic = serde_json::from_value(json!({
            "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 1 } },
            "code": 2322,
            "message": "Type 'string' is not assignable to type 'number'."
        }))
        .unwrap();
        let ts_code = convert_diagnostic("srv", &ts_wire).code.unwrap();
        assert_eq!(
            (
                ts_code.value.as_str(),
                ts_code.source.as_deref(),
                ts_code.href.as_deref()
            ),
            ("2322", None, None)
        );
        assert_eq!(ts_code.label("typescript"), "typescript(2322)");

        let no_code = lsp_types::Diagnostic {
            message: "unclassified".into(),
            source: Some(String::from("rustc")),
            ..Default::default()
        };
        assert_eq!(convert_diagnostic("srv", &no_code).code, None);
        let blank_src: lsp_types::Diagnostic = serde_json::from_value(json!({
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
            "code": "E1", "source": "", "message": "m"
        }))
        .unwrap();
        assert_eq!(
            convert_diagnostic("srv", &blank_src)
                .code
                .unwrap()
                .label(""),
            "E1"
        );
    }

    /// #533: server-initiated semantic-token, inlay-hint, and workspace-diagnostic
    /// refresh requests acknowledge and set only their own re-pull flag.
    #[test]
    fn router_refresh_requests_set_only_their_own_flag() {
        for (method, expected) in [
            ("workspace/semanticTokens/refresh", 0),
            ("workspace/inlayHint/refresh", 1),
            ("workspace/diagnostic/refresh", 2),
        ] {
            let flags = [
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            ];
            let (diag_tx, _diag_rx) = std_mpsc::channel();
            let (prog_tx, _prog_rx) = std_mpsc::channel();
            let mut router = ClientState::router(
                "srv".into(),
                flags[0].clone(),
                flags[1].clone(),
                flags[2].clone(),
                diag_tx,
                prog_tx,
                Vec::new(),
                Default::default(),
                Default::default(),
            );
            block_on(request(&mut router, method, serde_json::Value::Null))
                .unwrap_or_else(|e| panic!("{method} should be acknowledged: {e:?}"));
            for (idx, flag) in flags.iter().enumerate() {
                assert_eq!(
                    flag.load(Ordering::Relaxed),
                    idx == expected,
                    "{method}: flag {idx} mismatch"
                );
            }
        }
    }

    /// Router absorbs arbitrary vendor notifications without breaking the
    /// mainloop and answers `workspace/workspaceFolders` with the folder list.
    #[test]
    fn router_absorbs_unhandled_notifications_and_answers_workspace_folders() {
        let (diag_tx, _diag_rx) = std_mpsc::channel();
        let (prog_tx, _prog_rx) = std_mpsc::channel();
        let mut router = ClientState::router(
            "basedpyright".into(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            diag_tx,
            prog_tx,
            vec![WorkspaceFolder {
                uri: Url::from_file_path("/tmp/ws").unwrap(),
                name: "ws".into(),
            }],
            Default::default(),
            Default::default(),
        );
        for method in [
            "pyright/beginProgress",
            "foo/bar",
            "experimental/dap",
            "rust-analyzer/serverStatus",
        ] {
            notify(&mut router, method, json!({}));
        }
        let value = block_on(request(
            &mut router,
            "workspace/workspaceFolders",
            serde_json::Value::Null,
        ))
        .expect("workspace/workspaceFolders must be answered, not declined");
        assert_eq!(value, json!([{ "uri": "file:///tmp/ws", "name": "ws" }]));
    }

    /// #1599: `window/*` router handlers forward errors, questions, and
    /// `showDocument` requests to the app while keeping plain notes/logs in
    /// OUTPUT, and return the picked action, `null`, or `{ "success": ... }`.
    #[test]
    fn router_window_messages_questions_and_show_document() {
        let (mut router, rx) = router_with_updates("rust-analyzer");
        notify(
            &mut router,
            "window/showMessage",
            json!({ "type": 1, "message": "Failed to load workspaces." }),
        );
        let update = rx.try_recv().expect("error showMessage is forwarded");
        assert_eq!(update.server, "rust-analyzer");
        match update.event {
            ServerEvent::Message { level, text } => {
                assert_eq!(level, lsp_types::MessageType::ERROR);
                assert_eq!(text, "Failed to load workspaces.");
            }
            other => panic!("expected Message, got {other:?}"),
        }

        // Plain Info showMessage and any logMessage stay in OUTPUT.
        notify(
            &mut router,
            "window/showMessage",
            json!({ "type": 3, "message": "Loading packages..." }),
        );
        notify(
            &mut router,
            "window/logMessage",
            json!({ "type": 1, "message": "go list failed" }),
        );
        assert!(rx.try_recv().is_err(), "chatter must not be forwarded");

        // `window/showMessageRequest`: picked action vs dismissed (`null`).
        let answer = request(
            &mut router,
            "window/showMessageRequest",
            json!({
                "type": 2,
                "message": "go.mod needs updating",
                "actions": [{ "title": "Update" }, { "title": "Ignore" }]
            }),
        );
        let ServerEvent::Question {
            text,
            actions,
            reply,
            ..
        } = rx.try_recv().expect("question forwarded").event
        else {
            panic!("expected Question");
        };
        assert_eq!(text, "go.mod needs updating");
        let titles: Vec<&str> = actions.iter().map(|a| a.title.as_str()).collect();
        assert_eq!(titles, ["Update", "Ignore"]);
        reply.send(Some(actions[0].clone())).unwrap();
        assert_eq!(
            block_on(answer).expect("answered"),
            json!({ "title": "Update" })
        );

        let dismissed = request(
            &mut router,
            "window/showMessageRequest",
            json!({ "type": 3, "message": "Pick one", "actions": [{ "title": "A" }] }),
        );
        drop(rx.try_recv().expect("question forwarded"));
        assert_eq!(
            block_on(dismissed).expect("answered"),
            serde_json::Value::Null
        );

        // `window/showDocument`: external link accepted, local file dropped.
        let reply = request(
            &mut router,
            "window/showDocument",
            json!({ "uri": "https://go.dev/gopls", "external": true }),
        );
        match rx.try_recv().expect("forwarded").event {
            ServerEvent::ShowDocument {
                uri,
                external,
                take_focus,
                selection,
                reply: shown,
            } => {
                assert_eq!(uri.as_str(), "https://go.dev/gopls");
                assert!(external);
                assert!(take_focus, "takeFocus defaults to true");
                assert!(selection.is_none());
                shown.send(true).unwrap();
            }
            other => panic!("expected ShowDocument, got {other:?}"),
        }
        assert_eq!(
            block_on(reply).expect("answered"),
            json!({ "success": true })
        );

        let reply = request(
            &mut router,
            "window/showDocument",
            json!({
                "uri": "file:///tmp/a.go",
                "takeFocus": false,
                "selection": { "start": { "line": 4, "character": 2 }, "end": { "line": 4, "character": 6 } }
            }),
        );
        match rx.try_recv().expect("forwarded").event {
            ServerEvent::ShowDocument {
                external,
                take_focus,
                selection,
                ..
            } => {
                assert!(!external, "external defaults to false");
                assert!(!take_focus, "takeFocus: false is carried");
                assert_eq!(selection.map(|r| r.start.line), Some(4));
            }
            other => panic!("expected ShowDocument, got {other:?}"),
        }
        assert_eq!(
            block_on(reply).expect("answered"),
            json!({ "success": false })
        );
    }

    #[test]
    fn apply_workspace_edit_forwards_to_app_and_returns_applied_or_reason() {
        let (mut router, rx) = router_with_updates("vtsls");
        let reply = request(
            &mut router,
            "workspace/applyEdit",
            json!({
                "label": "Update imports",
                "edit": {
                    "changes": {
                        "file:///tmp/index.ts": [{
                            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 4 } },
                            "newText": "cart"
                        }]
                    }
                }
            }),
        );
        match rx.try_recv().expect("forwarded").event {
            ServerEvent::ApplyEdit { label, edit, reply } => {
                assert_eq!(label.as_deref(), Some("Update imports"));
                assert!(edit.changes.is_some());
                reply.send(Ok(())).unwrap();
            }
            other => panic!("expected ApplyEdit, got {other:?}"),
        }
        assert_eq!(
            block_on(reply).expect("answered"),
            json!({ "applied": true })
        );

        let reply = request(
            &mut router,
            "workspace/applyEdit",
            json!({ "edit": { "changes": {} } }),
        );
        match rx.try_recv().expect("forwarded").event {
            ServerEvent::ApplyEdit { reply, .. } => {
                reply.send(Err(String::from("outside workspace"))).unwrap();
            }
            other => panic!("expected ApplyEdit, got {other:?}"),
        }
        let val = block_on(reply).expect("answered");
        assert_eq!(val["applied"], json!(false));
        assert_eq!(val["failureReason"], json!("outside workspace"));

        let reply = request(
            &mut router,
            "workspace/applyEdit",
            json!({ "edit": { "changes": {} } }),
        );
        drop(rx.try_recv().expect("forwarded"));
        let val = block_on(reply).expect("answered");
        assert_eq!(val["applied"], json!(false));
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("build test tokio runtime")
            .block_on(fut)
    }

    fn server_on_path(cmd: &str) -> bool {
        let Some(path) = std::env::var_os("PATH") else {
            return false;
        };
        for entry in std::env::split_paths(&path) {
            let candidate = entry.join(cmd);
            if !candidate.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(&candidate)
                    && meta.permissions().mode() & 0o111 != 0
                {
                    return true;
                }
            }
            #[cfg(not(unix))]
            {
                return true;
            }
        }
        false
    }

    fn first_available_python_server() -> Option<ServerConfig> {
        if server_on_path("basedpyright-langserver") {
            Some(ServerConfig::basedpyright())
        } else if server_on_path("pyright-langserver") {
            Some(ServerConfig::pyright())
        } else {
            None
        }
    }

    fn run_initialize_shutdown(config: ServerConfig) {
        // The tempdir comes first because the probe has to run in the SAME
        // working directory the real spawn will use; see `server_runs_here`.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize tempdir");
        if let Err(reason) = server_runs_here(&config, &root) {
            eprintln!(
                "SKIPPED: {} does not run on this machine: {reason}",
                config.command
            );
            return;
        }
        let rt = LspRuntime::new().expect("runtime");
        let display_name = config.name;

        let result: Result<()> = rt.handle().block_on(async move {
            let (diag_tx, _diag_rx) = std_mpsc::channel();
            let (prog_tx, _prog_rx) = std_mpsc::channel();
            let mut client = LspClient::spawn(
                &config,
                &root,
                ClientCapabilities::default(),
                None,
                None,
                &[],
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                diag_tx,
                prog_tx,
            )
            .await?;
            client.shutdown().await
        });

        if let Err(e) = result {
            // The machine question was already answered above, so a failure
            // here is croft's handshake, not this box (#545).
            panic!("{display_name} runs on this machine, but the handshake failed: {e:#}");
        }
    }

    /// Whether this machine can actually RUN the server, asked BEFORE the
    /// handshake (#545). `Err` carries the reason, so the skip can say it.
    ///
    /// Classifying the handshake ERROR instead does not work, and the
    /// re-break proved it: feeding rust-analyzer malformed `initialize`
    /// params makes it EXIT rather than reply, which arrives as
    /// `ServiceStopped` - the same thing a rustup shim whose toolchain lacks
    /// the component produces. The two states are indistinguishable after the
    /// fact, so the environment question has to be settled first, and then any
    /// handshake failure is a failure.
    ///
    /// A server that exits without being spoken to cannot serve croft here: a
    /// real one blocks reading stdin. That is what separates "installed" from
    /// "runnable", which `server_on_path` (a file that exists and is +x)
    /// cannot see.
    ///
    /// `workspace_root` is not decoration. `LspClient::spawn` runs the server
    /// with `current_dir(workspace_root)`, and for a rustup shim the cwd is
    /// what SELECTS the toolchain: probing from the repo (whose
    /// `rust-toolchain.toml` pins a channel carrying the `rust-analyzer`
    /// component) while the real spawn runs in a tempdir (where the default
    /// channel may not carry it) answers a different question and turns a
    /// machine fact into a panic blaming croft. Reproduced on a box where
    /// `RUSTUP_TOOLCHAIN` was not exported.
    fn server_runs_here(config: &ServerConfig, workspace_root: &Path) -> Result<(), String> {
        let mut child = std::process::Command::new(&config.command)
            .args(&config.args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Kept rather than discarded: when the answer is "cannot run
            // here", this is the only evidence of WHY, and the skip line is
            // where it belongs.
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn failed: {e}"))?;
        // Never a fresh constant: what decides whether a launch failure has
        // printed and exited yet is suite contention, not this server
        // (CONTRIBUTING, "Waiting on a spawned process in a test"). Node
        // servers like basedpyright-langserver are exactly the case a fixed
        // budget turns into a coin flip.
        std::thread::sleep(crate::test_budget::spawn_budget(
            std::time::Duration::from_millis(200),
        ));
        let probed = child.try_wait();
        // Kill and reap on EVERY path, including the unexpected one: unwinding
        // straight out of the match left the server running for the rest of
        // the test binary.
        let _ = child.kill();
        let _ = child.wait();
        let exited = match probed {
            Ok(None) => None,
            Ok(Some(status)) => Some(status),
            // Not an answer to the question asked, so it must not spend the
            // skip exit - that is the #545 shape all over again.
            Err(e) => panic!("try_wait on {}: {e}", config.command),
        };
        let Some(status) = exited else {
            return Ok(());
        };
        Err(match child.stderr.take() {
            // Read on a thread with a deadline. A pipe reaches EOF only when
            // EVERY write end closes, not when the direct child exits, so a
            // launcher that forks and exits leaves its grandchild holding this
            // one - and a plain `read_to_string` there hangs forever inside a
            // test the CI workflow puts no `timeout-minutes` on. No configured
            // server forks today; the helper is generic over `ServerConfig`.
            Some(mut err) => {
                let (tx, rx) = std_mpsc::channel();
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut said = String::new();
                    let _ = err.read_to_string(&mut said);
                    let _ = tx.send(said);
                });
                match rx.recv_timeout(crate::test_budget::spawn_budget(
                    std::time::Duration::from_millis(200),
                )) {
                    Ok(said) if !said.trim().is_empty() => {
                        format!("exited {status} before the handshake: {}", said.trim())
                    }
                    _ => format!("exited {status} before the handshake"),
                }
            }
            None => format!("exited {status} before the handshake"),
        })
    }

    /// #545: `server_runs_here` distinguishes a live stdin-reading process from
    /// one that exits immediately or cannot spawn.
    #[test]
    fn the_probe_separates_a_process_that_stays_alive_from_one_that_exits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut blocks = ServerConfig::ruff();
        blocks.command = "cat".into();
        blocks.args = Vec::new();
        assert!(
            server_runs_here(&blocks, tmp.path()).is_ok(),
            "a process that sits reading stdin is what a real server looks like"
        );

        let mut exits = blocks.clone();
        exits.command = "true".into();
        let reason = server_runs_here(&exits, tmp.path())
            .expect_err("a process that exits at once cannot serve croft here");
        assert!(
            reason.contains("before the handshake"),
            "the skip must be able to say why, got {reason:?}"
        );

        let mut missing = blocks.clone();
        missing.command = "croft-no-such-language-server".into();
        assert!(
            server_runs_here(&missing, tmp.path())
                .expect_err("a command that cannot be launched")
                .contains("spawn failed"),
            "a missing binary is the ordinary skip, not a panic"
        );
    }

    /// #545: a process that passes the probe but never answers `initialize`
    /// must fail the test rather than skip.
    #[test]
    #[should_panic(expected = "handshake failed")]
    fn a_server_that_runs_but_never_answers_initialize_fails_the_test() {
        let mut stub = ServerConfig::ruff();
        stub.name = "stub";
        stub.command = "sh".into();
        let outlives_the_probe =
            crate::test_budget::spawn_budget(std::time::Duration::from_millis(200)) * 3;
        stub.args = vec![
            "-c".into(),
            format!("sleep {}", outlives_the_probe.as_secs_f32().ceil()),
        ];
        run_initialize_shutdown(stub);
    }

    /// #545: live `initialize` and `shutdown` handshake for each installed
    /// language server on `PATH` (basedpyright/pyright, rust-analyzer, ruff).
    #[test]
    fn initialize_and_shutdown_installed_servers() {
        let mut servers = Vec::new();
        if let Some(config) = first_available_python_server() {
            servers.push(config);
        } else {
            eprintln!("SKIPPED: no basedpyright/pyright on PATH");
        }
        if server_on_path("rust-analyzer") {
            servers.push(ServerConfig::rust_analyzer());
        } else {
            eprintln!("SKIPPED: rust-analyzer not on PATH");
        }
        if server_on_path("ruff") {
            servers.push(ServerConfig::ruff());
        } else {
            eprintln!("SKIPPED: ruff not on PATH");
        }
        for config in servers {
            run_initialize_shutdown(config);
        }
    }

    /// #1082: `documentColor` → `colorPresentation` must preserve `f64`
    /// channels verbatim instead of truncating through `lsp-types`'s `f32`
    /// (which turned `0.6` into `0.6000000238418579`).
    #[test]
    fn color_presentation_round_trips_f64_channels_without_f32_noise() {
        for alpha in ["0.6", "0.9", "0.5019607843137255"] {
            let incoming = format!(
                r#"[{{"range":{{"start":{{"line":1,"character":12}},"end":{{"line":1,"character":33}}}},"color":{{"red":0.058823529411764705,"green":0.09019607843137255,"blue":0.16470588235294117,"alpha":{alpha}}}}}]"#
            );
            let parsed: Vec<WireColorInformation> = serde_json::from_str(&incoming).unwrap();
            assert_eq!(parsed.len(), 1);
            let params = WireColorPresentationParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse("file:///style.css").unwrap(),
                },
                color: parsed[0].color,
                range: parsed[0].range,
            };
            let outgoing = serde_json::to_string(&params).unwrap();
            assert!(
                outgoing.contains(&format!(r#""alpha":{alpha}"#)),
                "expected exact alpha {alpha} in {outgoing}"
            );
            assert!(
                !outgoing.contains("0.6000000238418579"),
                "f32 widening noise leaked into {outgoing}"
            );
        }
    }

    /// The virtual environment this server inherits from the active Python
    /// selection, or none when the server is for another language.
    fn python_server_venv(config: &ServerConfig, root: &Path) -> Option<std::path::PathBuf> {
        python_server_env(config, root).and_then(|p| p.virtual_env)
    }

    /// #1372: a Python language server gets the project venv (`.venv`,
    /// `venv`, then `.env`) as `VIRTUAL_ENV` and, for the pyright family, as
    /// `python.pythonPath`; the venv's `bin` never goes on its `PATH`; no
    /// venv leaves `VIRTUAL_ENV` alone; other servers never get one.
    #[test]
    fn python_server_spawn_env_picks_up_project_venv_folders() {
        let make_venv = |root: &Path, name: &str| {
            let bin = root.join(name).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let py = bin.join("python");
            std::fs::write(&py, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            root.join(name)
        };
        let env_map = |cmd: &Command| -> std::collections::HashMap<String, Option<String>> {
            cmd.as_std()
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|val| val.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        let py_cfg = ServerConfig::ty();
        let node_extra = std::path::PathBuf::from("/opt/node/bin");

        // `venv/` is picked up; only `extra_path` goes ahead of PATH.
        let tmp = tempfile::tempdir().unwrap();
        let venv_dir = make_venv(tmp.path(), "venv");
        let venv = python_server_venv(&py_cfg, tmp.path());
        assert_eq!(venv.as_deref(), Some(venv_dir.as_path()));
        let mut cmd = Command::new(&py_cfg.command);
        configure_server_env(&mut cmd, venv.as_deref(), std::slice::from_ref(&node_extra));
        let envs = env_map(&cmd);
        assert_eq!(
            envs.get("VIRTUAL_ENV").and_then(|v| v.as_deref()),
            Some(venv_dir.to_string_lossy().as_ref())
        );
        let path = envs
            .get("PATH")
            .and_then(|v| v.as_deref())
            .expect("PATH set");
        let parts: Vec<std::path::PathBuf> = std::env::split_paths(path).collect();
        assert_eq!(parts[0], node_extra);
        assert!(
            !parts.contains(&venv_dir.join("bin")),
            "the venv's bin stays off the server's PATH: {parts:?}"
        );

        // `.venv/` takes precedence over `venv/`.
        let dot_venv = make_venv(tmp.path(), ".venv");
        assert_eq!(
            python_server_venv(&py_cfg, tmp.path()).as_deref(),
            Some(dot_venv.as_path())
        );

        // `.env/` is also discovered when neither `.venv/` nor `venv/` exists.
        let tmp_env = tempfile::tempdir().unwrap();
        let dot_env = make_venv(tmp_env.path(), ".env");
        assert_eq!(
            python_server_venv(&py_cfg, tmp_env.path()).as_deref(),
            Some(dot_env.as_path())
        );

        // No venv folder: `VIRTUAL_ENV` is not overridden (inherited env kept),
        // and with no `extra_path` neither is PATH.
        let empty = tempfile::tempdir().unwrap();
        let none = python_server_venv(&py_cfg, empty.path());
        assert_eq!(none, None);
        let mut cmd4 = Command::new(&py_cfg.command);
        configure_server_env(&mut cmd4, none.as_deref(), &[]);
        assert!(!env_map(&cmd4).contains_key("VIRTUAL_ENV"));
        assert!(!env_map(&cmd4).contains_key("PATH"));

        // Non-Python servers never get a venv even when `venv/` exists.
        assert_eq!(
            python_server_venv(&ServerConfig::rust_analyzer(), tmp.path()),
            None
        );

        // The type checkers are told the python itself; ruff needs none.
        for cfg in [ServerConfig::pyright(), ServerConfig::basedpyright()] {
            assert_eq!(
                venv_settings(&cfg, &dot_venv.join("bin/python")),
                Some(serde_json::json!({
                    "python": { "pythonPath": dot_venv.join("bin").join("python") }
                })),
                "{}",
                cfg.name
            );
        }
        // A system Python has no `VIRTUAL_ENV` to say, so ty is told too.
        assert_eq!(
            venv_settings(&ServerConfig::ty(), Path::new("/usr/bin/python3")),
            Some(serde_json::json!({
                "ty": { "configuration": { "environment": { "python": "/usr/bin/python3" } } }
            }))
        );
        assert_eq!(venv_settings(&ServerConfig::ruff(), &dot_venv), None);

        // Security (#1372): a bare server name must resolve from trusted
        // `extra_path` / inherited `PATH`, never from the project's
        // `.venv/bin`, so a project-supplied `.venv/bin/ty` can never hijack `ty`.
        let empty_path = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fake_sys = tempfile::tempdir().unwrap();
            let trusted_ty = fake_sys.path().join("ty");
            std::fs::write(&trusted_ty, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&trusted_ty, std::fs::Permissions::from_mode(0o755)).unwrap();
            let untrusted_ty = dot_venv.join("bin/ty");
            std::fs::write(&untrusted_ty, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&untrusted_ty, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            assert_eq!(
                resolve_server_program("ty", &[], Some(fake_sys.path().as_os_str())),
                Some(trusted_ty),
                "bare command resolves to trusted inherited PATH, not workspace .venv/bin"
            );
            // When absent from trusted PATH, refuse rather than letting child PATH
            // pick up `.venv/bin/ty`.
            assert_eq!(
                resolve_server_program("ty", &[], Some(empty_path.path().as_os_str())),
                None
            );
        }
        // Explicit absolute paths are preserved untouched.
        let abs = "/opt/lsp/bin/ty";
        assert_eq!(
            resolve_server_program(abs, &[], Some(empty_path.path().as_os_str())),
            Some(std::path::PathBuf::from(abs))
        );
    }

    /// #1372: a server found through a relative `PATH` folder is started by
    /// its absolute path. The child runs in the workspace root, where the
    /// relative path would name another file, or none.
    #[cfg(unix)]
    #[test]
    fn a_server_on_a_relative_path_folder_starts_by_its_absolute_path() {
        use std::os::unix::fs::PermissionsExt;
        let tools = tempfile::tempdir().unwrap();
        let server = tools.path().join("fake-ls");
        std::fs::write(&server, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        // `../../tmp/xyz` from croft's own folder: relative, yet it names
        // the temp folder, without writing into the checkout.
        let cwd = std::env::current_dir().unwrap();
        let up = cwd.components().count() - 1;
        let mut relative: std::path::PathBuf = std::iter::repeat_n("..", up).collect();
        relative.push(tools.path().strip_prefix("/").unwrap());
        assert!(relative.is_relative());
        let found = resolve_server_program("fake-ls", &[], Some(relative.as_os_str()))
            .expect("found on the relative folder");
        assert!(found.is_absolute(), "{found:?}");
        assert_eq!(
            std::fs::canonicalize(&found).unwrap(),
            std::fs::canonicalize(&server).unwrap()
        );
    }

    /// #1372: a launcher that finds its interpreter on `PATH`
    /// (`#!/usr/bin/env node`, as npm's pyright-langserver does) runs the
    /// trusted one, never one planted in the project's `.venv/bin`.
    #[cfg(unix)]
    #[test]
    fn a_python_server_launcher_never_runs_an_interpreter_planted_in_the_venv() {
        use std::os::unix::fs::PermissionsExt;
        let exe = |path: &Path, body: &str| {
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let workspace = tempfile::tempdir().unwrap();
        let bin = workspace.path().join(".venv").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        exe(&bin.join("python"), "#!/bin/sh\n");
        exe(&bin.join("croft-test-node"), "#!/bin/sh\necho planted\n");
        let trusted = tempfile::tempdir().unwrap();
        exe(
            &trusted.path().join("croft-test-node"),
            "#!/bin/sh\necho trusted\n",
        );
        exe(
            &trusted.path().join("fake-pyright-langserver"),
            "#!/usr/bin/env croft-test-node\n",
        );
        let cfg = ServerConfig {
            command: String::from("fake-pyright-langserver"),
            ..ServerConfig::pyright()
        };
        let extra = [trusted.path().to_path_buf()];
        let program = resolve_server_program(&cfg.command, &extra, None).expect("launcher found");
        let venv = python_server_venv(&cfg, workspace.path());
        assert!(venv.is_some(), "the project venv is found");
        let mut command = Command::new(&program);
        command.current_dir(workspace.path());
        configure_server_env(&mut command, venv.as_deref(), &extra);
        let out = crate::proc::output_retrying_busy(command.as_std_mut()).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "trusted",
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

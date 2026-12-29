use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;

use anyhow::Result;
use lsp_types::{
    ClientCapabilities, CodeActionCapabilityResolveSupport, CodeActionClientCapabilities,
    CodeActionKindLiteralSupport, CodeActionLiteralSupport, CodeActionOrCommand,
    CodeActionProviderCapability, CodeActionResponse, CompletionClientCapabilities,
    CompletionItemCapability, CompletionItemKind, CompletionItemKindCapability, CompletionResponse,
    DeclarationCapability, DiagnosticServerCapabilities, DocumentChangeOperation, DocumentChanges,
    DocumentSymbol, DocumentSymbolClientCapabilities, DocumentSymbolResponse,
    GotoDefinitionResponse, HoverContents, HoverProviderCapability,
    ImplementationProviderCapability, Location, MarkedString, MarkupKind, OneOf, Position,
    PublishDiagnosticsClientCapabilities, SemanticTokenModifier, SemanticTokenType,
    SemanticTokensClientCapabilities, SemanticTokensClientCapabilitiesRequests,
    SemanticTokensFullOptions, SemanticTokensRangeResult, SemanticTokensResult,
    SemanticTokensServerCapabilities, SemanticTokensWorkspaceClientCapabilities,
    ServerCapabilities, SymbolKind, TextDocumentClientCapabilities, TextEdit, TokenFormat,
    TypeDefinitionProviderCapability, Url, WindowClientCapabilities, WorkspaceClientCapabilities,
    WorkspaceEdit,
};
use tokio::sync::{Mutex as TokioMutex, mpsc as tokio_mpsc, oneshot};

use crate::ext_manifest::config::{Language, ServerConfig};
use crate::log_file;
use crate::lsp::client::LspClient;
use crate::lsp::registry::ServerRegistry;
use crate::lsp::runtime::LspRuntime;
use crate::text_edit::TextSpanEdit;

mod capabilities;
mod code_actions;
mod completion;
mod decorations;
mod diagnostics;
mod discovery;
mod documents;
mod eslint;
pub use eslint::workspace_uses_eslint;
mod formatting;
mod hover;
mod navigation;
mod rename;
mod semantic_tokens;
mod servers;
mod symbols;
mod text_ranges;
mod worker;
use capabilities::*;
pub use code_actions::CodeActionCommand;
pub use code_actions::CodeActionItem;
use code_actions::*;
pub use completion::CompletionItem;
pub use completion::CompletionResult;
pub use completion::CompletionTrigger;
pub use completion::InlineCompletionResult;
pub use completion::InlineItem;
pub use completion::ListedItem;
pub use completion::SignatureInfo;
pub use completion::SignatureSource;
use completion::*;
pub use decorations::ColorItem;
pub use decorations::DocumentLinkItem;
pub use decorations::FoldRangeKind;
pub use decorations::FoldingRangeItem;
pub use decorations::InlayHintItem;
use decorations::*;
pub use diagnostics::Diagnostic;
pub use diagnostics::DiagnosticCode;
pub use diagnostics::DiagnosticOrigin;
pub use diagnostics::DiagnosticSeverity;
pub use diagnostics::DiagnosticTags;
pub use diagnostics::DiagnosticsUpdate;
pub use diagnostics::diagnostics_by_source;
pub use diagnostics::diagnostics_source;
pub use diagnostics::diagnostics_store_key;
pub use diagnostics::one_line;
use diagnostics::*;
pub use discovery::is_on_path;
pub use discovery::path_and_first_line_to_language;
pub use discovery::path_to_language;
use discovery::*;
use documents::*;
pub use formatting::FormatResult;
pub use hover::HoverResult;
pub use hover::RustAnalyzerResult;
use hover::*;
pub use navigation::DeclarationResult;
pub use navigation::DefinitionResult;
pub use navigation::HierarchyKind;
pub use navigation::TypeDefinitionResult;
use navigation::*;
pub use rename::FileRenameOp;
pub use rename::PrepareRenameResult;
use rename::*;
use semantic_tokens::*;
use servers::*;
pub use symbols::OutlineKind;
pub use symbols::OutlineSymbol;
pub use symbols::WorkspaceSymbolItem;
use symbols::*;
#[cfg(any(test, feature = "test-hooks"))]
pub use text_ranges::DocumentHighlightsResult;
pub use text_ranges::LinkedEditingResult;
pub use text_ranges::OccurrenceItem;
use text_ranges::*;
use worker::*;

/// Something a server tells the user rather than the editor: its work-done
/// progress and its `window/*` messages, in the order it sent them.
#[derive(Debug)]
pub struct ServerUpdate {
    pub server: String,
    pub event: ServerEvent,
}

#[derive(Debug)]
pub enum ServerEvent {
    /// A `$/progress` update: `Some(text)` while a task is running (Begin /
    /// Report) and `None` when it ends (End), so the app can show or clear
    /// the per-server status (e.g. "rust-analyzer: Indexing 112/340 33%").
    Progress(Option<String>),
    /// A `window/showMessage` the user should see (#1599): an error, a
    /// warning, or a note with a link in it, such as rust-analyzer's
    /// "Failed to load workspaces" or gopls's "open your browser to …".
    /// Other notes and every `window/logMessage` stay in OUTPUT.
    Message {
        /// Read by the tests, to prove the level is forwarded.
        #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
        level: lsp_types::MessageType,
        text: String,
    },
    /// A `window/showMessageRequest`: a question with `actions` to pick
    /// from. The pick, or `None` when the user dismisses it, goes back on
    /// `reply`; dropping `reply` answers `None` too.
    Question {
        text: String,
        actions: Vec<lsp_types::MessageActionItem>,
        reply: oneshot::Sender<Option<lsp_types::MessageActionItem>>,
    },
    /// A `window/showDocument`: open `uri` in a tab, or in the browser when
    /// `external`, with `selection` selected, moving keyboard focus to it
    /// only when `take_focus`. Whether it was shown goes back on `reply`;
    /// dropping `reply` answers "not shown".
    ShowDocument {
        uri: lsp_types::Url,
        external: bool,
        take_focus: bool,
        selection: Option<lsp_types::Range>,
        reply: oneshot::Sender<bool>,
    },
    /// A `workspace/applyEdit` request from the server (#1001): apply text
    /// edits and file create/rename/delete operations, then report `Ok(())`
    /// or `Err(failure_reason)` on `reply`. Dropping `reply` answers not
    /// applied.
    ApplyEdit {
        label: Option<String>,
        edit: lsp_types::WorkspaceEdit,
        reply: oneshot::Sender<Result<(), String>>,
    },
}

/// Whether a `window/showMessage` is worth interrupting the user for: an
/// error or a warning, or a note that points somewhere (gopls answers
/// "Browse documentation" with "open your browser to <url>"). Anything else
/// is chatter that OUTPUT keeps.
pub fn message_is_shown(level: lsp_types::MessageType, text: &str) -> bool {
    use lsp_types::MessageType as MT;
    level == MT::ERROR
        || level == MT::WARNING
        || (level == MT::INFO && (text.contains("https://") || text.contains("http://")))
}

enum Cmd {
    AllowEslint {
        project: eslint::Project,
        lang: Language,
    },
    Configure(crate::lsp::settings::Settings),
    /// Gracefully shut every server down (LSP `shutdown`+`exit`, then await the
    /// child) and acknowledge on `done`. Sent by `LspManager`'s Drop so servers
    /// exit cleanly instead of being SIGKILLed by `kill_on_drop`.
    Shutdown {
        done: oneshot::Sender<()>,
    },
    OpenDoc {
        path: PathBuf,
        text: String,
        /// Only a manual override is pinned. The worker can re-evaluate
        /// automatic detection when language manifests change (#1066).
        language: Option<Language>,
        edit_seq: Option<u64>,
        epoch: u64,
        cache_generation: Option<u64>,
    },
    /// Stop and start again the servers that serve `path` (#1621), leaving
    /// every other language's servers running.
    RestartServersFor {
        path: PathBuf,
    },
    /// Stop and start again every running server for `language` (e.g. Python
    /// after changing the workspace's Python interpreter, #1373).
    RestartLanguage {
        language: Language,
    },
    /// Serve from `registry` from now on: the installed extensions or the
    /// disable set changed (#1842).
    ReplaceRegistry {
        registry: ServerRegistry,
    },
    /// A managed server for `lang` just finished installing in the background
    /// (#1119): probe and spawn any registered servers that are not already
    /// running on the live roots of `lang` and of every other language that
    /// server serves, without touching existing clients.
    ProbeInstalledServers {
        lang: Language,
    },
    /// Spawn the servers for every language whose project-root marker sits
    /// in the workspace root, before any file of theirs is opened (#27):
    /// rust-analyzer's cold indexing then overlaps with the user browsing
    /// the tree instead of starting at the first `.rs` open.
    PrewarmWorkspace,
    /// Replace the secondary workspace-root set (multi-root, #147): widens
    /// the project-root bound for future opens and prewarms roots that are
    /// new, so an added folder's servers start like a fresh workspace's.
    SetExtraRoots {
        roots: Vec<PathBuf>,
    },
    /// Pull whole-project diagnostics from every server that advertises
    /// `workspaceDiagnostics` (#533). Carries nothing: the previous result
    /// ids live with the client they were issued by.
    RequestWorkspaceDiagnostics,
    RequestSemanticTokens {
        path: PathBuf,
        seq: u64,
        generation: u64,
    },
    RequestSemanticTokensRange {
        path: PathBuf,
        start_line: u32,
        end: Position,
        seq: u64,
        generation: u64,
    },
    /// Persist a full semantic-token batch to the on-disk cache off the UI
    /// thread using the worker's already-synced `DocState::last_text`.
    StoreSemanticCache {
        path: PathBuf,
        seq: u64,
        legend: Arc<Vec<String>>,
        data: Vec<u32>,
    },
    RequestInlayHints {
        path: PathBuf,
        start_line: u32,
        end: Position,
        seq: u64,
        partial: bool,
    },
    RequestDocumentLinks {
        path: PathBuf,
        seq: u64,
    },
    RequestCodeLens {
        path: PathBuf,
        seq: u64,
    },
    RequestFoldingRanges {
        path: PathBuf,
        seq: u64,
    },
    RequestDocumentColors {
        path: PathBuf,
        seq: u64,
    },
    RequestColorPresentations {
        request_id: u64,
        path: PathBuf,
        color: (f64, f64, f64, f64),
        start: (u32, u32),
        end: (u32, u32),
    },
    ChangeDoc {
        path: PathBuf,
        text: String,
        edit_seq: Option<u64>,
        epoch: u64,
    },
    /// Single-line in-place edit patch, avoiding a whole-document join on the
    /// UI thread and full-document diff on the worker.
    ChangeDocLine {
        path: PathBuf,
        row: usize,
        line: String,
        edit_seq: Option<u64>,
        epoch: u64,
    },
    SaveDoc {
        path: PathBuf,
        text: String,
    },
    CloseDoc {
        path: PathBuf,
    },
    RequestCompletion {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        trigger: CompletionTrigger,
    },
    ResolveCompletion {
        request_id: u64,
        path: PathBuf,
        item: Arc<ListedItem>,
    },
    RequestSignatureHelp {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        previous: Option<(SignatureSource, usize)>,
    },
    RequestHover {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RustAnalyzer {
        request_id: u64,
        path: PathBuf,
        request: crate::lsp::rust_analyzer::RaRequest,
        line: u32,
        character: u32,
    },
    RequestDefinition {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestDocumentSymbols {
        path: PathBuf,
        seq: u64,
    },
    RequestDeclaration {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestTypeDefinition {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestImplementation {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestWorkspaceSymbols {
        request_id: u64,
        query: String,
    },
    RequestReferences {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestDocumentHighlights {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestLinkedEditing {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestInlineCompletion {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestSelectionRanges {
        request_id: u64,
        path: PathBuf,
        positions: Vec<(u32, u32)>,
    },
    RequestCallHierarchy {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        incoming: bool,
    },
    RequestTypeHierarchy {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        supertypes: bool,
    },
    RequestRename {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        new_name: String,
    },
    RequestPrepareRename {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
    },
    RequestWillRenameFiles {
        request_id: u64,
        renames: Vec<FileRenameOp>,
    },
    DidRenameFiles {
        renames: Vec<FileRenameOp>,
    },
    DidChangeWatchedFiles {
        changes: Vec<(PathBuf, lsp_types::FileChangeType)>,
    },
    RequestFormatting {
        request_id: u64,
        path: PathBuf,
        tab_size: u32,
        insert_spaces: bool,
    },
    RequestOnTypeFormatting {
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        ch: char,
        tab_size: u32,
        insert_spaces: bool,
    },
    RequestRangeFormatting {
        request_id: u64,
        path: PathBuf,
        start: (u32, u32),
        end: (u32, u32),
        tab_size: u32,
        insert_spaces: bool,
    },
    RequestCodeAction {
        request_id: u64,
        path: PathBuf,
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
        diagnostics: Vec<Diagnostic>,
        only: Option<String>,
    },
    ResolveCodeAction {
        request_id: u64,
        path: PathBuf,
        server: String,
        /// The full original `CodeAction` as JSON, sent back to the server intact.
        action: serde_json::Value,
    },
    ExecuteCommand {
        path: PathBuf,
        server: Option<String>,
        command: String,
        arguments: Vec<serde_json::Value>,
    },
}

/// One published language server entry in [`LangCapabilitySupport`], carrying
/// the client's shared exit flag so `Developer: Show Memory Usage` drops a
/// server as soon as its process exits even while the editor is idle (#694).
struct RunningServerEntry {
    name: String,
    pid: Option<u32>,
    exited: Arc<AtomicBool>,
}

/// Per-document wire version and editor edit-sequence tracking (#1001):
/// `queued_seq` is recorded on the UI thread before enqueueing `OpenDoc` /
/// `ChangeDoc`, while `wire_version` and `synced_seq` are updated by the
/// worker once the corresponding change has actually been sent.
#[derive(Default, Debug, Clone, Copy)]
pub(super) struct DocumentSyncState {
    pub(super) wire_version: Option<i32>,
    pub(super) synced_seq: Option<u64>,
    pub(super) queued_seq: Option<u64>,
    /// Monotonically increasing queue epoch for open/change commands on this
    /// path so older worker completions never clear a newer hold (#1001).
    pub(super) queue_epoch: u64,
    /// Queue epoch of the latest sequence-less `open_doc` / `change_doc` (such
    /// as an approval proposal check) that replaced the server's text without
    /// an editor `edit_seq`.
    pub(super) untracked_epoch: Option<u64>,
}

/// Per-language support for the optional, capability-gated navigation methods,
/// published by the worker once a server has spawned and read synchronously by
/// the app at menu-build time. The app only shows "Go to Declaration" /
/// "Go to Type Definition" for languages whose server actually implements the
/// matching method (so Declaration is hidden for TypeScript, whose vtsls
/// advertises `declarationProvider: false`), mirroring VS Code.
#[derive(Default)]
struct LangCapabilitySupport {
    declaration: HashMap<Language, bool>,
    type_definition: HashMap<Language, bool>,
    implementation: HashMap<Language, bool>,
    references: HashMap<Language, bool>,
    formatting: HashMap<Language, bool>,
    code_action: HashMap<Language, bool>,
    call_hierarchy: HashMap<Language, bool>,
    /// The server instances, by (language, project root) as
    /// `request_inline_completion` picks them, one of whose running servers
    /// offers inline completions (#607).
    inline_completion: HashSet<ClientKey>,
    /// Whether a server for the language wants `willRenameFiles` (#610).
    will_rename: HashMap<Language, bool>,
    /// Concatenated on-type trigger characters per language (#254);
    /// a missing entry means "not probed yet".
    on_type_triggers: HashMap<Language, String>,
    /// The `triggerCharacters` of each server instance's completion server
    /// (#929), by (language, project root) as `request_completion` picks it;
    /// no entry while none of that instance's running servers completes.
    completion_triggers: HashMap<ClientKey, String>,
    /// The project root each open document's servers run at (#929), so a
    /// file's typed triggers are those of the server that answers it.
    document_roots: HashMap<PathBuf, PathBuf>,
    /// The wire version and editor edit sequence sent for each open document (#1001).
    document_versions: HashMap<PathBuf, DocumentSyncState>,
    /// The language each open document was opened under (#1066), so files
    /// routed by shebang or a manual Language Mode override consult the right
    /// server's triggers and inline-completion capabilities.
    document_languages: HashMap<PathBuf, Language>,
    /// The wire version each closed document's next open starts at (#1066).
    /// A Language Mode switch reopens a file, and a late edit from the server
    /// it left names a version the new document must never reuse.
    document_next_versions: HashMap<PathBuf, i32>,
    /// The servers reporting on each open document, by name (#851): the
    /// built-in Markdown lint stands down for a file only while rumdl
    /// reports on it. A document the app never opened here (one shown only
    /// in a split's other group) has no entry, and a server leaves the
    /// lists it was on when it is retired from document pulls or given up
    /// on after crashing.
    document_servers: HashMap<PathBuf, Vec<String>>,
    /// Every server open on each open document, by name (#1626), retired
    /// from document pulls or not: a server that let one diagnostic pull
    /// lapse still answers other requests, so this, not
    /// `document_servers`, says whether it serves the file.
    document_clients: HashMap<PathBuf, Vec<String>>,
    /// Live language server processes by `(language, project_root)` for
    /// `Developer: Show Memory Usage` (#694).
    running_servers: HashMap<ClientKey, Vec<RunningServerEntry>>,
}
type CapabilitySupport = Arc<StdMutex<LangCapabilitySupport>>;

pub struct LspManager {
    /// The servers registered per language once the disable set is
    /// applied (#1511), so the app can tell whether a server is in play.
    registered_servers: HashMap<Language, Vec<&'static str>>,
    server_languages: HashMap<Language, Language>,
    /// Monotonic stamp handed to each semantic-token request. `seq`
    /// identifies CONTENT, not a request: `sync_lsp` and a server-driven
    /// refresh can have two full requests in flight at the same seq, and the
    /// retry loop emits an EMPTY batch after exhausting its backoff — so
    /// without an ordering stamp a late empty loser can blank a good overlay
    /// and be persisted to the content-keyed cache.
    semantic_generation: std::sync::atomic::AtomicU64,
    cmd_tx: tokio_mpsc::UnboundedSender<Cmd>,
    /// Every kind of reply the worker sends back, each on its own channel.
    replies: Replies,
    /// Test hook: a sender into every reply channel, so app tests can
    /// answer a request without a server.
    #[cfg(any(test, feature = "test-hooks"))]
    reply_test_tx: ResultSenders,
    /// Test hook: the text each document was last opened or changed with.
    #[cfg(any(test, feature = "test-hooks"))]
    synced_texts: std::sync::Mutex<HashMap<PathBuf, String>>,
    /// Test hook: the language each document was last opened with (#1066).
    #[cfg(any(test, feature = "test-hooks"))]
    synced_languages: std::sync::Mutex<HashMap<PathBuf, Option<Language>>>,
    capability_support: CapabilitySupport,
    semantic_refresh: Arc<AtomicBool>,
    inlay_refresh: Arc<AtomicBool>,
    diagnostic_refresh: Arc<AtomicBool>,
    /// Set by the worker when it restarted a language server that exited
    /// (#694); see [`LspManager::take_servers_restarted`].
    servers_restarted: Arc<AtomicBool>,
    next_request_id: u64,
    /// Read by the app tests, to prove the servers follow a workspace change.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    workspace_root: PathBuf,
    /// Tokio runtime hosting [`worker_loop`]; populated immediately when eager,
    /// or after Frame 1 when deferred so startup spawns 0 Tokio threads before paint.
    runtime: Arc<StdMutex<Option<LspRuntime>>>,
    /// Latched on `Drop` so a deferred post-first-frame init skips booting
    /// Tokio if the manager already dropped before Frame 1 finished.
    runtime_dropped: Arc<AtomicBool>,
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.runtime_dropped.store(true, Ordering::Release);
        // Ask the worker to gracefully shut every server down, and block until
        // it acks. We run on the app's main thread (not inside the LSP runtime),
        // so block_on the runtime handle is valid. An overall cap keeps an
        // unresponsive server from hanging app exit; afterwards the fields drop
        // — `cmd_tx` closes the worker loop and `runtime` joins the thread.
        let rt = self.runtime.lock().ok().and_then(|mut g| g.take());
        if let Some(rt) = rt {
            let (done_tx, done_rx) = oneshot::channel();
            if self.cmd_tx.send(Cmd::Shutdown { done: done_tx }).is_ok() {
                let _ = rt.handle().block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(3), done_rx).await
                });
            }
        }
    }
}

/// Where a document ends, as an LSP position: the last line's index and its
/// length in UTF-16 units. A text ending in `\n` ends at the start of the
/// empty line after it. This is the end of a whole-document request range;
/// strict servers such as rust-analyzer reject any later end (#1490).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn document_end(text: &str) -> Position {
    let line = text.matches('\n').count() as u32;
    let last = text.rsplit('\n').next().unwrap_or("");
    Position::new(line, last.encode_utf16().count() as u32)
}

/// The end of a range over a document's rows up to `end_row` (exclusive):
/// the start of that row, or the document's end when the range reaches it,
/// since a row past the last one is out of range (#1490).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn rows_end(text: &str, end_row: u32) -> Position {
    let end = document_end(text);
    if end_row <= end.line {
        Position::new(end_row, 0)
    } else {
        end
    }
}

impl LspManager {
    pub fn new(workspace_root: PathBuf) -> Result<Self> {
        let disabled = crate::prefs::Prefs::load_or_default().disabled_extensions;
        Self::new_with_disabled(workspace_root, &disabled, false)
    }

    /// Build an `LspManager` reusing an already-loaded `disabled` extension set
    /// (avoiding a duplicate `Prefs::load_or_default` disk read). When
    /// `defer_runtime` is true, the Tokio thread pool and worker task boot via
    /// [`crate::startup_gate::spawn_after_first_frame`] while commands buffer
    /// safely in the unbounded channel.
    pub fn new_with_disabled(
        workspace_root: PathBuf,
        disabled: &std::collections::BTreeSet<String>,
        defer_runtime: bool,
    ) -> Result<Self> {
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
        let worker = cmd_tx.downgrade();
        let (senders, replies) = reply_channels();
        #[cfg(any(test, feature = "test-hooks"))]
        let reply_test_tx = senders.clone();
        let capability_support: CapabilitySupport =
            Arc::new(StdMutex::new(LangCapabilitySupport::default()));
        let semantic_refresh = Arc::new(AtomicBool::new(false));
        let inlay_refresh = Arc::new(AtomicBool::new(false));
        let diagnostic_refresh = Arc::new(AtomicBool::new(false));
        let servers_restarted = Arc::new(AtomicBool::new(false));
        let root = workspace_root.clone();
        // Load user-installed extensions (`~/.config/croft/extensions`) and merge
        // them with the bundled ones. The language table must be initialised
        // before the first file open resolves a language, and the registry must
        // see the same user servers, so both are built from one read here.
        let user_with_dirs = crate::ext_manifest::read_extension_sources_with_dirs(
            &crate::ext_manifest::user_extensions_dir(),
        );
        let user_refs: Vec<&str> = user_with_dirs.iter().map(|(_, s)| s.as_str()).collect();
        // The language table keeps every language identity (so file detection and
        // highlighting stay intact); only server registration honors the disable
        // set, so a disabled LSP extension stops spawning without losing its
        // language. The set is read from prefs at construction; a live add,
        // removal or toggle reaches a running manager through
        // `reload_extensions`.
        crate::ext_manifest::languages::reload_with_user_sources(&user_refs);
        crate::highlight::load_enabled_grammars_once(&user_with_dirs, disabled);
        let registry = ServerRegistry::with_user_extensions_filtered(&user_refs, disabled);
        let registered_servers = registered_servers_of(&registry);
        let server_languages = registry.server_languages();

        let runtime: Arc<StdMutex<Option<LspRuntime>>> = Arc::new(StdMutex::new(None));
        let runtime_dropped = Arc::new(AtomicBool::new(false));
        let cap_clone = capability_support.clone();
        let sem_clone = semantic_refresh.clone();
        let inl_clone = inlay_refresh.clone();
        let diag_clone = diagnostic_refresh.clone();
        let rest_clone = servers_restarted.clone();

        if defer_runtime {
            let rt_slot = Arc::clone(&runtime);
            let dropped = Arc::clone(&runtime_dropped);
            crate::startup_gate::spawn_after_first_frame(move || {
                if dropped.load(Ordering::Acquire) {
                    return;
                }
                let Ok(rt) = LspRuntime::new() else {
                    return;
                };
                rt.handle().spawn(worker_loop(
                    root, registry, cmd_rx, worker, senders, cap_clone, sem_clone, inl_clone,
                    diag_clone, rest_clone,
                ));
                if let Ok(mut guard) = rt_slot.lock()
                    && !dropped.load(Ordering::Acquire)
                {
                    *guard = Some(rt);
                }
            });
        } else {
            let rt = LspRuntime::new()?;
            rt.handle().spawn(worker_loop(
                root, registry, cmd_rx, worker, senders, cap_clone, sem_clone, inl_clone,
                diag_clone, rest_clone,
            ));
            *runtime.lock().unwrap() = Some(rt);
        }

        Ok(Self {
            registered_servers,
            server_languages,
            semantic_generation: std::sync::atomic::AtomicU64::new(0),
            cmd_tx,
            replies,
            #[cfg(any(test, feature = "test-hooks"))]
            reply_test_tx,
            #[cfg(any(test, feature = "test-hooks"))]
            synced_texts: Default::default(),
            #[cfg(any(test, feature = "test-hooks"))]
            synced_languages: Default::default(),
            capability_support,
            semantic_refresh,
            inlay_refresh,
            diagnostic_refresh,
            servers_restarted,
            next_request_id: 1,
            workspace_root,
            runtime,
            runtime_dropped,
        })
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Allocate the next request id, send the command `make` builds around
    /// it, and return the id the reply will echo.
    fn send_request(&mut self, make: impl FnOnce(u64) -> Cmd) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        let _ = self.cmd_tx.send(make(id));
        id
    }

    fn server_language(&self, lang: Language) -> Language {
        self.server_languages.get(&lang).copied().unwrap_or(lang)
    }

    /// What the servers for `lang` reported in the per-language capability
    /// map `pick` names. `None` means no server has reported yet.
    fn language_supports(
        &self,
        lang: Language,
        pick: fn(&LangCapabilitySupport) -> &HashMap<Language, bool>,
    ) -> Option<bool> {
        let support = self.capability_support.lock().ok()?;
        pick(&support).get(&self.server_language(lang)).copied()
    }
}

/// Per-document `(result_id, flattened_data)` cache for `semanticTokens/full/delta`.
type SemanticPrevCache = Arc<TokioMutex<HashMap<PathBuf, (String, Vec<u32>)>>>;

struct ManagedClient {
    name: String,
    /// Additive (framework / supplementary) server (#2276): fans out alongside
    /// the primary server instead of acting as a first-registered-wins fallback.
    additive: bool,
    /// Child process id captured at spawn for live RSS reporting (#694).
    pid: Option<u32>,
    /// Shared with [`LspClient`]'s main-loop task; flipped to `true` when the
    /// server exits (#694).
    exited: Arc<AtomicBool>,
    client: Arc<TokioMutex<LspClient>>,
    supports_completion: bool,
    /// Its completion `triggerCharacters` (#929), as one string.
    completion_triggers: String,
    supports_signature_help: bool,
    /// Whether the server answers `workspace/diagnostic` (#533), read from
    /// the capability's inner `workspaceDiagnostics` flag rather than the
    /// outer `Option` - see `workspace_diagnostics_supported`.
    ///
    /// Written but not yet read: the request slice filters on it. Verified
    /// not to warn - a forced non-test rebuild under `-D warnings` with no
    /// `allow` is clean, because the field is written in a real constructor.
    supports_workspace_diagnostics: bool,
    /// The server's own `diagnosticProvider.identifier`, echoed back on every
    /// pull (#533). A server that registered more than one diagnostic source
    /// uses it to tell which one a previous result id belongs to, so sending
    /// `None` where it published an identifier throws its incrementality away.
    diagnostic_identifier: Option<String>,
    /// Result ids from this server's last pull (#533), behind the same async
    /// mutex the client is: a pull runs off the worker loop, so the cache has
    /// to outlive the borrow that started it.
    diagnostic_result_ids: Arc<TokioMutex<DiagnosticResultIds>>,
    /// Paths with outstanding problems, including files with no result id
    /// or open document. Retiring the server withdraws those rows too.
    workspace_files: Arc<StdMutex<HashSet<PathBuf>>>,
    /// Set once this server has let a `workspace/diagnostic` request expire,
    /// after which it is never pulled again for the life of the client.
    ///
    /// A request that times out cannot be cancelled: async-lsp assigns the id
    /// and parks the response sender in the mainloop's `outgoing` map, which
    /// is drained only by a response ARRIVING with that id (async-lsp 0.2.4
    /// `lib.rs:604`). A server that never answers therefore leaves one entry
    /// behind per request, forever. Since `workspace/diagnostic/refresh` is
    /// server-driven and unrated, a server that refreshes and then stalls
    /// would accrue one leak per refresh for the whole session. Asking it
    /// once and then stopping bounds the damage at exactly one.
    diagnostic_pull_stalled: Arc<AtomicBool>,
    /// Whether to send this server `textDocument/didSave`, and with the text
    /// or without it, read from its `textDocumentSync` (#854).
    save_notify: SaveNotify,
    /// Whether this server advertised `TextDocumentSyncKind::INCREMENTAL`.
    supports_incremental_sync: bool,
    /// Whether the server answers `textDocument/diagnostic` (#866), which
    /// advertising `diagnosticProvider` at all promises. croft declares the
    /// pull capability for the workspace pull (#533), and servers such as
    /// rumdl and the VS Code JSON, CSS and HTML servers then stop pushing,
    /// so for them a document pull is the only way diagnostics arrive.
    supports_document_diagnostics: bool,
    /// Set once this server lets a document pull expire; it is not asked
    /// again, for the reason `diagnostic_pull_stalled` gives.
    document_pull_stalled: Arc<AtomicBool>,
    /// Set once this server lets a prepareRename expire (#1677); later
    /// renames go straight to the word-under-cursor prompt, for the reason
    /// `diagnostic_pull_stalled` gives: an abandoned request leaks a
    /// mainloop entry, so one leak per client, not one per F2.
    prepare_rename_stalled: Arc<AtomicBool>,
    /// The newest pull generation per document (#866). A pull an edit has
    /// overtaken neither goes out nor, answered late, lands over a newer one.
    document_pull_generations: Arc<StdMutex<HashMap<PathBuf, u64>>>,
    supports_hover: bool,
    supports_definition: bool,
    supports_document_symbol: bool,
    supports_declaration: bool,
    supports_type_definition: bool,
    supports_implementation: bool,
    supports_references: bool,
    supports_document_highlight: bool,
    supports_linked_editing: bool,
    /// Offers `textDocument/inlineCompletion` (#607).
    supports_inline_completion: bool,
    supports_selection_range: bool,
    supports_call_hierarchy: bool,
    supports_type_hierarchy: bool,
    supports_workspace_symbols: bool,
    supports_rename: bool,
    supports_prepare_rename: bool,
    supports_formatting: bool,
    /// The server's on-type formatting trigger characters, when it
    /// advertises the provider (#254).
    on_type_triggers: Option<String>,
    supports_range_formatting: bool,
    supports_code_action: bool,
    /// The server's semantic-token legend (token-type names by index),
    /// captured at spawn. `None` when the server advertises no
    /// `semanticTokensProvider` with full-document support.
    semantic_legend: Option<Arc<Vec<String>>>,
    /// Whether the server's `semanticTokensProvider` also advertises range
    /// support. Used to prefer a purpose-built, incremental highlighter (e.g.
    /// ty, which answers in tens of ms even on a huge cold workspace and
    /// supports range) over one that only does full-document tokens after a
    /// slow whole-tree enumeration (e.g. basedpyright). See
    /// `request_semantic_tokens`.
    semantic_supports_range: bool,
    /// Whether the server's `semanticTokensProvider` advertises
    /// `full.delta == true` (`textDocument/semanticTokens/full/delta`).
    semantic_supports_delta: bool,
    /// Last `(result_id, flattened_data)` returned by this server per document
    /// path so subsequent edits can issue `semanticTokens/full/delta` and
    /// splice tiny `SemanticTokensEdit`s locally instead of re-fetching full
    /// arrays.
    semantic_prev: SemanticPrevCache,
    /// Whether the server advertises an `inlayHintProvider`
    /// (rust-analyzer, vtsls, gopls do; ruff does not).
    supports_inlay_hints: bool,
    supports_document_link: bool,
    /// `codeLensProvider` (#608), and whether it resolves lenses lazily.
    supports_code_lens: bool,
    code_lens_resolve: bool,
    /// The commands the server runs itself (`executeCommandProvider`).
    server_commands: Arc<Vec<String>>,
    supports_folding_range: bool,
    supports_document_color: bool,
    /// The paths this server wants `willRenameFiles` / `didRenameFiles`
    /// for (#610); `None` when it does not advertise the operation.
    will_rename: Option<Arc<crate::lsp::file_ops::FileOpFilters>>,
    did_rename: Option<Arc<crate::lsp::file_ops::FileOpFilters>>,
}

impl ManagedClient {
    /// A started server's state: what it said it can do, and fresh
    /// bookkeeping for the requests croft will send it.
    fn new(name: String, client: LspClient, support: ServerSupport) -> Self {
        let ServerSupport {
            supports_completion,
            completion_triggers,
            supports_signature_help,
            supports_workspace_diagnostics,
            diagnostic_identifier,
            save_notify,
            supports_incremental_sync,
            supports_document_diagnostics,
            supports_hover,
            supports_definition,
            supports_document_symbol,
            supports_declaration,
            supports_type_definition,
            supports_implementation,
            supports_references,
            supports_document_highlight,
            supports_linked_editing,
            supports_inline_completion,
            supports_selection_range,
            supports_call_hierarchy,
            supports_type_hierarchy,
            supports_workspace_symbols,
            supports_rename,
            supports_prepare_rename,
            supports_formatting,
            on_type_triggers,
            supports_range_formatting,
            supports_code_action,
            semantic_legend,
            semantic_supports_range,
            semantic_supports_delta,
            supports_inlay_hints,
            supports_document_link,
            supports_code_lens,
            code_lens_resolve,
            server_commands,
            supports_folding_range,
            supports_document_color,
            will_rename,
            did_rename,
        } = support;
        let pid = client.pid();
        let exited = client.exited_flag();
        Self {
            name,
            additive: false,
            pid,
            exited,
            client: Arc::new(TokioMutex::new(client)),
            supports_completion,
            completion_triggers,
            supports_signature_help,
            supports_workspace_diagnostics,
            diagnostic_identifier,
            diagnostic_result_ids: Arc::new(TokioMutex::new(DiagnosticResultIds::default())),
            workspace_files: Default::default(),
            diagnostic_pull_stalled: Arc::new(AtomicBool::new(false)),
            save_notify,
            supports_incremental_sync,
            supports_document_diagnostics,
            document_pull_stalled: Arc::new(AtomicBool::new(false)),
            prepare_rename_stalled: Arc::new(AtomicBool::new(false)),
            document_pull_generations: Arc::new(StdMutex::new(HashMap::new())),
            supports_hover,
            supports_definition,
            supports_document_symbol,
            supports_declaration,
            supports_type_definition,
            supports_implementation,
            supports_references,
            supports_document_highlight,
            supports_linked_editing,
            supports_inline_completion,
            supports_selection_range,
            supports_call_hierarchy,
            supports_type_hierarchy,
            supports_workspace_symbols,
            supports_rename,
            supports_prepare_rename,
            supports_formatting,
            on_type_triggers,
            supports_range_formatting,
            supports_code_action,
            semantic_legend,
            semantic_supports_range,
            semantic_supports_delta,
            semantic_prev: Arc::new(TokioMutex::new(HashMap::new())),
            supports_inlay_hints,
            supports_document_link,
            supports_code_lens,
            code_lens_resolve,
            server_commands,
            supports_folding_range,
            supports_document_color,
            will_rename,
            did_rename,
        }
    }

    /// Mark whether this server is an additive framework server (#2276).
    fn with_additive(mut self, additive: bool) -> Self {
        self.additive = additive;
        self
    }
}

/// Servers are keyed by language AND the file's project root, not language
/// alone. A monorepo has one `.venv` (and `pyproject.toml`) per sub-project, so
/// a single server rooted at croft's workspace root can't resolve any of them.
/// Following Zed's model, croft runs a server instance per (configured language family, project
/// root); each is rooted at the project so basedpyright/rust-analyzer/gopls
/// auto-detect that project's environment.
type ClientKey = (Language, PathBuf);

/// Why [`WorkerState::pick_server`] found no server to ask.
enum NoServer {
    /// The file is not open, or no server set exists for its language and
    /// root: the request is dropped without a reply (a hover gets an empty
    /// one).
    Unknown,
    /// Servers run for the file, but none carries the method.
    Unsupported,
}

struct WorkerState {
    eslint: eslint::Projects,
    settings: crate::lsp::settings::Settings,
    workspace_root: PathBuf,
    /// Secondary workspace roots (multi-root, #147). Servers stay one
    /// instance per (language, project root); these only widen the bound
    /// `project_root_for` walks within, so a file under a secondary root
    /// spawns its servers AT that root instead of falling back to the
    /// primary — the per-root-instance model every server supports.
    extra_roots: Vec<PathBuf>,
    registry: ServerRegistry,
    clients: HashMap<ClientKey, Vec<ManagedClient>>,
    docs: HashMap<PathBuf, DocState>,
    /// The language picked by hand for a file the app has open (#1066), kept
    /// apart from `docs`: a file whose server did not start has no entry
    /// there, and reopening it must not fall back to detection.
    picked_languages: HashMap<PathBuf, Language>,
    /// The language each open file was last sent under, detected or picked.
    /// Its `docs` entry goes when a restarted server can't take it back, and
    /// a later edit to one line of a script carries no `#!` line to detect
    /// the language from again (#1066).
    sent_languages: HashMap<PathBuf, Language>,
    capability_support: CapabilitySupport,
    // Shared with every spawned client's router; a client sets it on a
    // `workspace/semanticTokens/refresh` and the app polls + clears it.
    semantic_refresh: Arc<AtomicBool>,
    // Same contract for `workspace/inlayHint/refresh`.
    inlay_refresh: Arc<AtomicBool>,
    // Same contract for `workspace/diagnostic/refresh` (#533); the app polls
    // it and asks for a fresh workspace pull.
    diagnostic_refresh: Arc<AtomicBool>,
    // Cloned into every spawned client's router so the server-pushed
    // `textDocument/publishDiagnostics` notifications reach the app.
    diagnostics_tx: std_mpsc::Sender<DiagnosticsUpdate>,
    /// True on a successful workspace pull (even an empty one), false
    /// when its server retires and the next report is still pending.
    workspace_report_tx: std_mpsc::Sender<bool>,
    // Cloned into every spawned client's router so server `$/progress`
    // notifications (rust-analyzer indexing, etc.) reach the status bar.
    progress_tx: std_mpsc::Sender<ServerUpdate>,
    restarts: ServerRestarts,
    /// Latest in-flight background decoration task per `(path, kind)` so a new
    /// edit/scroll immediately aborts superseded RPCs (which also triggers
    /// `$/cancelRequest` via `async-lsp`'s `Drop` hook).
    in_flight_decorations: HashMap<(PathBuf, &'static str), tokio::task::JoinHandle<()>>,
}

/// Restart bookkeeping for servers that exited under a live workspace.
#[derive(Default)]
struct ServerRestarts {
    /// When each key's servers were last restarted, newest last.
    attempts: HashMap<ClientKey, Vec<std::time::Instant>>,
    /// Keys whose servers used up [`MAX_RESTARTS`]: left down until the
    /// workspace re-roots or croft restarts, so a crash loop cannot spin.
    gave_up: std::collections::HashSet<ClientKey>,
    /// When each framework server, which restarts by itself, last did so.
    framework_attempts: HashMap<(ClientKey, String), Vec<std::time::Instant>>,
    /// Framework servers that used up their own [`MAX_RESTARTS`]: no probe
    /// for another server starts them again until the root's servers are
    /// restarted.
    framework_gave_up: std::collections::HashSet<(ClientKey, String)>,
    /// Servers that never answered `initialize` for a root. They are not
    /// started there again until the root's servers are restarted, since
    /// each attempt holds the worker loop for the whole time limit.
    unanswered: std::collections::HashSet<(ClientKey, &'static str)>,
    /// Keys whose restart lost a server that ran before it, with the names
    /// of the servers that ran. The next pass restarts them as a set again: a
    /// non-empty list is never re-probed, and a lone missing server cannot be
    /// added to documents the others hold.
    incomplete: HashMap<ClientKey, Vec<String>>,
    /// Set by [`WorkerState::restart_dead_servers`] for the respawn it has
    /// already counted, so `ensure_clients` does not count it again: the
    /// servers that ran before it, which the respawn must bring back.
    respawn: Option<Vec<String>>,
    /// Raised after a restart; the app polls it to re-open its tabs.
    restarted: Arc<AtomicBool>,
}

struct DocState {
    language: Language,
    /// A hand-picked mode survives changes to filename and shebang rules.
    language_by_hand: bool,
    /// The canonical server-family language under which this document's client
    /// set lives in `WorkerState::clients` (#1061).
    server_language: Language,
    project_root: PathBuf,
    version: i32,
    /// Editor `edit_seq` matching `last_text` when opened or edited via
    /// sequence-tracked sync (`open_doc_seq` / `change_doc_seq` /
    /// `change_doc_line_seq`); `None` after an untracked replacement.
    last_seq: Option<u64>,
    /// Last full text transmitted to servers for this document, used to compute
    /// minimal UTF-16 incremental ranges and replay didOpen on late installs.
    last_text: String,
    /// Set after a partial or failed `didOpen`/`didChange` so the next change
    /// sends full text with a strictly newer version instead of an incremental
    /// delta against a diverged baseline (#1001).
    force_full_sync: bool,
}

impl DocState {
    fn client_key(&self) -> ClientKey {
        (self.server_language, self.project_root.clone())
    }
}

/// The reply channels the worker sends results back on, bundled so
/// `worker_loop` keeps a small argument list as request kinds grow.
/// [`Replies`] holds the other end of each; [`reply_channels`] makes both.
#[cfg_attr(any(test, feature = "test-hooks"), derive(Clone))]
struct ResultSenders {
    completion: std_mpsc::Sender<CompletionResult>,
    signature_help: std_mpsc::Sender<SignatureHelpResult>,
    hover: std_mpsc::Sender<HoverResult>,
    rust_analyzer: std_mpsc::Sender<RustAnalyzerResult>,
    definition: std_mpsc::Sender<DefinitionResult>,
    document_symbols: std_mpsc::Sender<DocumentSymbolsResult>,
    declaration: std_mpsc::Sender<DeclarationResult>,
    type_definition: std_mpsc::Sender<TypeDefinitionResult>,
    implementation: std_mpsc::Sender<ImplementationResult>,
    references: std_mpsc::Sender<ReferencesResult>,
    document_highlights: std_mpsc::Sender<DocumentHighlightsResult>,
    linked_editing: std_mpsc::Sender<LinkedEditingResult>,
    inline_completion: std_mpsc::Sender<InlineCompletionResult>,
    selection_ranges: std_mpsc::Sender<SelectionRangesResult>,
    call_hierarchy: std_mpsc::Sender<CallHierarchyResult>,
    workspace_symbols: std_mpsc::Sender<WorkspaceSymbolsResult>,
    rename: std_mpsc::Sender<RenameResult>,
    prepare_rename: std_mpsc::Sender<PrepareRenameResult>,
    will_rename_files: std_mpsc::Sender<WillRenameFilesResult>,
    formatting: std_mpsc::Sender<FormatResult>,
    on_type_formatting: std_mpsc::Sender<FormatResult>,
    code_action: std_mpsc::Sender<CodeActionResult>,
    semantic_tokens: std_mpsc::Sender<SemanticTokensUpdate>,
    inlay_hints: std_mpsc::Sender<InlayHintsUpdate>,
    document_links: std_mpsc::Sender<DocumentLinksUpdate>,
    code_lens: std_mpsc::Sender<CodeLensUpdate>,
    folding_ranges: std_mpsc::Sender<FoldingRangesUpdate>,
    document_colors: std_mpsc::Sender<DocumentColorsUpdate>,
    color_presentations: std_mpsc::Sender<ColorPresentationsResult>,
    diagnostics: std_mpsc::Sender<DiagnosticsUpdate>,
    workspace_report: std_mpsc::Sender<bool>,
    progress: std_mpsc::Sender<ServerUpdate>,
}

/// The app's end of the reply channels: one receiver per kind of reply,
/// named and ordered as in [`ResultSenders`]. Each kind keeps its own
/// channel, so one kind's replies arrive in the order they were sent and
/// the app drains the kinds in its own fixed order each tick.
struct Replies {
    completion: std_mpsc::Receiver<CompletionResult>,
    signature_help: std_mpsc::Receiver<SignatureHelpResult>,
    hover: std_mpsc::Receiver<HoverResult>,
    rust_analyzer: std_mpsc::Receiver<RustAnalyzerResult>,
    definition: std_mpsc::Receiver<DefinitionResult>,
    document_symbols: std_mpsc::Receiver<DocumentSymbolsResult>,
    declaration: std_mpsc::Receiver<DeclarationResult>,
    type_definition: std_mpsc::Receiver<TypeDefinitionResult>,
    implementation: std_mpsc::Receiver<ImplementationResult>,
    references: std_mpsc::Receiver<ReferencesResult>,
    document_highlights: std_mpsc::Receiver<DocumentHighlightsResult>,
    linked_editing: std_mpsc::Receiver<LinkedEditingResult>,
    inline_completion: std_mpsc::Receiver<InlineCompletionResult>,
    selection_ranges: std_mpsc::Receiver<SelectionRangesResult>,
    call_hierarchy: std_mpsc::Receiver<CallHierarchyResult>,
    workspace_symbols: std_mpsc::Receiver<WorkspaceSymbolsResult>,
    rename: std_mpsc::Receiver<RenameResult>,
    prepare_rename: std_mpsc::Receiver<PrepareRenameResult>,
    will_rename_files: std_mpsc::Receiver<WillRenameFilesResult>,
    formatting: std_mpsc::Receiver<FormatResult>,
    on_type_formatting: std_mpsc::Receiver<FormatResult>,
    code_action: std_mpsc::Receiver<CodeActionResult>,
    semantic_tokens: std_mpsc::Receiver<SemanticTokensUpdate>,
    inlay_hints: std_mpsc::Receiver<InlayHintsUpdate>,
    document_links: std_mpsc::Receiver<DocumentLinksUpdate>,
    code_lens: std_mpsc::Receiver<CodeLensUpdate>,
    folding_ranges: std_mpsc::Receiver<FoldingRangesUpdate>,
    document_colors: std_mpsc::Receiver<DocumentColorsUpdate>,
    color_presentations: std_mpsc::Receiver<ColorPresentationsResult>,
    diagnostics: std_mpsc::Receiver<DiagnosticsUpdate>,
    workspace_report: std_mpsc::Receiver<bool>,
    progress: std_mpsc::Receiver<ServerUpdate>,
}

/// One channel per kind of reply: the worker's senders and the app's
/// receivers, paired by name.
fn reply_channels() -> (ResultSenders, Replies) {
    let (completion, completion_rx) = std_mpsc::channel();
    let (signature_help, signature_help_rx) = std_mpsc::channel();
    let (hover, hover_rx) = std_mpsc::channel();
    let (rust_analyzer, rust_analyzer_rx) = std_mpsc::channel();
    let (definition, definition_rx) = std_mpsc::channel();
    let (document_symbols, document_symbols_rx) = std_mpsc::channel();
    let (declaration, declaration_rx) = std_mpsc::channel();
    let (type_definition, type_definition_rx) = std_mpsc::channel();
    let (implementation, implementation_rx) = std_mpsc::channel();
    let (references, references_rx) = std_mpsc::channel();
    let (document_highlights, document_highlights_rx) = std_mpsc::channel();
    let (linked_editing, linked_editing_rx) = std_mpsc::channel();
    let (inline_completion, inline_completion_rx) = std_mpsc::channel();
    let (selection_ranges, selection_ranges_rx) = std_mpsc::channel();
    let (call_hierarchy, call_hierarchy_rx) = std_mpsc::channel();
    let (workspace_symbols, workspace_symbols_rx) = std_mpsc::channel();
    let (rename, rename_rx) = std_mpsc::channel();
    let (prepare_rename, prepare_rename_rx) = std_mpsc::channel();
    let (will_rename_files, will_rename_files_rx) = std_mpsc::channel();
    let (formatting, formatting_rx) = std_mpsc::channel();
    let (on_type_formatting, on_type_formatting_rx) = std_mpsc::channel();
    let (code_action, code_action_rx) = std_mpsc::channel();
    let (semantic_tokens, semantic_tokens_rx) = std_mpsc::channel();
    let (inlay_hints, inlay_hints_rx) = std_mpsc::channel();
    let (document_links, document_links_rx) = std_mpsc::channel();
    let (code_lens, code_lens_rx) = std_mpsc::channel();
    let (folding_ranges, folding_ranges_rx) = std_mpsc::channel();
    let (document_colors, document_colors_rx) = std_mpsc::channel();
    let (color_presentations, color_presentations_rx) = std_mpsc::channel();
    let (diagnostics, diagnostics_rx) = std_mpsc::channel();
    let (workspace_report, workspace_report_rx) = std_mpsc::channel();
    let (progress, progress_rx) = std_mpsc::channel();
    (
        ResultSenders {
            completion,
            signature_help,
            hover,
            rust_analyzer,
            definition,
            document_symbols,
            declaration,
            type_definition,
            implementation,
            references,
            document_highlights,
            linked_editing,
            inline_completion,
            selection_ranges,
            call_hierarchy,
            workspace_symbols,
            rename,
            prepare_rename,
            will_rename_files,
            formatting,
            on_type_formatting,
            code_action,
            semantic_tokens,
            inlay_hints,
            document_links,
            code_lens,
            folding_ranges,
            document_colors,
            color_presentations,
            diagnostics,
            progress,
            workspace_report,
        },
        Replies {
            completion: completion_rx,
            signature_help: signature_help_rx,
            hover: hover_rx,
            rust_analyzer: rust_analyzer_rx,
            definition: definition_rx,
            document_symbols: document_symbols_rx,
            declaration: declaration_rx,
            type_definition: type_definition_rx,
            implementation: implementation_rx,
            references: references_rx,
            document_highlights: document_highlights_rx,
            linked_editing: linked_editing_rx,
            inline_completion: inline_completion_rx,
            selection_ranges: selection_ranges_rx,
            call_hierarchy: call_hierarchy_rx,
            workspace_symbols: workspace_symbols_rx,
            rename: rename_rx,
            prepare_rename: prepare_rename_rx,
            will_rename_files: will_rename_files_rx,
            formatting: formatting_rx,
            on_type_formatting: on_type_formatting_rx,
            code_action: code_action_rx,
            semantic_tokens: semantic_tokens_rx,
            inlay_hints: inlay_hints_rx,
            document_links: document_links_rx,
            code_lens: code_lens_rx,
            folding_ranges: folding_ranges_rx,
            document_colors: document_colors_rx,
            color_presentations: color_presentations_rx,
            diagnostics: diagnostics_rx,
            workspace_report: workspace_report_rx,
            progress: progress_rx,
        },
    )
}

/// One ordered step of an LSP `WorkspaceEdit` (`workspace/applyEdit`, #1001),
/// preserving document-change ordering so a `CreateFile` followed by
/// `TextEdits` on the new file executes in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceEditOp {
    TextEdits {
        path: PathBuf,
        version: Option<i32>,
        edits: Vec<TextSpanEdit>,
    },
    CreateFile {
        path: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    RenameFile {
        old_path: PathBuf,
        new_path: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    DeleteFile {
        path: PathBuf,
        recursive: bool,
        ignore_if_not_exists: bool,
    },
}

/// Convert an LSP `WorkspaceEdit` into ordered [`WorkspaceEditOp`] steps
/// (#1001). Per the LSP specification, `document_changes` takes precedence
/// over `changes` when both are populated so edits are never applied twice.
/// Returns `Err` if any entry names a non-`file://` URI.
pub fn parse_workspace_edit_ops(edit: &WorkspaceEdit) -> Result<Vec<WorkspaceEditOp>, String> {
    let uri_to_path = |uri: &Url| -> Result<PathBuf, String> {
        uri.to_file_path()
            .map_err(|()| format!("unsupported URI in workspace edit: {uri}"))
    };
    let text_op = |doc: &lsp_types::TextDocumentEdit| -> Result<WorkspaceEditOp, String> {
        Ok(WorkspaceEditOp::TextEdits {
            path: uri_to_path(&doc.text_document.uri)?,
            version: doc.text_document.version,
            edits: doc
                .edits
                .iter()
                .map(|e| match e {
                    OneOf::Left(te) => text_edit_to_span(te),
                    OneOf::Right(ate) => text_edit_to_span(&ate.text_edit),
                })
                .collect(),
        })
    };
    let mut out = Vec::new();
    if let Some(doc_changes) = edit.document_changes.as_ref() {
        match doc_changes {
            DocumentChanges::Edits(edits) => return edits.iter().map(text_op).collect(),
            DocumentChanges::Operations(ops) => {
                for op in ops {
                    match op {
                        DocumentChangeOperation::Edit(tde) => out.push(text_op(tde)?),
                        DocumentChangeOperation::Op(res_op) => match res_op {
                            lsp_types::ResourceOp::Create(cf) => {
                                let opts = cf.options.as_ref();
                                out.push(WorkspaceEditOp::CreateFile {
                                    path: uri_to_path(&cf.uri)?,
                                    overwrite: opts.and_then(|o| o.overwrite).unwrap_or(false),
                                    ignore_if_exists: opts
                                        .and_then(|o| o.ignore_if_exists)
                                        .unwrap_or(false),
                                });
                            }
                            lsp_types::ResourceOp::Rename(rf) => {
                                let opts = rf.options.as_ref();
                                out.push(WorkspaceEditOp::RenameFile {
                                    old_path: uri_to_path(&rf.old_uri)?,
                                    new_path: uri_to_path(&rf.new_uri)?,
                                    overwrite: opts.and_then(|o| o.overwrite).unwrap_or(false),
                                    ignore_if_exists: opts
                                        .and_then(|o| o.ignore_if_exists)
                                        .unwrap_or(false),
                                });
                            }
                            lsp_types::ResourceOp::Delete(df) => {
                                let opts = df.options.as_ref();
                                out.push(WorkspaceEditOp::DeleteFile {
                                    path: uri_to_path(&df.uri)?,
                                    recursive: opts.and_then(|o| o.recursive).unwrap_or(false),
                                    ignore_if_not_exists: opts
                                        .and_then(|o| o.ignore_if_not_exists)
                                        .unwrap_or(false),
                                });
                            }
                        },
                    }
                }
            }
        }
        return Ok(out);
    }
    if let Some(changes) = edit.changes.as_ref() {
        let mut sorted: Vec<(&Url, &Vec<TextEdit>)> = changes.iter().collect();
        sorted.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
        for (uri, edits) in sorted {
            let path = uri_to_path(uri)?;
            out.push(WorkspaceEditOp::TextEdits {
                path,
                version: None,
                edits: edits.iter().map(text_edit_to_span).collect(),
            });
        }
    }
    Ok(out)
}

/// Symbol rename and willRenameFiles expect only text edits. Never return
/// just part of a change that also needs a resource operation.
fn workspace_edits(edit: &WorkspaceEdit) -> Vec<(PathBuf, Vec<TextSpanEdit>)> {
    parse_workspace_edit_ops(edit)
        .ok()
        .and_then(|ops| {
            ops.into_iter()
                .map(|op| match op {
                    WorkspaceEditOp::TextEdits { path, edits, .. } => Some((path, edits)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn text_edit_to_span(te: &TextEdit) -> TextSpanEdit {
    TextSpanEdit {
        start: (
            te.range.start.line as usize,
            te.range.start.character as usize,
        ),
        end: (te.range.end.line as usize, te.range.end.character as usize),
        new_text: te.new_text.clone(),
        utf16: true,
    }
}

/// Result ids from the last `workspace/diagnostic` pull, per file (#533).
///
/// The incrementality contract: send back what the server last told us, and
/// it answers `Unchanged` for anything that has not moved instead of
/// resending the diagnostics. Without this every pull is a full re-report of
/// the whole workspace, which is the cost the pull path exists to avoid.
///
/// Keyed by URI string rather than `PathBuf` because that is what the server
/// echoes back, and round-tripping through a path loses the distinction on
/// any URI that is not a plain file (a server may report `untitled:` or a
/// virtual scheme). Comparing what it sent to what it sends is the whole job.
#[derive(Default)]
pub struct DiagnosticResultIds {
    by_uri: std::collections::HashMap<String, String>,
}

/// One routed prepare-rename: the server picked for it and where the
/// caret is.
struct PrepareRenameAsk {
    request_id: u64,
    server_name: String,
    client: Arc<TokioMutex<LspClient>>,
    uri: Url,
    line: u32,
    character: u32,
    /// The client's `prepare_rename_stalled`.
    stalled: Arc<AtomicBool>,
}

/// One server's share of a workspace pull (#533), gathered off the client
/// list so the request itself can run without holding the worker loop.
struct WorkspacePull {
    name: String,
    client: Arc<TokioMutex<LspClient>>,
    identifier: Option<String>,
    result_ids: Arc<TokioMutex<DiagnosticResultIds>>,
    workspace_files: Arc<StdMutex<HashSet<PathBuf>>>,
    /// Shared with the [`ManagedClient`], so a timeout recorded here is seen
    /// by every later `workspace_pull_targets` call.
    stalled: Arc<AtomicBool>,
}

/// Why a rustup proxy cannot start its server for a project (#927), and the
/// command that mends it for the toolchain that project selects.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RustupLack {
    why: String,
    fix: String,
}

#[cfg(any(test, feature = "test-hooks"))]
/// Shared JSON-RPC Content-Length framing prelude for Python stub LSP servers.
const PY_LSP_IO: &str = r#"
import json, sys

def read_msg():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length))

def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()
"#;

#[cfg(any(test, feature = "test-hooks"))]
fn python_stub_registry(
    python: &Path,
    root: &Path,
    name: &'static str,
    body: &str,
) -> ServerRegistry {
    let script = root.join(format!("{name}.py"));
    std::fs::write(&script, format!("{PY_LSP_IO}\n{body}")).expect("write fake server");
    let mut registry = ServerRegistry::new();
    registry.register(
        Language::PYTHON,
        ServerConfig {
            name,
            command: python.display().to_string(),
            args: vec![script.display().to_string()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        },
    );
    registry
}

#[cfg(any(test, feature = "test-hooks"))]
impl LspManager {
    /// Replace installed Python servers with an isolated app-test fixture.
    pub fn set_python_stub_for_test(&self, root: &Path, body: &str) -> bool {
        let Some(python) = crate::proc::find::on_path("python3") else {
            return false;
        };
        let registry = python_stub_registry(&python, root, "stub", body);
        self.cmd_tx.send(Cmd::ReplaceRegistry { registry }).unwrap();
        true
    }

    /// Test seam for App-level completion tests: swap the completion
    /// reply channel for one the test holds, so a reply lands in
    /// `drain_completion` at a chosen moment, as a slow server's does.
    /// The worker's own sender then goes nowhere, which a test-built App
    /// (no real servers) never uses anyway.
    pub fn completion_reply_sender_for_test(&mut self) -> std_mpsc::Sender<CompletionResult> {
        let (tx, rx) = std_mpsc::channel();
        self.replies.completion = rx;
        tx
    }
}

#[cfg(test)]
mod tests;

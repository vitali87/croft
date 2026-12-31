//! Running the programs extensions bring (#3095), and asking them things in
//! [`crate::ext_proto`]'s terms.
//!
//! A program starts with the first request for it and then stays, one per
//! extension, until croft lets it go. Requests block, so they are made from a
//! [`Job`](crate::jobs::Job), never on the UI thread. One that nobody wants
//! any more, takes too long or crashes costs that process only: the next
//! request starts a new one.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ext_manifest::ExtensionManifest;
use crate::ext_payload;
use crate::ext_proto::{
    self, Around, CheckFile, DOCUMENTS_OPEN, Document, GetLastPage, GetPage, HighlightText,
    Highlights, INITIALIZE, Initialize, Initialized, LastPage, OpenDocument, OpenTables, OpenTree,
    Outline, OutlineText, PROBLEMS_CHECK, PROGRESS, PartsAround, Problems, Progress,
    SYNTAX_HIGHLIGHT, SYNTAX_OUTLINE, SYNTAX_SELECTION_RANGES, SaveCells, SaveNode, Saved,
    SavedCells, TABLES_LAST_PAGE, TABLES_OPEN, TABLES_PAGE, TABLES_SAVE, TREES_OPEN, TREES_SAVE,
    TablePage, Tables, Tree,
};
use crate::highlight::CodeReader;
use crate::mcp::client::{request, response_result};
use crate::mcp::transport::McpTransport;

/// How long a program may say nothing about a request before it is stopped: no
/// answer, and no word on how far it is.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How many of those one that keeps saying how far it is gets for a request.
const LONGEST_REQUEST: u32 = 30;

/// How long a program gets to read code, whatever it says about how far it is. The
/// threads that color code are few,
/// and they wait for it.
const CODE_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest code a program is asked about.
const MAX_CODE_BYTES: usize = 1024 * 1024;

/// The longest document croft lays out: that happens on the UI thread.
const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum encoded JSON value crossing a webview bridge, in either direction.
pub const MAX_WEBVIEW_MESSAGE: usize = 8192;

/// How often a waiting request looks whether it is still wanted.
const WANTED_EVERY: Duration = Duration::from_millis(50);

/// How often a request looks whether it is its turn.
const TURN_EVERY: Duration = Duration::from_millis(5);

/// How long a request whose program died waits for the rest of its stderr.
const EXIT_REASON_WAIT: Duration = Duration::from_millis(500);

/// Why a request got no answer while others used the program: no fault of its own.
const BUSY: &str = "busy";

/// How often and how long to wait for a program that is still being written.
const BUSY_TRIES: usize = 50;
const BUSY_WAIT: Duration = Duration::from_millis(20);

/// What croft passes on from its own environment. The rest, tokens included,
/// is not the program's business.
const ENVIRONMENT: [&str; 6] = ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "TZ"];

/// The programs that are running, by extension.
pub struct Programs {
    /// Where they are unpacked.
    pub store: PathBuf,
    slots: HashMap<String, Arc<Slot>>,
}

/// One extension's program.
#[derive(Default)]
struct Slot {
    /// Held for a whole request, so requests take turns.
    running: Mutex<Option<Running>>,
    /// Why the last request lost the program, until a later one is answered.
    trouble: Mutex<Option<String>>,
}

struct Running {
    path: PathBuf,
    approval: String,
    transport: McpTransport,
    last_id: i64,
    /// Keeps its folder until `transport`, dropped before it, has stopped it.
    _in_use: Option<std::fs::File>,
}

impl Programs {
    pub fn new(store: PathBuf) -> Self {
        Self {
            store,
            slots: HashMap::new(),
        }
    }

    /// The program that came with `manifest`, whose text has this `sha256`, to
    /// be asked things. Nothing is started until it is, and then only the one
    /// this `approval` is about ([`ext_payload::approval`]).
    pub fn of(&mut self, manifest: &ExtensionManifest, sha256: &str, approval: String) -> Program {
        Program {
            slot: Arc::clone(self.slots.entry(manifest.id.clone()).or_default()),
            store: self.store.clone(),
            manifest: manifest.clone(),
            sha256: sha256.to_string(),
            approval,
            timeout: REQUEST_TIMEOUT,
            brief: false,
            progress: Arc::default(),
        }
    }

    /// Why each program that did not start, crashed or hung is not running. The
    /// next request starts it again, and its answer takes it off this list.
    pub fn troubles(&self) -> impl Iterator<Item = (&str, String)> {
        self.slots.iter().filter_map(|(id, slot)| {
            let why = slot.trouble.lock().unwrap_or_else(PoisonError::into_inner);
            Some((id.as_str(), why.clone()?))
        })
    }

    /// Let `id`'s program go, once what it is doing has ended: its extension
    /// was turned off, removed or replaced.
    pub fn stop(&mut self, id: &str) {
        if let Some(slot) = self.slots.remove(id) {
            // Stopping waits for the program to leave, so not here.
            let _ = std::thread::Builder::new()
                .name(String::from("ext-stop"))
                .spawn(move || drop(slot));
        }
    }
}

/// An extension's program, as a job on another thread uses it.
pub struct Program {
    slot: Arc<Slot>,
    store: PathBuf,
    manifest: ExtensionManifest,
    sha256: String,
    approval: String,
    /// How long it may say nothing.
    timeout: Duration,
    /// Whether `timeout` is also the longest a request may take, and the longest
    /// it waits for others to be done with the program.
    brief: bool,
    /// What it last said about how far it is, until someone takes it.
    progress: Arc<Mutex<Option<Progress>>>,
}

impl Program {
    /// Where to look, while a request runs on another thread, for what the
    /// program says about how far it is.
    pub fn progress(&self) -> Arc<Mutex<Option<Progress>>> {
        Arc::clone(&self.progress)
    }

    /// The tables in the file at `path`. `unwanted` stops this and every
    /// other request here once it is set.
    pub fn open_tables(&self, path: &Path, unwanted: &AtomicBool) -> Result<Tables, String> {
        let path = path.to_path_buf();
        self.ask(TABLES_OPEN, OpenTables { path }, unwanted)
    }

    /// One page of a table that [`Self::open_tables`] listed.
    pub fn table_page(
        &self,
        path: &Path,
        table: &str,
        page: usize,
        unwanted: &AtomicBool,
    ) -> Result<TablePage, String> {
        let ask = GetPage {
            path: path.to_path_buf(),
            table: table.to_string(),
            page,
        };
        self.ask(TABLES_PAGE, ask, unwanted)
    }

    /// The number of a table's last page.
    pub fn last_page(
        &self,
        path: &Path,
        table: &str,
        unwanted: &AtomicBool,
    ) -> Result<usize, String> {
        let ask = GetLastPage {
            path: path.to_path_buf(),
            table: table.to_string(),
        };
        self.ask(TABLES_LAST_PAGE, ask, unwanted)
            .map(|last: LastPage| last.page)
    }

    /// The file at `path` as Markdown, its pictures written to `pictures`.
    pub fn open_document(
        &self,
        path: &Path,
        pictures: Option<&Path>,
        unwanted: &AtomicBool,
    ) -> Result<String, String> {
        let ask = OpenDocument {
            path: path.to_path_buf(),
            pictures: pictures.map(Path::to_path_buf),
        };
        let got: Document = self.ask(DOCUMENTS_OPEN, ask, unwanted)?;
        if got.markdown.len() > MAX_DOCUMENT_BYTES {
            return Err(format!(
                "it answered with {} MB of text, more than the {} MB croft shows",
                got.markdown.len() / (1024 * 1024),
                MAX_DOCUMENT_BYTES / (1024 * 1024)
            ));
        }
        Ok(got.markdown)
    }

    /// What the file at `path` is made of.
    pub fn open_tree(&self, path: &Path, unwanted: &AtomicBool) -> Result<Tree, String> {
        let path = path.to_path_buf();
        self.ask(TREES_OPEN, OpenTree { path }, unwanted)
    }

    /// What is wrong in the file at `path`.
    pub fn check(&self, path: &Path, unwanted: &AtomicBool) -> Result<Problems, String> {
        let path = path.to_path_buf();
        self.ask(PROBLEMS_CHECK, CheckFile { path }, unwanted)
    }

    /// This program for reading code: see [`CodeReader`].
    pub fn for_code(self) -> Self {
        self.for_interaction()
    }

    /// Use the shorter deadline for code and interactive webviews.
    pub fn for_interaction(mut self) -> Self {
        self.timeout = CODE_TIMEOUT;
        self.brief = true;
        self
    }

    fn panel(&self, id: &str) -> Result<&crate::ext_manifest::WebviewDecl, String> {
        self.manifest
            .runtime
            .as_ref()
            .and_then(|r| r.webviews.iter().find(|v| v.id == id))
            .ok_or_else(|| String::from("unknown webview"))
    }

    // A reply may have been in flight when an installation was replaced.
    // Error strings are returned to the page too, so the same byte cap applies.
    fn ask_panel<T: DeserializeOwned>(
        &self,
        method: &str,
        request: impl Serialize,
        unwanted: &AtomicBool,
    ) -> Result<T, String> {
        let answer = self.ask(method, request, unwanted);
        if self.approved().is_err() {
            return Err(String::from(
                "Extension was replaced or removed. Open the panel again",
            ));
        }
        answer.map_err(|why| {
            if why.len() > MAX_WEBVIEW_MESSAGE
                || json!(&why).to_string().len() > MAX_WEBVIEW_MESSAGE
            {
                return String::from("webview error too large");
            }
            why
        })
    }

    /// Open a named panel without disclosing the current file or selection.
    pub fn open_webview(
        &self,
        ask: &ext_proto::OpenWebview,
        unwanted: &AtomicBool,
    ) -> Result<String, String> {
        self.panel(&ask.panel)?;
        let view: ext_proto::Webview = self.ask_panel(ext_proto::WEBVIEWS_OPEN, ask, unwanted)?;
        if view.html.is_empty()
            || view.html.len() > MAX_DOCUMENT_BYTES
            || view.html.trim().is_empty()
        {
            return Err(String::from("expected nonempty HTML up to 4 MiB"));
        }
        Ok(view.html)
    }

    /// Exchange one bounded JSON value with a panel that opts in to messaging.
    pub fn webview_message(
        &self,
        ask: &ext_proto::WebviewMessage,
        unwanted: &AtomicBool,
    ) -> Result<serde_json::Value, String> {
        if !self.panel(&ask.panel)?.messages {
            return Err(String::from("this webview takes no messages"));
        }
        if ask.body.to_string().len() > MAX_WEBVIEW_MESSAGE {
            return Err(String::from("webview message too large"));
        }
        let reply: ext_proto::WebviewReply =
            self.ask_panel(ext_proto::WEBVIEWS_MESSAGE, ask, unwanted)?;
        if reply.body.to_string().len() > MAX_WEBVIEW_MESSAGE {
            return Err(String::from("webview reply too large"));
        }
        Ok(reply.body)
    }

    /// Have the file at `path` with `ask.cells` changed written to `ask.to`,
    /// which is not there yet. It is there then unless the answer has something
    /// to confirm.
    pub fn save_cells(&self, ask: &SaveCells, unwanted: &AtomicBool) -> Result<SavedCells, String> {
        let saved: SavedCells = self.ask(TABLES_SAVE, ask, unwanted)?;
        if saved.confirm.is_none() {
            is_written(&ask.to)?;
        }
        Ok(saved)
    }

    /// Have the file that `node` of the tree at `path` holds written to `to`,
    /// which is not there yet.
    pub fn save_node(
        &self,
        path: &Path,
        node: &str,
        to: &Path,
        unwanted: &AtomicBool,
    ) -> Result<(), String> {
        let ask = SaveNode {
            path: path.to_path_buf(),
            node: node.to_string(),
            to: to.to_path_buf(),
        };
        let Saved {} = self.ask(TREES_SAVE, ask, unwanted)?;
        is_written(to)
    }

    fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl Serialize,
        unwanted: &AtomicBool,
    ) -> Result<T, String> {
        let slot = self.turn(unwanted)?;
        self.ask_in_turn(slot, method, params, unwanted)
    }

    fn ask_in_turn<T: DeserializeOwned>(
        &self,
        mut slot: MutexGuard<'_, Option<Running>>,
        method: &str,
        params: impl Serialize,
        unwanted: &AtomicBool,
    ) -> Result<T, String> {
        let path = self.approved()?;
        // After an upgrade the new version answers from here on.
        let mut running = match slot
            .take()
            .filter(|r| r.path == path && r.approval == self.approval)
            .and_then(Running::if_alive)
        {
            Some(running) => running,
            None => self.start(unwanted).inspect_err(|why| match why.as_str() {
                BUSY => {}
                _ => self.note(Some(why), unwanted),
            })?,
        };
        let answer = running.call(method, &params, self, unwanted);
        if let Err(Trouble::Lost(why)) = &answer {
            self.note(Some(why), unwanted);
        } else {
            self.note(None, unwanted);
            *slot = Some(running);
        }
        match answer {
            Ok(result) => T::deserialize(result).map_err(|e| {
                format!(
                    "'{}' gave an answer croft cannot read: {e}",
                    self.manifest.id
                )
            }),
            Err(Trouble::Refused(why) | Trouble::Lost(why)) => Err(why),
        }
    }

    /// Wait until no other request is using the program, for as long as this one
    /// is wanted, and no longer than [`Self::patience`].
    fn turn(&self, unwanted: &AtomicBool) -> Result<MutexGuard<'_, Option<Running>>, String> {
        let started = Instant::now();
        while !unwanted.load(Ordering::Relaxed) {
            match self.slot.running.try_lock() {
                Ok(slot) => return Ok(slot),
                Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(TryLockError::WouldBlock)
                    if self.patience().is_some_and(|p| started.elapsed() > p) =>
                {
                    return Err(String::from(BUSY));
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(TURN_EVERY),
            }
        }
        Err(String::from("stopped"))
    }

    /// The longest a request waits for others to be done with the program.
    fn patience(&self) -> Option<Duration> {
        self.brief.then_some(self.timeout)
    }

    /// Remember why the program was lost, or that it answers. One stopped
    /// because nobody wanted its answer any more is in no trouble.
    fn note(&self, why: Option<&String>, unwanted: &AtomicBool) {
        if why.is_none() || !unwanted.load(Ordering::Relaxed) {
            let mut trouble = (self.slot.trouble.lock()).unwrap_or_else(PoisonError::into_inner);
            *trouble = why.cloned();
        }
    }

    /// The path of the program, if it is still the one that was approved.
    fn approved(&self) -> Result<PathBuf, String> {
        let path = ext_payload::program(&self.store, &self.manifest, &self.sha256)
            .map_err(|e| e.to_string())?;
        if ext_payload::approval(&self.store, &self.manifest.id, &self.sha256) != self.approval {
            return Err(format!(
                "'{}' was replaced; open the file with it again",
                self.manifest.id
            ));
        }
        Ok(path)
    }

    /// Start the program and agree on the protocol.
    fn start(&self, unwanted: &AtomicBool) -> Result<Running, String> {
        let id = &self.manifest.id;
        let environment: BTreeMap<String, String> = ENVIRONMENT
            .iter()
            .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
            .collect();
        // Held until it answers, so nothing takes its place after the check: the
        // interpreter of a script opens it only once it runs.
        let held = ext_payload::hold(&self.store, id, self.patience());
        let _held = held.map_err(|e| match is_timeout(&e) {
            true => String::from(BUSY),
            false => e.to_string(),
        })?;
        let path = self.approved()?;
        // An install can have held it for a while.
        if unwanted.load(Ordering::Relaxed) {
            return Err(String::from("stopped"));
        }
        // A disk without locks is no reason not to run it: no folder is ever
        // deleted there but by an uninstall.
        let in_use = ext_payload::in_use(&self.store, &self.manifest, &self.sha256).ok();
        let here = path.parent().unwrap_or(Path::new("/"));
        let spawn = || McpTransport::spawn(&path.to_string_lossy(), &[], here, &environment);
        let mut started = spawn();
        for _ in 0..BUSY_TRIES {
            if !(started.as_ref()).is_err_and(is_still_written) {
                break;
            }
            std::thread::sleep(BUSY_WAIT);
            started = spawn();
        }
        let transport =
            started.map_err(|e| format!("'{id}' could not start: {}", e.root_cause()))?;
        let mut running = Running {
            path,
            approval: self.approval.clone(),
            transport,
            last_id: 0,
            _in_use: in_use,
        };
        let hello = Initialize {
            protocol: ext_proto::VERSION,
            croft: env!("CARGO_PKG_VERSION").to_string(),
        };
        let answer = match running.call(INITIALIZE, &hello, self, unwanted) {
            Ok(answer) => answer,
            Err(Trouble::Refused(why) | Trouble::Lost(why)) => {
                return Err(format!("'{id}' did not start: {why}"));
            }
        };
        match serde_json::from_value::<Initialized>(answer) {
            Ok(agreed) if agreed.protocol == ext_proto::VERSION => Ok(running),
            _ => Err(format!(
                "'{id}' does not speak version {} of the extension protocol",
                ext_proto::VERSION
            )),
        }
    }
}

impl CodeReader for Program {
    /// One slot is one run of the program, and one approval one consent.
    fn key(&self) -> String {
        format!("{:p} {}", Arc::as_ptr(&self.slot), self.approval)
    }

    fn color(
        &self,
        language: &str,
        text: &str,
        within: Option<(usize, usize)>,
    ) -> Option<Highlights> {
        self.ask_about_code(SYNTAX_HIGHLIGHT, language, text, |language, text| {
            HighlightText {
                language,
                text,
                within,
            }
        })
    }

    fn outline(&self, language: &str, text: &str) -> Option<Outline> {
        self.ask_about_code(SYNTAX_OUTLINE, language, text, |language, text| {
            OutlineText { language, text }
        })
    }

    fn parts_around(
        &self,
        language: &str,
        text: &str,
        selections: &[(usize, usize)],
    ) -> Option<Around> {
        let selections = selections.to_vec();
        self.ask_about_code(SYNTAX_SELECTION_RANGES, language, text, |language, text| {
            PartsAround {
                language,
                text,
                selections,
            }
        })
    }
}

impl Program {
    /// Ask about `text`, which is written in `language`. `None` if it cannot say.
    /// One that crashed or hung is not asked again, on each key typed, until
    /// something else gets an answer from it or it is let go.
    fn ask_about_code<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        language: &str,
        text: &str,
        params: impl FnOnce(String, String) -> P,
    ) -> Option<T> {
        let in_trouble = || {
            let trouble = self.slot.trouble.lock();
            trouble.unwrap_or_else(PoisonError::into_inner).is_some()
        };
        if text.len() > MAX_CODE_BYTES || in_trouble() {
            return None;
        }
        let ask = params(language.to_string(), text.to_string());
        // Never let go halfway: that would stop the program, and an edit follows
        // the last one within moments.
        let wanted = AtomicBool::new(false);
        let slot = self.turn(&wanted).ok()?;
        let answer = self.ask_in_turn(slot, method, ask, &wanted);
        if let Err(why) = &answer
            && in_trouble()
        {
            let id = &self.manifest.id;
            let what = format!("{id} reads no more {language}: {why}");
            crate::output::push("Extensions", crate::output::OutputLevel::Error, &what);
        }
        answer.ok()
    }
}

/// Whether the program wrote the file `to`, as it says. A link is none: it would
/// be followed to whatever it names.
fn is_written(to: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(to) {
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(String::from("it says it wrote the file, but there is none")),
    }
}

/// Whether another croft held the program for too long.
fn is_timeout(e: &anyhow::Error) -> bool {
    (e.root_cause().downcast_ref::<std::io::Error>())
        .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
}

/// Whether a program could not start because its file is open for writing: one
/// just unpacked is, for a moment, in any process another thread started then.
fn is_still_written(e: &anyhow::Error) -> bool {
    (e.root_cause().downcast_ref::<std::io::Error>())
        .is_some_and(|e| e.kind() == std::io::ErrorKind::ExecutableFileBusy)
}

/// Why a request got no result.
enum Trouble {
    /// The program answered with an error and is fine to ask again.
    Refused(String),
    /// The program is gone or has to go: a later answer to this request would
    /// be taken for the next one's.
    Lost(String),
}

impl Running {
    fn if_alive(mut self) -> Option<Self> {
        self.transport.is_running().then_some(self)
    }

    fn call(
        &mut self,
        method: &str,
        params: &impl Serialize,
        program: &Program,
        unwanted: &AtomicBool,
    ) -> Result<serde_json::Value, Trouble> {
        if unwanted.load(Ordering::Relaxed) {
            return Err(Trouble::Lost(String::from("stopped")));
        }
        self.last_id += 1;
        let id = self.last_id;
        if self
            .transport
            .send(&request(id, method, json!(params)))
            .is_err()
        {
            return Err(Trouble::Lost(self.transport.exit_reason(EXIT_REASON_WAIT)));
        }
        let longest = program.timeout * if program.brief { 1 } else { LONGEST_REQUEST };
        let started = Instant::now();
        let mut heard = started;
        loop {
            match self.transport.incoming.recv_timeout(WANTED_EVERY) {
                Ok(message) if message["id"] == id && message.get("method").is_none() => {
                    if let Some(why) = message["error"]["message"].as_str() {
                        return Err(Trouble::Refused(why.to_string()));
                    }
                    return response_result(&message).map_err(|e| Trouble::Refused(e.to_string()));
                }
                Ok(message) if message["method"] == PROGRESS => {
                    if let Ok(news) = Progress::deserialize(&message["params"]) {
                        heard = Instant::now();
                        let mut last =
                            (program.progress.lock()).unwrap_or_else(PoisonError::into_inner);
                        *last = Some(news);
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Trouble::Lost(self.transport.exit_reason(EXIT_REASON_WAIT)));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if unwanted.load(Ordering::Relaxed) {
                return Err(Trouble::Lost(String::from("stopped")));
            }
            let silent = heard.elapsed() >= program.timeout;
            if silent || started.elapsed() >= longest {
                return Err(Trouble::Lost(format!(
                    "no answer after {} s, so it was stopped",
                    started.elapsed().as_secs()
                )));
            }
        }
    }
}

/// Unpack `script`, a `/bin/sh` program, under `store` as extension `id`,
/// which opens `.tbl` files as tables, `.dtx` ones as documents and `.box` ones
/// as trees, and checks `.chk` and `.tsv` ones, colors `.loud` ones, and return the manifest it is installed with and the sha256 of its
/// text.
#[cfg(any(test, feature = "test-hooks"))]
pub fn install_script_for_test(
    store: &Path,
    id: &str,
    script: &str,
) -> (ExtensionManifest, String) {
    let source = script_manifest_for_test(id);
    let manifest = crate::ext_manifest::parse(&source).unwrap();
    let (payload, bytes) =
        ext_payload::payload_for_test(&[("run", format!("#!/bin/sh\n{script}").as_bytes())]);
    ext_payload::install(store, &manifest, source.as_bytes(), &payload, &bytes)
        .unwrap()
        .keep();
    (manifest, crate::net::sha256_hex(source.as_bytes()))
}

/// The `extension.toml` of [`install_script_for_test`].
#[cfg(any(test, feature = "test-hooks"))]
pub fn script_manifest_for_test(id: &str) -> String {
    format!(
        "id = \"{id}\"\nname = \"Tables\"\nversion = \"1.0.0\"\napi_version = 2\n\n[runtime]\nprogram = \"run\"\ntables = [\"tbl\"]\ndocuments = [\"dtx\"]\ntrees = [\"box\"]\nproblems = [\"chk\", \"tsv\"]\nsyntax = [\"loud\"]\n\n[[grammars]]\nid = \"loud\"\nname = \"Loud\"\nextensions = [\"loud\"]\nkeywords = [\"rule\"]\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers `initialize`, then hands each later line to `each`.
    fn answering(each: &str) -> String {
        format!(
            "read -r _\necho '{{\"id\":1,\"result\":{{\"protocol\":2}}}}'\nn=1\nwhile read -r line; do n=$((n+1)); {each}; done\n"
        )
    }

    #[test]
    fn webview_calls_stay_on_declared_panels_and_bound_both_sides() {
        use crate::ext_proto::{OpenWebview, WebviewMessage};
        let store = tempfile::tempdir().unwrap();
        let source = r#"id = "board"
name = "Board"
version = "1.0"
api_version = 2
[runtime]
program = "run"
[[runtime.webviews]]
id = "summary"
title = "Summary"
[[runtime.webviews]]
id = "detail"
title = "Detail"
messages = true
"#;
        let script = answering(
            r#"case "$line" in
          *webviews/open*summary*) result='{"html":"<b>works</b>"}' ;;
          *webviews/open*) result='{"html":" "}' ;;
          *webviews/message*refusal*) printf '{"id":%s,"error":{"code":-32000,"message":"%09000d"}}\n' "$n" 0; continue ;;
          *webviews/message*huge*) result=$(printf '{"body":"%09000d"}' 1) ;;
          *webviews/message*replace*) echo other > "$(dirname "$0")/.croft-payload"; result='{"body":"late reply"}' ;;
          *webviews/message*detail*) result='{"body":{"ok":true}}' ;;
          *) exit 1 ;;
        esac; echo "{\"id\":$n,\"result\":$result}""#,
        );
        let m = crate::ext_manifest::parse(source).unwrap();
        let sha = crate::net::sha256_hex(source.as_bytes());
        let (payload, bytes) =
            ext_payload::payload_for_test(&[("run", format!("#!/bin/sh\n{script}").as_bytes())]);
        ext_payload::install(store.path(), &m, source.as_bytes(), &payload, &bytes)
            .unwrap()
            .keep();
        let approval = ext_payload::approval(store.path(), "board", &sha);
        let program = Programs::new(store.path().into())
            .of(&m, &sha, approval)
            .for_interaction();
        assert_eq!(program.patience(), Some(CODE_TIMEOUT));
        let open = |panel: &str| {
            program.open_webview(
                &OpenWebview {
                    panel: panel.into(),
                    instance: "tab".into(),
                },
                &WANTED,
            )
        };
        let post = |panel: &str, body| {
            program.webview_message(
                &WebviewMessage {
                    panel: panel.into(),
                    instance: "tab".into(),
                    body,
                },
                &WANTED,
            )
        };
        assert!(post("detail", json!("refusal")).unwrap_err().len() <= MAX_WEBVIEW_MESSAGE);
        assert!(open("unknown").is_err());
        assert!(post("summary", json!({})).unwrap_err().contains("messages"));
        assert_eq!(open("summary").unwrap(), "<b>works</b>");
        assert!(open("detail").unwrap_err().contains("HTML"));
        assert!(
            post("detail", json!("x".repeat(9000)))
                .unwrap_err()
                .contains("large")
        );
        assert!(post("detail", json!("huge")).unwrap_err().contains("large"));
        assert_eq!(post("detail", json!({"a":1})).unwrap(), json!({"ok":true}));
        assert!(
            post("detail", json!("replace"))
                .unwrap_err()
                .contains("replaced")
        );
    }

    static WANTED: AtomicBool = AtomicBool::new(false);

    /// A program whose file something still has open for writing starts as soon
    /// as it is closed.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_program_still_being_written_is_waited_for() {
        let store = tempfile::tempdir().unwrap();
        let script = answering(r#"echo "{\"id\":$n,\"result\":{\"page\":7}}""#);
        let (manifest, sha256) = install_script_for_test(store.path(), "lite", &script);
        let path = ext_payload::program(store.path(), &manifest, &sha256).unwrap();
        let writer = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let closes = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        let approval = ext_payload::approval(store.path(), "lite", &sha256);
        let program = Programs::new(store.path().into()).of(&manifest, &sha256, approval);
        assert_eq!(program.last_page(Path::new("/f"), "t", &WANTED), Ok(7));
        closes.join().unwrap();
    }

    /// One process answers every request, and it is a new one after an
    /// upgrade, a crash, or a request that was stopped.
    #[test]
    fn a_program_stays_until_it_is_lost() {
        let store = tempfile::tempdir().unwrap();
        let mut programs = Programs::new(store.path().into());
        // A page number answers with the process id; page 13 is a crash and
        // page 99 never answers.
        let script = answering(
            r#"case "$line" in
              *'"page":13'*) echo "out of luck" >&2; exit 3;;
              *'"page":99'*) ;;
              *'"page":98'*) echo "{\"id\":$n,\"result\":{\"columns\":[\"$$\"],\"rows\":[],\"more\":false}}"; exec sleep 30;;
              *'"page":97'*) for percent in 1 2 3 4; do
                  echo "{\"method\":\"progress\",\"params\":{\"message\":\"step\",\"percent\":$percent}}"
                  sleep 0.2; done
                echo "{\"id\":$n,\"result\":{\"columns\":[\"$$\"],\"rows\":[],\"more\":false}}";;
              *'"page":4'*) echo "{\"id\":$n,\"error\":{\"code\":-32000,\"message\":\"no such page\"}}";;
              *) echo "{\"id\":$n,\"result\":{\"columns\":[\"$$\"],\"rows\":[],\"more\":false}}";;
            esac"#,
        );
        let (manifest, sha256) = install_script_for_test(store.path(), "lite", &script);
        let approval = ext_payload::approval(store.path(), "lite", &sha256);
        let mut program = programs.of(&manifest, &sha256, approval);
        program.timeout = Duration::from_millis(300);
        let page = |n| program.table_page(Path::new("/f.tbl"), "t", n, &WANTED);
        let pid = |n| page(n).unwrap().columns[0].clone();

        let first = pid(0);
        assert_eq!(pid(1), first, "the same process");
        assert_eq!(page(4).unwrap_err(), "no such page");
        let why = program.open_document(Path::new("/f.dtx"), None, &WANTED);
        assert!(why.unwrap_err().contains("cannot read"), "it is a page");
        assert_eq!(programs.troubles().count(), 0);
        assert_eq!(pid(2), first, "an error is only an answer");
        let why = page(13).unwrap_err();
        assert!(why.contains("out of luck"), "{why}");
        let troubles: Vec<_> = programs.troubles().collect();
        assert_eq!(troubles, [("lite", why)], "until it answers again");
        let second = pid(3);
        assert_ne!(second, first, "started again after a crash");
        assert_eq!(programs.troubles().count(), 0);
        let why = page(99).unwrap_err();
        assert!(why.contains("no answer"), "{why}");
        assert_ne!(pid(5), second, "started again after it hung");

        // Longer than the wait for an answer, but it says it is at work.
        page(97).unwrap();
        let said = program.progress().lock().unwrap().take().unwrap();
        assert_eq!((said.message.as_str(), said.percent), ("step", Some(4)));

        // It stops reading: the request that does not fit the pipe ends too.
        page(98).unwrap();
        let long = "t".repeat(1 << 20);
        let why = program.table_page(Path::new("/f.tbl"), &long, 6, &WANTED);
        assert!(why.unwrap_err().contains("no answer"));
        assert!(page(6).is_ok());

        let (new, bytes) = ext_payload::payload_for_test(&[("run", b"#!/bin/sh\nexit 9\n")]);
        let body = script_manifest_for_test("lite");
        let placed = ext_payload::install(store.path(), &manifest, body.as_bytes(), &new, &bytes);
        placed.unwrap().keep();
        let folders = || store.path().join("lite").read_dir().unwrap().count();
        assert_eq!(folders(), 2, "the old one runs, so its files stay");
        let why = page(7).unwrap_err();
        assert!(why.contains("was replaced"), "{why}");

        let unwanted = AtomicBool::new(true);
        let why = program.table_page(Path::new("/f.tbl"), "t", 0, &unwanted);
        assert_eq!(why.unwrap_err(), "stopped");
    }

    /// The threads that color code cannot wait for one that only says it is at work.
    #[test]
    fn coloring_ends_in_time_whatever_the_program_says() {
        let store = tempfile::tempdir().unwrap();
        let mut programs = Programs::new(store.path().into());
        let script = answering(
            r#"while sleep 0.05; do echo '{"method":"progress","params":{"message":"soon"}}'; done"#,
        );
        let (manifest, sha256) = install_script_for_test(store.path(), "slow", &script);
        let approval = ext_payload::approval(store.path(), "slow", &sha256);
        let mut program = programs.of(&manifest, &sha256, approval).for_code();
        program.timeout = Duration::from_millis(500);
        // Another croft is starting it, or replacing it.
        let held = ext_payload::hold(store.path(), "slow", None).unwrap();
        assert_eq!(program.color("loud", "HEY", None), None);
        assert_eq!(programs.troubles().count(), 0, "it did nothing wrong");
        drop(held);
        assert_eq!(program.color("loud", "HEY", None), None);
        let (_, why) = programs.troubles().next().unwrap();
        assert!(why.contains("no answer after 0 s"), "{why}");
    }

    /// One let go in the middle of a request was not in trouble; one that does
    /// not start is.
    #[test]
    fn only_a_failure_counts_as_trouble() {
        let store = tempfile::tempdir().unwrap();
        let mut programs = Programs::new(store.path().into());
        let asked = store.path().join("asked");
        let hangs = answering(&format!("touch {asked:?}"));
        let (manifest, sha256) = install_script_for_test(store.path(), "hangs", &hangs);
        let approval = ext_payload::approval(store.path(), "hangs", &sha256);
        let program = programs.of(&manifest, &sha256, approval);
        let let_go = AtomicBool::new(false);
        let unwanted = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let ask = scope.spawn(|| program.open_tables(Path::new("/f.tbl"), &unwanted));
            while !asked.exists() && !ask.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            // One that waits for its turn ends at once when it is let go.
            let waits = scope.spawn(|| program.check(Path::new("/f.chk"), &let_go).map(drop));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waits.is_finished());
            let_go.store(true, Ordering::Relaxed);
            assert_eq!(waits.join().unwrap().unwrap_err(), "stopped");
            assert!(!ask.is_finished());

            unwanted.store(true, Ordering::Relaxed);
            assert_eq!(ask.join().unwrap().unwrap_err(), "stopped");
        });
        assert_eq!(programs.troubles().count(), 0);

        let (manifest, sha256) = install_script_for_test(store.path(), "dead", "exit 9\n");
        let approval = ext_payload::approval(store.path(), "dead", &sha256);
        let program = programs.of(&manifest, &sha256, approval);
        assert!(program.open_tables(Path::new("/f.tbl"), &WANTED).is_err());
        let (id, why) = programs.troubles().next().unwrap();
        assert!(id == "dead" && why.contains("did not start"), "{why}");
        programs.stop("dead");
        assert_eq!(programs.troubles().count(), 0);
    }

    #[test]
    fn a_program_is_not_replaced_while_it_starts() {
        let store = tempfile::tempdir().unwrap();
        let mark = |name: &str| store.path().join(name);
        let (up, answered) = (mark("up"), mark("answered"));
        let script = format!(
            "touch {up:?}; read -r _; sleep 0.3; touch {answered:?}\necho '{{\"id\":1,\"result\":{{\"protocol\":2}}}}'\ncat\n"
        );
        let (manifest, sha256) = install_script_for_test(store.path(), "slow", &script);
        let approval = ext_payload::approval(store.path(), "slow", &sha256);
        let program = Programs::new(store.path().into()).of(&manifest, &sha256, approval);
        std::thread::scope(|scope| {
            let start = scope.spawn(|| program.start(&WANTED).map(drop));
            while !up.exists() && !start.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            install_script_for_test(store.path(), "slow", "exit 9\n");
            assert!(answered.exists());
            start.join().unwrap().unwrap();
        });
        let why = program.start(&WANTED).map(drop).unwrap_err();
        assert!(why.contains("was replaced"), "{why}");

        // Let go while it waits for its turn: it does not start at all.
        let (manifest, sha256) = install_script_for_test(store.path(), "slow", &script);
        std::fs::remove_file(&up).unwrap();
        let approval = ext_payload::approval(store.path(), "slow", &sha256);
        let program = Programs::new(store.path().into()).of(&manifest, &sha256, approval);
        let unwanted = AtomicBool::new(false);
        let held = ext_payload::hold(store.path(), "slow", None).unwrap();
        std::thread::scope(|scope| {
            let start = scope.spawn(|| program.start(&unwanted).map(drop));
            std::thread::sleep(Duration::from_millis(50));
            unwanted.store(true, Ordering::Relaxed);
            drop(held);
            assert_eq!(start.join().unwrap().unwrap_err(), "stopped");
        });
        assert!(!up.exists());
    }

    #[test]
    fn a_program_that_cannot_be_used_says_why() {
        let store = tempfile::tempdir().unwrap();
        let mut programs = Programs::new(store.path().into());
        let mut open = |id: &str, script: Option<&str>| {
            let (manifest, sha256) = match script {
                Some(script) => install_script_for_test(store.path(), id, script),
                None => {
                    let source = script_manifest_for_test(id);
                    (
                        crate::ext_manifest::parse(&source).unwrap(),
                        crate::net::sha256_hex(source.as_bytes()),
                    )
                }
            };
            let approval = ext_payload::approval(store.path(), id, &sha256);
            programs
                .of(&manifest, &sha256, approval)
                .open_tables(Path::new("/f.tbl"), &WANTED)
                .unwrap_err()
        };
        let why = open("absent", None);
        assert!(why.contains("not fully installed"), "{why}");
        let why = open("dies", Some("echo 'needs a newer system' >&2; exit 1\n"));
        assert!(why.contains("needs a newer system"), "{why}");
        let why = open(
            "old",
            Some("read -r _; echo '{\"id\":1,\"result\":{\"protocol\":1}}'; cat\n"),
        );
        assert!(why.contains("does not speak version 2"), "{why}");
        let nonsense = answering(r#"echo "{\"id\":$n,\"result\":[]}""#);
        let why = open("odd", Some(&nonsense));
        assert!(why.contains("cannot read"), "{why}");
    }
}

//! Running the servers: starting the ones a file needs, pre-warming the workspace,
//! restarting a server that died, swapping in a new registry, and which server serves a
//! document.

use super::*;
use crate::idle_wait::SendToUi;

/// The names of the servers `registry` registers, per language.
pub(super) fn registered_servers_of(
    registry: &ServerRegistry,
) -> HashMap<Language, Vec<&'static str>> {
    registry
        .languages()
        .map(|lang| {
            let names = registry.for_language(lang).iter().map(|c| c.name).collect();
            (lang, names)
        })
        .collect()
}

impl LspManager {
    /// Send the merged preferences through the worker queue so a server
    /// started after the reload receives the same snapshot as a live one.
    pub fn configure(&self, settings: &crate::lsp::settings::Settings) {
        let _ = self.cmd_tx.send(Cmd::Configure(settings.clone()));
    }

    /// Pre-warm the workspace's evident language servers (VS Code's
    /// `workspaceContains` activation). Inert under test: the suite builds
    /// hundreds of Apps in marker-bearing tempdirs and must never spawn a
    /// real rust-analyzer as a construction side effect.
    pub fn prewarm_workspace(&self) {
        if crate::in_test_harness() {
            return;
        }
        let _ = self.cmd_tx.send(Cmd::PrewarmWorkspace);
    }

    /// Replace the secondary workspace-root set (multi-root, #147). Inert
    /// under `cfg(test)` like `prewarm_workspace`, for the same reason:
    /// test-built Apps must never spawn real servers.
    pub fn set_extra_roots(&self, roots: Vec<PathBuf>) {
        if crate::in_test_harness() {
            return;
        }
        let _ = self.cmd_tx.send(Cmd::SetExtraRoots { roots });
    }

    /// Restart the servers serving `path` (#1621): the user's "Language
    /// Servers: Restart for This File". The app re-opens its tabs when they
    /// are back, as after a crash restart.
    pub fn restart_servers_for(&self, path: PathBuf) {
        let _ = self.cmd_tx.send(Cmd::RestartServersFor { path });
    }

    /// Restart every running server for `language` (e.g. Python after
    /// selecting a new interpreter, #1373). Other languages' servers keep
    /// running undisturbed.
    pub fn restart_servers_for_language(&self, language: Language) {
        let _ = self.cmd_tx.send(Cmd::RestartLanguage { language });
    }

    /// Follow an extension added, removed, turned on or off (#1842):
    /// `user_sources` are the installed manifests now and `disabled` the
    /// disable set. Their languages resolve at once, and when that changes
    /// which servers a language registers, the worker swaps the new set in:
    /// that language's running servers stop, and the app re-opens its tabs,
    /// so the next of its files starts what is registered now. Every other
    /// language's servers keep running. Returns the servers no language
    /// registers any more.
    pub fn reload_extensions(
        &mut self,
        user_sources: &[&str],
        disabled: &std::collections::BTreeSet<String>,
    ) -> Vec<&'static str> {
        crate::ext_manifest::languages::reload_with_user_sources(user_sources);
        let registry = ServerRegistry::with_user_extensions_filtered(user_sources, disabled);
        let registered = registered_servers_of(&registry);
        let server_languages = registry.server_languages();
        if registered == self.registered_servers && server_languages == self.server_languages {
            return Vec::new();
        }
        let kept: std::collections::HashSet<&str> =
            registered.values().flatten().copied().collect();
        let mut gone: Vec<&'static str> = self
            .registered_servers
            .values()
            .flatten()
            .copied()
            .filter(|name| !kept.contains(name))
            .collect();
        gone.sort_unstable();
        gone.dedup();
        self.server_languages = server_languages;
        self.registered_servers = registered;
        let _ = self.cmd_tx.send(Cmd::ReplaceRegistry { registry });
        gone
    }

    /// Re-probe and start any newly installed servers on the live roots of
    /// `lang` and of every other language they serve (#1119), leaving
    /// already-running sibling servers untouched.
    pub fn probe_installed_servers(&self, lang: Language) {
        let _ = self.cmd_tx.send(Cmd::ProbeInstalledServers { lang });
    }

    /// Pop the next server progress update or `window/*` message, if any.
    /// The app keeps a per-server progress map so the status bar can show or
    /// clear "Indexing…", and shows the messages.
    pub fn drain_server_update(&self) -> Option<ServerUpdate> {
        self.replies.progress.try_recv().ok()
    }

    /// Returns and clears the "a language server was restarted" flag (#694).
    /// The restarted server knows no documents, so the app answers by
    /// re-opening every tab against it.
    pub fn take_servers_restarted(&self) -> bool {
        self.servers_restarted.swap(false, Ordering::Relaxed)
    }

    /// Whether the server named `name` is registered for `lang`, i.e. no
    /// disabled extension removed it (#1511).
    pub fn server_registered(&self, lang: Language, name: &str) -> bool {
        self.registered_servers
            .get(&lang)
            .is_some_and(|names| names.contains(&name))
    }

    /// Test hook: replace the servers registered for `lang`, as a disabled
    /// or added extension would.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_registered_servers_for_test(&mut self, lang: Language, names: &[&'static str]) {
        self.registered_servers.insert(lang, names.to_vec());
    }

    /// Whether the server named `name` is open on the document `path`
    /// (#1626), whether or not it still reports diagnostics on it.
    pub fn document_served_by(&self, path: &Path, name: &str) -> bool {
        self.capability_support.lock().is_ok_and(|s| {
            s.document_clients
                .get(path)
                .is_some_and(|names| names.iter().any(|n| n == name))
        })
    }

    /// Whether any running server has the open document `path` (#1566):
    /// one that does answers its completions, and word completion waits for
    /// that answer instead of opening on the document's words at once.
    pub fn document_has_server(&self, path: &Path) -> bool {
        self.capability_support.lock().is_ok_and(|s| {
            s.document_servers
                .get(path)
                .is_some_and(|names| !names.is_empty())
        })
    }

    /// Test hook: record `names` as the servers reporting on `path`, as an
    /// open would, without starting any.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_document_servers_for_test(&self, path: &Path, names: &[&str]) {
        if let Ok(mut support) = self.capability_support.lock() {
            support.document_servers.insert(
                path.to_path_buf(),
                names.iter().map(|n| n.to_string()).collect(),
            );
        }
    }

    /// Test hook: record `names` as the servers open on `path` (#1626),
    /// without starting any or marking them as reporting on it.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_document_clients_for_test(&self, path: &Path, names: &[&str]) {
        if let Ok(mut support) = self.capability_support.lock() {
            support.document_clients.insert(
                path.to_path_buf(),
                names.iter().map(|n| n.to_string()).collect(),
            );
        }
    }

    /// Currently running language servers across all open project roots, as
    /// `(name, pid)` pairs sorted for deterministic display (#694). Entries
    /// whose live exit flag has flipped to `true` are excluded immediately,
    /// even if no worker command has run since the server exited.
    pub fn running_servers(&self) -> Vec<(String, Option<u32>)> {
        let Ok(support) = self.capability_support.lock() else {
            return Vec::new();
        };
        let mut out: Vec<(String, Option<u32>)> = support
            .running_servers
            .values()
            .flatten()
            .filter(|entry| !entry.exited.load(Ordering::Acquire))
            .map(|entry| (entry.name.clone(), entry.pid))
            .collect();
        out.sort();
        out
    }

    /// Test hook: seed the running language servers snapshot without spawning
    /// real child processes (#694).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_running_servers_for_test(&self, servers: Vec<(String, Option<u32>)>) {
        if let Ok(mut support) = self.capability_support.lock() {
            support.running_servers.clear();
            if !servers.is_empty() {
                let entries = servers
                    .into_iter()
                    .map(|(name, pid)| RunningServerEntry {
                        name,
                        pid,
                        exited: Arc::new(AtomicBool::new(false)),
                    })
                    .collect();
                support
                    .running_servers
                    .insert((Language::RUST, PathBuf::new()), entries);
            }
        }
    }
}

/// How often a (language, root)'s servers may be restarted after exiting,
/// and within what window (#694). A server that dies on every start would
/// otherwise respawn on every keystroke; past the limit croft leaves it
/// down and says so, as it did before restarts existed.
pub(super) const MAX_RESTARTS: usize = 3;

pub(super) const RESTART_WINDOW: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// How long a server that finished installing mid-session has to answer
/// `initialize` before it is left off (#1119). Starting it runs on the
/// worker loop, which takes no other command until it answers, so one that
/// never does would otherwise stop every language's features. Servers
/// answer within a second or two; the margin is for a slow machine.
pub(super) const INSTALLED_SERVER_INIT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

/// How long a server started for a file or a workspace has to answer
/// `initialize` before it is left off. The worker loop waits for it, so
/// one that never answers would otherwise stop every other language's
/// features and could not even be turned off. Longer than for a server
/// installed mid-session: a cold JVM or .NET server loads the project first.
pub(super) const SERVER_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

impl ServerRestarts {
    pub(super) fn reporting_to(restarted: Arc<AtomicBool>) -> Self {
        Self {
            restarted,
            ..Self::default()
        }
    }

    /// Record a restart of `key` at `now` if the budget allows one.
    pub(super) fn try_restart(&mut self, key: &ClientKey, now: std::time::Instant) -> bool {
        let attempts = self.attempts.entry(key.clone()).or_default();
        attempts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        if attempts.len() >= MAX_RESTARTS {
            self.gave_up.insert(key.clone());
            return false;
        }
        attempts.push(now);
        true
    }
}

impl WorkerState {
    /// Mirror `self.clients`' live `(name, pid, exited)` entries into the
    /// shared capability snapshot so the UI thread can list running language
    /// servers without blocking on the worker loop (#694).
    pub(super) fn publish_running_servers(&self) {
        let Ok(mut support) = self.capability_support.lock() else {
            return;
        };
        support.running_servers.clear();
        for (key, clients) in &self.clients {
            let live: Vec<RunningServerEntry> = clients
                .iter()
                .filter(|m| !m.exited.load(Ordering::Acquire))
                .map(|m| RunningServerEntry {
                    name: m.name.clone(),
                    pid: m.pid,
                    exited: m.exited.clone(),
                })
                .collect();
            if !live.is_empty() {
                support.running_servers.insert(key.clone(), live);
            }
        }
    }

    /// Tell the user a language server was given up on: in OUTPUT, and as an
    /// error on the status bar, where a server that quietly stays off
    /// otherwise looks like one that has nothing to say.
    fn report_gave_up(&self, msg: &str) {
        log_file::log(&format!("lsp restart: {msg}"));
        crate::output::push("Language Servers", crate::output::OutputLevel::Error, msg);
        let _ = self.progress_tx.send_to_ui(ServerUpdate {
            server: "Language servers".into(),
            event: ServerEvent::Message {
                level: lsp_types::MessageType::ERROR,
                text: msg.to_string(),
            },
        });
    }

    /// Gracefully shut down every managed client concurrently. Each client's
    /// `shutdown` self-bounds its child-wait, so a single unresponsive server
    /// can't block the others. Clients are left in the map; their eventual Drop
    /// aborts the (now-finished) MainLoop and reaps the (now-exited) child.
    pub(super) async fn shutdown_all(&mut self) {
        let clients: Vec<Arc<TokioMutex<LspClient>>> = self
            .clients
            .values()
            .flatten()
            .map(|m| m.client.clone())
            .collect();
        let mut tasks = Vec::with_capacity(clients.len());
        for client in clients {
            tasks.push(tokio::spawn(async move {
                let mut client = client.lock().await;
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), client.shutdown())
                    .await;
            }));
        }
        for t in tasks {
            let _ = t.await;
        }
        if let Ok(mut support) = self.capability_support.lock() {
            support.running_servers.clear();
        }
    }

    /// Restart the servers of every (language, root) with a server that has
    /// exited (#694): killed by the OOM killer, which croft asks to pick
    /// language servers first, or crashed. Their documents are forgotten and
    /// the app is told to re-open its tabs, since a new server knows none of
    /// them. Past [`MAX_RESTARTS`] in [`RESTART_WINDOW`] the dead servers are
    /// dropped and left down instead.
    pub(super) async fn restart_dead_servers(&mut self) {
        let dead: Vec<ClientKey> = self
            .clients
            .iter()
            .filter(|(key, clients)| {
                !self.restarts.gave_up.contains(*key)
                    && (self.restarts.incomplete.contains_key(*key)
                        || clients.iter().any(|managed| {
                            // A client in use is not a dead one; skip it rather
                            // than wait on the lock.
                            managed
                                .client
                                .try_lock()
                                .is_ok_and(|client| client.has_exited())
                        }))
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in dead {
            let Some(clients) = self.clients.remove(&key) else {
                continue;
            };
            let Some(clients) = self.recover_framework_servers(&key, clients).await else {
                continue;
            };
            let names: Vec<&str> = clients.iter().map(|c| c.name.as_str()).collect();
            // A server that never came up is not one the restart lost; a set
            // still short from the last restart keeps what it is missing.
            let expected = self
                .restarts
                .incomplete
                .get(&key)
                .cloned()
                .unwrap_or_else(|| names.iter().map(|n| n.to_string()).collect());
            if !self.restarts.try_restart(&key, std::time::Instant::now()) {
                let msg = format!(
                    "{} stopped {MAX_RESTARTS} times in 10 minutes; leaving it off until croft restarts or the workspace reopens",
                    names.join(", ")
                );
                self.report_gave_up(&msg);
                // Keep the survivors; `gave_up` stops both this pass and the
                // empty-list re-probe from spawning the dead ones again.
                let mut alive = Vec::new();
                for managed in clients {
                    if managed.client.try_lock().map_or(true, |c| !c.has_exited()) {
                        alive.push(managed);
                    } else {
                        managed.withdraw_workspace_diagnostics(
                            &self.diagnostics_tx,
                            &self.workspace_report_tx,
                        );
                    }
                }
                // The dead ones report on nothing any more.
                if let Ok(mut support) = self.capability_support.lock() {
                    for (path, doc) in &self.docs {
                        if doc.client_key() != key {
                            continue;
                        }
                        if let Some(names) = support.document_servers.get_mut(path) {
                            names.retain(|n| alive.iter().any(|m| &m.name == n));
                        }
                        if let Some(names) = support.document_clients.get_mut(path) {
                            names.retain(|n| alive.iter().any(|m| &m.name == n));
                        }
                    }
                }
                self.restarts.incomplete.remove(&key);
                self.clients.insert(key, alive);
                self.publish_running_servers();
                continue;
            }
            let msg = format!("{} stopped; restarting", names.join(", "));
            log_file::log(&format!("lsp restart: {msg} for {}", key.1.display()));
            crate::output::push("Language Servers", crate::output::OutputLevel::Info, &msg);
            // The survivors go too: servers for one key are spawned and
            // opened as a set, and a half-restarted set would hold documents
            // the new server never saw.
            for managed in clients {
                managed.withdraw_workspace_diagnostics(
                    &self.diagnostics_tx,
                    &self.workspace_report_tx,
                );
                let mut client = managed.client.lock().await;
                if !client.has_exited() {
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_secs(3), client.shutdown())
                            .await;
                }
            }
            if let Ok(mut support) = self.capability_support.lock() {
                for (path, doc) in &self.docs {
                    if doc.client_key() == key {
                        support.document_servers.remove(path);
                        support.document_clients.remove(path);
                        if let Some(state) = support.document_versions.get_mut(path) {
                            state.wire_version = None;
                            state.synced_seq = None;
                        }
                        support.document_languages.remove(path);
                    }
                }
            }
            self.docs.retain(|_, doc| doc.client_key() != key);
            // Respawn as a re-probe, not a first attempt, so a set that comes
            // back short is marked incomplete and tried again.
            self.clients.insert(key.clone(), Vec::new());
            self.publish_running_servers();
            self.restarts.respawn = Some(expected);
            self.ensure_clients(key.0, &key.1).await;
            self.restarts.restarted.store(true, Ordering::Relaxed);
        }
    }

    /// A framework server only adds to the others, so one that exited is
    /// started again by itself while they keep running (#2276). Puts the
    /// servers of `key` back and returns `None` when that is all there was to
    /// do; gives `clients` back when the set has to be restarted.
    async fn recover_framework_servers(
        &mut self,
        key: &ClientKey,
        clients: Vec<ManagedClient>,
    ) -> Option<Vec<ManagedClient>> {
        let exited =
            |c: &ManagedClient| c.client.try_lock().is_ok_and(|client| client.has_exited());
        let (gone, alive): (Vec<_>, Vec<_>) = clients.into_iter().partition(exited);
        if gone.is_empty()
            || alive.is_empty()
            || gone.iter().any(|c| !c.additive)
            || self.restarts.incomplete.contains_key(key)
        {
            return Some(alive.into_iter().chain(gone).collect());
        }
        self.clients.insert(key.clone(), alive);
        let now = std::time::Instant::now();
        let mut again = false;
        for managed in &gone {
            managed.withdraw_workspace_diagnostics(&self.diagnostics_tx, &self.workspace_report_tx);
            for (path, _) in self.docs.iter().filter(|(_, d)| d.client_key() == *key) {
                for pulled in [false, true] {
                    let _ = self.diagnostics_tx.send_to_ui(DiagnosticsUpdate {
                        path: path.clone(),
                        server: managed.name.clone(),
                        diagnostics: Vec::new(),
                        pulled,
                    });
                }
                if let Ok(mut support) = self.capability_support.lock() {
                    let support = &mut *support;
                    for lists in [&mut support.document_servers, &mut support.document_clients] {
                        if let Some(names) = lists.get_mut(path) {
                            names.retain(|n| n != &managed.name);
                        }
                    }
                }
            }
            let attempts = self
                .restarts
                .framework_attempts
                .entry((key.clone(), managed.name.clone()))
                .or_default();
            attempts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
            if attempts.len() < MAX_RESTARTS {
                attempts.push(now);
                again = true;
                log_file::log(&format!(
                    "lsp restart: {} stopped; restarting for {}",
                    managed.name,
                    key.1.display()
                ));
            } else {
                self.restarts
                    .framework_gave_up
                    .insert((key.clone(), managed.name.clone()));
                self.report_gave_up(&format!(
                    "{} stopped {MAX_RESTARTS} times in 10 minutes; leaving it off until the language servers restart",
                    managed.name
                ));
            }
        }
        self.publish_capabilities_for_key(key);
        self.publish_running_servers();
        if again {
            self.probe_installed_servers(key.0).await;
        }
        None
    }

    /// Restart the servers serving `path` at the user's request (#1621): the
    /// (language, root) its document was opened under, else the one its last
    /// language and project root would open it under, so the servers of
    /// other roots keep running. Unlike a crash restart this spends no
    /// budget and lifts a give-up, since the user asked for it.
    pub(super) async fn restart_servers_for(&mut self, path: &Path) {
        let keys: Vec<ClientKey> = match self.docs.get(path) {
            Some(doc) => vec![doc.client_key()],
            None => self
                .last_language(path)
                .map(|lang| {
                    let root = self.project_root_for(path, lang);
                    self.client_key(lang, &root)
                })
                .filter(|key| self.clients.contains_key(key))
                .into_iter()
                .collect(),
        };
        if keys.is_empty() {
            crate::output::push(
                "Language Servers",
                crate::output::OutputLevel::Info,
                &format!("No language server serves {}", path.display()),
            );
            return;
        }
        for key in keys {
            self.restart_key(key).await;
        }
        self.restarts.restarted.store(true, Ordering::Relaxed);
    }

    /// Restart every running server whose language family matches `language`
    /// (#1373), so changing the Python interpreter respawns Python servers
    /// with the new `VIRTUAL_ENV` and interpreter without restarting other servers.
    pub(super) async fn restart_servers_for_language(&mut self, language: Language) {
        let family = language.server_family();
        let keys: Vec<ClientKey> = self
            .clients
            .keys()
            .filter(|(lang, _)| lang.server_family() == family)
            .cloned()
            .collect();
        if keys.is_empty() {
            return;
        }
        for key in keys {
            self.restart_key(key).await;
        }
        self.restarts.restarted.store(true, Ordering::Relaxed);
    }

    /// Shut the servers of `key` down and start them again, forgetting its
    /// documents, which the new servers never saw.
    pub(super) async fn restart_key(&mut self, key: ClientKey) {
        self.reconcile_eslint().await;
        let names = self.retire_key(&key).await;
        let mut expected = self.restarts.incomplete.remove(&key).unwrap_or(names);
        expected.retain(|name| self.eslint_allowed(name, &key.1));
        self.clients.insert(key.clone(), Vec::new());
        if !expected.is_empty() {
            self.restarts.respawn = Some(expected.clone());
        }
        self.ensure_clients(key.0, &key.1).await;
        // `retire_key` forgot this group's documents; notify the app to send
        // fresh opens even when the replacement client list came back empty,
        // and mark the empty key in `attempts` (with zero spent retries) so if
        // that resent open also fails, a later edit still re-probes within the
        // restart budget and reopens the tab once the server is available (#1013).
        if !expected.is_empty() && self.clients.get(&key).is_some_and(Vec::is_empty) {
            self.restarts.attempts.entry(key.clone()).or_default();
        }
        self.restarts.restarted.store(true, Ordering::Relaxed);
        let msg = if expected.is_empty() {
            format!("Started the language servers for {}", key.1.display())
        } else {
            format!("Restarted {} for {}", expected.join(", "), key.1.display())
        };
        log_file::log(&format!("lsp restart: {msg}"));
        crate::output::push("Language Servers", crate::output::OutputLevel::Info, &msg);
    }

    /// Shut the servers of `key` down and forget them, its documents and
    /// its restart budget, returning the names of the servers that ran.
    pub(super) async fn retire_key(&mut self, key: &ClientKey) -> Vec<String> {
        let clients = self.clients.remove(key).unwrap_or_default();
        let names: Vec<String> = clients.iter().map(|c| c.name.clone()).collect();
        for client in &clients {
            client.withdraw_workspace_diagnostics(&self.diagnostics_tx, &self.workspace_report_tx);
        }
        // Withdraw what the old servers published or answered to a pull
        // (#1102) for their documents: a server that does not come back
        // would never clear it, and one that does reports again once the
        // app re-opens the tabs.
        for (path, doc) in &self.docs {
            if doc.client_key() != *key {
                continue;
            }
            for name in &names {
                for pulled in [false, true] {
                    let _ = self.diagnostics_tx.send_to_ui(DiagnosticsUpdate {
                        path: path.clone(),
                        server: name.clone(),
                        diagnostics: Vec::new(),
                        pulled,
                    });
                }
            }
        }
        for managed in clients {
            let mut client = managed.client.lock().await;
            if !client.has_exited() {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), client.shutdown())
                    .await;
            }
        }
        // Nothing serves its documents now, as after a crash; whatever
        // starts next says what it serves.
        if let Ok(mut support) = self.capability_support.lock() {
            for (path, doc) in &self.docs {
                if doc.client_key() == *key {
                    support.document_servers.remove(path);
                    support.document_clients.remove(path);
                    if let Some(state) = support.document_versions.get_mut(path) {
                        state.wire_version = None;
                        state.synced_seq = None;
                    }
                    support.document_languages.remove(path);
                }
            }
            support.completion_triggers.remove(key);
            support.inline_completion.remove(key);
        }
        self.docs.retain(|_, doc| doc.client_key() != *key);
        self.restarts.gave_up.remove(key);
        self.restarts.unanswered.retain(|(k, _)| k != key);
        self.restarts.attempts.remove(key);
        self.restarts
            .framework_attempts
            .retain(|(k, _), _| k != key);
        self.restarts.framework_gave_up.retain(|(k, _)| k != key);
        self.publish_running_servers();
        names
    }

    /// Serve from `registry` from now on (#1842). A (language, root) whose
    /// servers it changes has the running ones shut down and is forgotten,
    /// so the next of its files starts what is registered now, as a first
    /// open does; the app re-opens its tabs for that. Every other key's
    /// servers keep running.
    pub(super) async fn replace_registry(&mut self, registry: ServerRegistry) {
        let old = std::mem::replace(&mut self.registry, registry);
        // A file an added or removed extension maps to another language or
        // project root now leaves the servers of its old one, so the app's
        // re-open reaches the new one's as an open, not as a change.
        let moved: Vec<PathBuf> = self
            .docs
            .iter()
            .filter(|(path, doc)| {
                // An extension can claim an existing filename or shebang.
                // Only a manual choice takes priority over new associations.
                let current = if doc.language_by_hand {
                    crate::ext_manifest::languages::resolve(doc.language.lsp_id())
                } else {
                    path_and_first_line_to_language(path, Some(&doc.last_text))
                };
                current.map(|lang| {
                    let root = self.project_root_for(path, lang);
                    (lang, self.registry.server_language(lang), root)
                }) != Some((doc.language, doc.server_language, doc.project_root.clone()))
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in moved {
            self.close_doc(path).await;
        }
        let changed: Vec<ClientKey> = self
            .clients
            .keys()
            .filter(|(lang, _)| {
                old.for_language(*lang) != self.registry.for_language(*lang)
                    || self.registry.activation_changed(&old, *lang)
                    || self.registry.server_language(*lang) != *lang
            })
            .cloned()
            .collect();
        for key in changed {
            let stopped = self.retire_key(&key).await;
            self.restarts.incomplete.remove(&key);
            if !stopped.is_empty() {
                let msg = format!(
                    "Stopped {} for {}: the extensions serving it changed",
                    stopped.join(", "),
                    key.1.display()
                );
                log_file::log(&format!("lsp registry: {msg}"));
                crate::output::push("Language Servers", crate::output::OutputLevel::Info, &msg);
            }
        }
        // Tabs the old registry served nothing for were never opened here,
        // so every tab goes out again, as after a restart.
        self.restarts.restarted.store(true, Ordering::Relaxed);
    }

    /// Spawn `resolved` server configs concurrently against `root` and return
    /// the successfully initialized clients.
    ///
    /// A server that has not answered `initialize` within `init_timeout`
    /// counts as failed: its process is killed (the client's child is
    /// `kill_on_drop`) and the others are returned without it, so a server
    /// that never answers cannot hold the worker loop (#1119). The names of
    /// those servers are returned beside the clients.
    async fn spawn_resolved_clients(
        &self,
        root: &Path,
        resolved: Vec<(ServerConfig, Vec<PathBuf>, bool)>,
        init_timeout: std::time::Duration,
    ) -> (Vec<ManagedClient>, Vec<&'static str>) {
        let outcomes = futures::future::join_all(resolved.into_iter().map(
            |(config, extra_path, additive)| {
                let caps = build_client_capabilities();
                let refresh = self.semantic_refresh.clone();
                let inlay_refresh = self.inlay_refresh.clone();
                let diagnostic_refresh = self.diagnostic_refresh.clone();
                let diagnostics = self.diagnostics_tx.clone();
                let progress = self.progress_tx.clone();
                async move {
                    let spawn = LspClient::spawn(
                        &config,
                        root,
                        caps,
                        self.settings.get(config.name),
                        self.eslint.defaults(config.name, root),
                        &extra_path,
                        refresh,
                        inlay_refresh,
                        diagnostic_refresh,
                        diagnostics,
                        progress,
                    );
                    let result = tokio::time::timeout(init_timeout, spawn).await;
                    (config, additive, result)
                }
            },
        ))
        .await;
        let mut spawned: Vec<ManagedClient> = Vec::new();
        let mut unanswered = Vec::new();
        for (config, additive, result) in outcomes {
            match result {
                Err(_) => {
                    self.report_gave_up(&format!(
                        "{} did not answer initialize within {init_timeout:?}; left it off for {}",
                        config.name,
                        root.display()
                    ));
                    unanswered.push(config.name);
                }
                Ok(Ok(client)) => {
                    let support =
                        server_support(client.capabilities(), client.supports_type_hierarchy());
                    log_file::log(&format!(
                        "lsp[{}] spawned, root={} supports_completion={} supports_signature_help={} supports_hover={} supports_definition={} supports_declaration={} supports_type_definition={} supports_implementation={} supports_references={} supports_rename={}",
                        config.name,
                        root.display(),
                        support.supports_completion,
                        support.supports_signature_help,
                        support.supports_hover,
                        support.supports_definition,
                        support.supports_declaration,
                        support.supports_type_definition,
                        support.supports_implementation,
                        support.supports_references,
                        support.supports_rename,
                    ));
                    spawned.push(
                        ManagedClient::new(config.name.to_string(), client, support)
                            .with_additive(additive),
                    );
                }
                Ok(Err(e)) => {
                    log_file::log(&format!("lsp[{}] spawn failed: {e}", config.name));
                }
            }
        }
        (spawned, unanswered)
    }

    /// Publish per-language and per-root capability flags from `self.clients`
    /// for `key`, so adding a sibling server merges its capabilities with
    /// already-running servers instead of overwriting them.
    pub(super) fn publish_capabilities_for_key(&self, key: &ClientKey) {
        let lang = key.0;
        let key_clients: &[ManagedClient] = self.clients.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let lang_clients: Vec<&ManagedClient> = self
            .clients
            .iter()
            .filter(|((l, _), _)| *l == lang)
            .flat_map(|(_, cs)| cs.iter())
            .collect();
        let supports_declaration = lang_clients.iter().any(|c| c.supports_declaration);
        let supports_type_definition = lang_clients.iter().any(|c| c.supports_type_definition);
        let supports_implementation = lang_clients.iter().any(|c| c.supports_implementation);
        let supports_references = lang_clients.iter().any(|c| c.supports_references);
        let supports_formatting = lang_clients.iter().any(|c| c.supports_formatting);
        let supports_code_action = lang_clients.iter().any(|c| c.supports_code_action);
        let supports_call_hierarchy = lang_clients.iter().any(|c| c.supports_call_hierarchy);
        if let Ok(mut support) = self.capability_support.lock() {
            support.declaration.insert(lang, supports_declaration);
            support
                .type_definition
                .insert(lang, supports_type_definition);
            support.implementation.insert(lang, supports_implementation);
            support.references.insert(lang, supports_references);
            support.formatting.insert(lang, supports_formatting);
            let triggers: String = lang_clients
                .iter()
                .filter_map(|c| c.on_type_triggers.as_deref())
                .collect();
            // No entry when nothing advertises the provider — a missing
            // entry is the documented "no server carries it" answer.
            // Removed (not skipped) on the empty case so a re-probe of
            // the same language overwrites last-write-wins, like every
            // sibling capability map above.
            if triggers.is_empty() {
                support.on_type_triggers.remove(&lang);
            } else {
                support.on_type_triggers.insert(lang, triggers);
            }
            // The server `request_completion` picks: the first that
            // completes.
            let mut triggers = String::new();
            let all: Vec<&ManagedClient> = key_clients.iter().collect();
            for client in select_clients(&all, |c| c.supports_completion) {
                for ch in client.completion_triggers.chars() {
                    if !triggers.contains(ch) {
                        triggers.push(ch);
                    }
                }
            }
            if triggers.is_empty() {
                support.completion_triggers.remove(key);
            } else {
                support.completion_triggers.insert(key.clone(), triggers);
            }
            support.code_action.insert(lang, supports_code_action);
            support.call_hierarchy.insert(lang, supports_call_hierarchy);
            if key_clients.iter().any(|c| c.supports_inline_completion) {
                support.inline_completion.insert(key.clone());
            } else {
                support.inline_completion.remove(key);
            }
            support
                .will_rename
                .insert(lang, lang_clients.iter().any(|c| c.will_rename.is_some()));
        }
    }

    /// Re-probe every live root after a managed server for `lang` finishes
    /// installing (#1119), spawning only servers that are not already running
    /// and sending `didOpen` for currently open documents only to those newly
    /// spawned clients. Ordinary opens still skip re-probing non-empty lists.
    ///
    /// `lang` is the language the install reports, the first one its server
    /// declares, so the roots of every other language that server serves
    /// (vtsls's `typescriptreact` beside `typescript`) are probed too, each
    /// with its own language's servers.
    pub(super) async fn probe_installed_servers(&mut self, lang: Language) {
        self.probe_installed_servers_within(lang, INSTALLED_SERVER_INIT_TIMEOUT)
            .await;
    }

    /// [`Self::probe_installed_servers`] with the time each new server has to
    /// answer `initialize`, so a test can take the timeout path quickly.
    pub(super) async fn probe_installed_servers_within(
        &mut self,
        lang: Language,
        init_timeout: std::time::Duration,
    ) {
        let keys: Vec<ClientKey> = self
            .clients
            .keys()
            .filter(|(l, _)| {
                *l == lang
                    || self
                        .registry
                        .for_language(*l)
                        .iter()
                        .any(|c| c.language == lang)
            })
            .filter(|k| !self.restarts.gave_up.contains(*k))
            .cloned()
            .collect();
        if keys.is_empty() {
            return;
        }
        crate::startup_gate::wait_async().await;
        // Per root, the servers that resolved and are not running there yet.
        let mut pending = Vec::new();
        for key in keys {
            let running_names: std::collections::HashSet<String> = self
                .clients
                .get(&key)
                .into_iter()
                .flatten()
                .map(|c| c.name.clone())
                .collect();
            let owner = owning_workspace_root(&key.1, &self.workspace_root, &self.extra_roots);
            let missing = self
                .registry
                .configs_for_root_within(key.0, &key.1, owner)
                .into_iter()
                .filter(|(c, _)| {
                    let gave_up = (key.clone(), c.name.to_string());
                    !running_names.contains(c.name)
                        && !self.restarts.framework_gave_up.contains(&gave_up)
                        && self.eslint_allowed(c.name, &key.1)
                })
                .map(|(c, additive)| (c.with_user_args(), additive))
                .collect::<Vec<_>>();
            let resolved = resolve_active(&missing, &key.1, owner, false).await;
            if !resolved.is_empty() {
                pending.push((key, resolved));
            }
        }
        // Every root's new servers start at once, each bounded by
        // `init_timeout`: the worker loop takes no other command meanwhile,
        // so this is the longest the running servers wait on the probe.
        let this: &Self = self;
        let started =
            futures::future::join_all(pending.into_iter().map(|(key, resolved)| async move {
                let (spawned, _) = this
                    .spawn_resolved_clients(&key.1, resolved, init_timeout)
                    .await;
                (key, spawned)
            }))
            .await;
        let mut any_spawned = false;
        for (key, spawned) in started {
            if spawned.is_empty() {
                continue;
            }
            any_spawned = true;
            // Each root's servers, documents and language id are its own
            // language's, not necessarily the one the install reported.
            let lang = key.0;
            let registry_order: Vec<&'static str> = self
                .registry
                .for_language(lang)
                .iter()
                .map(|c| c.name)
                .collect();
            let was_empty = self
                .clients
                .get(&key)
                .is_none_or(|clients| clients.is_empty());
            spawn_workspace_pull(
                workspace_pull_targets(spawned.iter()),
                self.diagnostics_tx.clone(),
                self.workspace_report_tx.clone(),
            );
            // Send `didOpen` and initial pull diagnostics for open documents
            // under `(lang, root)` ONLY to the newly spawned sibling servers,
            // never re-opening documents on already-running servers.
            let open_docs: Vec<(PathBuf, Language, i32, String)> = self
                .docs
                .iter()
                .filter(|(_, d)| d.server_language == key.0 && d.project_root == key.1)
                .map(|(p, d)| (p.clone(), d.language, d.version, d.last_text.clone()))
                .collect();
            for (path, language, version, text) in &open_docs {
                let Ok(uri) = Url::from_file_path(path) else {
                    continue;
                };
                let admitted: Vec<&ManagedClient> = spawned
                    .iter()
                    .filter(|c| self.admits(c, path, &key))
                    .collect();
                for c in &admitted {
                    let mut client = c.client.lock().await;
                    if let Err(e) =
                        client.did_open(uri.clone(), language.lsp_id(), *version, text.clone())
                    {
                        log_file::log(&format!("lsp[{}] did_open failed: {e}", c.name));
                    }
                }
                let pulls = document_pull_targets(
                    admitted.into_iter(),
                    path,
                    &uri,
                    &self.capability_support,
                );
                spawn_document_pulls(
                    pulls,
                    self.diagnostics_tx.clone(),
                    std::time::Duration::ZERO,
                );
            }
            let list = self.clients.entry(key.clone()).or_default();
            list.extend(spawned);
            // Preserve registry priority order so mid-session late installs
            // behave identically to a fresh launch (e.g. ty before ruff).
            list.sort_by_key(|c| {
                registry_order
                    .iter()
                    .position(|&name| name == c.name)
                    .unwrap_or(usize::MAX)
            });
            if let Some(expected) = self.restarts.incomplete.get(&key)
                && expected
                    .iter()
                    .all(|name| list.iter().any(|c| &c.name == name))
            {
                self.restarts.incomplete.remove(&key);
            }
            self.publish_capabilities_for_key(&key);
            if let Ok(mut support) = self.capability_support.lock() {
                for (path, _, _, _) in &open_docs {
                    let clients = self.clients_for(path, &key).unwrap_or_default();
                    let reporting = clients
                        .iter()
                        .filter(|c| !c.document_pull_stalled.load(Ordering::Relaxed))
                        .map(|c| c.name.clone())
                        .collect();
                    let open_on = clients.iter().map(|c| c.name.clone()).collect();
                    support.document_servers.insert(path.clone(), reporting);
                    support.document_clients.insert(path.clone(), open_on);
                }
            }
            if was_empty {
                self.restarts.restarted.store(true, Ordering::Relaxed);
            }
        }
        if any_spawned {
            self.semantic_refresh.store(true, Ordering::Relaxed);
            self.inlay_refresh.store(true, Ordering::Relaxed);
            self.diagnostic_refresh.store(true, Ordering::Relaxed);
            self.publish_running_servers();
        }
    }

    /// The servers of `key` that may be sent the document `path`.
    pub(super) fn clients_for(&self, path: &Path, key: &ClientKey) -> Option<Vec<&ManagedClient>> {
        let clients = self.clients.get(key)?;
        Some(
            clients
                .iter()
                .filter(|c| self.admits(c, path, key))
                .collect(),
        )
    }

    /// Whether `managed`, a server of `key`, may be sent the document `path`.
    /// A file outside every workspace folder uses the servers of the primary
    /// one, but a framework server was started for what that folder holds,
    /// which says nothing about such a file (#2276).
    fn admits(&self, managed: &ManagedClient, path: &Path, key: &ClientKey) -> bool {
        path.starts_with(&key.1) || !self.registry.is_conditional(key.0, &managed.name)
    }

    pub(super) fn client_key(&self, lang: Language, root: &Path) -> ClientKey {
        (self.registry.server_language(lang), root.to_path_buf())
    }

    pub(super) async fn ensure_clients(&mut self, lang: Language, root: &Path) -> &[ManagedClient] {
        self.ensure_clients_within(lang, root, SERVER_START_TIMEOUT)
            .await
    }

    /// [`Self::ensure_clients`] with the time each server has to answer
    /// `initialize`, so a test can take the timeout path quickly.
    pub(super) async fn ensure_clients_within(
        &mut self,
        lang: Language,
        root: &Path,
        init_timeout: std::time::Duration,
    ) -> &[ManagedClient] {
        // Re-probe when the cached list is empty: a server (e.g. the managed
        // vtsls) may have finished its background install since the first
        // attempt, so this is how TS LSP comes alive without a relaunch.
        // A non-empty list is stable and never re-probed.
        let key = self.client_key(lang, root);
        let server_lang = key.0;
        let first_attempt = !self.clients.contains_key(&key);
        // A key whose servers crash-looped stays down (#694): the empty-list
        // re-probe below would otherwise respawn them on every open.
        let empty = !first_attempt
            && self
                .clients
                .get(&key)
                .is_some_and(|clients| clients.is_empty());
        let respawn = self.restarts.respawn.take();
        let prepaid = respawn.is_some();
        let mut should_try = !self.restarts.gave_up.contains(&key) && (first_attempt || empty);
        // An empty list left by a restart whose respawn failed is re-probed
        // by every request. Each re-probe is another restart and spends the
        // same budget, so a server that never comes back stops being launched.
        if should_try
            && empty
            && !prepaid
            && self.restarts.attempts.contains_key(&key)
            && !self.restarts.try_restart(&key, std::time::Instant::now())
        {
            let msg = format!(
                "language servers for {} did not come back after {MAX_RESTARTS} restarts in 10 minutes; leaving them off until croft restarts or the workspace reopens",
                key.1.display()
            );
            self.report_gave_up(&msg);
            should_try = false;
        }
        if should_try {
            // A launch's first frame comes first (see `startup_gate`): a file
            // restored at launch, or a restored extra root, otherwise starts
            // its servers, and the `rustup` that resolves rust-analyzer,
            // while that frame is still being drawn.
            crate::startup_gate::wait_async().await;
            let owner =
                owning_workspace_root(root, &self.workspace_root, &self.extra_roots).to_path_buf();
            let active_specs: Vec<(ServerConfig, bool)> = self
                .registry
                .configs_for_root_within(server_lang, root, &owner)
                .into_iter()
                .filter(|(c, _)| self.eslint_allowed(c.name, root))
                .filter(|(c, _)| !self.restarts.unanswered.contains(&(key.clone(), c.name)))
                .map(|(cfg, additive)| (cfg.with_user_args(), additive))
                .collect();
            let configs: Vec<ServerConfig> = active_specs.iter().map(|(c, _)| c.clone()).collect();
            // Spawn every server for this root concurrently rather than awaiting
            // each in turn. The worker loop processes commands one at a time, so
            // a sequential spawn chain made the OpenDoc command (and the
            // semantic-token request queued right behind it) block on the SUM of
            // ty + basedpyright + ruff init handshakes. Concurrent spawn bounds
            // the cold-root stall to the SLOWEST single handshake instead.
            let resolved = resolve_active(&active_specs, root, &owner, first_attempt).await;
            if first_attempt
                && resolved.is_empty()
                && let Some(note) = missing_servers_note(
                    server_lang,
                    &configs,
                    crate::lsp::install::missing_installer,
                )
            {
                report_missing_servers_once(server_lang, &note);
            }
            let (spawned, unanswered) = self
                .spawn_resolved_clients(root, resolved, init_timeout)
                .await;
            let unanswered = unanswered.into_iter().map(|name| (key.clone(), name));
            self.restarts.unanswered.extend(unanswered);
            // The first pull (#533). A server that answers workspace
            // diagnostics reports on files no editor has opened, and firing
            // here is what puts them in PROBLEMS without a manual command -
            // there is no other moment that covers a workspace whose files
            // are all still closed. Servers that do not advertise it drop out
            // in `workspace_pull_targets`, so this stays silent for them.
            spawn_workspace_pull(
                workspace_pull_targets(spawned.iter()),
                self.diagnostics_tx.clone(),
                self.workspace_report_tx.clone(),
            );
            // An empty list that comes back is a restart as far as the app is
            // concerned: it sent its tabs while the list was empty, so these
            // servers have none of them (#694).
            if !first_attempt && !spawned.is_empty() {
                self.restarts.restarted.store(true, Ordering::Relaxed);
            }
            // A restart that lost a server which ran before it is retried as
            // a set by the next `restart_dead_servers` pass. One that never
            // came up, never answered, is intentionally excluded by ESLint
            // approval/config gating, or only adds to the others (Angular,
            // Tailwind CSS), is not a reason to restart the others.
            let respawn = respawn.map(|mut expected| {
                expected.retain(|name| {
                    active_specs
                        .iter()
                        .any(|(c, additive)| c.name == name && !additive)
                        && !self
                            .restarts
                            .unanswered
                            .iter()
                            .any(|(k, silent)| *k == key && silent == name)
                });
                expected
            });
            match respawn {
                Some(expected)
                    if !spawned.is_empty()
                        && expected
                            .iter()
                            .any(|name| !spawned.iter().any(|c| &c.name == name)) =>
                {
                    self.restarts.incomplete.insert(key.clone(), expected);
                }
                _ => {
                    self.restarts.incomplete.remove(&key);
                }
            }
            self.clients.insert(key.clone(), spawned);
            self.publish_capabilities_for_key(&key);
            self.publish_running_servers();
        }
        self.clients.get(&key).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Project root for `path` of `lang`: the language's own `root_markers`
    /// first, else (when the language declares no markers of its own, e.g. HTML
    /// or CSS) the nearest ancestor matching a conditional server (Angular,
    /// Tailwind CSS, #2276), else the owning workspace root.
    pub(super) fn project_root_for(&self, path: &Path, lang: Language) -> PathBuf {
        let owner = owning_workspace_root(path, &self.workspace_root, &self.extra_roots);
        if !manifest_names(lang).is_empty() {
            return project_root_within(path, lang, owner);
        }
        self.registry
            .conditional_root_for(lang, path, owner)
            .unwrap_or_else(|| owner.to_path_buf())
    }

    /// The first server running for the open document `path` that `supports`
    /// a method, as its name and client. Re-probes first, so a server
    /// installed since the file was opened (e.g. the managed vtsls finishing
    /// its lazy background install) is picked up without reopening the file;
    /// cheap once the list is non-empty.
    pub(super) async fn pick_server(
        &mut self,
        path: &Path,
        supports: impl Fn(&ManagedClient) -> bool,
    ) -> Result<(String, Arc<TokioMutex<LspClient>>), NoServer> {
        let doc = self.docs.get(path).ok_or(NoServer::Unknown)?;
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        self.clients_for(path, &key)
            .ok_or(NoServer::Unknown)?
            .iter()
            .find(|c| supports(c))
            .map(|c| (c.name.clone(), c.client.clone()))
            .ok_or(NoServer::Unsupported)
    }

    /// Every server running for `path` that should answer a request gated on
    /// `supports`: the first non-additive (primary) server plus every running
    /// `additive` server supporting it (#2276). Preserves first-registered-wins
    /// for primary/fallback pairs (ty vs basedpyright) while letting framework
    /// servers (Angular, Tailwind CSS) contribute alongside the base server.
    pub(super) async fn pick_servers(
        &mut self,
        path: &Path,
        supports: fn(&ManagedClient) -> bool,
    ) -> Result<Vec<AskedServer>, NoServer> {
        let doc = self.docs.get(path).ok_or(NoServer::Unknown)?;
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        let clients = self.clients_for(path, &key).ok_or(NoServer::Unknown)?;
        let picked: Vec<AskedServer> = select_clients(&clients, supports)
            .into_iter()
            .map(AskedServer::of)
            .collect();
        if picked.is_empty() {
            Err(NoServer::Unsupported)
        } else {
            Ok(picked)
        }
    }

    /// Spawn (or begin provisioning) the servers for every language whose
    /// root marker is evident in the workspace root — exactly what the
    /// first `open_doc` of that language would do, minus the document.
    pub(super) async fn prewarm_workspace(&mut self) {
        self.prewarm_root(self.workspace_root.clone()).await;
    }

    /// Prewarm one root: spawn the servers for every language whose
    /// marker sits at that root. Startup runs it on the primary; adding a
    /// workspace folder (#147) runs it on the new root so its servers
    /// come up like a fresh workspace's. Deduplicates by [`ServerRegistry::server_language`]
    /// so shared server families (e.g. TS/TSX/JS/JSX -> vtsls) spawn once
    /// per root (#1061).
    pub(super) async fn prewarm_root(&mut self, root: PathBuf) {
        let mut seen = HashSet::new();
        for lang in crate::ext_manifest::languages::languages_evident_in(&root) {
            let server_lang = self.registry.server_language(lang);
            if !seen.insert(server_lang) {
                continue;
            }
            let clients = self.ensure_clients(server_lang, &root).await;
            if !clients.is_empty() {
                log_file::log(&format!(
                    "lsp prewarm: {} server(s) up for {} at {}",
                    clients.len(),
                    server_lang.lsp_id(),
                    root.display()
                ));
            }
        }
    }
}

/// Initial startup and late installs obey the same activation rules,
/// including scoped node_modules paths and each server's role.
async fn resolve_active(
    configs: &[(ServerConfig, bool)],
    root: &Path,
    owner: &Path,
    first_attempt: bool,
) -> Vec<(ServerConfig, Vec<PathBuf>, bool)> {
    futures::future::join_all(configs.iter().map(|(config, additive)| async move {
        resolve_for_root_in(config, root, owner, first_attempt)
            .await
            .map(|(cfg, extra)| (cfg, extra, *additive))
    }))
    .await
    .into_iter()
    .flatten()
    .collect()
}

/// A server picked to answer a request, and whether it only adds to the
/// answer of the primary one (#2276).
pub(super) struct AskedServer {
    pub(super) name: String,
    client: Arc<TokioMutex<LspClient>>,
    additive: bool,
}

impl AskedServer {
    pub(super) fn of(managed: &ManagedClient) -> Self {
        Self {
            name: managed.name.clone(),
            client: managed.client.clone(),
            additive: managed.additive,
        }
    }
}

/// How long a framework server may hold up an answer the primary server has
/// already given. Nothing else bounds a request, so one that hangs would
/// otherwise keep that answer from ever being shown.
pub(super) const FRAMEWORK_ANSWER_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// Ask every one of `servers` at once and return their answers in the same
/// order, without those of framework servers still silent
/// [`FRAMEWORK_ANSWER_GRACE`] after the primary answered. With no primary
/// among them, the first answer starts that wait. An answer that `settles`
/// the request ends it as soon as no server before it is still to answer.
pub(super) async fn ask_all<T, F: Future<Output = T>>(
    servers: Vec<AskedServer>,
    ask: impl Fn(String, Arc<TokioMutex<LspClient>>) -> F,
    settles: impl Fn(&T) -> bool,
) -> Vec<T> {
    use futures::StreamExt;
    let primary = servers.iter().position(|s| !s.additive);
    let mut answers: Vec<Option<T>> = servers.iter().map(|_| None).collect();
    let mut asked: futures::stream::FuturesUnordered<_> = servers
        .into_iter()
        .enumerate()
        .map(|(i, server)| {
            let answer = ask(server.name, server.client);
            async move { (i, answer.await) }
        })
        .collect();
    let mut deadline = None;
    loop {
        let next = match deadline {
            None => asked.next().await,
            Some(at) => tokio::time::timeout_at(at, asked.next())
                .await
                .unwrap_or_default(),
        };
        let Some((i, answer)) = next else { break };
        answers[i] = Some(answer);
        if deadline.is_none() && primary.is_none_or(|p| p == i) {
            deadline = Some(tokio::time::Instant::now() + FRAMEWORK_ANSWER_GRACE);
        }
        let first = answers.iter().map_while(Option::as_ref);
        if first.into_iter().any(&settles) {
            break;
        }
    }
    answers.into_iter().flatten().collect()
}

/// Pick the first non-additive (primary) client matching `supports`, plus
/// every `additive` client matching `supports`, preserving registration order
/// (#2276).
pub(super) fn select_clients<'a>(
    clients: &[&'a ManagedClient],
    supports: fn(&ManagedClient) -> bool,
) -> Vec<&'a ManagedClient> {
    let mut picked = Vec::new();
    let mut saw_primary = false;
    for &c in clients {
        if !supports(c) {
            continue;
        }
        if c.additive {
            picked.push(c);
        } else if !saw_primary {
            saw_primary = true;
            picked.push(c);
        }
    }
    picked
}

/// Whether a `boolean | <Options>`-shaped capability (definition, rename, ...)
/// is actually supported. `None` is unsupported; a bare `false` is unsupported;
/// `true` or an options object is supported. The bare-`false` case is the one
/// `Option::is_some` got wrong.
pub(super) fn one_of_supported<B>(cap: &Option<OneOf<bool, B>>) -> bool {
    match cap {
        Some(OneOf::Left(b)) => *b,
        Some(OneOf::Right(_)) => true,
        None => false,
    }
}

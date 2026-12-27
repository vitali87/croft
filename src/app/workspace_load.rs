//! Prepare an incoming workspace on a worker (#3121). The current workspace
//! remains live until all requested sections and their settings are ready.
//! A newer request or Esc forgets the reply even if the OS is still waiting
//! on a mount. No worker owns a terminal, the live tree or the folder store.

use super::*;
use crate::jobs::{Latest, Poll};
use crate::widgets::file_tree::RootListing;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub(super) enum Request {
    Root(PathBuf),
    File(PathBuf),
    Add(PathBuf),
    Codeql(crate::codeql_db::DbEntry),
    Restore(Vec<PathBuf>),
}

pub(super) type AfterLoad = Box<dyn FnOnce(&mut App) + Send>;

pub(super) struct WorkspaceLoad {
    pub(super) request: Request,
    sync_terminals: bool,
    then: Option<AfterLoad>,
}

pub(super) struct Prepared {
    primary: Option<Primary>,
    extra: Vec<RootListing>,
    snippets: crate::snippets::SnippetSet,
    watch: crate::config_sync::ConfigWatch,
    adding: bool,
}

struct Primary {
    tree: RootListing,
    settings: crate::config_layers::MergedConfig,
    ledger: crate::agent_lane::AgentLedger,
}

pub(super) struct Current {
    roots: crate::workspace::WorkspaceRoots,
    folders_path: PathBuf,
    ledger_store: Option<PathBuf>,
    exclude: crate::search::PathFilter,
    settings_chain: Vec<PathBuf>,
}

/// Repeated attempts against a stuck mount leave a bounded number of
/// blocked system calls. Only the newest answer can reach the live UI.
pub(super) type Loader = Latest<(Current, Request), Result<Prepared, String>>;

pub(super) fn loader() -> Loader {
    Latest::new(
        "workspace-load",
        |(current, request): (Current, Request), stop| current.prepare(request, stop),
    )
}

impl Current {
    fn prepare(mut self, request: Request, stop: &AtomicBool) -> Result<Prepared, String> {
        let check = || {
            if stop.load(Ordering::Relaxed) {
                Err(String::from("Workspace load cancelled"))
            } else {
                Ok(())
            }
        };
        check()?;
        let workspace_file = matches!(request, Request::File(_));
        let adding = matches!(request, Request::Add(_) | Request::Codeql(_));
        let (new_root, folders) = match request {
            Request::Root(path) => {
                let mut saved = crate::workspace::load_folders(&self.folders_path);
                let folders = saved
                    .remove(&path.display().to_string())
                    .unwrap_or_default();
                (Some(path), folders)
            }
            Request::File(path) => {
                let folders = crate::workspace::parse_workspace_file(&path)
                    .map_err(|e| format!("Workspace file: {e}"))?;
                let mut folders = folders.into_iter();
                (folders.next(), folders.collect())
            }
            Request::Add(path) => (None, vec![path]),
            Request::Codeql(db) => (None, vec![App::prepare_codeql_source(&db, &self.roots)?]),
            Request::Restore(folders) => (None, folders),
        };
        let (primary, mut watch) = if let Some(path) = new_root {
            check()?;
            if !path.is_dir() {
                if workspace_file {
                    return Err(format!("Workspace file: missing folder {}", path.display()));
                }
                return Err(format!("Not a folder: {}", path.display()));
            }
            let settings = crate::config_layers::load_merged(Some(&path));
            // Keep the stamp from the settings read. A config edit made
            // while listing a slow directory should trigger a live reload.
            let watch = crate::config_sync::ConfigWatch::new(config_watch_paths(&settings.chain));
            self.exclude = crate::search::PathFilter::excluding(&settings.prefs.files_exclude);
            check()?;
            let tree = RootListing::read(path.clone(), None, &self.exclude)
                .map_err(|err| format!("Could not open {}: {err}", path.display()))?;
            check()?;
            let ledger = App::read_agent_ledger(
                self.ledger_store.as_deref(),
                &tree.canonical.display().to_string(),
            );
            self.roots.replace_primary(path);
            (
                Some(Primary {
                    tree,
                    settings,
                    ledger,
                }),
                watch,
            )
        } else {
            (
                None,
                crate::config_sync::ConfigWatch::new(config_watch_paths(&self.settings_chain)),
            )
        };
        let mut extra = Vec::new();
        for path in folders {
            check()?;
            let listing =
                match RootListing::read(path.clone(), Some(self.roots.primary()), &self.exclude) {
                    Ok(folder) => folder,
                    // Missing saved folders are pruned, but never overwrite a
                    // stored arrangement just because a mount is inaccessible.
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        if adding {
                            return Err(format!("Not a folder: {}", path.display()));
                        }
                        continue;
                    }
                    Err(e) => return Err(format!("Could not open {}: {e}", path.display())),
                };
            if self.roots.add(listing.path.clone()) {
                extra.push(listing);
            } else if adding {
                return Err(String::from("Folder is already in the workspace"));
            }
        }
        check()?;
        for path in snippet_watch_paths(self.roots.iter()) {
            watch.watch(path);
        }
        check()?;
        let snippets = load_all_snippets(self.roots.iter());
        Ok(Prepared {
            primary,
            extra,
            snippets,
            watch,
            adding,
        })
    }
}

impl App {
    pub(super) fn load_workspace(
        &mut self,
        request: Request,
        sync_terminals: bool,
        then: Option<AfterLoad>,
    ) {
        let description = match &request {
            Request::Root(path) | Request::File(path) | Request::Add(path) => {
                path.display().to_string()
            }
            Request::Codeql(db) => format!("source of CodeQL database {}", db.name),
            Request::Restore(_) => String::from("workspace folders"),
        };
        self.workspace_load = None;
        self.close_zoxide_jump();
        let current = Current {
            roots: self.roots.clone(),
            folders_path: self.workspace_folders_path.clone(),
            ledger_store: self.agent_ledger_store.clone(),
            exclude: self.tree.exclude.clone(),
            settings_chain: self.settings_chain.clone(),
        };
        match self.workspace_loader.ask((current, request.clone())) {
            Ok(()) => {
                self.workspace_load = Some(WorkspaceLoad {
                    request,
                    sync_terminals,
                    then,
                });
                self.status = format!("Loading {description} (Esc to cancel)");
            }
            Err(e) => self.status = format!("Could not load {description}: {e}"),
        }
    }

    pub(super) fn cancel_workspace_load(&mut self) -> bool {
        let pending = self.workspace_load.take().is_some();
        self.workspace_loader.forget();
        pending
    }

    /// The old request may have captured settings or snippets before
    /// a live reload. Prepare again from the current inputs.
    pub(super) fn refresh_pending_workspace(&mut self) {
        if let Some(load) = self.workspace_load.take() {
            self.load_workspace(load.request, load.sync_terminals, load.then);
        }
    }

    pub(super) fn poll_workspace_load(&mut self) -> bool {
        let result = match self.workspace_loader.poll() {
            Poll::Pending => return false,
            Poll::Died => Err(String::from("Workspace loader stopped")),
            Poll::Done(outcome) => outcome,
        };
        self.finish_workspace_load(result)
    }

    pub(super) fn finish_workspace_load(&mut self, result: Result<Prepared, String>) -> bool {
        let Some(load) = self.workspace_load.take() else {
            return false;
        };
        match result {
            Err(error) => self.status = error,
            // A setting saved while the folder was read is newer than the
            // prepared ones. Installing those would undo it, and the watch
            // passes over croft's own saves, so nothing would correct it.
            Ok(ready) if ready.watch.outdated_beside(&self.config_watch) => {
                self.workspace_load = Some(load);
                self.refresh_pending_workspace();
            }
            Ok(ready) => {
                self.install_workspace(ready, load.sync_terminals);
                if let Some(done) = load.then {
                    done(self);
                }
            }
        }
        true
    }

    fn install_workspace(&mut self, ready: Prepared, sync_terminals: bool) {
        let mut shell_synced = true;
        let settings = ready.primary.map(|primary| {
            self.fs_watch.seed_folder(&primary.tree, true);
            shell_synced = self.apply_workspace_root(primary.tree, primary.ledger, sync_terminals);
            // The worker used this exclusion set for the first listing.
            // Applying the settings must not trigger a second, blocking read.
            self.files_exclude
                .clone_from(&primary.settings.prefs.files_exclude);
            self.tree.exclude = crate::search::PathFilter::excluding(&self.files_exclude);
            primary.settings
        });
        let count = ready.extra.len();
        for listing in ready.extra {
            self.fs_watch.seed_folder(&listing, false);
            let path = listing.path.clone();
            self.roots.add(path.clone());
            self.tree.add_root_listing(listing);
            crate::file_encoding::set_workspace_default(&path, self.files_encoding);
            self.restore_python_interpreter_for(&path);
            if !cfg!(test) {
                self.kick_python_interpreter_discovery_for(&path);
            }
            self.git_extra.push((path.clone(), GitWorker::spawn(path)));
        }
        self.snippets = ready.snippets;
        self.config_watch.install_prepared(ready.watch);
        self.rebind_workspace_watchers();
        if count > 0 {
            self.sync_workspace_fanout();
            self.refresh_workspace_title();
            self.install_file_associations(self.files_associations.clone());
        }
        if let Some(settings) = settings {
            self.install_merged_settings(settings);
            self.status = format!("Workspace root: {}", self.workspace_root().display());
            if count > 0 {
                let plural = if count == 1 { "" } else { "s" };
                self.status
                    .push_str(&format!(" (+{count} workspace folder{plural})"));
            }
            if !shell_synced {
                self.status.push_str(" (terminal busy; shell not moved)");
            }
        } else if ready.adding {
            self.status = format!(
                "Added folder: {}",
                self.roots.as_slice().last().unwrap().display()
            );
        } else {
            self.status = format!("Restored {count} workspace folder(s)");
        }
        self.save_workspace_folders();
    }
}

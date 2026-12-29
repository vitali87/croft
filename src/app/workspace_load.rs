//! Prepare an incoming workspace on a worker (#3121). The current workspace
//! remains live until all requested sections and their settings are ready.
//! A newer request or Esc forgets the reply even if the OS is still waiting
//! on a mount. No worker owns a terminal, the live tree or the folder store.

use super::*;
use crate::jobs::{Latest, Poll};
use crate::python_env::FolderPython;
use crate::widgets::file_tree::RootListing;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a database's source was found or extracted, once the worker knows.
pub(super) type SourceFolder = std::sync::Arc<std::sync::OnceLock<PathBuf>>;

#[derive(Clone)]
pub(super) enum Request {
    Root(PathBuf),
    /// A folder typed in Open Folder…, opened under its real name: its saved
    /// folders and its Open Recent entry are kept under that one (#1498).
    Folder(PathBuf),
    File(PathBuf),
    Add(PathBuf),
    Codeql(crate::codeql_db::DbEntry, SourceFolder),
    /// The folders saved for the open primary root.
    Restore(Vec<PathBuf>),
    /// The folders a launch named: exactly these, whatever is saved.
    Launch(Vec<PathBuf>),
}

pub(super) type AfterLoad = Box<dyn FnOnce(&mut App) + Send>;

pub(super) struct WorkspaceLoad {
    pub(super) request: Request,
    sync_terminals: bool,
    then: Option<AfterLoad>,
    /// The startup folders this request was made ahead of. They are asked
    /// for again once it is done, so adding a folder early loses none.
    resume: Option<Request>,
}

impl WorkspaceLoad {
    /// Whether the startup folders are still to come, or some of them.
    pub(super) fn opens_startup_folders(&self) -> bool {
        self.resume.is_some() || matches!(self.request, Request::Restore(_) | Request::Launch(_))
    }

    /// Whether `folder` may be a workspace root once this is done.
    pub(super) fn may_open(&self, folder: &Path) -> bool {
        self.resume.is_some()
            || match &self.request {
                Request::Add(path) => path == folder,
                Request::Restore(_) | Request::Launch(_) => true,
                _ => false,
            }
    }
}

/// What an installed workspace changes in the saved folder set.
enum Save {
    /// The set is the live one: a workspace file named it.
    Exact,
    /// Only these entries. Another window, or a restore still to come, may
    /// know of folders this one does not have open.
    Change {
        add: Vec<PathBuf>,
        remove: Vec<PathBuf>,
        /// The saved list `remove` was worked out from. It holds for no
        /// other list: a folder that was gone may be back and saved again.
        read: Vec<PathBuf>,
    },
}

pub(super) struct Prepared {
    primary: Option<Primary>,
    extra: Vec<(RootListing, FolderPython)>,
    /// Folders that are there but could not be read.
    unreadable: Vec<String>,
    save: Save,
    snippets: crate::snippets::SnippetSet,
    watch: crate::config_sync::ConfigWatch,
    adding: bool,
}

struct Primary {
    /// The `.code-workspace` it was opened through.
    workspace_file: Option<PathBuf>,
    tree: RootListing,
    python: FolderPython,
    settings: crate::config_layers::MergedConfig,
    ledger: crate::agent_lane::AgentLedger,
}

pub(super) struct Current {
    roots: crate::workspace::WorkspaceRoots,
    folders_path: PathBuf,
    ledger_store: Option<PathBuf>,
    exclude: crate::search::PathFilter,
    settings_chain: Vec<PathBuf>,
    python_store: Option<PathBuf>,
    python_default: Option<PathBuf>,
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
        let mut default = self.python_default.take();
        let python = |root: &Path, default: Option<&Path>| {
            FolderPython::look_up(
                root,
                self.python_store.as_deref(),
                default,
                std::env::var_os("PATH").as_deref(),
            )
        };
        let workspace_file = match &request {
            Request::File(path) => Some(path.clone()),
            _ => None,
        };
        let adding = matches!(request, Request::Add(_) | Request::Codeql(..));
        let exact = matches!(request, Request::File(_) | Request::Launch(_));
        let request = match request {
            Request::Folder(path) => Request::Root(path.canonicalize().unwrap_or(path)),
            other => other,
        };
        let (new_root, folders) = match request {
            Request::Root(path) | Request::Folder(path) => {
                let mut saved = crate::workspace::load_folders(&self.folders_path);
                let folders = saved
                    .remove(&path.display().to_string())
                    .unwrap_or_default();
                (Some(path), folders)
            }
            Request::File(path) => {
                let file = crate::workspace::read_workspace_file(&path)
                    .map_err(|e| format!("Workspace file: {e}"))?;
                let mut folders = file.folders.into_iter();
                (folders.next(), folders.collect())
            }
            Request::Add(path) => (None, vec![path]),
            Request::Codeql(db, found) => {
                let folder = App::prepare_codeql_source(&db)?;
                if self.roots.iter().any(|root| root == folder) {
                    return Err(format!(
                        "The source of CodeQL database {} is already in the workspace",
                        db.name
                    ));
                }
                let _ = found.set(folder.clone());
                (None, vec![folder])
            }
            Request::Restore(folders) | Request::Launch(folders) => (None, folders),
        };
        // Stamped before any of these files is read: a save made meanwhile
        // then shows as newer than what was read.
        let mut watch =
            crate::config_sync::ConfigWatch::new(config_watch_paths(&self.settings_chain));
        let primary = if let Some(path) = new_root {
            check()?;
            if !path.is_dir() {
                if workspace_file.is_some() {
                    return Err(format!("Workspace file: missing folder {}", path.display()));
                }
                return Err(format!("Not a folder: {}", path.display()));
            }
            // The first read says which files the settings come from. They
            // are stamped, then read for good, so that an edit made during
            // the read shows as newer here too.
            let mut settings = crate::config_layers::load_merged(Some(&path));
            for _ in 0..3 {
                let chain = std::mem::take(&mut settings.chain);
                watch.set_paths(config_watch_paths(&chain));
                settings = crate::config_layers::load_merged(Some(&path));
                if settings.chain == chain {
                    break;
                }
            }
            watch.set_paths(config_watch_paths(&settings.chain));
            self.exclude = crate::search::PathFilter::excluding(&settings.prefs.files_exclude);
            default =
                crate::python_env::user_default_of(settings.prefs.python_interpreter.as_deref());
            check()?;
            let tree = RootListing::read(path.clone(), None, &self.exclude)
                .map_err(|err| format!("Could not open {}: {err}", path.display()))?;
            check()?;
            let ledger = App::read_agent_ledger(
                self.ledger_store.as_deref(),
                &tree.canonical.display().to_string(),
            );
            let python = python(&path, default.as_deref());
            self.roots.replace_primary(path);
            Some(Primary {
                workspace_file,
                python,
                tree,
                settings,
                ledger,
            })
        } else {
            None
        };
        let read = folders.clone();
        let mut extra = Vec::new();
        let (mut add, mut remove) = (Vec::new(), Vec::new());
        let mut unreadable = Vec::new();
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
                        remove.push(path);
                        continue;
                    }
                    // The others open all the same, and it stays saved.
                    Err(e) => {
                        let why = format!("Could not open {}: {e}", path.display());
                        if adding {
                            return Err(why);
                        }
                        unreadable.push(why);
                        continue;
                    }
                };
            // Saved under the name the live root gets.
            if adding || exact || listing.path != path {
                add.push(listing.path.clone());
                remove.extend((listing.path != path).then_some(path));
            }
            if self.roots.add(listing.path.clone()) {
                let python = python(&listing.path, default.as_deref());
                extra.push((listing, python));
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
            // The live set is not the whole one while a folder is missing.
            save: if exact && unreadable.is_empty() {
                Save::Exact
            } else {
                Save::Change { add, remove, read }
            },
            unreadable,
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
        let resume = self.workspace_load.take().and_then(|old| {
            matches!(request, Request::Add(_) | Request::Codeql(..))
                .then_some(match old.request {
                    startup @ (Request::Restore(_) | Request::Launch(_)) => Some(startup),
                    _ => old.resume,
                })
                .flatten()
        });
        self.ask_for_workspace(WorkspaceLoad {
            request,
            sync_terminals,
            then,
            resume,
        });
    }

    fn ask_for_workspace(&mut self, mut load: WorkspaceLoad) {
        // An earlier attempt may still be at work on the one it was given.
        if let Request::Codeql(_, found) = &mut load.request {
            *found = SourceFolder::default();
        }
        let description = match &load.request {
            Request::Root(path)
            | Request::Folder(path)
            | Request::File(path)
            | Request::Add(path) => path.display().to_string(),
            Request::Codeql(db, _) => format!("source of CodeQL database {}", db.name),
            Request::Restore(_) | Request::Launch(_) => String::from("workspace folders"),
        };
        self.close_zoxide_jump();
        let current = Current {
            roots: self.roots.clone(),
            folders_path: self.workspace_folders_path.clone(),
            ledger_store: self.agent_ledger_store.clone(),
            exclude: self.tree.exclude.clone(),
            settings_chain: self.settings_chain.clone(),
            python_store: self
                .python_interpreters_disk_enabled()
                .then(|| self.python_interpreters_store_path()),
            python_default: crate::python_env::configured_user_default(),
        };
        match self.workspace_loader.ask((current, load.request.clone())) {
            Ok(()) => {
                self.workspace_load = Some(load);
                self.status = format!("Loading {description} (Esc to cancel)");
            }
            Err(e) => self.status = format!("Could not load {description}: {e}"),
        }
    }

    /// Cancels the request under way. Startup folders it was made ahead of
    /// are asked for again: they are not what was cancelled.
    pub(super) fn cancel_workspace_load(&mut self) -> bool {
        let pending = self.workspace_load.take();
        self.workspace_loader.forget();
        let cancelled = pending.is_some();
        self.resume_startup_folders(pending.and_then(|load| load.resume));
        cancelled
    }

    fn resume_startup_folders(&mut self, resume: Option<Request>) {
        if let Some(request) = resume
            && self.workspace_load.is_none()
        {
            self.ask_quietly(WorkspaceLoad {
                request,
                sync_terminals: true,
                then: None,
                resume: None,
            });
        }
    }

    /// The old request may have captured settings, snippets or an agent
    /// ledger before a live change. Prepare again from the current inputs.
    pub(super) fn refresh_pending_workspace(&mut self) {
        if let Some(load) = self.workspace_load.take() {
            self.ask_quietly(load);
        }
    }

    /// Ask without replacing what the status line says.
    fn ask_quietly(&mut self, load: WorkspaceLoad) {
        let status = self.status.clone();
        self.ask_for_workspace(load);
        if self.workspace_load.is_some() {
            self.status = status;
        }
    }

    pub(super) fn poll_workspace_load(&mut self) -> bool {
        let changed = self.poll_loaded_workspace();
        self.start_lane_agents();
        changed
    }

    fn poll_loaded_workspace(&mut self) -> bool {
        // Installing a workspace looks at files: not before the first frame.
        if crate::startup_gate::first_frame_pending() {
            return false;
        }
        let result = match self.workspace_loader.poll() {
            Poll::Pending => return false,
            Poll::Died => Err(String::from("Workspace loader stopped")),
            Poll::Done(outcome) => outcome,
        };
        self.finish_workspace_load(result)
    }

    pub(super) fn finish_workspace_load(&mut self, result: Result<Prepared, String>) -> bool {
        let Some(mut load) = self.workspace_load.take() else {
            return false;
        };
        let resume = load.resume.take();
        let source = match &load.request {
            Request::Codeql(_, found) => found.get().cloned(),
            _ => None,
        };
        match result {
            Err(why) => self.status = why,
            // A setting saved while the folder was read is newer than the
            // prepared ones. Installing those would undo it, and the watch
            // passes over croft's own saves, so nothing would correct it.
            Ok(ready) if ready.watch.outdated_beside(&self.config_watch) => {
                load.resume = resume;
                self.ask_quietly(load);
                return true;
            }
            Ok(ready) => {
                self.install_workspace(ready, load.sync_terminals);
                if let Some(done) = load.then {
                    done(self);
                }
            }
        }
        // Only now: a load that was cancelled or replaced changes nothing.
        if let Some(source) = source.filter(|source| self.roots.iter().any(|root| root == source)) {
            self.note_codeql_source_added(source);
        }
        // What followed may have asked for another workspace already.
        self.resume_startup_folders(resume);
        true
    }

    fn install_workspace(&mut self, ready: Prepared, sync_terminals: bool) {
        let mut shell_synced = true;
        let settings = ready.primary.map(|primary| {
            // A late startup session belongs only to the workspace being left.
            let changed_root = primary.tree.path != self.workspace_root();
            if changed_root {
                self.leave_workspace_marks();
            }
            self.saved_session = None;
            self.saved_folders = None;
            self.fs_watch.seed_folder(&primary.tree, true);
            self.workspace_file = primary.workspace_file;
            shell_synced = self.apply_workspace_root(
                primary.tree,
                primary.ledger,
                &primary.python,
                sync_terminals,
            );
            if changed_root {
                self.read_saved_session(false);
            }
            // The worker used this exclusion set for the first listing.
            // Applying the settings must not trigger a second, blocking read.
            self.files_exclude
                .clone_from(&primary.settings.prefs.files_exclude);
            self.tree.exclude = crate::search::PathFilter::excluding(&self.files_exclude);
            primary.settings
        });
        let count = ready.extra.len();
        for (listing, python) in ready.extra {
            self.fs_watch.seed_folder(&listing, false);
            let path = listing.path.clone();
            self.roots.add(path.clone());
            self.tree.add_root_listing(listing);
            crate::file_encoding::set_workspace_default(&path, self.files_encoding);
            self.install_folder_python(&python);
            if !cfg!(test) {
                self.kick_python_interpreter_discovery_for(&path);
            }
            self.git_extra.push((path.clone(), GitWorker::spawn(path)));
        }
        if settings.is_some() {
            self.forget_workspace_launches();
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
            // The worker has looked its folders' Python up with it already.
            self.adopt_python_interpreter_setting(&settings.prefs);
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
        for why in ready.unreadable {
            self.status = format!("{}; {why}", self.status);
        }
        match ready.save {
            Save::Exact => self.save_workspace_folders(),
            Save::Change { add, remove, read } => {
                self.change_saved_folders(&add, &remove, Some(&read));
            }
        }
    }
}

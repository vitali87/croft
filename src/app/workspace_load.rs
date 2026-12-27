//! Prepare an incoming workspace on a worker (#3121). The current workspace
//! remains live until all requested sections and their settings are ready.
//! A newer request or Esc forgets the reply even if the OS is still waiting
//! on a mount. No worker owns a terminal, the live tree or the folder store.

use super::*;
use crate::jobs::{Latest, Poll};
use crate::python_env::FolderPython;
use crate::widgets::file_tree::RootListing;
use codeql::SourceHold;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub(super) enum Request {
    Root(PathBuf),
    /// A folder typed in Open Folder…, opened under its real name: its saved
    /// folders and its Open Recent entry are kept under that one (#1498).
    Folder(PathBuf),
    File(PathBuf),
    Add(PathBuf),
    Codeql(crate::codeql_db::DbEntry),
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

/// Older extractions of a CodeQL database's source, and the open roots that
/// are real folders by the very path they were opened by.
#[derive(Default)]
pub(super) struct OutdatedSources {
    pub(super) folders: Vec<PathBuf>,
    pub(super) real_roots: Vec<PathBuf>,
}

pub(super) struct Prepared {
    primary: Option<Primary>,
    extra: Vec<(RootListing, FolderPython)>,
    source_holds: Vec<(PathBuf, SourceHold)>,
    /// Folders that are there but could not be read.
    unreadable: Vec<String>,
    save: Save,
    outdated_sources: OutdatedSources,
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

/// Why no workspace was prepared, and what it leaves to clean up.
#[derive(Default)]
pub(super) struct Refused {
    why: String,
    outdated_sources: OutdatedSources,
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self {
            why,
            ..Self::default()
        }
    }
}

/// Repeated attempts against a stuck mount leave a bounded number of
/// blocked system calls. Only the newest answer can reach the live UI.
pub(super) type Loader = Latest<(Current, Request), Result<Prepared, Refused>>;

pub(super) fn loader() -> Loader {
    Latest::new(
        "workspace-load",
        |(current, request): (Current, Request), stop| current.prepare(request, stop),
    )
}

impl Current {
    fn prepare(mut self, request: Request, stop: &AtomicBool) -> Result<Prepared, Refused> {
        let check = || {
            if stop.load(Ordering::Relaxed) {
                Err(String::from("Workspace load cancelled"))
            } else {
                Ok(())
            }
        };
        check()?;
        let python = |root: &Path| {
            FolderPython::look_up(
                root,
                self.python_store.as_deref(),
                self.python_default.as_deref(),
                std::env::var_os("PATH").as_deref(),
            )
        };
        let workspace_file = match &request {
            Request::File(path) => Some(path.clone()),
            _ => None,
        };
        let adding = matches!(request, Request::Add(_) | Request::Codeql(_));
        let exact = matches!(request, Request::File(_) | Request::Launch(_));
        let mut outdated_sources = OutdatedSources::default();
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
            Request::Codeql(db) => {
                let (folder, outdated) = App::prepare_codeql_source(&db)?;
                // Asked of the file system here, off the UI thread.
                outdated_sources = OutdatedSources {
                    folders: outdated,
                    real_roots: self
                        .roots
                        .iter()
                        .chain([folder.as_path()])
                        .filter(|root| root.canonicalize().is_ok_and(|real| real == *root))
                        .map(Path::to_path_buf)
                        .collect(),
                };
                if self.roots.iter().any(|root| root == folder) {
                    return Err(Refused {
                        why: format!(
                            "The source of CodeQL database {} is already in the workspace",
                            db.name
                        ),
                        outdated_sources,
                    });
                }
                (None, vec![folder])
            }
            Request::Restore(folders) | Request::Launch(folders) => (None, folders),
        };
        // Stamped before any of these files is read: a save made meanwhile
        // then shows as newer than what was read.
        let mut watch =
            crate::config_sync::ConfigWatch::new(config_watch_paths(&self.settings_chain));
        let mut source_holds = Vec::new();
        let primary = if let Some(path) = new_root {
            check()?;
            if let Some(hold) = SourceHold::keep(&path)? {
                source_holds.push((path.clone(), hold));
            }
            if !path.is_dir() {
                if workspace_file.is_some() {
                    return Err(format!("Workspace file: missing folder {}", path.display()).into());
                }
                return Err(format!("Not a folder: {}", path.display()).into());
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
            check()?;
            let tree = RootListing::read(path.clone(), None, &self.exclude)
                .map_err(|err| format!("Could not open {}: {err}", path.display()))?;
            check()?;
            let ledger = App::read_agent_ledger(
                self.ledger_store.as_deref(),
                &tree.canonical.display().to_string(),
            );
            let python = python(&path);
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
            let hold = match SourceHold::keep(&path) {
                Ok(hold) => hold,
                Err(why) if adding => return Err(why.into()),
                Err(why) => {
                    unreadable.push(why);
                    continue;
                }
            };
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
                            return Err(format!("Not a folder: {}", path.display()).into());
                        }
                        remove.push(path);
                        continue;
                    }
                    // The others open all the same, and it stays saved.
                    Err(e) => {
                        let why = format!("Could not open {}: {e}", path.display());
                        if adding {
                            return Err(why.into());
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
                let python = python(&listing.path);
                source_holds.extend(hold.map(|hold| (listing.path.clone(), hold)));
                extra.push((listing, python));
            } else if adding {
                return Err(String::from("Folder is already in the workspace").into());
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
            source_holds,
            // The live set is not the whole one while a folder is missing.
            save: if exact && unreadable.is_empty() {
                Save::Exact
            } else {
                Save::Change { add, remove, read }
            },
            unreadable,
            outdated_sources,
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
            matches!(request, Request::Add(_) | Request::Codeql(_))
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

    fn ask_for_workspace(&mut self, load: WorkspaceLoad) {
        let description = match &load.request {
            Request::Root(path)
            | Request::Folder(path)
            | Request::File(path)
            | Request::Add(path) => path.display().to_string(),
            Request::Codeql(db) => format!("source of CodeQL database {}", db.name),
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

    pub(super) fn cancel_workspace_load(&mut self) -> bool {
        let pending = self.workspace_load.take().is_some();
        self.workspace_loader.forget();
        pending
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
        let held = self.poll_launch_hold();
        let result = match self.workspace_loader.poll() {
            Poll::Pending => return held,
            Poll::Died => Err(String::from("Workspace loader stopped").into()),
            Poll::Done(outcome) => outcome,
        };
        self.finish_workspace_load(result)
    }

    /// Take the hold on the root croft was launched in, if it is an extracted
    /// source and still the root.
    fn poll_launch_hold(&mut self) -> bool {
        let Some(job) = self.launch_hold.take() else {
            return false;
        };
        let (root, hold) = match job.poll() {
            Poll::Pending => {
                self.launch_hold = Some(job);
                return false;
            }
            Poll::Died => return false,
            Poll::Done(done) => done,
        };
        if self.workspace_root() != root {
            return false;
        }
        match hold {
            Ok(hold) => {
                self.source_holds.extend(hold.map(|hold| (root, hold)));
                false
            }
            Err(why) => {
                self.status = format!("{why}: open another folder");
                true
            }
        }
    }

    pub(super) fn finish_workspace_load(&mut self, result: Result<Prepared, Refused>) -> bool {
        let Some(mut load) = self.workspace_load.take() else {
            return false;
        };
        let resume = load.resume.take();
        match result {
            Err(refused) => {
                self.status = refused.why;
                self.drop_outdated_sources(refused.outdated_sources);
            }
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
        // What followed may have asked for another workspace already.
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
            self.source_holds.clear();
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
        self.source_holds.extend(ready.source_holds);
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
        self.drop_outdated_sources(ready.outdated_sources);
    }

    /// Drop older extractions of a CodeQL database's source, unless a root is
    /// one of them or lies within one. All of them stay while a root is open
    /// that is not known to be a real folder: a link can be pointed at an
    /// extraction at any time. One that another croft has open stays too
    /// ([`SourceHold`]). Each moves away first, here where roots are
    /// opened and closed, so no workspace can open one that is being deleted.
    /// [`delete_moved`] then looks at the roots again.
    pub(super) fn drop_outdated_sources(&mut self, outdated: OutdatedSources) {
        let open = self.roots.as_slice();
        if !open.iter().all(|root| outdated.real_roots.contains(root)) {
            return;
        }
        let moved: Vec<Moved> = outdated
            .folders
            .into_iter()
            .filter(|path| !open.iter().any(|root| root.starts_with(path)))
            .filter_map(|path| {
                let hold = SourceHold::take(&path)?;
                // Moved already by a croft that ended before it was deleted.
                if path.extension().is_some_and(|ext| ext == "outdated") {
                    return Some(Moved {
                        away: path,
                        from: None,
                        _hold: hold,
                    });
                }
                // Its own name each time: one moved before may still be there.
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let mut name = path.file_name()?.to_os_string();
                name.push(format!(".{}-{id}.outdated", std::process::id()));
                let away = path.with_file_name(name);
                std::fs::rename(&path, &away).ok()?;
                Some(Moved {
                    away,
                    from: Some(path),
                    _hold: hold,
                })
            })
            .collect();
        if moved.is_empty() {
            return;
        }
        // What croft's exit cuts short is swept the next time.
        let open = open.to_vec();
        let _ = std::thread::Builder::new()
            .name(String::from("remove-folders"))
            .spawn(move || delete_moved(moved, &open));
    }
}

/// An outdated extraction under the name it waits for its deletion with.
struct Moved {
    away: PathBuf,
    /// The name it had, unless an earlier run moved it.
    from: Option<PathBuf>,
    /// No croft can open it meanwhile, by this name or the old one.
    _hold: SourceHold,
}

/// Delete extractions that were moved away, unless one of the `open` roots,
/// all real folders when they were opened, no longer is one. Another program
/// may have put a link into an extraction in its place. That link leads
/// nowhere since the move, and none made later can lead there, so this look
/// cannot come too early: everything moves back and stays.
fn delete_moved(moved: Vec<Moved>, open: &[PathBuf]) {
    let real = |root: &PathBuf| root.canonicalize().is_ok_and(|path| path == *root);
    let unchanged = open.iter().all(real);
    for Moved { away, from, _hold } in moved {
        if unchanged {
            let _ = std::fs::remove_dir_all(away);
        } else if let Some(from) = from {
            let _ = std::fs::rename(away, from);
        }
    }
}

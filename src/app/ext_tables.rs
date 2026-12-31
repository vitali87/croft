//! Files an extension's program shows as tables, documents or trees, or checks
//! for problems (#3095): asking it off the main loop, and putting its answers in
//! the grid, the document view, the tree view or PROBLEMS.
//!
//! Each tab has at most one question out. Asking another lets the earlier one
//! go, which stops the program if it was busy with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::app::App;
use crate::app::viewers::{sheet_follow_cursor, sheet_visible_rows};
use crate::build_matchers::{BuildDiag, ColumnUnit, DEFAULT_TABSTOP};
use crate::ext_host::Program;
use crate::ext_proto::{
    EditedCell, Problem, Progress, SaveCells, Severity, TablePage, Tables, Tree,
};
use crate::ext_tree::{TreeView, file_name};
use crate::highlight::CodeReader;
use crate::jobs::{Job, Poll, Start};
use crate::lsp::manager::DiagnosticSeverity;
use crate::markdown::{PictureFolder, ViewProgram};
use crate::mcp::registry::{CHECKER, COLORER, ContributedViewer, DOCUMENT_VIEWER, TREE_VIEWER};
use crate::session_state::OpenTabState;
use crate::sheet::{ConfirmSave, SheetKind, SheetView, StagedFile, TableProgram};
use crate::widgets::editor::{
    Editor, EditorTabs, SaveOutcome, WORKBOOKS, WriteProtection, write_protection,
};

/// The most problems of one file that croft lists.
const MAX_PROBLEMS: usize = 10_000;

/// One question a program is answering.
pub(super) struct TableAsk {
    /// What the tab that asked knows it by; opening a file has no tab yet.
    id: u64,
    path: PathBuf,
    /// The viewer asked, `<extension id>/<viewer id>`.
    key: String,
    want: Want,
    /// What was allowed to answer it.
    approval: String,
    /// Whether the answer goes in the tabs that wait for it with the file's bytes
    /// ([`App::wait_in_tab`]), and nowhere once those are gone.
    in_tab: bool,
    /// The file as it was when this was asked.
    pub(super) stamp: Option<(SystemTime, u64)>,
    pub(super) job: Job<Result<Got, String>>,
    /// What the program says about how far it is, until it is shown.
    progress: Arc<Mutex<Option<Progress>>>,
}

#[derive(Clone, PartialEq, Eq)]
enum Want {
    /// Show the file's tables, in a tab of its own.
    Open,
    /// Show the file as a document: in a tab of its own, or `again` in the one
    /// that shows it, because the file changed.
    Document { again: bool },
    /// The same as a tree.
    Tree { again: bool },
    /// Look for problems in the file, `by_hand` if the reader asked for it.
    Check { by_hand: bool },
    /// Write out the file that `node` of the tree holds, to open it.
    Node {
        node: String,
        name: String,
        to: NodeTo,
    },
    /// The file changed: read it again, `table` at `page` too. The cursor stays
    /// unless the reader asked to `land` elsewhere.
    Again {
        table: String,
        page: Target,
        land: Option<Land>,
    },
    Page {
        table: String,
        page: Target,
        land: Land,
    },
    /// Write the file with these cells changed, to put in its place.
    Save {
        cells: Vec<EditedCell>,
        /// The user has seen what the program said about it.
        confirmed: bool,
        /// Whether it was this file's own save, which can be repeated to confirm.
        direct: bool,
    },
}

/// The cells of a program's table that were unsaved when croft last ended, until
/// that program shows the table again.
pub(super) struct UnopenedTables {
    path: PathBuf,
    /// The viewer to show them in, `<extension id>/<viewer id>`.
    key: String,
    /// The tab as it was kept.
    tab: OpenTabState,
    /// The file as it was then.
    stamp: Option<(SystemTime, u64)>,
    /// Where they are kept meanwhile.
    backup: PathBuf,
    asked: bool,
}

/// Where the file of a tree's node goes.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum NodeTo {
    /// A tab, from this folder of croft's own.
    Tab(PathBuf),
    /// The folder the reader named.
    Folder(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    At(usize),
    Last,
}

/// Where the cell cursor goes on a page that arrives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Land {
    Top,
    Bottom,
    /// The last row's last cell.
    End,
}

pub(super) enum Got {
    /// The file, and the page a reload asked for beside it.
    Tables(Tables, Option<(usize, TablePage)>),
    Page(usize, TablePage),
    /// Its Markdown, and the folder with its pictures if it has any.
    Document(String, Option<Arc<PictureFolder>>),
    Tree(Tree),
    Problems(Vec<Problem>),
    /// A node's file, written here.
    File(PathBuf),
    /// The file with its cells changed, beside the one it replaces.
    Saved(StagedFile),
    /// What the user should know before the cells are saved.
    Confirm(String),
}

impl Want {
    /// The file's stamp, as a tab that shows it this way takes it.
    fn stamp(&self, path: &Path) -> Option<(SystemTime, u64)> {
        let database = matches!(
            self,
            Want::Open | Want::Again { .. } | Want::Page { .. } | Want::Save { .. }
        );
        Editor::disk_stamp_with_wal(path, database)
    }

    /// Whether the status bar tells how this ends. What is said there about how
    /// far a program is would stay after any other.
    fn says_how_it_ends(&self) -> bool {
        matches!(
            self,
            Want::Open
                | Want::Document { again: false }
                | Want::Tree { again: false }
                | Want::Check { by_hand: true }
                | Want::Node { .. }
                | Want::Save { .. }
        )
    }

    /// Ask `program`, on a job's thread.
    fn ask(&self, program: &Program, path: &Path, unwanted: &AtomicBool) -> Result<Got, String> {
        let last = |table: &str| {
            let at = program.last_page(path, table, unwanted)?;
            Ok::<_, String>((at, program.table_page(path, table, at, unwanted)?))
        };
        match self {
            Want::Open => program
                .open_tables(path, unwanted)
                .map(|tables| Got::Tables(tables, None)),
            Want::Document { .. } => {
                // Without a folder there are no pictures, and the text still is.
                let pictures = crate::paths::doc_images_scratch_dir().ok().and_then(|of| {
                    let folder = of.join(crate::paths::random_hex_nonce());
                    std::fs::create_dir(&folder).ok()?;
                    Some(PictureFolder::new(folder))
                });
                let to = pictures.as_ref().map(PictureFolder::path);
                let markdown = program.open_document(path, to, unwanted)?;
                // This only removes an empty one.
                let used = |folder: &PictureFolder| std::fs::remove_dir(folder.path()).is_err();
                Ok(Got::Document(markdown, pictures.filter(used).map(Arc::new)))
            }
            Want::Check { .. } => {
                let found = program.check(path, unwanted)?;
                Ok(Got::Problems(found.problems))
            }
            Want::Tree { .. } => program.open_tree(path, unwanted).map(Got::Tree),
            Want::Node { node, name, to } => {
                // The program only ever writes in croft's own folder.
                let scratch = match to {
                    NodeTo::Tab(folder) => folder.clone(),
                    NodeTo::Folder(_) => {
                        crate::paths::archive_scratch_dir().map_err(|e| e.to_string())?
                    }
                };
                std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
                let part = scratch.join(format!(".part-{}", crate::paths::random_hex_nonce()));
                let put = program
                    .save_node(path, node, &part, unwanted)
                    .and_then(|()| to.put(&part, name));
                let _ = std::fs::remove_file(&part);
                put.map(Got::File)
            }
            Want::Save {
                cells, confirmed, ..
            } => {
                let said = |e: std::io::Error| e.to_string();
                let scratch = crate::paths::archive_scratch_dir().map_err(said)?;
                std::fs::create_dir_all(&scratch).map_err(said)?;
                let ask = SaveCells {
                    path: path.to_path_buf(),
                    cells: cells.clone(),
                    to: scratch.join(format!(".part-{}", crate::paths::random_hex_nonce())),
                    confirmed: *confirmed,
                };
                let saved = program.save_cells(&ask, unwanted).and_then(|saved| {
                    if let Some(why) = saved.confirm {
                        return Ok(Got::Confirm(why));
                    }
                    let mut written = std::fs::File::open(&ask.to).map_err(said)?;
                    // A link stays one: what it names is what is replaced.
                    let path = std::fs::canonicalize(path).map_err(said)?;
                    StagedFile::new(&path, &mut written).map(Got::Saved)
                });
                let _ = std::fs::remove_file(&ask.to);
                saved
            }
            Want::Again { table, page, .. } => {
                let tables = program.open_tables(path, unwanted)?;
                let listed = tables.tables.iter().find(|t| t.name == *table);
                if listed.is_none_or(|t| *page == Target::At(0) && !t.first.unread()) {
                    return Ok(Got::Tables(tables, None));
                }
                let mut got = match page {
                    Target::At(at) => (*at, program.table_page(path, table, *at, unwanted)?),
                    Target::Last => last(table)?,
                };
                if got.1.rows.is_empty() {
                    // The table shrank short of it.
                    got = last(table)?;
                }
                Ok(Got::Tables(tables, Some(got)))
            }
            Want::Page { table, page, .. } => {
                let (at, got) = match page {
                    Target::At(at) => (*at, program.table_page(path, table, *at, unwanted)?),
                    Target::Last => last(table)?,
                };
                Ok(Got::Page(at, got))
            }
        }
    }
}

impl NodeTo {
    /// Give the file the program wrote at `part` its place and its `name`.
    fn put(&self, part: &Path, name: &str) -> Result<PathBuf, String> {
        match self {
            NodeTo::Tab(folder) => {
                let to = folder.join(name);
                // A copy, so an edit of it would be lost: read-only, and no
                // other user's to read.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let own = std::fs::Permissions::from_mode(0o400);
                    std::fs::set_permissions(part, own).map_err(|e| e.to_string())?;
                }
                std::fs::rename(part, &to).map_err(|e| e.to_string())?;
                Ok(to)
            }
            NodeTo::Folder(folder) => {
                let to = folder.join(name);
                let failed = |e: std::io::Error| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => {
                        format!("{} is there already", to.display())
                    }
                    _ => format!("{}: {e}", to.display()),
                };
                std::fs::create_dir_all(folder).map_err(failed)?;
                let mut from = std::fs::File::open(part).map_err(failed)?;
                let mut new = std::fs::File::create_new(&to).map_err(failed)?;
                if let Err(e) = std::io::copy(&mut from, &mut new) {
                    let _ = std::fs::remove_file(&to);
                    return Err(failed(e));
                }
                Ok(to)
            }
        }
    }
}

/// What saving the cells of a tab comes to.
pub(super) enum CellSave {
    Refused(anyhow::Result<SaveOutcome>),
    /// This question is out for it already.
    Saving(u64),
    /// To be asked with [`App::ask_to_save`]; the tab waits for the answer.
    Ask(Box<CellSaveAsk>),
}

pub(super) struct CellSaveAsk {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    key: String,
    approval: String,
    want: Want,
    /// The question the tab waited for until now.
    before: Option<u64>,
}

/// Prepare saving the unsaved cells of `tab`, which a program shows, `asks` being
/// the questions that are out.
pub(super) fn cells_to_save(
    asks: &[TableAsk],
    tab: &mut Editor,
    force: bool,
    direct: bool,
) -> CellSave {
    let refuse = |why: &str| CellSave::Refused(Err(anyhow::anyhow!("{why}")));
    let Some(path) = tab.path.clone() else {
        return refuse("no file to save to");
    };
    let changed = tab.disk_changed_externally();
    let stamp = Editor::disk_stamp_with_wal(&path, true);
    let protection = write_protection(&path);
    let overwrite = direct && tab.overwrite_protected_armed;
    let Some(view) = tab.sheet.as_mut() else {
        return refuse("not a table");
    };
    let cells = view.table_edits();
    let Some(program) = view.program.as_mut() else {
        return refuse("no program shows it");
    };
    let saving = |a: &&TableAsk| Some(a.id) == program.waiting;
    if let Some(ask) = asks.iter().find(saving)
        && matches!(ask.want, Want::Save { .. })
    {
        return CellSave::Saving(ask.id);
    }
    if (changed || program.behind || program.stale) && !force {
        tab.disk_conflict = true;
        return CellSave::Refused(Ok(SaveOutcome::DiskConflict));
    }
    match protection {
        Some(WriteProtection::Owned) if !overwrite => {
            return CellSave::Refused(Ok(SaveOutcome::WriteProtected));
        }
        Some(WriteProtection::NotOwned) => return refuse("it is another user's to write"),
        _ => {}
    }
    let confirm = ConfirmSave { cells, stamp };
    let confirmed = direct && program.confirm.as_ref() == Some(&confirm);
    let id = next_id();
    CellSave::Ask(Box::new(CellSaveAsk {
        id,
        path,
        key: program.key.clone(),
        approval: program.approval.clone(),
        want: Want::Save {
            cells: confirm.cells,
            confirmed,
            direct,
        },
        before: program.waiting.replace(id),
    }))
}

/// Whether `table` of `view` has the cell at `row` and `column`, as far as its
/// program says how large it is.
fn holds_cell(view: &SheetView, table: &str, row: usize, column: usize) -> bool {
    let Some(at) = (view.table_pages.iter()).position(|(name, _)| name == table) else {
        return false;
    };
    let size = (view.program.as_ref()).and_then(|p| *p.sizes.get(at)?);
    size.is_none_or(|(rows, columns)| row < rows && column < columns)
}

/// Where `table` of `view` starts in the file; `None` for one that is not there,
/// or whose program does not say, as that of the spreadsheets extension before
/// 0.2.0 does not.
fn start_of(view: &SheetView, table: &str) -> Option<(usize, usize)> {
    let at = (view.table_pages.iter()).position(|(name, _)| name == table)?;
    view.program.as_ref()?.starts.get(at).copied().flatten()
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl App {
    /// Open `path` with the program `viewer` stands for.
    pub(super) fn open_with_program(&mut self, viewer: &ContributedViewer, path: &Path) {
        if viewer.id == COLORER {
            self.color_with_program(viewer, path);
            return;
        }
        if self.has_unsaved_tab(path) {
            self.status = format!("{}: save {} first", viewer.label, self.status_path(path));
            return;
        }
        if viewer.id == CHECKER {
            self.status = format!("{}: {}\u{2026}", viewer.label, self.status_path(path));
            self.check_with_program(viewer, path, true);
            return;
        }
        let key = viewer.key();
        let want = match viewer.id.as_str() {
            DOCUMENT_VIEWER => Want::Document { again: false },
            TREE_VIEWER => Want::Tree { again: false },
            _ => Want::Open,
        };
        let opens = |w: &Want| {
            let again = matches!(
                w,
                Want::Document { again: true } | Want::Tree { again: true }
            );
            !again && matches!(w, Want::Open | Want::Document { .. } | Want::Tree { .. })
        };
        let is_open = |a: &TableAsk| opens(&a.want) && a.path == path;
        // The same choice made again while it is being answered.
        let asked = (self.table_asks.iter()).position(|a| is_open(a) && a.key == key);
        if let Some(at) = asked {
            let id = self.table_asks[at].id;
            // Asked for elsewhere, it opens there.
            self.table_asks[at].in_tab &= self.wait_in_tab(path, id);
            return;
        }
        self.table_asks.retain(|a| !is_open(a));
        self.status = format!(
            "{}: reading {}\u{2026}",
            viewer.label,
            self.status_path(path)
        );
        let id = next_id();
        self.ask_program(viewer, path, want, id, None);
        // Cells that wait for these tables need a tab in any case.
        let has_cells = self.unopened_tables.iter().any(|t| t.path == path);
        if !has_cells
            && let Some(at) = self.table_asks.iter().position(|a| a.id == id)
            && matches!(self.table_asks[at].want, Want::Open | Want::Document { .. })
        {
            self.table_asks[at].in_tab = self.wait_in_tab(path, id);
        }
    }

    /// Check `path`, which was just saved, with every program that checks such
    /// files and that the user has allowed. None is asked about here: a save is
    /// no moment for a question.
    pub(super) fn check_with_allowed_programs(&mut self, path: &Path) {
        let checkers = crate::mcp::registry::checkers_for_path_in_dir(
            &self.config_dir,
            &self.disabled_extensions,
            path,
        );
        for checker in checkers {
            let approval = self.approval(&checker.ext_id, &checker.manifest_sha256);
            if self.has_program_consent(&checker.ext_id, &approval) {
                self.check_with_program(&checker, path, false);
            }
        }
    }

    fn check_with_program(&mut self, checker: &ContributedViewer, path: &Path, by_hand: bool) {
        let key = checker.key();
        // An answer about the file as it was is of no use now.
        self.table_asks
            .retain(|a| !(matches!(a.want, Want::Check { .. }) && a.key == key && a.path == path));
        self.ask_program(checker, path, Want::Check { by_hand }, next_id(), None);
    }

    /// Color the code of `path`, and of every other file in the languages
    /// `colorer` stands for, with its program from here on.
    fn color_with_program(&mut self, colorer: &ContributedViewer, path: &Path) {
        // One that crashed or hung starts afresh.
        self.stop_program(&colorer.ext_id);
        if self.editor.path.as_deref() != Some(path)
            && let Err(e) = self.open_at(path, 0, 0)
        {
            self.status = format!("{}: {e}", self.status_path(path));
            return;
        }
        let kinds: Vec<String> = (colorer.extensions.iter())
            .map(|e| format!(".{e}"))
            .collect();
        self.status = format!("{}: on for {} files", colorer.label, kinds.join(", "));
    }

    /// Hand the editors the programs that may color code now: those of the
    /// enabled extensions whose user allowed them. Nothing starts here, only
    /// once such a file is shown.
    pub(super) fn sync_coloring_programs(&mut self) {
        self.coloring_due = crate::startup_gate::first_frame_pending();
        if self.coloring_due {
            return;
        }
        let mut programs = std::collections::HashMap::new();
        for (language, of) in crate::highlight::languages_of_programs() {
            let (manifest, sha256) = &*of;
            let approval = self.approval(&manifest.id, sha256);
            // The grammars still have those of an extension just turned off.
            if !self.disabled_extensions.contains(&manifest.id)
                && self.has_program_consent(&manifest.id, &approval)
            {
                let program = self.ext_programs.of(manifest, sha256, approval);
                let program: Arc<dyn CodeReader> = Arc::new(program.for_code());
                programs.insert(language, program);
            }
        }
        let changed = crate::highlight::color_with_programs(programs);
        if changed.is_empty() {
            return;
        }
        self.forget_outline();
        for tab in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|group| group.editors.iter_mut())
        {
            if let Some(crate::highlight::LangKind::Custom(id)) = tab.language()
                && changed.contains(&id)
            {
                tab.restart_highlighting();
            }
        }
    }

    /// Let go of the checks still running: PROBLEMS is about another workspace
    /// now.
    pub(super) fn forget_checks(&mut self) {
        self.table_asks
            .retain(|a| !matches!(a.want, Want::Check { .. }));
    }

    fn has_unsaved_tab(&self, path: &Path) -> bool {
        self.editor_layout
            .all_groups(&self.editor)
            .any(|g| g.has_unsaved_tab(path))
    }

    /// Let the program of the extension `id` go, and what it was asked.
    pub(super) fn stop_program(&mut self, id: &str) {
        self.table_asks
            .retain(|a| a.key.split_once('/').is_none_or(|(of, _)| of != id));
        self.stop_extension_webviews(id);
        self.ext_programs.stop(id);
        self.drop_found_by(id);
        self.sync_coloring_programs();
        self.show_extension_states();
    }

    /// Turn the active tab's table to page `page`.
    pub(super) fn ask_table_page(&mut self, page: usize, land: Land) {
        self.ask_page(Target::At(page), land);
    }

    /// Ask for the table in front when its program has left it for later. A
    /// request the tab waits for comes first.
    fn read_table_in_front(&mut self) {
        let Some(view) = self.editor.sheet.as_mut() else {
            return;
        };
        let at = view.current_sheet;
        let Some(program) = view.program.as_mut() else {
            return;
        };
        if (self.table_asks.iter()).any(|a| Some(a.id) == program.waiting) {
            return;
        }
        if (program.unread.get_mut(at)).is_some_and(std::mem::take) {
            self.ask_table_page(0, Land::Top);
        }
    }

    /// Turn the active tab's table to its last page.
    pub(super) fn ask_last_table_page(&mut self) {
        self.ask_page(Target::Last, Land::End);
    }

    fn ask_page(&mut self, page: Target, land: Land) {
        let unsaved = has_unsaved_cells(&self.editor);
        let (Some(path), Some(view)) = (self.editor.path.clone(), self.editor.sheet.as_mut())
        else {
            return;
        };
        let (Some(program), Some((table, _))) = (
            view.program.as_mut(),
            view.table_pages.get(view.current_sheet),
        ) else {
            return;
        };
        let table = table.clone();
        let waiting = program.waiting;
        let saving = |a: &TableAsk| Some(a.id) == waiting && matches!(a.want, Want::Save { .. });
        if self.table_asks.iter().any(saving) {
            self.status = String::from("Still saving; turn the page when it is done");
            return;
        }
        program.behind |= std::mem::take(&mut program.stale);
        // The unsaved cells are of the file as it was.
        if program.behind && unsaved {
            self.status = String::from("It changed on disk: save or revert your edits first");
            return;
        }
        // A page of the file as it is now would not match the tables read from
        // it before, so they are read again too.
        let want = if program.behind {
            let land = Some(land);
            Want::Again { table, page, land }
        } else {
            Want::Page { table, page, land }
        };
        // The same key pressed again while it is being answered.
        if (self.table_asks.iter()).any(|a| Some(a.id) == program.waiting && a.want == want) {
            return;
        }
        let id = next_id();
        let before = program.waiting.replace(id);
        let (key, approval) = (program.key.clone(), program.approval.clone());
        self.table_asks.retain(|a| Some(a.id) != before);
        self.ask_viewer(&key, &path, want, id, &approval);
    }

    /// Have the program behind the active tab write its unsaved cells. `None`
    /// means it is at it: the answer lands in the tab like any other.
    pub(super) fn save_table_cells(
        &mut self,
        force: bool,
        direct: bool,
    ) -> Option<anyhow::Result<SaveOutcome>> {
        let path = self.editor.path.clone()?;
        match cells_to_save(&self.table_asks, &mut self.editor, force, direct) {
            CellSave::Refused(why) => return Some(why),
            CellSave::Saving(_) => {
                self.status = format!("{}: still saving", self.status_path(&path));
            }
            CellSave::Ask(ask) => {
                self.status = format!("Saving {}\u{2026}", self.status_path(&path));
                self.ask_to_save(*ask);
            }
        }
        None
    }

    /// Ask the program for a save that [`cells_to_save`] prepared. False when it
    /// was not asked; the status says why.
    pub(super) fn ask_to_save(&mut self, ask: CellSaveAsk) -> bool {
        self.table_asks.retain(|a| Some(a.id) != ask.before);
        self.ask_viewer(&ask.key, &ask.path, ask.want, ask.id, &ask.approval);
        self.is_asked(ask.id)
    }

    /// Whether the program still has to answer question `id`.
    pub(super) fn is_asked(&self, id: u64) -> bool {
        self.table_asks.iter().any(|a| a.id == id)
    }

    /// Put the file with the cells that `ask` was to save in its place.
    fn land_saved_cells(
        &mut self,
        ask: &TableAsk,
        cells: &[EditedCell],
        file: StagedFile,
    ) -> Result<(), String> {
        let path = ask.path.as_path();
        let Some(tab) = self.tab_waiting_for(ask.id) else {
            return Ok(());
        };
        if Editor::disk_stamp_with_wal(path, true) != ask.stamp {
            tab.disk_conflict = true;
            return Err(String::from("it changed on disk meanwhile; save again"));
        }
        file.put()?;
        tab.set_disk_stamp(Editor::disk_stamp_with_wal(path, true));
        tab.disk_conflict = false;
        tab.overwrite_protected_armed = false;
        let Some(view) = tab.sheet.as_mut() else {
            return Ok(());
        };
        view.note_saved_cells(cells);
        let unsaved = view.dirty;
        // What it computes from them may have changed, and how it shows them.
        let place = view.table_pages.get(view.current_sheet).cloned();
        let id = next_id();
        if let Some(program) = &mut view.program {
            program.waiting = Some(id);
        }
        tab.set_dirty(unsaved);
        let (seats, described) = (tab.provenance_to_record(), tab.bytes_for_disk());
        self.after_write_of(path, seats, described);
        let plural = if cells.len() == 1 { "" } else { "s" };
        let name = self.status_path(path);
        self.status = format!("Saved {name} ({} cell{plural})", cells.len());
        if let Some((table, page)) = place {
            let page = Target::At(page);
            let land = None;
            let want = Want::Again { table, page, land };
            self.ask_viewer(&ask.key, path, want, id, &ask.approval);
        }
        Ok(())
    }

    /// Keep the cells of `tab`, unsaved in a program's table when croft last
    /// ended, until that program shows it again, which it is asked to as soon as
    /// there is a frame on screen. False when `tab` has none, or there is nowhere
    /// to keep them.
    pub(super) fn wait_for_tables(
        &mut self,
        tab: &OpenTabState,
        stamp: Option<(SystemTime, u64)>,
    ) -> bool {
        let of_workbook = tab.dirty
            && !tab.sheet_cells.is_empty()
            && tab.workbook_coordinates
            && tab.sheet_formulas.is_empty();
        let key = match &tab.table_viewer {
            Some(key) => key.clone(),
            // From a croft that read workbooks itself.
            None if of_workbook => String::from(WORKBOOKS),
            None => return false,
        };
        let Some(path) = &tab.path else {
            return false;
        };
        let Some(backup) = self.hold_unrestored(vec![(tab.clone(), stamp)]) else {
            return false;
        };
        self.unopened_tables.push(UnopenedTables {
            path: path.clone(),
            key,
            tab: tab.clone(),
            stamp,
            backup,
            asked: false,
        });
        true
    }

    /// Ask for the tables that have unsaved cells waiting for them.
    fn open_waiting_tables(&mut self) {
        if (self.unopened_tables.iter()).all(|t| t.asked) || self.coloring_due {
            return;
        }
        let waiting: Vec<_> = (self.unopened_tables.iter_mut())
            .filter(|t| !t.asked)
            .map(|t| {
                t.asked = true;
                (t.path.clone(), t.key.clone())
            })
            .collect();
        for (path, key) in waiting {
            let viewer = crate::mcp::registry::viewer_by_id_in_dir(
                &self.config_dir,
                &self.disabled_extensions,
                &key,
            );
            match viewer {
                Some(viewer) => self.open_with_program(&viewer, &path),
                None => {
                    // Its tab offers the extension, if that is on offer.
                    let _ = self.editor.open_pinned(&path);
                    let name = self.status_path(&path);
                    self.status = format!("{name} has unsaved cells that need {key} to show them");
                }
            }
        }
    }

    /// Put the unsaved cells that waited for the table `ask` opened in it.
    fn restore_waiting_cells(&mut self, ask: &TableAsk) {
        let is_it = |t: &UnopenedTables| t.path == ask.path && t.key == ask.key;
        let Some(at) = self.unopened_tables.iter().position(is_it) else {
            return;
        };
        let Some(view) = self.editor.sheet.as_mut() else {
            return;
        };
        let waited = self.unopened_tables.remove(at);
        let mut tab = waited.tab;
        let cells = std::mem::take(&mut tab.sheet_cells);
        let mut back = Vec::new();
        for (table, row, column, value) in cells {
            // croft used to count a workbook's cells from the file's first.
            let start = match tab.table_viewer {
                Some(_) => Some((0, 0)),
                None => start_of(view, &table),
            };
            let place = start.and_then(|s| Some((row.checked_sub(s.0)?, column.checked_sub(s.1)?)));
            // The table may have shrunk since: one cell too many, and the program
            // would refuse to save any.
            match place.filter(|(row, column)| holds_cell(view, &table, *row, *column)) {
                Some((row, column)) => back.push(EditedCell {
                    table,
                    row,
                    column,
                    value,
                }),
                None => tab.sheet_cells.push((table, row, column, value)),
            }
        }
        let untold = tab.table_viewer.is_none()
            && (tab.sheet_cells.iter()).any(|(table, ..)| {
                view.table_pages.iter().any(|(name, _)| name == table)
                    && start_of(view, table).is_none()
            });
        if !back.is_empty() {
            view.restore_table_edits(back);
            self.editor.mark_dirty();
        }
        self.status = format!(
            "{}: restored its unsaved cells",
            self.status_path(&ask.path)
        );
        if !tab.sheet_cells.is_empty() {
            let lost = tab.sheet_cells.len();
            if self.hold_unrestored(vec![(tab, waited.stamp)]).is_none() {
                self.status = String::from("Could not keep the unsaved cells it has no place for");
                return;
            }
            let why = if untold {
                "need a newer version of the extension"
            } else {
                "have no place in it now"
            };
            self.status = format!(
                "{}: {lost} of its unsaved cells {why}; they are kept",
                self.status_path(&ask.path)
            );
        }
        if waited.stamp.is_some() && waited.stamp != self.editor.disk_stamp() {
            // Its save asks before it overwrites the change.
            self.editor.set_disk_stamp(waited.stamp);
            self.status.push_str("; it changed on disk since");
        }
        // It goes once this croft's own backup has them.
        self.hot_exit_consumed.push(waited.backup);
    }

    /// Open the file that the selected node of the active tab's tree holds, or
    /// open or close the branch it is.
    pub(super) fn open_selected_node(&mut self) {
        let (Some(path), Some(tree)) = (self.editor.path.clone(), self.editor.tree.as_mut()) else {
            return;
        };
        if tree.toggle() {
            return;
        }
        let Some(node) = tree.selected_node().filter(|n| n.file) else {
            return;
        };
        let (node, name) = (node.id.clone(), file_name(&node.label));
        let program = tree.program.clone();
        // Beside each other, so two nodes with the same name do not meet, and
        // named after the file they come from, which tells their tabs apart.
        let folder = Self::archive_extract_dir(&path).map(|of_file| {
            let of_node = crate::net::sha256_hex(node.as_bytes());
            let name = of_file.file_name().unwrap_or_default();
            of_file.with_file_name(&of_node[..16]).join(name)
        });
        match folder {
            Ok(folder) => self.ask_node(&path, &program, node, name, NodeTo::Tab(folder)),
            Err(e) => self.status = format!("{name}: {e}"),
        }
    }

    /// Have `program` write the file of `node`, a node of its tree of `path`.
    pub(super) fn ask_node(
        &mut self,
        path: &Path,
        program: &ViewProgram,
        node: String,
        name: String,
        to: NodeTo,
    ) {
        self.status = format!("{}: reading {name}\u{2026}", self.status_path(path));
        let want = Want::Node { node, name, to };
        let same = |a: &TableAsk| a.path == path && a.key == program.key && a.want == want;
        // The same key pressed again while it is being answered.
        if self.table_asks.iter().any(same) {
            return;
        }
        // Only the file asked for last is wanted in a tab.
        self.table_asks.retain(|a| {
            !matches!(
                &a.want,
                Want::Node {
                    to: NodeTo::Tab(_),
                    ..
                }
            ) || matches!(
                &want,
                Want::Node {
                    to: NodeTo::Folder(_),
                    ..
                }
            )
        });
        self.ask_viewer(&program.key, path, want, next_id(), &program.approval);
    }

    /// Ask for a tab that the viewer `key` opened, `approval` being what was
    /// allowed to run then.
    fn ask_viewer(&mut self, key: &str, path: &Path, want: Want, id: u64, approval: &str) {
        match crate::mcp::registry::viewer_by_id_in_dir(
            &self.config_dir,
            &self.disabled_extensions,
            key,
        ) {
            Some(viewer) => self.ask_program(&viewer, path, want, id, Some(approval)),
            None => self.status = format!("{key} is no longer available"),
        }
    }

    fn ask_program(
        &mut self,
        viewer: &ContributedViewer,
        path: &Path,
        want: Want,
        id: u64,
        opened_by: Option<&str>,
    ) {
        let Some(manifest) = &viewer.program else {
            return;
        };
        // Every question passes here, so none reaches a program the user has not
        // allowed: a tab outlives the version of the extension it was opened with.
        // The approval is read first, so what runs is what the check was about.
        let approval = self.approval(&viewer.ext_id, &viewer.manifest_sha256);
        // Another program may not read this file at all, or split it otherwise.
        if opened_by.is_some_and(|before| before != approval) {
            self.status = format!(
                "{} was replaced; open {} with it again",
                viewer.ext_id,
                self.status_path(path)
            );
            return;
        }
        if !self.has_program_consent(&viewer.ext_id, &approval) {
            self.status = format!(
                "{} is not allowed to run; open {} with it again to allow it",
                viewer.ext_id,
                self.status_path(path)
            );
            return;
        }
        let program = self
            .ext_programs
            .of(manifest, &viewer.manifest_sha256, approval.clone());
        let progress = program.progress();
        let stamp = want.stamp(path);
        let (file, asked) = (path.to_path_buf(), want.clone());
        let job = Job::spawn_stoppable("ext-tables", Start::Now, move |unwanted| {
            asked.ask(&program, &file, unwanted)
        });
        match job {
            Ok(job) => self.table_asks.push(TableAsk {
                id,
                path: path.to_path_buf(),
                key: viewer.key(),
                want,
                approval,
                in_tab: false,
                stamp,
                job,
                progress,
            }),
            Err(e) => self.status = format!("{}: {e}", viewer.label),
        }
    }

    /// Put the answers that have come in on screen, and ask again about the
    /// files that changed on disk. True when something changed.
    pub(super) fn drain_table_asks(&mut self) -> bool {
        if self.coloring_due {
            self.sync_coloring_programs();
        }
        let mut answers = Vec::new();
        let mut pending = Vec::new();
        for ask in std::mem::take(&mut self.table_asks) {
            match ask.job.poll() {
                Poll::Pending => pending.push(ask),
                Poll::Done(answer) => answers.push((ask, answer)),
                Poll::Died => answers.push((ask, Err(String::from("it stopped unexpectedly")))),
            }
        }
        self.table_asks = pending;
        let news = (self.table_asks.iter())
            .filter(|ask| ask.want.says_how_it_ends())
            .find_map(|ask| Some((ask, ask.progress.lock().ok()?.take()?)));
        let changed = !answers.is_empty() || news.is_some();
        if let Some((ask, news)) = news {
            self.status = format!("{}: {}", self.status_path(&ask.path), in_words(&news));
        }
        let answered = !answers.is_empty();
        for (ask, answer) in answers {
            let mut unsaved = match &answer {
                Ok(Got::Confirm(why)) => Some(format!(
                    "{} Save it on its own to confirm",
                    printable(why, 300)
                )),
                _ => None,
            };
            if let Err(why) = answer.and_then(|got| self.land_answer(&ask, got)) {
                self.status = format!("{}: {why}", self.status_path(&ask.path));
                unsaved = Some(why);
            }
            if let Some(why) = unsaved {
                self.note_failed_exit_save(ask.id, &why);
            }
        }
        self.ask_about_changed_files();
        self.ask_about_changed_views();
        self.open_waiting_tables();
        if answered {
            self.show_extension_states();
        }
        self.read_table_in_front();
        self.exit_once_saved();
        // No program starts before the first frame.
        let seen_to = !self.coloring_due && self.see_to_wanted_viewer();
        changed || seen_to
    }

    /// Open the answer to `ask` in a tab, as `open` does.
    fn open_answer(
        &mut self,
        ask: &TableAsk,
        open: impl FnOnce(&mut EditorTabs) -> anyhow::Result<()>,
    ) -> Result<(), String> {
        if self.has_unsaved_tab(&ask.path) {
            return Err(String::from("it has unsaved changes now; save it first"));
        }
        open(&mut self.editor).map_err(|e| e.to_string())?;
        note_change_since(ask, &mut self.editor);
        self.status = format!("Opened {} ({})", self.status_path(&ask.path), ask.key);
        self.editor.status.clone_from(&self.status);
        Ok(())
    }

    /// Have the tabs that wait for the answer to `ask` `show` it, wherever the
    /// reader is now.
    fn fill_waiting_tabs(
        &mut self,
        ask: &TableAsk,
        show: impl Fn(&mut Editor),
    ) -> Result<(), String> {
        if self.has_unsaved_tab(&ask.path) {
            return Err(String::from("it has unsaved changes now; save it first"));
        }
        for tab in self.tabs_waiting_to_show(ask.id, &ask.path) {
            show(tab);
            note_change_since(ask, tab);
        }
        if self.editor.path.as_deref() == Some(&ask.path) {
            self.status = format!("Opened {} ({})", self.status_path(&ask.path), ask.key);
            self.editor.status.clone_from(&self.status);
        }
        Ok(())
    }

    fn land_answer(&mut self, ask: &TableAsk, got: Got) -> Result<(), String> {
        let (path, key) = (ask.path.as_path(), ask.key.as_str());
        match (&ask.want, got) {
            (Want::Open, Got::Tables(tables, _)) if ask.in_tab => {
                let view = view_of(ask, tables)?;
                self.fill_waiting_tabs(ask, |tab| tab.show_tables(&ask.path, view.clone()))?;
            }
            (Want::Open, Got::Tables(tables, _)) => {
                let view = view_of(ask, tables)?;
                self.open_answer(ask, |tabs| tabs.open_tables(path, view))?;
                self.restore_waiting_cells(ask);
            }
            (Want::Save { cells, .. }, Got::Saved(file)) => {
                self.land_saved_cells(ask, cells, file)?;
            }
            (Want::Save { cells, direct, .. }, Got::Confirm(why)) => {
                let save = Self::save_chord_label();
                let Some(program) = self.tab_waiting_for(ask.id).and_then(program_of) else {
                    return Ok(());
                };
                program.confirm = direct.then(|| ConfirmSave {
                    cells: cells.clone(),
                    stamp: ask.stamp,
                });
                let why = printable(&why, 300);
                self.status = match direct {
                    true => format!("{why} Press {save} again to save it"),
                    false => format!("{why} Save it on its own to confirm"),
                };
            }
            (Want::Document { again: false }, Got::Document(markdown, pictures)) if ask.in_tab => {
                let program = ViewProgram {
                    pictures,
                    ..program_for(ask)
                };
                self.fill_waiting_tabs(ask, |tab| {
                    tab.show_program_document(&ask.path, markdown.clone(), program.clone());
                })?;
            }
            (Want::Document { again: false }, Got::Document(markdown, pictures)) => {
                let program = ViewProgram {
                    pictures,
                    ..program_for(ask)
                };
                self.open_answer(ask, |tabs| tabs.open_document(path, markdown, program))?;
            }
            (Want::Document { again: true }, Got::Document(markdown, pictures)) => {
                let program = ViewProgram {
                    pictures,
                    ..program_for(ask)
                };
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    tab.show_program_document(path, markdown, program);
                    note_change_since(ask, tab);
                }
            }
            (Want::Tree { again: false }, Got::Tree(tree)) => {
                let view = TreeView::new(program_for(ask), tree)?;
                self.open_answer(ask, |tabs| tabs.open_tree(path, view))?;
            }
            (Want::Tree { again: true }, Got::Tree(tree)) => {
                let view = TreeView::new(program_for(ask), tree)?;
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    tab.show_program_tree(path, view);
                    note_change_since(ask, tab);
                }
            }
            (Want::Check { by_hand }, Got::Problems(found)) => {
                let by = key.split_once('/').map_or(key, |(id, _)| id);
                let shown = found.len().min(MAX_PROBLEMS);
                let rows = found.into_iter().take(MAX_PROBLEMS);
                let rows = rows.map(|p| problem_row(by, path, p)).collect();
                let owner = Self::checker_id(key, path);
                self.install_build_diags(owner, None, rows, DEFAULT_TABSTOP);
                self.refresh_problems_badge();
                if *by_hand {
                    let plural = if shown == 1 { "" } else { "s" };
                    let file = self.status_path(path);
                    self.status = format!("{by}: {shown} problem{plural} in {file}");
                }
            }
            (Want::Node { name, to, .. }, Got::File(file)) => {
                self.status = match to {
                    NodeTo::Folder(_) => format!("Extracted to {}", self.status_path(&file)),
                    NodeTo::Tab(_) => {
                        self.open_at(&file, 0, 0).map_err(|e| e.to_string())?;
                        // Pinned, so the next one opens beside it.
                        self.editor.pin_active();
                        let from = self.status_path(path);
                        format!("Opened {name} from {from} (read-only copy)")
                    }
                };
            }
            (Want::Again { table, land, .. }, Got::Tables(tables, page)) => {
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    let view = view_of(ask, tables)?;
                    // Written once more since this was asked: what was read may be of
                    // both versions, so it is only shown until it is read again.
                    let changed = Editor::disk_stamp_with_wal(path, true) != ask.stamp;
                    let stale = changed || program_of(tab).is_some_and(|p| p.stale);
                    // Edits made to the old version could end up in other cells.
                    let unsaved = has_unsaved_cells(tab);
                    if unsaved && (stale || program_of(tab).is_some_and(|p| p.behind)) {
                        tab.disk_conflict = true;
                        if let Some(program) = program_of(tab) {
                            program.behind = true;
                        }
                        return Err(String::from(
                            "it changed on disk; save to overwrite it, or revert your edits",
                        ));
                    }
                    tab.refresh_tables(view, table, page)?;
                    let visible = sheet_visible_rows(tab.last_inner);
                    if let (Some(land), Some(view)) = (land, tab.sheet.as_mut()) {
                        land_cursor(view, table, *land, visible);
                    }
                    if stale && let Some(program) = program_of(tab) {
                        program.behind = true;
                        let id = next_id();
                        program.waiting = Some(id);
                        // The same question, not one about what is shown now: a
                        // file read half written may have lacked the page.
                        self.ask_viewer(key, path, ask.want.clone(), id, &ask.approval);
                    }
                }
            }
            (Want::Page { table, page, land }, Got::Page(at, got)) => {
                if got.rows.is_empty() && at > 0 && *page != Target::Last {
                    return Err(String::from("that was the last page"));
                }
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    let visible = sheet_visible_rows(tab.last_inner);
                    if let Some(view) = tab.sheet.as_mut() {
                        turn_page(view, table, at, got)?;
                        land_cursor(view, table, *land, visible);
                        let unsaved = view.dirty;
                        tab.set_dirty(unsaved);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The tab that asked the question `id`, unless it has asked another since.
    fn tab_waiting_for(&mut self, id: u64) -> Option<&mut Editor> {
        self.editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
            .find_map(|e| {
                let tables = e.sheet.as_ref().and_then(|s| s.program.as_ref());
                let waiting = match tables {
                    Some(tables) => tables.waiting,
                    None => e.view_program().and_then(|p| p.waiting),
                };
                (waiting == Some(id)).then_some(e)
            })
    }

    /// Ask again for the document or tree of every tab whose file changed on
    /// disk.
    fn ask_about_changed_views(&mut self) {
        let tabs = (self.editor_layout.all_groups_mut(&mut self.editor))
            .flat_map(|g| g.editors.iter_mut());
        let changed: Vec<_> = tabs
            .filter_map(|tab| {
                let want = match tab.tree {
                    Some(_) => Want::Tree { again: true },
                    None => Want::Document { again: true },
                };
                let program = tab.view_program()?;
                if !std::mem::take(&mut program.stale) {
                    return None;
                }
                let id = next_id();
                let before = program.waiting.replace(id);
                let program = program.clone();
                Some((tab.path.clone()?, program, want, id, before))
            })
            .collect();
        for (path, program, want, id, before) in changed {
            self.table_asks.retain(|a| Some(a.id) != before);
            self.ask_viewer(&program.key, &path, want, id, &program.approval);
        }
    }

    /// Ask again for the tables of every tab whose file changed on disk.
    fn ask_about_changed_files(&mut self) {
        let mut changed = Vec::new();
        for tab in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            // The edits that kept the new tables out were undone since.
            let settled = tab.disk_conflict && !has_unsaved_cells(tab);
            let Some(view) = tab.sheet.as_mut().filter(|s| s.kind == SheetKind::Program) else {
                continue;
            };
            let place = view.table_pages.get(view.current_sheet).cloned();
            if let (Some(program), Some(path), Some(place)) =
                (view.program.as_mut(), &tab.path, place)
                && (std::mem::take(&mut program.stale) || (program.behind && settled))
            {
                tab.disk_conflict = false;
                program.behind = true;
                let id = next_id();
                let before = program.waiting.replace(id);
                let by = (program.key.clone(), program.approval.clone());
                changed.push((by, path.clone(), place, id, before));
            }
        }
        for ((key, approval), path, (table, page), id, before) in changed {
            let before = (self.table_asks.iter())
                .position(|a| Some(a.id) == before)
                .map(|at| self.table_asks.remove(at).want);
            // The page the reader was turning to is still where they are going.
            let want = match before {
                Some(Want::Page { table, page, land }) => Want::Again {
                    table,
                    page,
                    land: Some(land),
                },
                Some(again @ Want::Again { .. }) => again,
                _ => Want::Again {
                    table,
                    page: Target::At(page),
                    land: None,
                },
            };
            self.ask_viewer(&key, &path, want, id, &approval);
        }
    }
}

/// Whether `tab` has cells to save, the one being typed into included.
fn has_unsaved_cells(tab: &Editor) -> bool {
    tab.sheet.as_ref().is_some_and(|s| s.dirty) || tab.sheet_pending_cell().is_some()
}

fn program_of(tab: &mut Editor) -> Option<&mut TableProgram> {
    tab.sheet.as_mut()?.program.as_mut()
}

/// `problem` in `path` as a row of PROBLEMS, found by the extension `by`.
fn problem_row(by: &str, path: &Path, problem: Problem) -> BuildDiag {
    BuildDiag {
        file: path.to_string_lossy().into_owned(),
        line: problem.line.saturating_sub(1),
        col: problem.column.saturating_sub(1),
        column_unit: Some(ColumnUnit::Char),
        severity: match problem.severity {
            Severity::Error => DiagnosticSeverity::Error,
            Severity::Warning => DiagnosticSeverity::Warning,
            Severity::Info => DiagnosticSeverity::Information,
        },
        message: problem.message,
        source: by.to_string(),
        needs_file: false,
    }
}

/// What a program says about how far it is, for the status bar.
fn in_words(news: &Progress) -> String {
    let mut words = printable(&news.message, 100);
    if let Some(percent) = news.percent {
        words.push_str(&format!(" ({}%)", percent.min(100)));
    }
    words
}

/// At most `chars` of what a program says, for the status bar.
fn printable(said: &str, chars: usize) -> String {
    said.chars()
        .filter(|c| !c.is_control())
        .take(chars)
        .collect()
}

/// Have the file read once more if it was written after `ask` was asked. Called
/// once `tab` shows the answer, whose stamp is what later writes are told by: a
/// write while it was laid out is in that stamp already.
fn note_change_since(ask: &TableAsk, tab: &mut Editor) {
    let changed = tab.disk_stamp() != ask.stamp;
    if let Some(program) = program_of(tab) {
        program.stale = changed;
    } else if let Some(program) = tab.view_program() {
        program.stale = changed;
    }
}

/// What the tab with the answer to `ask` keeps about it.
fn program_for(ask: &TableAsk) -> ViewProgram {
    ViewProgram {
        key: ask.key.clone(),
        approval: ask.approval.clone(),
        stale: false,
        waiting: None,
        pictures: None,
    }
}

/// The answer to `ask` as a view.
fn view_of(ask: &TableAsk, tables: Tables) -> Result<SheetView, String> {
    let size = std::fs::metadata(&ask.path).map_or(0, |m| m.len());
    let mut view = crate::ext_table::view(&ask.key, size, tables)?;
    if let Some(program) = &mut view.program {
        program.approval.clone_from(&ask.approval);
    }
    Ok(view)
}

/// Show page `page` of `table`.
fn turn_page(view: &mut SheetView, table: &str, page: usize, got: TablePage) -> Result<(), String> {
    let (Some(program), Some(idx)) = (&view.program, place_of(view, table)) else {
        return Ok(());
    };
    let data = crate::ext_table::sheet(program, idx, page, got)?;
    view.show_page(idx, page, data);
    Ok(())
}

/// Put the cell cursor where `land` says in the page of `table`, `visible` rows
/// of which are on screen.
fn land_cursor(view: &mut SheetView, table: &str, land: Land, visible: usize) {
    let Some(idx) = place_of(view, table) else {
        return;
    };
    let data = &mut view.sheets[idx];
    data.cur_row = match land {
        Land::Top => 0,
        Land::Bottom | Land::End => data.row_count().saturating_sub(1),
    };
    if land == Land::End {
        data.cur_col = data.col_count().saturating_sub(1);
    }
    sheet_follow_cursor(view, idx, visible);
}

fn place_of(view: &SheetView, table: &str) -> Option<usize> {
    view.table_pages.iter().position(|(t, _)| t == table)
}

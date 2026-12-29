//! Files an extension's program shows as tables or documents (#3095): asking it
//! for them off the main loop, and putting its answers in the grid or the
//! document view.
//!
//! Each tab has at most one question out. Asking another lets the earlier one
//! go, which stops the program if it was busy with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use crate::app::App;
use crate::app::viewers::{sheet_follow_cursor, sheet_visible_rows};
use crate::ext_host::Program;
use crate::ext_proto::{TablePage, Tables};
use crate::jobs::{Job, Poll, Start};
use crate::markdown::DocumentProgram;
use crate::mcp::registry::{ContributedViewer, DOCUMENT_VIEWER};
use crate::sheet::{SheetKind, SheetView, TableProgram};
use crate::widgets::editor::Editor;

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
    /// The file as it was when this was asked.
    pub(super) stamp: Option<(SystemTime, u64)>,
    pub(super) job: Job<Result<Got, String>>,
}

#[derive(Clone, PartialEq, Eq)]
enum Want {
    /// Show the file's tables, in a tab of its own.
    Open,
    /// Show the file as a document: in a tab of its own, or `again` in the one
    /// that shows it, because the file changed.
    Document { again: bool },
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
    /// Its Markdown.
    Document(String),
}

impl Want {
    /// The file's stamp, as a tab that shows it this way takes it.
    fn stamp(&self, path: &Path) -> Option<(SystemTime, u64)> {
        Editor::disk_stamp_with_wal(path, !matches!(self, Want::Document { .. }))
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
            Want::Document { .. } => program.open_document(path, unwanted).map(Got::Document),
            Want::Again { table, page, .. } => {
                let tables = program.open_tables(path, unwanted)?;
                if *page == Target::At(0) || !tables.tables.iter().any(|t| t.name == *table) {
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

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl App {
    /// Open `path` with the program `viewer` stands for.
    pub(super) fn open_with_program(&mut self, viewer: &ContributedViewer, path: &Path) {
        if self.has_unsaved_tab(path) {
            self.status = format!("{}: save {} first", viewer.label, self.status_path(path));
            return;
        }
        let key = viewer.key();
        let want = match viewer.id.as_str() {
            DOCUMENT_VIEWER => Want::Document { again: false },
            _ => Want::Open,
        };
        let opens = |w: &Want| matches!(w, Want::Open | Want::Document { again: false });
        let is_open = |a: &TableAsk| opens(&a.want) && a.path == path;
        // The same choice made again while it is being answered.
        if self.table_asks.iter().any(|a| is_open(a) && a.key == key) {
            return;
        }
        self.table_asks.retain(|a| !is_open(a));
        self.status = format!(
            "{}: reading {}\u{2026}",
            viewer.label,
            self.status_path(path)
        );
        self.ask_program(viewer, path, want, next_id(), None);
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
        self.ext_programs.stop(id);
        self.show_extension_states();
    }

    /// Turn the active tab's table to page `page`.
    pub(super) fn ask_table_page(&mut self, page: usize, land: Land) {
        self.ask_page(Target::At(page), land);
    }

    /// Turn the active tab's table to its last page.
    pub(super) fn ask_last_table_page(&mut self) {
        self.ask_page(Target::Last, Land::End);
    }

    fn ask_page(&mut self, page: Target, land: Land) {
        let (Some(path), Some(view)) = (self.editor.path.clone(), self.editor.sheet.as_mut())
        else {
            return;
        };
        let (Some(program), Some((table, _))) = (
            view.program.as_mut(),
            view.sqlite_pages.get(view.current_sheet),
        ) else {
            return;
        };
        let table = table.clone();
        program.behind |= std::mem::take(&mut program.stale);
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
                stamp,
                job,
            }),
            Err(e) => self.status = format!("{}: {e}", viewer.label),
        }
    }

    /// Put the answers that have come in on screen, and ask again about the
    /// files that changed on disk. True when something changed.
    pub(super) fn drain_table_asks(&mut self) -> bool {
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
        let changed = !answers.is_empty();
        for (ask, answer) in answers {
            if let Err(why) = answer.and_then(|got| self.land_answer(&ask, got)) {
                self.status = format!("{}: {why}", self.status_path(&ask.path));
            }
        }
        self.ask_about_changed_files();
        self.ask_about_changed_documents();
        if changed {
            self.show_extension_states();
        }
        changed
    }

    fn land_answer(&mut self, ask: &TableAsk, got: Got) -> Result<(), String> {
        let (path, key) = (ask.path.as_path(), ask.key.as_str());
        match (&ask.want, got) {
            (Want::Open, Got::Tables(tables, _)) => {
                if self.has_unsaved_tab(path) {
                    return Err(String::from("it has unsaved changes now; save it first"));
                }
                self.editor
                    .open_tables(path, view_of(ask, tables)?)
                    .map_err(|e| e.to_string())?;
                // Written while it was read: read it once more.
                let changed = self.editor.disk_stamp() != ask.stamp;
                if let Some(program) = program_of(&mut self.editor) {
                    program.stale = changed;
                }
                self.status = format!("Opened {} ({key})", self.status_path(path));
                self.editor.status.clone_from(&self.status);
            }
            (Want::Document { again: false }, Got::Document(markdown)) => {
                if self.has_unsaved_tab(path) {
                    return Err(String::from("it has unsaved changes now; save it first"));
                }
                self.editor
                    .open_document(path, markdown, document_of(ask))
                    .map_err(|e| e.to_string())?;
                note_change_since(ask, &mut self.editor);
                self.status = format!("Opened {} ({key})", self.status_path(path));
                self.editor.status.clone_from(&self.status);
            }
            (Want::Document { again: true }, Got::Document(markdown)) => {
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    tab.show_program_document(path, markdown, document_of(ask));
                    note_change_since(ask, tab);
                }
            }
            (Want::Again { table, land, .. }, Got::Tables(tables, page)) => {
                if let Some(tab) = self.tab_waiting_for(ask.id) {
                    let view = view_of(ask, tables)?;
                    // Written once more since this was asked: what was read may be of
                    // both versions, so it is only shown until it is read again.
                    let changed = Editor::disk_stamp_with_wal(path, true) != ask.stamp;
                    let stale = changed || program_of(tab).is_some_and(|p| p.stale);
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
            .find(|e| {
                let tables = e.sheet.as_ref().and_then(|s| s.program.as_ref());
                let document = (e.markdown_preview.as_ref()).and_then(|md| md.program.as_ref());
                let waiting = (tables.map(|p| p.waiting)).or(document.map(|p| p.waiting));
                waiting == Some(Some(id))
            })
    }

    /// Ask again for the document of every tab whose file changed on disk.
    fn ask_about_changed_documents(&mut self) {
        let tabs = (self.editor_layout.all_groups_mut(&mut self.editor))
            .flat_map(|g| g.editors.iter_mut());
        let changed: Vec<_> = tabs
            .filter_map(|tab| {
                let program = tab.markdown_preview.as_mut()?.program.as_mut()?;
                let path = tab.path.as_ref()?;
                std::mem::take(&mut program.stale).then(|| {
                    let id = next_id();
                    let before = program.waiting.replace(id);
                    (path.clone(), program.clone(), id, before)
                })
            })
            .collect();
        for (path, program, id, before) in changed {
            self.table_asks.retain(|a| Some(a.id) != before);
            let want = Want::Document { again: true };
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
            let Some(view) = tab.sheet.as_mut().filter(|s| s.kind == SheetKind::Program) else {
                continue;
            };
            let place = view.sqlite_pages.get(view.current_sheet).cloned();
            if let (Some(program), Some(path), Some(place)) =
                (view.program.as_mut(), &tab.path, place)
                && std::mem::take(&mut program.stale)
            {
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

fn program_of(tab: &mut Editor) -> Option<&mut TableProgram> {
    tab.sheet.as_mut()?.program.as_mut()
}

/// Have the file read once more if it was written after `ask` was asked. Called
/// once `tab` shows the answer, whose stamp is what later writes are told by: a
/// write while the document was laid out is in that stamp already.
fn note_change_since(ask: &TableAsk, tab: &mut Editor) {
    let changed = tab.disk_stamp() != ask.stamp;
    if let Some(program) = (tab.markdown_preview.as_mut()).and_then(|md| md.program.as_mut()) {
        program.stale = changed;
    }
}

/// What the tab with the answer to `ask` keeps about it.
fn document_of(ask: &TableAsk) -> DocumentProgram {
    DocumentProgram {
        key: ask.key.clone(),
        approval: ask.approval.clone(),
        stale: false,
        waiting: None,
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
    view.sheets[idx] = crate::ext_table::sheet(program, idx, page, got)?;
    view.sqlite_pages[idx].1 = page;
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
    view.sqlite_pages.iter().position(|(t, _)| t == table)
}

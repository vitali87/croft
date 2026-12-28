//! Files an extension's program shows as tables (#3095): asking it for them
//! off the main loop, and putting its answers in the grid.
//!
//! Each open file has at most one question out. Asking another lets the
//! earlier one go, which stops the program if it was busy with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::app::App;
use crate::app::viewers::{sheet_follow_cursor, sheet_visible_rows};
use crate::ext_host::Program;
use crate::ext_proto::{TablePage, Tables};
use crate::jobs::{Job, Poll, Start};
use crate::mcp::registry::ContributedViewer;
use crate::sheet::{SheetKind, SheetView};

/// One question a program is answering.
pub(super) struct TableAsk {
    path: PathBuf,
    /// The viewer asked, `<extension id>/<viewer id>`.
    key: String,
    want: Want,
    job: Job<Result<Got, String>>,
}

#[derive(Clone, PartialEq, Eq)]
enum Want {
    /// Show the file, in a tab of its own.
    Open,
    /// The file changed: read it again, `table` at `page` too.
    Again { table: String, page: usize },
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

enum Got {
    /// The file, and the page a reload asked for beside it.
    Tables(Tables, Option<(usize, TablePage)>),
    Page(usize, TablePage),
}

impl Want {
    /// Ask `program`, on a job's thread.
    fn ask(&self, program: &Program, path: &Path, unwanted: &AtomicBool) -> Result<Got, String> {
        match self {
            Want::Open => program
                .open_tables(path, unwanted)
                .map(|tables| Got::Tables(tables, None)),
            Want::Again { table, page } => {
                let tables = program.open_tables(path, unwanted)?;
                if *page == 0 || !tables.tables.iter().any(|t| t.name == *table) {
                    return Ok(Got::Tables(tables, None));
                }
                let mut at = *page;
                let mut got = program.table_page(path, table, at, unwanted)?;
                if got.rows.is_empty() {
                    // The table shrank short of it.
                    at = program.last_page(path, table, unwanted)?;
                    got = program.table_page(path, table, at, unwanted)?;
                }
                Ok(Got::Tables(tables, Some((at, got))))
            }
            Want::Page { table, page, .. } => {
                let at = match page {
                    Target::At(page) => *page,
                    Target::Last => program.last_page(path, table, unwanted)?,
                };
                let got = program.table_page(path, table, at, unwanted)?;
                Ok(Got::Page(at, got))
            }
        }
    }
}

impl App {
    /// Open `path` with the program `viewer` stands for.
    pub(super) fn open_with_program(&mut self, viewer: &ContributedViewer, path: &Path) {
        if self.has_unsaved_tab(path) {
            self.status = format!("{}: save {} first", viewer.label, self.status_path(path));
            return;
        }
        self.status = format!(
            "{}: reading {}\u{2026}",
            viewer.label,
            self.status_path(path)
        );
        self.ask_program(viewer, path, Want::Open);
    }

    fn has_unsaved_tab(&self, path: &Path) -> bool {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .any(|e| e.dirty && e.path.as_deref() == Some(path))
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
        let (Some(path), Some(view)) = (self.editor.path.clone(), self.editor.sheet.as_ref())
        else {
            return;
        };
        let (Some(program), Some((table, _))) = (
            view.program.as_ref(),
            view.sqlite_pages.get(view.current_sheet),
        ) else {
            return;
        };
        let (key, table) = (program.key.clone(), table.clone());
        self.ask_viewer(&key, &path, Want::Page { table, page, land });
    }

    fn ask_viewer(&mut self, key: &str, path: &Path, want: Want) {
        match crate::mcp::registry::viewer_by_id_in_dir(
            &self.config_dir,
            &self.disabled_extensions,
            key,
        ) {
            Some(viewer) => self.ask_program(&viewer, path, want),
            None => self.status = format!("{key} is no longer available"),
        }
    }

    fn ask_program(&mut self, viewer: &ContributedViewer, path: &Path, want: Want) {
        let Some(manifest) = &viewer.program else {
            return;
        };
        // Every question passes here, so none reaches a program the user has not
        // allowed: a tab outlives the version of the extension it was opened with.
        if !self.has_extension_consent(&viewer.ext_id, &viewer.manifest_sha256) {
            self.status = format!(
                "{} is not allowed to run as it is now; open {} with it again to allow it",
                viewer.ext_id,
                self.status_path(path)
            );
            return;
        }
        // The same key pressed again while it is being answered.
        let key = viewer.key();
        if self
            .table_asks
            .iter()
            .any(|a| a.path == path && a.key == key && a.want == want)
        {
            return;
        }
        let program = self.ext_programs.of(manifest, &viewer.manifest_sha256);
        let (file, asked) = (path.to_path_buf(), want.clone());
        let job = Job::spawn_stoppable("ext-tables", Start::Now, move |unwanted| {
            asked.ask(&program, &file, unwanted)
        });
        self.table_asks.retain(|a| a.path != path);
        match job {
            Ok(job) => self.table_asks.push(TableAsk {
                path: path.to_path_buf(),
                key,
                want,
                job,
            }),
            Err(e) => self.status = format!("{}: {e}", viewer.label),
        }
    }

    /// Put the answers that have come in on screen, and ask again about the
    /// files that changed on disk. True when something changed.
    pub(super) fn drain_table_asks(&mut self) -> bool {
        let mut answers = Vec::new();
        self.table_asks.retain_mut(|ask| {
            let answer = match ask.job.poll() {
                Poll::Pending => return true,
                Poll::Done(answer) => answer,
                Poll::Died => Err(String::from("it stopped unexpectedly")),
            };
            let taken = std::mem::take(&mut ask.path);
            answers.push((taken, ask.key.clone(), ask.want.clone(), answer));
            false
        });
        let changed = !answers.is_empty();
        for (path, key, want, answer) in answers {
            let landed = answer.and_then(|got| self.land_answer(&path, &key, want, got));
            if let Err(why) = landed {
                self.status = format!("{}: {why}", self.status_path(&path));
            }
        }
        self.ask_about_changed_files();
        changed
    }

    fn land_answer(&mut self, path: &Path, key: &str, want: Want, got: Got) -> Result<(), String> {
        match (want, got) {
            (Want::Open, Got::Tables(tables, _)) => {
                if self.has_unsaved_tab(path) {
                    return Err(String::from("it has unsaved changes now; save it first"));
                }
                let view = crate::ext_table::view(key, size_of(path), tables)?;
                self.editor
                    .open_tables(path, view)
                    .map_err(|e| e.to_string())?;
                self.status = format!("Opened {} ({key})", self.status_path(path));
                self.editor.status.clone_from(&self.status);
            }
            (Want::Again { table, .. }, Got::Tables(tables, page)) => {
                for tab in self.tabs_reading(path, key) {
                    let view = crate::ext_table::view(key, size_of(path), tables.clone())?;
                    tab.refresh_tables(view, &table, page.clone());
                }
            }
            (Want::Page { table, page, land }, Got::Page(at, got)) => {
                if got.rows.is_empty() && at > 0 && page != Target::Last {
                    return Err(String::from("that was the last page"));
                }
                for tab in self.tabs_reading(path, key) {
                    let visible = sheet_visible_rows(tab.last_inner);
                    if let Some(view) = tab.sheet.as_mut() {
                        turn_page(view, &table, at, got.clone(), land, visible);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The tabs that show `path` through viewer `key`.
    fn tabs_reading<'a>(
        &'a mut self,
        path: &'a Path,
        key: &'a str,
    ) -> impl Iterator<Item = &'a mut crate::widgets::editor::Editor> {
        self.editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
            .filter(move |e| {
                e.path.as_deref() == Some(path)
                    && e.sheet
                        .as_ref()
                        .and_then(|s| s.program.as_ref())
                        .is_some_and(|p| p.key == key)
            })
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
            if let (Some(program), Some(path), Some((table, page))) =
                (view.program.as_mut(), &tab.path, place)
                && std::mem::take(&mut program.stale)
            {
                let again = Want::Again { table, page };
                changed.push((program.key.clone(), path.clone(), again));
            }
        }
        for (key, path, want) in changed {
            self.ask_viewer(&key, &path, want);
        }
    }
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or_default()
}

/// Show page `page` of `table`, `visible` rows high.
fn turn_page(
    view: &mut SheetView,
    table: &str,
    page: usize,
    got: TablePage,
    land: Land,
    visible: usize,
) {
    let (Some(program), Some(idx)) = (
        &view.program,
        view.sqlite_pages.iter().position(|(t, _)| t == table),
    ) else {
        return;
    };
    let mut data = crate::ext_table::sheet(program, idx, page, got);
    if land != Land::Top {
        data.cur_row = data.row_count().saturating_sub(1);
    }
    if land == Land::End {
        data.cur_col = data.col_count().saturating_sub(1);
    }
    view.sheets[idx] = data;
    view.sqlite_pages[idx].1 = page;
    sheet_follow_cursor(view, idx, visible);
}

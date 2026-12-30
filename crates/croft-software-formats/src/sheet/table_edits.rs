//! The unsaved cells of a table that an extension's program reads (#3095). The
//! grid holds one page of it, so the cells edited on the others are kept beside
//! it until their page is shown again.

use std::collections::HashSet;

use super::{SheetData, SheetKind, SheetView, history};
use crate::ext_proto::EditedCell;

impl SheetView {
    /// Whether an edit is known by its cell, for a save that writes just those.
    pub(super) fn saves_by_cell(&self) -> bool {
        matches!(self.kind, SheetKind::Xlsx | SheetKind::Program)
    }

    /// Whether any cell of such a view is unsaved, on the pages shown or not.
    pub fn has_cell_edits(&self) -> bool {
        !self.cell_edits.is_empty() || self.program.as_ref().is_some_and(|p| !p.kept.is_empty())
    }

    /// Every unsaved cell of the program's tables.
    pub fn table_edits(&self) -> Vec<EditedCell> {
        let kept = self.program.iter().flat_map(|p| p.kept.iter().cloned());
        let shown = self.cell_edits.iter();
        kept.chain(shown.filter_map(|&cell| self.edited_cell(cell)))
            .collect()
    }

    fn edited_cell(&self, (sheet, row, column): (usize, usize, usize)) -> Option<EditedCell> {
        let data = self.sheets.get(sheet)?;
        Some(EditedCell {
            table: self.table_pages.get(sheet)?.0.clone(),
            row: data.row_base + row,
            column,
            value: data.cell_value(row, column).to_string(),
        })
    }

    /// Where `cell` is in the grid, if its row is on a page shown.
    fn place_of_cell(&self, cell: &EditedCell) -> Option<(usize, usize, usize)> {
        let idx = (self.table_pages.iter()).position(|(table, _)| *table == cell.table)?;
        let data = self.sheets.get(idx)?;
        let row = cell.row.checked_sub(data.row_base)?;
        let there = data.rows.get(row)?.len() > cell.column;
        there.then_some((idx, row, cell.column))
    }

    /// Show `data`, page `page` of the table at `idx`, with what is unsaved on
    /// it. The steps to undo were about the page before it.
    pub fn show_page(&mut self, idx: usize, page: usize, mut data: SheetData) {
        if self.current_sheet == idx {
            self.commit_edit();
        }
        self.keep_edits();
        data.revision = self.sheets[idx].revision + 1;
        self.sheets[idx] = data;
        self.table_pages[idx].1 = page;
        self.note_read(idx);
        self.put_edits_back();
    }

    /// The table at `idx` has a page now.
    pub fn note_read(&mut self, idx: usize) {
        let unread = self.program.as_mut().and_then(|p| p.unread.get_mut(idx));
        if let Some(unread) = unread {
            *unread = false;
        }
    }

    /// Take over what is unsaved in `old`, the view of the same file that this
    /// one replaces.
    pub fn take_edits_of(&mut self, mut old: SheetView) {
        old.keep_edits();
        let revision = old.sheets.iter().map(|s| s.revision).max().unwrap_or(0) + 1;
        for data in &mut self.sheets {
            data.revision = revision;
        }
        if let (Some(program), Some(old)) = (&mut self.program, old.program) {
            program.kept = old.kept;
            program.confirm = old.confirm;
        }
        self.put_edits_back();
    }

    /// Have `cells` unsaved here, as they were in a tab before this one.
    pub fn restore_table_edits(&mut self, cells: impl IntoIterator<Item = EditedCell>) {
        if let Some(program) = &mut self.program {
            program.kept.extend(cells);
        }
        self.put_edits_back();
    }

    /// `saved` is in the file now. A cell edited once more since then is not, nor
    /// one whose edit was undone.
    pub fn note_saved_cells(&mut self, saved: &[EditedCell]) {
        let edits = std::mem::take(&mut self.cell_edits);
        let known: HashSet<_> = edits.iter().copied().collect();
        let written: HashSet<_> = (saved.iter())
            .filter_map(|cell| self.place_of_cell(cell))
            .collect();
        let edits: Vec<_> = (written.difference(&known).copied())
            .chain(edits.iter().copied())
            .collect();
        let saved: HashSet<&EditedCell> = saved.iter().collect();
        let still = |&cell: &(usize, usize, usize)| {
            (self.edited_cell(cell)).is_some_and(|edited| !saved.contains(&edited))
        };
        self.cell_edits = edits.into_iter().filter(still).collect();
        if let Some(program) = &mut self.program {
            program.kept.retain(|cell| !saved.contains(cell));
            program.confirm = None;
        }
        self.forget_clean_points(&written);
        self.saved_grid();
    }

    /// Forget what is unsaved, and what the program was asked: a save under way is
    /// not wanted either. The cells show it until the file is read again.
    pub fn drop_table_edits(&mut self) {
        self.editing = None;
        self.cell_edits.clear();
        self.history = history::History::default();
        if let Some(program) = &mut self.program {
            program.kept.clear();
            program.confirm = None;
            program.waiting = None;
        }
        self.dirty = false;
    }

    /// Note the unsaved cells by their place in the table, not on the page.
    fn keep_edits(&mut self) {
        let edits = self.table_edits();
        self.cell_edits.clear();
        self.history = history::History::default();
        if let Some(program) = &mut self.program {
            program.kept = edits;
        }
    }

    /// Put the unsaved cells that are on the pages shown in the grid.
    fn put_edits_back(&mut self) {
        let Some(program) = &mut self.program else {
            return;
        };
        let mut on_page = vec![Vec::new(); self.sheets.len()];
        let kept = std::mem::take(&mut program.kept);
        let mut elsewhere = Vec::new();
        for cell in kept {
            match self.place_of_cell(&cell) {
                Some((idx, row, column)) => {
                    self.cell_edits.push((idx, row, column));
                    on_page[idx].push((Some(row), column, cell.value));
                }
                None => elsewhere.push(cell),
            }
        }
        if let Some(program) = &mut self.program {
            program.kept = elsewhere;
        }
        for (data, cells) in self.sheets.iter_mut().zip(on_page) {
            data.set_cells(cells);
        }
        self.dirty = self.has_cell_edits();
    }
}

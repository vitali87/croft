//! Undo for one open grid (#1037). Entries retain changed values or row
//! permutations, never full sheet snapshots.

use super::{SavedFormula, SheetData, SheetKind, SheetView};
use std::collections::{HashSet, VecDeque};

pub enum StructureEdit {
    InsertRow,
    DeleteRow,
    InsertCol,
    DeleteCol,
}

type Cursor = (usize, usize);
const MAX_STEPS: usize = 500;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct History {
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    sheet: usize,
    before: Cursor,
    after: Cursor,
    // On the other side of this edit, did the CSV differ from disk?
    // For XLSX this applies to just the cell, since a save can be partial.
    pending: bool,
    cost: usize,
    change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Cell {
        shown: String,
        raw: Option<String>,
        formula: Option<SavedFormula>,
        /// Whether it was a missing value, not an empty one.
        null: bool,
        row_len: usize,
    },
    InsertRow(usize),
    DeleteRow(Vec<String>),
    InsertCol(usize),
    DeleteCol {
        header: Option<String>,
        cells: Vec<(usize, String)>,
    },
    // new row -> old row, including the relative order of duplicates.
    Sort(Vec<usize>),
}

impl SheetView {
    /// Scroll far enough to reveal the caret after moving or restoring it.
    pub fn follow_cursor(&mut self, idx: usize, visible: usize) {
        let body_w = self.grid.body_w.max(8) as usize;
        let Some(data) = self.sheets.get_mut(idx) else {
            return;
        };
        if data.cur_row < data.scroll_row {
            data.scroll_row = data.cur_row;
        } else if visible > 0 && data.cur_row >= data.scroll_row + visible {
            data.scroll_row = data.cur_row + 1 - visible;
        }
        if data.cur_col < data.scroll_col {
            data.scroll_col = data.cur_col;
        } else {
            // Advance until the cursor column's right edge fits. `get`, since a
            // caller that shrank the sheet may not have clamped the caret yet.
            while data.scroll_col < data.cur_col {
                let Some(span) = data.col_widths.get(data.scroll_col..=data.cur_col) else {
                    break;
                };
                let used: usize = span.iter().map(|&w| w as usize + 1).sum();
                if used <= body_w {
                    break;
                }
                data.scroll_col += 1;
            }
        }
    }

    fn reset_consent(&mut self) {
        self.confirm_formulas = false;
        self.confirm_manual = false;
        self.warning_revision = None;
        self.conflict_revision = None;
    }

    fn remember(&mut self, before: Cursor, change: Change, cost: usize) {
        self.reset_consent();
        let sheet = self.current_sheet;
        let data = &self.sheets[sheet];
        let after = (data.cur_row, data.cur_col);
        let pending = if self.saves_by_cell() {
            let cell = (sheet, before.0, before.1);
            if self.cell_edits.contains(&cell) {
                true
            } else {
                self.cell_edits.push(cell);
                false
            }
        } else {
            self.dirty
        };
        self.dirty = true;
        let h = &mut self.history;
        for step in h.redo.drain(..) {
            h.bytes -= step.cost;
        }
        h.bytes += cost;
        h.undo.push_back(Step {
            sheet,
            before,
            after,
            pending,
            cost,
            change,
        });
        // Keep the last action reversible even for a single oversized column.
        while h.undo.len() > 1 && (h.undo.len() > MAX_STEPS || h.bytes > MAX_BYTES) {
            h.bytes -= h.undo.pop_front().unwrap().cost;
        }
    }

    pub(super) fn edit_cell(&mut self, value: String) -> Option<Cursor> {
        let data = self.sheets.get_mut(self.current_sheet)?;
        let (r, c) = (data.cur_row, data.cur_col);
        let row_len = data.rows.get(r)?.len();
        let shown = data.cell(r, c).to_owned();
        let raw = data.raw_values.get(&(r, c)).cloned();
        let formula = data.formulas.get(&(r, c)).cloned();
        let null = data.null_cells.contains(&(r, c));
        let cost = shown.len()
            + raw.as_ref().map_or(0, String::len)
            + formula.as_ref().map_or(0, SavedFormula::byte_len)
            + value.len();
        data.set_cell(r, c, value);
        self.remember(
            (r, c),
            Change::Cell {
                shown,
                raw,
                formula,
                null,
                row_len,
            },
            cost,
        );
        Some((r, c))
    }

    /// Record the grid's current row or column operation, including ragged
    /// rows that did not reach a deleted column.
    pub fn change_structure(&mut self, action: StructureEdit) -> bool {
        if !matches!(self.kind, SheetKind::Csv | SheetKind::Tsv) {
            return false;
        }
        let Some(data) = self.sheets.get_mut(self.current_sheet) else {
            return false;
        };
        let (r, c) = (data.cur_row, data.cur_col);
        let (change, cost) = match action {
            StructureEdit::InsertRow => {
                let at = (r + 1).min(data.row_count());
                data.insert_row(at);
                data.cur_row = at;
                (Change::InsertRow(at), 0)
            }
            StructureEdit::DeleteRow => {
                let Some(removed) = data.rows.get(r) else {
                    return false;
                };
                let cost = std::mem::size_of_val(removed.as_slice())
                    + removed.iter().map(String::len).sum::<usize>();
                let removed = std::mem::take(&mut data.rows[r]);
                data.delete_row(r);
                (Change::DeleteRow(removed), cost)
            }
            StructureEdit::InsertCol => {
                let at = (c + 1).min(data.col_count());
                data.insert_col(at);
                data.cur_col = at;
                (Change::InsertCol(at), 0)
            }
            StructureEdit::DeleteCol => {
                if c >= data.col_count() {
                    return false;
                }
                let header = data.headers.get_mut(c).map(std::mem::take);
                let cells: Vec<_> = data
                    .rows
                    .iter_mut()
                    .enumerate()
                    .filter_map(|(i, row)| row.get_mut(c).map(|s| (i, std::mem::take(s))))
                    .collect();
                let cost = header.as_ref().map_or(0, String::len)
                    + std::mem::size_of_val(cells.as_slice())
                    + cells.iter().map(|(_, s)| s.len()).sum::<usize>();
                data.delete_col(c);
                (Change::DeleteCol { header, cells }, cost)
            }
        };
        data.cur_row = data.cur_row.min(data.row_count().saturating_sub(1));
        data.cur_col = data.cur_col.min(data.col_count().saturating_sub(1));
        self.remember((r, c), change, cost);
        true
    }

    /// A sort that moves no rows leaves the dirty flag and redo history alone.
    pub fn sort_rows(&mut self, col: usize) -> bool {
        let data = &mut self.sheets[self.current_sheet];
        let before = (data.cur_row, data.cur_col);
        let (ascending, order) = data.sort_with_order(col);
        if order.iter().enumerate().any(|(i, &j)| i != j) {
            let cost = std::mem::size_of_val(order.as_slice());
            self.remember(before, Change::Sort(order), cost);
        }
        ascending
    }

    /// Called after a successful save with only the skipped cells still
    /// queued. Each step leading away from a saved value now makes it dirty.
    /// A skipped formula retains its previous clean point.
    pub fn saved_grid(&mut self) {
        self.dirty = self.has_cell_edits();
        for step in self.history.undo.iter_mut().chain(&mut self.history.redo) {
            if !self
                .cell_edits
                .contains(&(step.sheet, step.before.0, step.before.1))
            {
                step.pending = true;
            }
        }
    }

    /// `cells` hold something else in the file now, also those edited once more
    /// while they were saved: no step leads back to what was there.
    pub(super) fn forget_clean_points(&mut self, cells: &HashSet<(usize, usize, usize)>) {
        for step in self.history.undo.iter_mut().chain(&mut self.history.redo) {
            step.pending |= cells.contains(&(step.sheet, step.before.0, step.before.1));
        }
    }

    /// An XLSX save may invalidate cached results behind a still-pending
    /// overwrite. Undo should then show the formula, not an obsolete total.
    pub fn refresh_undo_formula(&mut self, cell: (usize, usize, usize), formula: &str) {
        for step in self.history.undo.iter_mut().chain(&mut self.history.redo) {
            if !step.pending
                && (step.sheet, step.before.0, step.before.1) == cell
                && let Change::Cell { shown, raw, .. } = &mut step.change
            {
                *shown = super::formula_display(formula);
                *raw = None;
            }
        }
    }

    /// An XLSX save replaced a formula cell on disk. Attach its original
    /// `<f>` definition to the clean-side history step so undoing across the
    /// save and saving again restores the formula instead of a constant or
    /// inline string.
    pub fn record_overwritten_formula(&mut self, cell: (usize, usize, usize), saved: SavedFormula) {
        let display = super::formula_display(&saved.text);
        for step in self.history.undo.iter_mut().chain(&mut self.history.redo) {
            if !step.pending
                && (step.sheet, step.before.0, step.before.1) == cell
                && let Change::Cell {
                    shown,
                    raw,
                    formula,
                    ..
                } = &mut step.change
            {
                let old_len = formula.as_ref().map_or(0, SavedFormula::byte_len);
                let new_len = saved.byte_len();
                step.cost = step.cost.saturating_sub(old_len).saturating_add(new_len);
                self.history.bytes = self
                    .history
                    .bytes
                    .saturating_sub(old_len)
                    .saturating_add(new_len);
                *shown = display.clone();
                *raw = None;
                *formula = Some(saved.clone());
            }
        }
        while self.history.undo.len() > 1 && self.history.bytes > MAX_BYTES {
            self.history.bytes -= self.history.undo.pop_front().unwrap().cost;
        }
    }

    /// Undo first cancels an unfinished entry. An existing redo never
    /// overwrites a cell being typed.
    pub fn step_history(&mut self, redo: bool) -> bool {
        if self.editing.is_some() {
            if redo {
                return false;
            }
            self.editing = None;
            return true;
        }
        let step = if redo {
            self.history.redo.pop()
        } else {
            self.history.undo.pop_back()
        };
        let Some(mut step) = step else { return false };
        self.reset_consent();
        self.current_sheet = step.sheet;
        let data = &mut self.sheets[step.sheet];
        step.apply(data, redo);
        if self.saves_by_cell() {
            let coord = (step.sheet, step.before.0, step.before.1);
            let was_pending = self.cell_edits.contains(&coord);
            if was_pending && !step.pending {
                self.cell_edits.retain(|&c| c != coord);
            } else if !was_pending && step.pending {
                self.cell_edits.push(coord);
            }
            step.pending = was_pending;
            self.dirty = self.has_cell_edits();
        } else {
            std::mem::swap(&mut self.dirty, &mut step.pending);
        }
        if redo {
            self.history.undo.push_back(step)
        } else {
            self.history.redo.push(step)
        }
        self.follow_cursor(self.current_sheet, usize::from(self.grid.data_rows));
        true
    }
}

impl Step {
    fn apply(&mut self, data: &mut SheetData, redo: bool) {
        let (r, c) = self.before;
        match &mut self.change {
            Change::Cell {
                shown,
                raw,
                formula,
                null,
                row_len,
            } => {
                let row = &mut data.rows[r];
                let previous_len = row.len();
                if row.len() <= c {
                    row.resize(c + 1, String::new());
                }
                std::mem::swap(shown, &mut row[c]);
                row.truncate(*row_len);
                *row_len = previous_len;
                let current = data.raw_values.remove(&(r, c));
                if let Some(value) = raw.take() {
                    data.raw_values.insert((r, c), value);
                }
                *raw = current;
                let current_formula = data.formulas.remove(&(r, c));
                if let Some(saved) = formula.take() {
                    data.formulas.insert((r, c), saved);
                }
                *formula = current_formula;
                let was_null = data.null_cells.remove(&(r, c));
                if std::mem::replace(null, was_null) {
                    data.null_cells.insert((r, c));
                }
            }
            Change::InsertRow(at) => {
                if redo {
                    data.insert_row(*at);
                } else {
                    data.delete_row(*at);
                }
            }
            Change::DeleteRow(removed) => {
                if redo {
                    *removed = data.rows.remove(r);
                } else {
                    data.rows.insert(r, std::mem::take(removed));
                }
            }
            Change::InsertCol(at) => {
                if redo {
                    data.insert_col(*at);
                } else {
                    // insert_col appends to rows shorter than the target.
                    for row in std::iter::once(&mut data.headers).chain(&mut data.rows) {
                        if !row.is_empty() {
                            row.remove((*at).min(row.len() - 1));
                        }
                    }
                }
            }
            Change::DeleteCol { header, cells } => {
                if let Some(value) = header {
                    if redo {
                        *value = data.headers.remove(c);
                    } else {
                        data.headers.insert(c, std::mem::take(value));
                    }
                }
                for (i, value) in cells {
                    if redo {
                        *value = data.rows[*i].remove(c);
                    } else {
                        data.rows[*i].insert(c, std::mem::take(value));
                    }
                }
            }
            Change::Sort(order) => {
                let mut rows = vec![Vec::new(); order.len()];
                for (new, &old) in order.iter().enumerate() {
                    let (from, to) = if redo { (old, new) } else { (new, old) };
                    rows[to] = std::mem::take(&mut data.rows[from]);
                }
                data.rows = rows;
            }
        }
        (data.cur_row, data.cur_col) = if redo { self.after } else { self.before };
        data.revision += 1;
        data.recompute_widths();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sheet::{parse_delimited, view_from_sheets};

    fn grid(kind: SheetKind) -> SheetView {
        let data = parse_delimited(b"item,qty\nB,2\nA,1\nB\nC,3,7\n", b',', "Items").unwrap();
        view_from_sheets(kind, 0, vec![data])
    }

    #[test]
    fn ragged_edges_and_duplicate_keys_round_trip_through_a_stack_and_save() {
        let mut view = grid(SheetKind::Csv);
        let initial = view.sheets[0].clone();
        view.sheets[0].cur_row = 2;
        view.sheets[0].cur_col = 2;
        view.edit_cell("tail".into());
        view.sort_rows(0);
        for op in [
            StructureEdit::InsertCol,
            StructureEdit::DeleteRow,
            StructureEdit::DeleteCol,
            StructureEdit::InsertRow,
        ] {
            assert!(view.change_structure(op));
        }
        let final_grid = view.sheets[0].clone();
        view.saved_grid();
        for _ in 0..6 {
            assert!(view.step_history(false));
            assert!(view.dirty);
        }
        assert_eq!(view.sheets[0].rows, initial.rows);
        assert_eq!(view.sheets[0].headers, initial.headers);
        for _ in 0..6 {
            assert!(view.step_history(true));
        }
        assert!(!view.dirty);
        assert_eq!(view.sheets[0].rows, final_grid.rows);
        assert_eq!(view.sheets[0].headers, final_grid.headers);
        assert!(view.step_history(false));
        view.edit_cell("branch".into());
        assert!(!view.step_history(true));
        assert!(view.dirty);
    }

    #[test]
    fn workbook_undo_follows_the_sheet_and_restores_raw_numbers_and_pending_cells() {
        let mut v = grid(SheetKind::Xlsx);
        let mut second = v.sheets[0].clone();
        second.rows[0][1] = "21%".into();
        second.raw_values.insert((0, 1), "0.21".into());
        v.sheets.push(second);
        v.current_sheet = 1;
        v.sheets[1].cur_col = 1;
        v.edit_cell("0.7".into());
        v.current_sheet = 0;
        v.edit_cell("West".into());
        v.confirm_formulas = true;
        v.confirm_manual = true;
        v.warning_revision = Some([0; 32]);
        assert!(v.step_history(false));
        assert_eq!(v.cell_edits, [(1, 0, 1)]);
        assert!(!v.confirm_formulas && !v.confirm_manual && v.warning_revision.is_none());
        assert!(v.step_history(false));
        assert_eq!(v.current_sheet, 1);
        assert!(!v.dirty);
        assert_eq!(v.sheets[1].cell(0, 1), "21%");
        assert_eq!(v.sheets[1].cell_value(0, 1), "0.21");
        assert!(v.step_history(true));
        assert_eq!(v.sheets[1].cell_value(0, 1), "0.7");
        v.cell_edits.clear();
        v.saved_grid();
        assert!(v.step_history(false));
        assert_eq!(v.cell_edits, [(1, 0, 1)]);
        v.current_sheet = 0;
        v.edit_cell("East".into());
        assert_eq!(v.cell_edits, [(1, 0, 1), (0, 0, 0)]);
        assert!(!v.step_history(true));
        assert!(v.step_history(false));
        assert_eq!(v.cell_edits, [(1, 0, 1)]);
    }

    #[test]
    fn evicting_old_edits_keeps_an_unsaved_cell_pending() {
        let mut v = grid(SheetKind::Xlsx);
        v.edit_cell("older".into());
        v.sheets[0].cur_col = 1;
        for i in 0..MAX_STEPS {
            v.edit_cell(i.to_string());
        }
        for _ in 0..MAX_STEPS {
            assert!(v.step_history(false));
        }
        assert!(!v.step_history(false));
        assert_eq!(v.cell_edits, [(0, 0, 0)]);
        assert!(v.dirty);
        v.edit_cell("new".into());
        assert!(!v.step_history(true));
        assert_eq!(v.history.undo.len(), 1);
    }
}

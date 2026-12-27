//! In-place editing and cell structure operations for Jupyter notebooks (#1048).
//!
//! Pure `.ipynb` JSON transformations (edit source, insert/delete/move cell,
//! change cell type, clear outputs) plus [`NotebookCellEditor`], the embedded
//! multi-line editor rendered right inside the notebook view when editing a
//! cell in place.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highlight::{
    LangKind, LangRegistry, compute_line_starts, highlight_text, lang_for_fence,
};
use crate::theme::Theme;
use croft_software_core::notebook_json::{joined, lines_of, parse, render};

/// Maximum undo snapshots retained per open inline cell-edit session.
const CELL_UNDO_LIMIT: usize = 200;
const CELL_UNDO_BYTES: usize = 16 * 1024 * 1024;

/// Jupyter notebook cell kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    Code,
    Markdown,
    Raw,
}

impl CellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
            Self::Raw => "raw",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "markdown" => Self::Markdown,
            "raw" => Self::Raw,
            _ => Self::Code,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Code => "Code",
            Self::Markdown => "Markdown",
            Self::Raw => "Raw",
        }
    }
}

/// Caret motion inside [`NotebookCellEditor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellCaretMove {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// Number of cells in an `.ipynb` document.
#[cfg(any(test, feature = "test-hooks"))]
pub fn cell_count(ipynb_json: &str) -> Option<usize> {
    let doc: serde_json::Value = parse(ipynb_json)?;
    Some(doc.get("cells")?.as_array()?.len())
}

/// The `(kind, source)` of cell `idx` in the parsed notebook.
pub fn cell_info(doc: &serde_json::Value, idx: usize) -> Option<(CellKind, String)> {
    let cell = doc.get("cells")?.as_array()?.get(idx)?;
    let kind = CellKind::from_str(cell.get("cell_type")?.as_str()?);
    let source = cell.get("source").map(joined).unwrap_or_default();
    Some((kind, source))
}

/// Optional nbformat 4.5+ cell ID of cell `idx`.
pub fn cell_id(doc: &serde_json::Value, idx: usize) -> Option<String> {
    doc.get("cells")?
        .as_array()?
        .get(idx)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// Result of matching an open inline [`NotebookCellEditor`] against the latest
/// notebook JSON after remote or background updates (#1048).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellTarget {
    /// The edited cell is present at this index.
    Index(usize),
    /// The edited cell was deleted or shifted ambiguously; committing must
    /// re-insert the pending source at `insert_at` instead of overwriting a
    /// neighbouring cell.
    Detached { insert_at: usize },
}

/// Syntax language declared by the notebook's kernelspec (defaults to Python).
pub fn notebook_lang(doc: &serde_json::Value) -> Option<LangKind> {
    let name = doc
        .pointer("/metadata/kernelspec/language")
        .and_then(|v| v.as_str())
        .unwrap_or("python");
    lang_for_fence(name)
}

/// Replace `cells[idx].source` with `new_source`, preserving all metadata,
/// outputs, execution counts, attachments, and other cells (#1048).
#[cfg(test)]
pub fn set_cell_source(ipynb_json: &str, idx: usize, new_source: &str) -> Option<String> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let cell = doc.get_mut("cells")?.as_array_mut()?.get_mut(idx)?;
    cell.as_object_mut()?
        .insert(String::from("source"), lines_of(new_source));
    Some(render(&doc))
}

fn new_cell_value(
    kind: CellKind,
    source: &str,
    needs_id: bool,
    preferred_id: Option<&str>,
    existing: &[serde_json::Value],
) -> Option<serde_json::Value> {
    let mut cell = serde_json::json!({
        "cell_type": kind.as_str(),
        "metadata": {},
        "source": lines_of(source),
    });
    if kind == CellKind::Code {
        cell["execution_count"] = serde_json::Value::Null;
        cell["outputs"] = serde_json::json!([]);
    }
    if let Some(id) = preferred_id
        && existing
            .iter()
            .all(|other| other["id"].as_str() != Some(id))
    {
        cell["id"] = id.into();
    } else if needs_id {
        // New cells in nbformat 4.5+ need a unique id. Do not reuse the
        // position of a deleted cell that may still have output in flight.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = (0..=existing.len())
            .map(|i| format!("croft-{now:x}-{i:x}"))
            .find(|id| {
                existing
                    .iter()
                    .all(|other| other["id"].as_str() != Some(id))
            })?;
        cell["id"] = id.into();
    }
    Some(cell)
}

/// Count cells in `doc` matching `(kind, source)` so ID-less target
/// reconciliation never identifies a deleted cell by a surviving duplicate.
pub fn matching_cell_count(doc: &serde_json::Value, kind: CellKind, source: &str) -> usize {
    let Some(cells) = doc.get("cells").and_then(|v| v.as_array()) else {
        return 0;
    };
    cells
        .iter()
        .filter(|cell| {
            cell.get("cell_type")
                .and_then(|v| v.as_str())
                .map(CellKind::from_str)
                == Some(kind)
                && cell.get("source").map(joined).unwrap_or_default() == source
        })
        .count()
}

/// Locate the backing cell belonging to `ed` inside `doc`, tracking cell IDs
/// (nbformat 4.5+) or matching original `(cell_type, source)` when cells lack
/// IDs (#1048). Never maps onto an unrelated neighbouring cell or a surviving
/// duplicate after a remote insert or delete.
pub fn reconcile_cell_target(doc: &serde_json::Value, ed: &NotebookCellEditor) -> CellTarget {
    let Some(cells) = doc.get("cells").and_then(|v| v.as_array()) else {
        return CellTarget::Detached { insert_at: 0 };
    };
    if let Some(id) = ed.cell_id.as_deref() {
        return match cells
            .iter()
            .position(|c| c.get("id").and_then(|v| v.as_str()) == Some(id))
        {
            Some(pos) => CellTarget::Index(pos),
            None => CellTarget::Detached {
                insert_at: ed.cell_index.min(cells.len()),
            },
        };
    }
    let matches_original = |cell: &serde_json::Value| -> bool {
        cell.get("cell_type")
            .and_then(|v| v.as_str())
            .map(CellKind::from_str)
            == Some(ed.kind)
            && cell.get("source").map(joined).unwrap_or_default() == ed.original
    };
    let mut matches = cells
        .iter()
        .enumerate()
        .filter_map(|(i, c)| matches_original(c).then_some(i));
    if let Some(first) = matches.next() {
        if matches.next().is_none() && ed.original_match_count == 1 {
            return CellTarget::Index(first);
        }
        if !ed.detached
            && cells.len() == ed.original_cell_count
            && cells.get(ed.cell_index).is_some_and(matches_original)
        {
            return CellTarget::Index(ed.cell_index);
        }
    }
    CellTarget::Detached {
        insert_at: ed.cell_index.min(cells.len()),
    }
}

/// Apply `ed`'s pending source to `ipynb_json`, reconciling its target cell
/// against remote structural edits. If the original cell disappeared, re-insert
/// the edited cell instead of overwriting a neighbour or discarding the draft.
pub fn apply_cell_editor(ipynb_json: &str, ed: &NotebookCellEditor) -> Option<(String, usize)> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let target = reconcile_cell_target(&doc, ed);
    let needs_id = doc["nbformat_minor"].as_u64().is_some_and(|v| v >= 5);
    let cells = doc.get_mut("cells")?.as_array_mut()?;
    let idx = match target {
        CellTarget::Index(idx) => {
            let cell = cells.get_mut(idx)?;
            cell.as_object_mut()?
                .insert(String::from("source"), lines_of(&ed.text()));
            idx
        }
        CellTarget::Detached { insert_at } => {
            let pos = insert_at.min(cells.len());
            let cell = new_cell_value(ed.kind, &ed.text(), needs_id, ed.cell_id.as_deref(), cells)?;
            cells.insert(pos, cell);
            pos
        }
    };
    Some((render(&doc), idx))
}

/// Insert a fresh empty cell of `kind` at `at` (clamped to `0..=cells.len()`).
pub fn insert_cell(ipynb_json: &str, at: usize, kind: CellKind) -> Option<(String, usize)> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let needs_id = doc["nbformat_minor"].as_u64().is_some_and(|v| v >= 5);
    let cells = doc.get_mut("cells")?.as_array_mut()?;
    let pos = at.min(cells.len());
    let cell = new_cell_value(kind, "", needs_id, None, cells)?;
    cells.insert(pos, cell);
    Some((render(&doc), pos))
}

/// Delete cell `idx`. Returns `(updated_json, next_selected_idx)`.
pub fn delete_cell(ipynb_json: &str, idx: usize) -> Option<(String, usize)> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let cells = doc.get_mut("cells")?.as_array_mut()?;
    if idx >= cells.len() {
        return None;
    }
    cells.remove(idx);
    let next = idx.min(cells.len().saturating_sub(1));
    Some((render(&doc), next))
}

/// Move cell `idx` up (`delta = -1`) or down (`delta = 1`). Returns `None` if
/// already at the boundary.
pub fn move_cell(ipynb_json: &str, idx: usize, delta: isize) -> Option<(String, usize)> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let cells = doc.get_mut("cells")?.as_array_mut()?;
    let target = idx.checked_add_signed(delta)?;
    if idx >= cells.len() || target >= cells.len() || idx == target {
        return None;
    }
    cells.swap(idx, target);
    Some((render(&doc), target))
}

/// Convert cell `idx` to `kind`, normalizing code-only fields (`outputs`,
/// `execution_count`) per nbformat 4.
pub fn change_cell_type(ipynb_json: &str, idx: usize, kind: CellKind) -> Option<String> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let obj = doc
        .get_mut("cells")?
        .as_array_mut()?
        .get_mut(idx)?
        .as_object_mut()?;
    let current = obj
        .get("cell_type")
        .and_then(|v| v.as_str())
        .map(CellKind::from_str);
    if current == Some(kind) {
        return None;
    }
    obj.insert(
        String::from("cell_type"),
        serde_json::Value::String(kind.as_str().to_string()),
    );
    match kind {
        CellKind::Code => {
            // Code cells cannot store attachments. Refuse the conversion
            // until the user moves the embedded files out of the source cell.
            if obj
                .get("attachments")
                .is_some_and(|a| a.as_object().is_none_or(|o| !o.is_empty()))
            {
                return None;
            }
            obj.remove("attachments");
            obj.entry(String::from("execution_count"))
                .or_insert(serde_json::Value::Null);
            obj.entry(String::from("outputs"))
                .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        }
        CellKind::Markdown | CellKind::Raw => {
            obj.remove("execution_count");
            obj.remove("outputs");
        }
    }
    Some(render(&doc))
}

/// Clear `outputs` and `execution_count` on code cell `idx`. Returns `None` if
/// the cell is not a code cell or already has no outputs / count.
pub fn clear_cell_outputs(ipynb_json: &str, idx: usize) -> Option<String> {
    let mut doc: serde_json::Value = parse(ipynb_json)?;
    let cell = doc.get_mut("cells")?.as_array_mut()?.get_mut(idx)?;
    clear_output(cell).then(|| render(&doc))
}

fn clear_output(cell: &mut serde_json::Value) -> bool {
    if cell["cell_type"] != "code"
        || (cell["execution_count"].is_null()
            && cell["outputs"].as_array().is_none_or(Vec::is_empty))
    {
        return false;
    }
    cell["outputs"] = serde_json::json!([]);
    cell["execution_count"] = serde_json::Value::Null;
    true
}

/// Clear `outputs` and `execution_count` on every code cell in the notebook.
pub fn clear_all_outputs(ipynb_json: &str) -> Option<String> {
    let mut doc = parse(ipynb_json)?;
    let mut changed = false;
    for cell in doc.get_mut("cells")?.as_array_mut()? {
        changed |= clear_output(cell);
    }
    changed.then(|| render(&doc))
}

/// Embedded multi-line editor state for editing one notebook cell in place
/// inside the rendered notebook view (#1048).
#[derive(Clone, Debug)]
pub struct NotebookCellEditor {
    pub cell_index: usize,
    /// Stable nbformat 4.5+ cell id when the cell had one at edit start.
    pub cell_id: Option<String>,
    /// Cell count when the editor opened (or last reconciled), used to detect
    /// ambiguous structural shifts in ID-less notebooks.
    pub original_cell_count: usize,
    /// How many cells matched `(kind, original)` when editing started, so
    /// deleting one of two identical cells does not overwrite the survivor.
    pub original_match_count: usize,
    /// True when the backing cell was removed or became ambiguous under a
    /// remote edit; committing re-inserts the draft instead of overwriting a
    /// neighbour.
    pub detached: bool,
    pub kind: CellKind,
    pub lang: Option<LangKind>,
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub selection: Option<((usize, usize), (usize, usize))>,
    undo: Vec<(Vec<String>, usize, usize)>,
    redo: Vec<(Vec<String>, usize, usize)>,
    pub dirty: bool,
    pub original: String,
    /// Dirty state of the JSON itself, including any kernel batch since Enter.
    pub backing_dirty: bool,
    /// Monotonic revision bumped on inline edits so hot-exit sees each change
    /// without bumping the backing buffer's `edit_seq`.
    pub edit_rev: u64,
    /// Timestamp of the latest inline edit for hot-exit settling.
    pub last_edit_at: Option<std::time::Instant>,
    /// The source region in the last render. Only this region changes on a keystroke.
    pub rendered_len: usize,
    pub reveal_caret: bool,
    /// Built line index (inside `MarkdownPreview::lines`) where `lines[0]` of
    /// this cell editor begins, recorded by `notebook::render_with_cells` so
    /// the frame renderer can place the terminal caret at the exact cell.
    pub first_edit_line: usize,
}

fn byte_at_char(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(b, _)| b)
}

impl NotebookCellEditor {
    pub fn from_source(
        cell_index: usize,
        kind: CellKind,
        lang: Option<LangKind>,
        source: &str,
    ) -> Self {
        let lines: Vec<String> = if source.is_empty() {
            vec![String::new()]
        } else {
            source
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
                .collect()
        };
        let last_row = lines.len().saturating_sub(1);
        let last_col = lines.get(last_row).map_or(0, |l| l.chars().count());
        Self {
            cell_index,
            cell_id: None,
            original_cell_count: 0,
            original_match_count: 1,
            detached: false,
            kind,
            lang,
            original: lines.join("\n"),
            rendered_len: lines.len(),
            reveal_caret: true,
            backing_dirty: false,
            edit_rev: 0,
            last_edit_at: None,
            lines,
            cursor_row: last_row,
            cursor_col: last_col,
            selection: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            first_edit_line: 0,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Adjust only the visible window of the source. The surrounding outputs
    /// keep their normal Markdown wrapping, so a long code line never moves the
    /// caret onto a different source line.
    pub fn caret_width(&self) -> usize {
        use unicode_width::UnicodeWidthStr;
        let line = &self.lines[self.cursor_row];
        line[..byte_at_char(line, self.cursor_col)]
            .replace('\t', "    ")
            .width()
    }

    pub fn left_column(&self, width: u16) -> usize {
        self.caret_width()
            .saturating_sub(width.saturating_sub(3) as usize)
    }

    pub fn place_caret(&mut self, row: usize, x: usize, width: u16) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;
        let Some(line) = self.lines.get(row) else {
            return;
        };
        let target = x.saturating_sub(2) + self.left_column(width);
        let mut col = 0;
        let mut at = 0;
        for grapheme in line.graphemes(true) {
            let n = if grapheme == "\t" {
                4
            } else {
                grapheme.width()
            };
            if at + n > target {
                break;
            }
            at += n;
            col += grapheme.chars().count();
        }
        self.cursor_row = row;
        self.cursor_col = col;
        self.selection = None;
    }

    pub fn fit_lines(&self, lines: &mut [Line<'static>], width: u16) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;
        let start = self.left_column(width);
        let end = start + width.saturating_sub(2) as usize;
        for line in lines {
            if start == 0 && line.width() <= width as usize {
                continue;
            }
            let mut x = 0;
            for span in line.spans.iter_mut().skip(1) {
                let mut text = String::new();
                for g in span.content.graphemes(true) {
                    let next = x + g.width();
                    if x >= start && next <= end {
                        text.push_str(g);
                    } else if x < start && next > start {
                        text.push_str(&" ".repeat(next.min(end) - start));
                    }
                    x = next;
                    if x >= end {
                        break;
                    }
                }
                span.content = text.into();
            }
        }
    }

    pub fn normalized_selection(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, h) = self.selection?;
        if a == h {
            return None;
        }
        Some(if a <= h { (a, h) } else { (h, a) })
    }

    pub fn selection_text(&self) -> Option<String> {
        let ((sr, sc), (er, ec)) = self.normalized_selection()?;
        if sr == er {
            let line = self.lines.get(sr)?;
            let sb = byte_at_char(line, sc);
            let eb = byte_at_char(line, ec);
            return Some(line[sb..eb].to_string());
        }
        let mut out = String::new();
        for r in sr..=er.min(self.lines.len().saturating_sub(1)) {
            if r > sr {
                out.push('\n');
            }
            let line = &self.lines[r];
            if r == sr {
                out.push_str(&line[byte_at_char(line, sc)..]);
            } else if r == er {
                out.push_str(&line[..byte_at_char(line, ec)]);
            } else {
                out.push_str(line);
            }
        }
        Some(out)
    }

    fn push_undo(&mut self) {
        // Keep the most recent edit even for an unusually large cell.
        // Bound the older entries by bytes as well as snapshot count.
        let cost = |lines: &[String]| {
            std::mem::size_of_val(lines) + lines.iter().map(String::len).sum::<usize>()
        };
        let mut bytes = cost(&self.lines);
        let keep = self
            .undo
            .iter()
            .rev()
            .take(CELL_UNDO_LIMIT - 1)
            .take_while(|(lines, ..)| {
                bytes = bytes.saturating_add(cost(lines));
                bytes <= CELL_UNDO_BYTES
            })
            .count();
        self.undo.drain(..self.undo.len() - keep);
        self.undo
            .push((self.lines.clone(), self.cursor_row, self.cursor_col));
        self.redo.clear();
    }

    fn delete_selection_in_place(&mut self) -> bool {
        let Some(((sr, sc), (er, ec))) = self.normalized_selection() else {
            self.selection = None;
            return false;
        };
        if sr == er {
            let sb = byte_at_char(&self.lines[sr], sc);
            let eb = byte_at_char(&self.lines[sr], ec);
            self.lines[sr].replace_range(sb..eb, "");
        } else {
            let pb = byte_at_char(&self.lines[sr], sc);
            let sb = byte_at_char(&self.lines[er], ec);
            let suffix = self.lines[er][sb..].to_string();
            self.lines[sr].truncate(pb);
            self.lines[sr].push_str(&suffix);
            self.lines.drain(sr + 1..=er);
        }
        self.cursor_row = sr;
        self.cursor_col = sc;
        self.selection = None;
        true
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.push_undo();
        self.delete_selection_in_place();
        let pieces: Vec<&str> = text
            .split('\n')
            .map(|p| p.strip_suffix('\r').unwrap_or(p))
            .collect();
        let r = self.cursor_row.min(self.lines.len().saturating_sub(1));
        let c = self.cursor_col.min(self.lines[r].chars().count());
        let b = byte_at_char(&self.lines[r], c);
        if pieces.len() == 1 {
            self.lines[r].insert_str(b, pieces[0]);
            self.cursor_row = r;
            self.cursor_col = c + pieces[0].chars().count();
        } else {
            let tail = self.lines[r].split_off(b);
            self.lines[r].push_str(pieces[0]);
            let mut inserted = Vec::with_capacity(pieces.len() - 1);
            for mid in &pieces[1..pieces.len() - 1] {
                inserted.push((*mid).to_string());
            }
            let last_p = *pieces.last().expect("pieces.len() > 1");
            inserted.push(format!("{last_p}{tail}"));
            let added = inserted.len();
            self.lines.splice(r + 1..r + 1, inserted);
            self.cursor_row = r + added;
            self.cursor_col = last_p.chars().count();
        }
        self.dirty = true;
    }

    pub fn insert_newline(&mut self) {
        self.insert_str("\n");
    }

    pub fn backspace(&mut self) -> bool {
        if self.normalized_selection().is_some() {
            self.push_undo();
            self.delete_selection_in_place();
            self.dirty = true;
            return true;
        }
        let r = self.cursor_row.min(self.lines.len().saturating_sub(1));
        let c = self.cursor_col.min(self.lines[r].chars().count());
        if c > 0 {
            self.push_undo();
            let sb = byte_at_char(&self.lines[r], c - 1);
            let eb = byte_at_char(&self.lines[r], c);
            self.lines[r].replace_range(sb..eb, "");
            self.cursor_row = r;
            self.cursor_col = c - 1;
            self.dirty = true;
            true
        } else if r > 0 {
            self.push_undo();
            let cur = self.lines.remove(r);
            let prev_len = self.lines[r - 1].chars().count();
            self.lines[r - 1].push_str(&cur);
            self.cursor_row = r - 1;
            self.cursor_col = prev_len;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.normalized_selection().is_some() {
            self.push_undo();
            self.delete_selection_in_place();
            self.dirty = true;
            return true;
        }
        let r = self.cursor_row.min(self.lines.len().saturating_sub(1));
        let max_c = self.lines[r].chars().count();
        let c = self.cursor_col.min(max_c);
        if c < max_c {
            self.push_undo();
            let sb = byte_at_char(&self.lines[r], c);
            let eb = byte_at_char(&self.lines[r], c + 1);
            self.lines[r].replace_range(sb..eb, "");
            self.dirty = true;
            true
        } else if r + 1 < self.lines.len() {
            self.push_undo();
            let next = self.lines.remove(r + 1);
            self.lines[r].push_str(&next);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn cut_selection(&mut self) -> Option<String> {
        let text = self.selection_text()?;
        if text.is_empty() {
            return None;
        }
        self.push_undo();
        self.delete_selection_in_place();
        self.dirty = true;
        Some(text)
    }

    pub fn select_all(&mut self) {
        let lr = self.lines.len().saturating_sub(1);
        let lc = self.lines.get(lr).map_or(0, |l| l.chars().count());
        self.cursor_row = lr;
        self.cursor_col = lc;
        self.selection = Some(((0, 0), (lr, lc)));
    }

    pub fn move_cursor(&mut self, mv: CellCaretMove, extend: bool) {
        let r = self.cursor_row.min(self.lines.len().saturating_sub(1));
        let len = self.lines[r].chars().count();
        let c = self.cursor_col.min(len);
        let anchor = if extend {
            self.selection.map_or((r, c), |(a, _)| a)
        } else {
            (r, c)
        };
        let (nr, nc) = match mv {
            CellCaretMove::Left => {
                if !extend && let Some((start, _)) = self.normalized_selection() {
                    start
                } else if c > 0 {
                    (r, c - 1)
                } else if r > 0 {
                    (r - 1, self.lines[r - 1].chars().count())
                } else {
                    (0, 0)
                }
            }
            CellCaretMove::Right => {
                if !extend && let Some((_, end)) = self.normalized_selection() {
                    end
                } else if c < len {
                    (r, c + 1)
                } else if r + 1 < self.lines.len() {
                    (r + 1, 0)
                } else {
                    (r, len)
                }
            }
            CellCaretMove::Up => {
                if r > 0 {
                    (r - 1, c.min(self.lines[r - 1].chars().count()))
                } else {
                    (0, c)
                }
            }
            CellCaretMove::Down => {
                if r + 1 < self.lines.len() {
                    (r + 1, c.min(self.lines[r + 1].chars().count()))
                } else {
                    (r, c)
                }
            }
            CellCaretMove::Home => (r, 0),
            CellCaretMove::End => (r, len),
        };
        self.cursor_row = nr;
        self.cursor_col = nc;
        self.selection = if extend && anchor != (nr, nc) {
            Some((anchor, (nr, nc)))
        } else {
            None
        };
    }

    pub fn undo(&mut self) -> bool {
        let Some((lines, row, col)) = self.undo.pop() else {
            return false;
        };
        self.redo
            .push((self.lines.clone(), self.cursor_row, self.cursor_col));
        self.lines = lines;
        self.cursor_row = row;
        self.cursor_col = col;
        self.selection = None;
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some((lines, row, col)) = self.redo.pop() else {
            return false;
        };
        self.undo
            .push((self.lines.clone(), self.cursor_row, self.cursor_col));
        self.lines = lines;
        self.cursor_row = row;
        self.cursor_col = col;
        self.selection = None;
        self.dirty = true;
        true
    }

    /// Render the editable cell's lines inline for `notebook::render_with_cells`,
    /// with syntax highlighting in the cell's language and a crisp editing bar.
    pub fn render_lines(&self, theme: Theme, registry: &mut LangRegistry) -> Vec<Line<'static>> {
        let accent = Style::default()
            .fg(theme.ui(Color::Rgb(0x61, 0xaf, 0xef)))
            .add_modifier(Modifier::BOLD);
        let edit_bg = theme.ui(Color::Rgb(0x22, 0x28, 0x34));
        let sel_bg = theme.selection();
        let text = self.lines.join("\n");
        let per_line = match self.lang {
            Some(kind) => {
                let starts = compute_line_starts(text.as_bytes());
                highlight_text(registry, kind, text.as_bytes(), &starts)
            }
            None => vec![Vec::new(); self.lines.len()],
        };
        let sel = self.normalized_selection();
        let mut out = Vec::with_capacity(self.lines.len() + 1);
        for (row_idx, line) in self.lines.iter().enumerate() {
            let mut spans: Vec<Span<'static>> = vec![Span::styled("▌ ", accent.bg(edit_bg))];
            let hi = per_line.get(row_idx).map(Vec::as_slice).unwrap_or(&[]);
            if line.is_empty() {
                spans.push(Span::styled(" ", Style::default().bg(edit_bg)));
            } else if let Some(((sr, sc), (er, ec))) = sel
                && row_idx >= sr
                && row_idx <= er
            {
                let len_c = line.chars().count();
                let s_c = if row_idx == sr { sc.min(len_c) } else { 0 };
                let e_c = if row_idx == er { ec.min(len_c) } else { len_c };
                let sb = byte_at_char(line, s_c);
                let eb = byte_at_char(line, e_c);
                if sb > 0 {
                    spans.push(Span::styled(
                        line[..sb].to_string(),
                        Style::default().bg(edit_bg),
                    ));
                }
                if eb > sb {
                    spans.push(Span::styled(
                        line[sb..eb].to_string(),
                        Style::default().bg(sel_bg),
                    ));
                }
                if eb < line.len() {
                    spans.push(Span::styled(
                        line[eb..].to_string(),
                        Style::default().bg(edit_bg),
                    ));
                }
            } else if hi.is_empty() {
                spans.push(Span::styled(line.clone(), Style::default().bg(edit_bg)));
            } else {
                let mut at = 0usize;
                for s in hi {
                    let r = s.range();
                    let rs = r.start.min(line.len());
                    let re = r.end.min(line.len());
                    if rs > at {
                        spans.push(Span::styled(
                            line[at..rs].to_string(),
                            Style::default().bg(edit_bg),
                        ));
                    }
                    if re > rs {
                        spans.push(Span::styled(line[rs..re].to_string(), s.style.bg(edit_bg)));
                    }
                    at = at.max(re);
                }
                if at < line.len() {
                    spans.push(Span::styled(
                        line[at..].to_string(),
                        Style::default().bg(edit_bg),
                    ));
                }
            }
            for span in &mut spans {
                if span.content.contains('\t') {
                    span.content = span.content.replace('\t', "    ").into();
                }
            }
            out.push(Line::from(spans));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_nb() -> String {
        serde_json::json!({
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": {"kernelspec": {"language": "python"}},
            "cells": [
                {
                    "cell_type": "markdown",
                    "metadata": {},
                    "source": ["# Title\n", "intro"]
                },
                {
                    "cell_type": "code",
                    "execution_count": 3,
                    "metadata": {},
                    "outputs": [{"output_type": "stream", "name": "stdout", "text": ["6\n"]}],
                    "source": ["x = 1 + 2\n", "print(x * 2)"]
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn set_cell_source_preserves_outputs_and_metadata() {
        let nb = sample_nb();
        let updated = set_cell_source(&nb, 1, "x = 10\nprint(x)").expect("updated");
        assert_eq!(
            cell_info(&parse(&updated).unwrap(), 1),
            Some((CellKind::Code, String::from("x = 10\nprint(x)")))
        );
        let doc: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(doc["cells"][1]["execution_count"], 3);
        assert_eq!(doc["cells"][1]["outputs"].as_array().unwrap().len(), 1);
        assert_eq!(
            doc["cells"][1]["source"],
            serde_json::json!(["x = 10\n", "print(x)"])
        );
    }

    #[test]
    fn notebook_insertion_respects_nbformat_and_protects_attachments() {
        let old = r#"{"nbformat":4,"nbformat_minor":4,"cells":[]}"#;
        let (first, _) = insert_cell(old, 0, CellKind::Code).unwrap();
        assert!(parse(&first).unwrap()["cells"][0].get("id").is_none());
        let new = r#"{"nbformat":4,"nbformat_minor":5,"cells":[]}"#;
        let (first, _) = insert_cell(new, 0, CellKind::Markdown).unwrap();
        let (second, _) = insert_cell(&first, 0, CellKind::Code).unwrap();
        let mut doc = parse(&second).unwrap();
        let cells = doc["cells"].as_array().unwrap();
        let id = cells[0]["id"].as_str().unwrap();
        assert!(!id.is_empty() && id.len() <= 64 && id != cells[1]["id"].as_str().unwrap());
        assert_eq!(second, render(&doc));
        doc["cells"][1]["attachments"] = serde_json::json!({"a.png":{"image/png":"AAA"}});
        assert!(change_cell_type(&render(&doc), 1, CellKind::Code).is_none());
    }

    #[test]
    fn insert_delete_move_change_type_and_clear_outputs_roundtrip() {
        let nb = sample_nb();
        let (nb, idx) = insert_cell(&nb, 1, CellKind::Code).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(cell_count(&nb), Some(3));
        assert_eq!(
            cell_info(&parse(&nb).unwrap(), 1),
            Some((CellKind::Code, String::new()))
        );

        // Move inserted cell down to index 2.
        let (nb, idx) = move_cell(&nb, 1, 1).unwrap();
        assert_eq!(idx, 2);
        // Moving past the end returns None.
        assert!(move_cell(&nb, 2, 1).is_none());

        // Change code cell -> markdown drops outputs & execution_count.
        let nb = change_cell_type(&nb, 1, CellKind::Markdown).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&nb).unwrap();
        assert_eq!(doc["cells"][1]["cell_type"], "markdown");
        assert!(doc["cells"][1].get("outputs").is_none());
        assert!(doc["cells"][1].get("execution_count").is_none());

        // Change back -> code adds execution_count + outputs.
        let nb = change_cell_type(&nb, 1, CellKind::Code).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&nb).unwrap();
        assert_eq!(doc["cells"][1]["cell_type"], "code");
        assert!(doc["cells"][1]["outputs"].is_array());

        // Clear outputs on the original sample.
        let cleared = clear_cell_outputs(&sample_nb(), 1).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&cleared).unwrap();
        assert!(doc["cells"][1]["outputs"].as_array().unwrap().is_empty());
        assert!(doc["cells"][1]["execution_count"].is_null());
        assert!(clear_cell_outputs(&cleared, 1).is_none());

        // Delete cell.
        let (nb, next) = delete_cell(&nb, 2).unwrap();
        assert_eq!(cell_count(&nb), Some(2));
        assert_eq!(next, 1);
    }

    #[test]
    fn cell_editor_editing_selection_undo_and_redo() {
        let mut ed =
            NotebookCellEditor::from_source(0, CellKind::Code, Some(LangKind::Python), "x = 1");
        ed.insert_str(" + 2");
        assert_eq!(ed.text(), "x = 1 + 2");
        ed.insert_newline();
        ed.insert_str("print(x)");
        assert_eq!(ed.text(), "x = 1 + 2\nprint(x)");
        assert!(ed.backspace());
        assert_eq!(ed.text(), "x = 1 + 2\nprint(x");
        assert!(ed.undo());
        assert_eq!(ed.text(), "x = 1 + 2\nprint(x)");
        assert!(ed.redo());
        assert_eq!(ed.text(), "x = 1 + 2\nprint(x");
        ed.select_all();
        assert_eq!(ed.selection_text().as_deref(), Some("x = 1 + 2\nprint(x"));
        ed.insert_str("y = 9");
        assert_eq!(ed.text(), "y = 9");
    }
}

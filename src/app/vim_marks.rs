//! Vim's saved positions follow the text they name: marks, the previous
//! jump and the last Visual selection move when lines are added or removed
//! around them, go when their line does, and come back when that is undone.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::packed_lines::PackedLines;

/// How many positions of removed lines one buffer remembers for undo.
const MAX_REMOVED: usize = 256;

/// The largest changed region compared line by line. In a larger one only
/// positions outside it, or in a region of the same size, are kept.
const MAX_COMPARED_LINES: usize = 20_000;

/// Which text a saved position belongs to: a file, or a tab with no file.
/// A tab's own number is never given to another tab, unlike the number in
/// the name `Untitled-1`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum VimBuffer {
    File(PathBuf),
    Tab(u64),
}

/// A buffer's text when its saved positions were last matched to it.
#[derive(Clone, Debug)]
pub(super) struct MarkText {
    tab: u64,
    edit_seq: u64,
    lines: Arc<PackedLines>,
    /// Positions whose line was removed, with the hash of the text they were
    /// in: undoing the removal brings that exact text back.
    removed: Vec<(u64, Saved, (usize, usize))>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Saved {
    Local(char),
    Global(char),
}

fn text_hash(lines: &PackedLines) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    lines.as_str().hash(&mut hasher);
    hasher.finish()
}

/// Where each old row is after an edit that left the caret on row `caret`.
struct MovedRows {
    /// The changed region: rows before `start` stayed and rows from `old_end`
    /// on moved by the difference to `new_end`.
    start: usize,
    old_end: usize,
    new_end: usize,
    /// Inside the region, the new row of each old one, `None` when it went.
    inside: Vec<Option<usize>>,
}

impl MovedRows {
    fn between(old: &PackedLines, new: &PackedLines, caret: usize) -> Self {
        let shorter = old.len().min(new.len());
        let same = |i: usize| old.get(i) == new.get(i);
        // Among identical lines the caret tells which one was edited, so the
        // unchanged part before it ends there first.
        let mut start = (0..shorter.min(caret)).take_while(|&i| same(i)).count();
        let tail = (0..shorter - start)
            .take_while(|&i| old.get(old.len() - 1 - i) == new.get(new.len() - 1 - i))
            .count();
        while start + tail < shorter && same(start) {
            start += 1;
        }
        let (old_end, new_end) = (old.len() - tail, new.len() - tail);
        let (rows, now) = (old_end - start, new_end - start);
        let inside = if rows == now && (rows <= 1 || rows > MAX_COMPARED_LINES) {
            (start..new_end).map(Some).collect()
        } else if rows.max(now) > MAX_COMPARED_LINES {
            vec![None; rows]
        } else {
            let was: Vec<&str> = (start..old_end).filter_map(|i| old.get(i)).collect();
            let is: Vec<&str> = (start..new_end).filter_map(|i| new.get(i)).collect();
            let mut inside = vec![None; rows];
            // Lines that appeared, by their text: a line that went from one
            // place and appeared at another was moved.
            let mut added: HashMap<&str, Vec<usize>> = HashMap::new();
            for op in similar::capture_diff_slices(similar::Algorithm::Myers, &was, &is) {
                let (from, to) = (op.old_range(), op.new_range());
                if op.tag() == similar::DiffTag::Insert {
                    for new_row in to.clone() {
                        added.entry(is[new_row]).or_default().push(start + new_row);
                    }
                }
                if op.tag() != similar::DiffTag::Delete {
                    for (row, new_row) in from.zip(to) {
                        inside[row] = Some(start + new_row);
                    }
                }
            }
            for (row, new_row) in inside.iter_mut().enumerate() {
                if new_row.is_none()
                    && let Some([at]) = added.get(was[row]).map(Vec::as_slice)
                {
                    *new_row = Some(*at);
                }
            }
            inside
        };
        Self {
            start,
            old_end,
            new_end,
            inside,
        }
    }

    fn row(&self, row: usize) -> Option<usize> {
        if row < self.start {
            Some(row)
        } else if row >= self.old_end {
            Some(row - self.old_end + self.new_end)
        } else {
            self.inside[row - self.start]
        }
    }
}

impl App {
    pub(super) fn vim_buffer(&self) -> VimBuffer {
        match &self.editor.path {
            Some(path) => VimBuffer::File(path.clone()),
            None => VimBuffer::Tab(self.editor.tab_id),
        }
    }

    /// Called before a position in the active buffer is saved.
    pub(super) fn vim_watch_buffer(&mut self) {
        let buffer = self.vim_buffer();
        if self.vim_extra.mark_texts.contains_key(&buffer) {
            return self.vim_follow_edits();
        }
        let text = MarkText {
            tab: self.editor.tab_id,
            edit_seq: self.editor.edit_seq,
            lines: self.editor.packed_text(),
            removed: Vec::new(),
        };
        self.vim_extra.mark_texts.insert(buffer, text);
    }

    /// Move the active buffer's saved positions along with every edit made
    /// since the last call. Does nothing for a buffer that has none.
    pub(super) fn vim_follow_edits(&mut self) {
        if self.vim_extra.mark_texts.is_empty() {
            return;
        }
        let buffer = self.vim_buffer();
        let Some(text) = self.vim_extra.mark_texts.get_mut(&buffer) else {
            return;
        };
        let (tab, edit_seq) = (self.editor.tab_id, self.editor.edit_seq);
        if (text.tab, text.edit_seq) == (tab, edit_seq) {
            return;
        }
        (text.tab, text.edit_seq) = (tab, edit_seq);
        let old = std::mem::replace(&mut text.lines, self.editor.packed_text());
        let new = text.lines.clone();
        let mut removed = std::mem::take(&mut text.removed);
        let moved = MovedRows::between(&old, &new, self.editor.cursor_row);
        let mut gone = Vec::new();
        self.vim_extra
            .local_marks
            .retain(|(of, mark), at| match moved.row(at.0) {
                _ if *of != buffer => true,
                Some(row) => {
                    at.0 = row;
                    true
                }
                None => {
                    gone.push((Saved::Local(*mark), *at));
                    false
                }
            });
        self.vim_extra
            .global_marks
            .retain(|mark, (of, row, col)| match moved.row(*row) {
                _ if *of != buffer => true,
                Some(new_row) => {
                    *row = new_row;
                    true
                }
                None => {
                    gone.push((Saved::Global(*mark), (*row, *col)));
                    false
                }
            });
        if let Some(last) = &mut self.vim_extra.last_visual
            && last.buffer == buffer
        {
            // A selection whose end went is cut to what is left of it.
            let left = |row: usize| moved.row(row).unwrap_or(moved.start);
            last.anchor.0 = left(last.anchor.0);
            last.head.0 = left(last.head.0);
        }
        if !removed.is_empty() {
            let now = text_hash(&new);
            removed.retain(|(hash, saved, at)| {
                if *hash != now {
                    return true;
                }
                // A mark set again since then is the newer one.
                match *saved {
                    Saved::Local(mark) => {
                        self.vim_extra
                            .local_marks
                            .entry((buffer.clone(), mark))
                            .or_insert(*at);
                    }
                    Saved::Global(mark) => {
                        self.vim_extra.global_marks.entry(mark).or_insert((
                            buffer.clone(),
                            at.0,
                            at.1,
                        ));
                    }
                }
                false
            });
        }
        if !gone.is_empty() {
            let was = text_hash(&old);
            removed.extend(gone.into_iter().map(|(saved, at)| (was, saved, at)));
            let extra = removed.len().saturating_sub(MAX_REMOVED);
            removed.drain(..extra);
        }
        if let Some(text) = self.vim_extra.mark_texts.get_mut(&buffer) {
            text.removed = removed;
        }
    }

    /// The active buffer was saved under another name: its saved positions
    /// go with it, and any the file at that name had go away.
    pub(super) fn vim_rename_buffer(&mut self, from: &VimBuffer) {
        let to = self.vim_buffer();
        if *from == to {
            return;
        }
        let state = &mut self.vim_extra;
        let Some(text) = state.mark_texts.remove(from) else {
            return;
        };
        state.mark_texts.insert(to.clone(), text);
        state.local_marks.retain(|(of, _), _| *of != to);
        state.local_marks = std::mem::take(&mut state.local_marks)
            .into_iter()
            .map(|((of, mark), at)| (if of == *from { to.clone() } else { of }, mark, at))
            .map(|(of, mark, at)| ((of, mark), at))
            .collect();
        for (of, _, _) in state.global_marks.values_mut() {
            if of == from {
                *of = to.clone();
            }
        }
        if let Some(last) = &mut state.last_visual
            && last.buffer == *from
        {
            last.buffer = to;
        }
    }
}

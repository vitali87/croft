//! Extended Vim operations on `App`: registers, marks, jump list, scrolling,
//! text objects, indent/case operators, single-key edits (`r`, `J`, `s`, `~`),
//! `%` / `*` / `#` motions, Visual helpers (`vi"`, `o`, `gv`), and extended
//! Ex commands (`:s`, `:%s`, `:g/.../d`, `:noh`, ranges, `:e`, `:w`, `:wa`,
//! `:sp`, `:vs`, `:bn`, `:bp`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::vim_marks::{MarkText, VimBuffer};
use super::*;
use crate::vim::ex::{
    ExAddr, ExCommand, ExRange, parse_ex_command, run_global_delete_on_lines,
    run_substitute_on_lines,
};
use crate::vim::objects::find_text_object;
use crate::vim::{Op, ScrollKind, SearchDir, TextObject, VimMode};

const MAX_UNTITLED_JUMPS: usize = 64;

/// Saved endpoints of the most recent Visual selection for `gv`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VimLastVisual {
    pub(super) buffer: VimBuffer,
    pub(super) anchor: (usize, usize),
    pub(super) head: (usize, usize),
    pub(super) linewise: bool,
    pub(super) blockwise: bool,
}

/// App-side state supporting Vim registers, marks, `gv`, and untitled jumps.
#[derive(Clone, Debug, Default)]
pub(super) struct VimAppState {
    pub(super) repeat: super::vim_repeat::RepeatState,
    /// Kept through the parser's mode transition until the block is applied.
    pub(super) block_anchor: Option<(usize, usize)>,
    pub(super) block_insert: bool,
    /// Register chosen by `"{reg}` for the immediately following action.
    pub(super) active_register: Option<char>,
    /// Named registers (`'a'..='z'`) and the yank register (`'0'`).
    pub(super) registers: HashMap<char, String>,
    /// The registers last filled from a block selection, with that text: such
    /// a register is put as a rectangle for as long as it holds the text.
    block_registers: HashMap<char, String>,
    /// Per-buffer marks (`'a'..='z'` plus `'\''` for the previous jump pos).
    pub(super) local_marks: HashMap<(VimBuffer, char), (usize, usize)>,
    /// Cross-file uppercase marks (`'A'..='Z'`).
    pub(super) global_marks: HashMap<char, (VimBuffer, usize, usize)>,
    /// The text the saved positions of each buffer were last matched to.
    pub(super) mark_texts: HashMap<VimBuffer, MarkText>,
    /// Last visual selection for `gv`.
    pub(super) last_visual: Option<VimLastVisual>,
    /// Fallback jump history when the active buffer has no file path yet.
    pub(super) untitled_jump_back: Vec<(usize, usize)>,
    pub(super) untitled_jump_forward: Vec<(usize, usize)>,
}

#[derive(Clone, Copy)]
pub(super) enum BlockEdit {
    Operate(Op),
    Replace(char),
    Insert(bool),
    Join,
}

fn swap_case_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_lowercase() {
            for up in c.to_uppercase() {
                out.push(up);
            }
        } else if c.is_uppercase() {
            for lo in c.to_lowercase() {
                out.push(lo);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_vim_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_vim_bracket(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}')
}

/// Whether two paths name one file, through links and `..` too.
fn is_same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    a == b
        || matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b))
            if (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

impl App {
    /// Saved marks and endpoints can outlive a reload or a shorter edit.
    /// Keep them inside the active symbol and on a whole grapheme.
    pub(super) fn vim_endpoint(&self, (row, col): (usize, usize)) -> (usize, usize) {
        let point = (row.min(self.editor.lines.len().saturating_sub(1)), col);
        let (row, col) = self.clamp_to_symbol_clip(point);
        let end = self.editor.next_grapheme_col_at(row, col);
        (row, self.editor.prev_grapheme_col_at(row, end))
    }

    pub(super) fn vim_clear_block(&mut self) {
        if self.vim_extra.block_anchor.take().is_some() || self.vim_extra.block_insert {
            self.editor.clear_selection();
            self.editor.collapse_carets();
            self.vim_extra.block_insert = false;
        }
    }

    /// Apply one command to all selected rows in a single undo step.
    /// For `I`, `A` and `c` the existing multi-cursor handler types at the
    /// resulting left or right edges until Escape leaves Insert mode.
    pub(super) fn vim_apply_block(&mut self, edit: BlockEdit) {
        use crate::widgets::editor::{EditorSelection, TextSpanEdit};
        use unicode_segmentation::UnicodeSegmentation;
        let Some(anchor) = self.vim_extra.block_anchor else {
            return;
        };
        let head = self.vim_endpoint((self.editor.cursor_row, self.editor.cursor_col));
        if self.editor.lines.is_empty() {
            self.editor.lines.push(String::new());
        }
        let spans = self.editor.vim_block_rows(self.vim_endpoint(anchor), head);
        self.vim_save_last_visual();
        self.vim_clear_block();
        let (first, col) = spans[0].anchor;
        self.editor.cursor_row = first;
        self.editor.cursor_col = col;
        match edit {
            BlockEdit::Join => return self.vim_join_lines(spans.len()),
            BlockEdit::Operate(op @ (Op::Indent | Op::Dedent)) => {
                return self.vim_operate_lines(op, first, spans.len());
            }
            _ => {}
        }

        let mut edits = Vec::new();
        let mut pieces = Vec::new();
        for span in &spans {
            let (start, end) = (span.anchor, span.head);
            let text: String = self.editor.lines[start.0]
                .chars()
                .skip(start.1)
                .take(end.1 - start.1)
                .collect();
            let new_text = match edit {
                BlockEdit::Replace(ch) => ch.to_string().repeat(text.graphemes(true).count()),
                BlockEdit::Operate(Op::UpperCase) => text.to_uppercase(),
                BlockEdit::Operate(Op::LowerCase) => text.to_lowercase(),
                BlockEdit::Operate(Op::ToggleCase) => swap_case_str(&text),
                BlockEdit::Operate(op @ (Op::Yank | Op::Change | Op::Delete)) => {
                    pieces.push(text);
                    if op == Op::Yank {
                        continue;
                    }
                    String::new()
                }
                _ => continue,
            };
            if start != end {
                edits.push(TextSpanEdit {
                    start,
                    end,
                    new_text,
                    utf16: false,
                });
            }
        }
        if !pieces.is_empty() {
            let yank = matches!(edit, BlockEdit::Operate(Op::Yank));
            let register = self.vim_extra.active_register;
            let text = pieces.join("\n");
            // Appending to an empty register is an ordinary write to it.
            let register = register.map(|r| {
                let held = self.vim_extra.registers.get(&r.to_ascii_lowercase());
                if r.is_ascii_uppercase() && held.is_none_or(String::is_empty) {
                    r.to_ascii_lowercase()
                } else {
                    r
                }
            });
            self.vim_extra.active_register = register;
            self.vim_write_register(&text, yank);
            let mut hold = |register: char| {
                self.vim_extra
                    .block_registers
                    .insert(register, text.clone());
            };
            match register {
                // An append keeps the shape the register had.
                Some('_') | Some('A'..='Z') => {}
                Some('+' | '*' | '"') | None => {
                    hold('"');
                    if yank {
                        hold('0');
                    }
                }
                Some(named) => hold(named),
            }
        }
        self.editor.apply_span_edits(&edits);
        self.editor.cursor_row = first;
        self.editor.cursor_col = col;
        if matches!(edit, BlockEdit::Insert(_) | BlockEdit::Operate(Op::Change)) {
            let at = |s: &EditorSelection| {
                if matches!(edit, BlockEdit::Insert(true)) {
                    s.head
                } else {
                    s.anchor
                }
            };
            self.editor.cursor_col = at(&spans[0]).1;
            self.editor.carets = spans
                .iter()
                .skip(1)
                .map(|span| {
                    let p = at(span);
                    EditorSelection { anchor: p, head: p }
                })
                .collect();
            self.vim_extra.block_insert = true;
            self.status = String::from("-- INSERT --");
        } else {
            self.vim_clamp_normal_col();
            self.status.clear();
        }
        self.editor.ensure_cursor_col_visible();
    }

    /// Store yanked/deleted text into the active Vim register (`"{reg}`), or
    /// into the system clipboard + fallback register when unnamed / `+` / `*`.
    pub(super) fn vim_write_register(&mut self, text: &str, is_yank: bool) -> CopyLanding {
        let reg = self.vim_extra.active_register.take();
        if reg != Some('_') && !reg.is_some_and(|r| r.is_ascii_uppercase()) {
            let key = match reg {
                Some(r) if r.is_ascii_alphabetic() || r == '0' => r.to_ascii_lowercase(),
                _ => '"',
            };
            self.vim_extra.block_registers.remove(&key);
            if key == '"' && is_yank {
                self.vim_extra.block_registers.remove(&'0');
            }
        }
        match reg {
            Some('_') => CopyLanding::Local,
            Some(r) if r.is_ascii_lowercase() => {
                self.vim_extra.registers.insert(r, text.to_string());
                CopyLanding::Local
            }
            Some(r) if r.is_ascii_uppercase() => {
                let key = r.to_ascii_lowercase();
                let held = self.vim_extra.registers.entry(key).or_default();
                match self.vim_extra.block_registers.get_mut(&key) {
                    // A block grows by rows and stays a block.
                    Some(block) if block == held => {
                        held.push('\n');
                        held.push_str(text.strip_suffix('\n').unwrap_or(text));
                        block.clone_from(held);
                    }
                    _ => held.push_str(text),
                }
                CopyLanding::Local
            }
            Some('0') => {
                self.vim_extra.registers.insert('0', text.to_string());
                CopyLanding::Local
            }
            None | Some('"') => {
                if is_yank {
                    self.vim_extra.registers.insert('0', text.to_string());
                }
                self.copy_where_pasted(text)
            }
            Some(_) => self.copy_where_pasted(text),
        }
    }

    /// Read text for `p` / `P` from the active Vim register (`"{reg}`), or
    /// from the clipboard when unnamed / `+` / `*`.
    pub(super) fn vim_read_register(&mut self) -> Result<Option<String>, String> {
        let reg = self.vim_extra.active_register.take();
        match reg {
            Some('_') => Ok(None),
            Some(r) if r.is_ascii_alphabetic() || r == '0' => {
                let key = r.to_ascii_lowercase();
                match self.vim_extra.registers.get(&key) {
                    Some(text) if !text.is_empty() => Ok(Some(text.clone())),
                    _ => Err(format!("Register \"{r} is empty")),
                }
            }
            _ => match self.clipboard_text() {
                None => Err(String::from(
                    "Nothing to paste: the clipboard can't be read",
                )),
                Some(t) if t.is_empty() => {
                    Err(String::from("Nothing to paste: the clipboard is empty"))
                }
                Some(t) => Ok(Some(t)),
            },
        }
    }

    /// Whether `register` still holds `text` as a block selection left it.
    pub(super) fn vim_register_is_block(&self, register: Option<char>, text: &str) -> bool {
        let key = match register {
            Some(r) if r.is_ascii_alphabetic() || r == '0' => r.to_ascii_lowercase(),
            _ => '"',
        };
        self.vim_extra.block_registers.get(&key).map(String::as_str) == Some(text)
    }

    /// Remember the current position before a Vim jump (`G`, `gg`, `{n}G`,
    /// `%`, `/`, `?`, `*`, `#`, marks, `:N`, `:$`) so `Ctrl+O` and `''` can
    /// return here.
    pub(super) fn vim_record_jump(&mut self) {
        let pos = (self.editor.cursor_row, self.editor.cursor_col);
        self.vim_watch_buffer();
        self.vim_extra
            .local_marks
            .insert((self.vim_buffer(), '\''), pos);
        if let Some(loc) = self.current_nav_loc() {
            self.nav.record(loc);
        } else {
            if self.vim_extra.untitled_jump_back.last() != Some(&pos) {
                self.vim_extra.untitled_jump_back.push(pos);
                if self.vim_extra.untitled_jump_back.len() > MAX_UNTITLED_JUMPS {
                    self.vim_extra.untitled_jump_back.remove(0);
                }
            }
            self.vim_extra.untitled_jump_forward.clear();
        }
    }

    pub(super) fn vim_jump_back(&mut self, count: usize) {
        for _ in 0..count.max(1) {
            if self.editor.path.is_some() {
                let changes = self.nav.changes();
                self.nav_back();
                if self.nav.changes() == changes {
                    break;
                }
            } else if let Some((row, col)) = self.vim_extra.untitled_jump_back.pop() {
                let cur = (self.editor.cursor_row, self.editor.cursor_col);
                if self.vim_extra.untitled_jump_forward.last() != Some(&cur) {
                    self.vim_extra.untitled_jump_forward.push(cur);
                }
                let r = row.min(self.editor.lines.len().saturating_sub(1));
                let c = col.min(self.vim_line_len(r));
                self.editor.cursor_row = r;
                self.editor.cursor_col = c;
                self.editor.ensure_cursor_col_visible();
            } else {
                self.status = String::from("No previous location");
                break;
            }
        }
    }

    pub(super) fn vim_jump_forward(&mut self, count: usize) {
        for _ in 0..count.max(1) {
            if self.editor.path.is_some() {
                let changes = self.nav.changes();
                self.nav_forward();
                if self.nav.changes() == changes {
                    break;
                }
            } else if let Some((row, col)) = self.vim_extra.untitled_jump_forward.pop() {
                let cur = (self.editor.cursor_row, self.editor.cursor_col);
                if self.vim_extra.untitled_jump_back.last() != Some(&cur) {
                    self.vim_extra.untitled_jump_back.push(cur);
                }
                let r = row.min(self.editor.lines.len().saturating_sub(1));
                let c = col.min(self.vim_line_len(r));
                self.editor.cursor_row = r;
                self.editor.cursor_col = c;
                self.editor.ensure_cursor_col_visible();
            } else {
                self.status = String::from("No forward location");
                break;
            }
        }
    }

    /// Record mark `m{a-zA-Z}` at the active cursor position.
    pub(super) fn vim_set_mark(&mut self, mark: char) {
        self.vim_watch_buffer();
        let pos = (self.editor.cursor_row, self.editor.cursor_col);
        if mark.is_ascii_uppercase() {
            self.vim_extra
                .global_marks
                .insert(mark, (self.vim_buffer(), pos.0, pos.1));
        } else {
            self.vim_extra
                .local_marks
                .insert((self.vim_buffer(), mark), pos);
        }
    }

    /// Look up a mark in the current buffer (without moving). Returns `None`
    /// if the mark is unset or points to a different file.
    pub(super) fn vim_lookup_local_mark(&self, mark: char) -> Option<(usize, usize)> {
        let key = if mark == '`' { '\'' } else { mark };
        if key.is_ascii_uppercase() {
            let (buffer, row, col) = self.vim_extra.global_marks.get(&key)?;
            if *buffer == self.vim_buffer() {
                let r = (*row).min(self.editor.lines.len().saturating_sub(1));
                let c = (*col).min(self.vim_line_len(r));
                return Some((r, c));
            }
            return None;
        }
        let &(row, col) = self.vim_extra.local_marks.get(&(self.vim_buffer(), key))?;
        let r = row.min(self.editor.lines.len().saturating_sub(1));
        let c = col.min(self.vim_line_len(r));
        Some((r, c))
    }

    /// Jump to mark `'{mark}` (linewise first non-blank) or `` `{mark} ``
    /// (exact position), recording the previous position for `''` / `Ctrl+O`.
    pub(super) fn vim_goto_mark(&mut self, mark: char, linewise: bool) -> bool {
        let key = if mark == '`' { '\'' } else { mark };
        if key.is_ascii_uppercase() {
            let Some((buffer, row, col)) = self.vim_extra.global_marks.get(&key).cloned() else {
                self.status = format!("Mark '{mark}' not set");
                return false;
            };
            if matches!(buffer, VimBuffer::Tab(_)) && buffer != self.vim_buffer() {
                self.status = format!("Mark '{mark}' belongs to another untitled buffer");
                return false;
            }
            self.vim_record_jump();
            if let VimBuffer::File(p) = buffer
                && self.editor.path.as_deref() != Some(p.as_path())
            {
                let target_col = if linewise { 0 } else { col };
                if let Err(e) = self.open_at(&p, row, target_col) {
                    self.status = format!("Mark '{mark}' failed: {e}");
                    return false;
                }
                if linewise {
                    self.editor.cursor_col = self.vim_first_non_blank(self.editor.cursor_row);
                }
                return true;
            }
            let r = row.min(self.editor.lines.len().saturating_sub(1));
            self.editor.cursor_row = r;
            self.editor.cursor_col = if linewise {
                self.vim_first_non_blank(r)
            } else {
                col.min(self.vim_line_len(r))
            };
            self.editor.ensure_cursor_col_visible();
            return true;
        }

        let Some((row, col)) = self.vim_lookup_local_mark(key) else {
            self.status = format!("Mark '{mark}' not set");
            return false;
        };
        self.vim_record_jump();
        self.editor.cursor_row = row;
        self.editor.cursor_col = if linewise {
            self.vim_first_non_blank(row)
        } else {
            col
        };
        self.editor.ensure_cursor_col_visible();
        true
    }

    /// Vim `%` motion: if cursor sits on a bracket, jump to its match;
    /// otherwise scan forward on the current line for the next bracket and
    /// jump to its match. Returns `true` when the cursor moved.
    pub(super) fn vim_jump_matching_bracket(&mut self, record_jump: bool) -> bool {
        let orig = (self.editor.cursor_row, self.editor.cursor_col);
        let Some(line) = self.editor.lines.get(orig.0) else {
            return false;
        };
        let chars: Vec<char> = line.chars().collect();
        let on_bracket = chars.get(orig.1).copied().is_some_and(is_vim_bracket);
        if !on_bracket {
            let Some(next_col) = (orig.1 + 1..chars.len()).find(|&i| is_vim_bracket(chars[i]))
            else {
                return false;
            };
            self.editor.cursor_col = next_col;
        }
        if self.editor.jump_to_matching_bracket() {
            if record_jump {
                let landed = (self.editor.cursor_row, self.editor.cursor_col);
                self.editor.cursor_row = orig.0;
                self.editor.cursor_col = orig.1;
                self.vim_record_jump();
                self.editor.cursor_row = landed.0;
                self.editor.cursor_col = landed.1;
            }
            true
        } else {
            self.editor.cursor_row = orig.0;
            self.editor.cursor_col = orig.1;
            false
        }
    }

    /// `*` / `#`: search forward or backward for the whole word under (or
    /// next after) the cursor, updating Vim's last search for `n`/`N`.
    pub(super) fn vim_search_word_under_cursor(&mut self, dir: SearchDir, count: usize) {
        let row = self.editor.cursor_row;
        let col = self.editor.cursor_col;
        let word = self
            .editor
            .word_at(row, col)
            .and_then(|(s, e)| {
                let line = self.editor.lines.get(row)?;
                let w: String = line.chars().skip(s).take(e.saturating_sub(s)).collect();
                if w.chars().all(is_vim_word_char) && !w.is_empty() {
                    Some(w)
                } else {
                    None
                }
            })
            .or_else(|| {
                let line = self.editor.lines.get(row)?;
                let chars: Vec<char> = line.chars().collect();
                let start = (col..chars.len()).find(|&i| is_vim_word_char(chars[i]))?;
                let mut end = start + 1;
                while end < chars.len() && is_vim_word_char(chars[end]) {
                    end += 1;
                }
                Some(chars[start..end].iter().collect())
            });
        let Some(word) = word else {
            self.status = String::from("No word under cursor");
            return;
        };
        // Reuse Vim's regex search so counts, repeated searches and
        // wraparound have the same semantics as /\<word\> (#1043).
        let pattern = format!(r"\<{word}\>");
        self.vim.set_last_search(dir, pattern.clone());
        self.vim_search(dir, &pattern, count, None);
    }

    /// Indent or dedent inclusive lines `first..=last` (already clamped to any
    /// symbol tab clip) in one undo step, landing on the first non-blank.
    pub(super) fn vim_indent_lines(&mut self, first: usize, last: usize, indent: bool) {
        let n = last + 1 - first;
        let last_len = self.vim_line_len(last);
        self.editor.cursor_row = first;
        self.editor.cursor_col = 0;
        if first < last {
            self.editor.selection = Some(crate::widgets::editor::EditorSelection {
                anchor: (first, 0),
                head: (last, last_len),
            });
        } else {
            self.editor.clear_selection();
        }
        if indent {
            self.editor.indent_lines();
        } else {
            self.editor.dedent_lines();
        }
        self.editor.clear_selection();
        self.editor.cursor_row = first;
        self.editor.cursor_col = self.vim_first_non_blank(first);
        self.editor.ensure_cursor_col_visible();
        self.status = if indent {
            format!("Indented {n} line(s)")
        } else {
            format!("Dedented {n} line(s)")
        };
    }

    /// Transform case (`gU`/`gu`/`g~` or Visual `U`/`u`/`~`) over the current
    /// editor selection, leaving the cursor at `start` with no selection.
    pub(super) fn vim_transform_case_selection(&mut self, op: Op, start: (usize, usize)) {
        match op {
            Op::UpperCase => self
                .editor
                .transform_selection_case(crate::widgets::editor::CaseTransform::Upper),
            Op::LowerCase => self
                .editor
                .transform_selection_case(crate::widgets::editor::CaseTransform::Lower),
            Op::ToggleCase => {
                let text = self.editor.selection_text();
                if !text.is_empty() {
                    let swapped = swap_case_str(&text);
                    self.editor.begin_undo_group();
                    self.editor.delete_selection();
                    self.editor.insert_str(&swapped);
                    self.editor.end_undo_group();
                }
            }
            _ => return,
        }
        self.editor.clear_selection();
        self.editor.cursor_row = start.0.min(self.editor.lines.len().saturating_sub(1));
        self.editor.cursor_col = start.1.min(self.vim_line_len(self.editor.cursor_row));
        self.editor.ensure_cursor_col_visible();
    }

    /// Resolve a Vim text object (`iw`, `i"`, `a(`, `ip`, `it`, ...) and apply
    /// `op` to it.
    pub(super) fn vim_operate_textobject(&mut self, op: Op, obj: TextObject, count: usize) {
        let row = self.editor.cursor_row;
        let col = self.editor.cursor_col;
        let Some(span) = find_text_object(&self.editor.lines, row, col, obj, count) else {
            // Do not enter Insert mode or keep an open undo group when the
            // target object does not exist (e.g. `ci"` on a line with no `"`).
            self.end_vim_undo_groups();
            self.vim_extra.active_register = None;
            self.status = String::from("Vim text object not found");
            return;
        };
        if span.linewise {
            self.vim_operate_lines(op, span.start.0, span.end.0 + 1 - span.start.0);
            return;
        }
        let start = self.clamp_to_symbol_clip(span.start);
        let end = self.clamp_to_symbol_clip(span.end);
        if start == end {
            self.vim_extra.active_register = None;
            if op == Op::Change && span.start == start {
                self.editor.cursor_row = start.0;
                self.editor.cursor_col = start.1;
                self.editor.ensure_cursor_col_visible();
                self.vim.enter_insert_mode();
                self.status = String::from("-- INSERT --");
            } else {
                self.end_vim_undo_groups();
                self.vim_extra.active_register = None;
            }
            return;
        }
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: start,
            head: end,
        });
        self.vim_apply_operator_to_selection(op, start);
    }

    /// `r{ch}` / `{count}r{ch}` in Normal mode: replace `count` chars starting
    /// at the cursor without entering Insert mode.
    pub(super) fn vim_replace_char(&mut self, ch: char, count: usize) {
        let n = count.max(1);
        let row = self.editor.cursor_row;
        let col = self.editor.cursor_col;
        let len = self.vim_line_len(row);
        let (end, steps) = self.editor.next_grapheme_col_n_at(row, col, n, len);
        if steps < n {
            return;
        }
        let replacement: String = std::iter::repeat_n(ch, n).collect();
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: (row, col),
            head: (row, end),
        });
        self.editor.begin_undo_group();
        self.editor.delete_selection();
        self.editor.insert_str(&replacement);
        self.editor.end_undo_group();
        self.editor.clear_selection();
        self.editor.cursor_row = row;
        self.editor.cursor_col = col + n - 1;
        self.editor.ensure_cursor_col_visible();
    }

    /// Visual `r{ch}`: replace every non-newline character in the active
    /// selection with `ch` in one undo step, then return to Normal mode.
    pub(super) fn vim_visual_replace_char(&mut self, ch: char) {
        self.vim_save_last_visual();
        let Some(sel) = self.editor.selection else {
            self.vim_visual_line = false;
            return;
        };
        let ((sr, sc), (er, ec)) = sel.normalised();
        let (start, end) = if self.vim_visual_line {
            ((sr, 0), (er, self.vim_line_len(er)))
        } else {
            // Visual selections already include the entire final grapheme.
            ((sr, sc), (er, ec))
        };
        let start = self.clamp_to_symbol_clip(start);
        let end = self.clamp_to_symbol_clip(end);
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: start,
            head: end,
        });
        let text = self.editor.selection_text();
        if !text.is_empty() {
            use unicode_segmentation::UnicodeSegmentation;
            let replaced: String = text
                .graphemes(true)
                .map(|g| if g == "\n" { '\n' } else { ch })
                .collect();
            self.editor.begin_undo_group();
            self.editor.delete_selection();
            self.editor.insert_str(&replaced);
            self.editor.end_undo_group();
        }
        self.editor.clear_selection();
        self.editor.cursor_row = start.0;
        self.editor.cursor_col = start.1;
        self.editor.ensure_cursor_col_visible();
        self.vim_visual_line = false;
        self.status.clear();
    }

    /// `J` / `{count}J` in Normal mode: join `count.max(2)` lines in one undo
    /// step (`J` and `2J` join 2 lines, `3J` joins 3 lines).
    pub(super) fn vim_join_lines(&mut self, count: usize) {
        let row = self.editor.cursor_row;
        let hi = self
            .editor
            .symbol_clip()
            .map_or(self.editor.lines.len(), |(_, e)| e);
        let n_lines = count.max(2);
        let last = row.saturating_add(n_lines - 1).min(hi.saturating_sub(1));
        if last <= row {
            return;
        }
        // Vim includes the last row even when it is empty. Keep existing
        // trailing blanks, use two spaces after sentence punctuation, and
        // leave the caret where the final line was joined.
        let mut joined = self.editor.lines[row].clone();
        let mut seam = 0;
        for (i, line) in self.editor.lines[row + 1..=last].iter().enumerate() {
            let piece = line.trim_start_matches([' ', '\t']);
            if row + 1 + i == last {
                seam = joined.chars().count();
            }
            if !joined.is_empty()
                && !piece.is_empty()
                && !piece.starts_with(')')
                && !joined.ends_with([' ', '\t'])
            {
                if joined.ends_with(['.', '?', '!']) {
                    joined.push(' ');
                }
                joined.push(' ');
            }
            joined.push_str(piece);
        }
        let end = (last, self.vim_line_len(last));
        self.editor.clear_selection();
        self.editor
            .apply_span_edits(&[crate::widgets::editor::TextSpanEdit {
                start: (row, 0),
                end,
                new_text: joined,
                utf16: false,
            }]);
        self.editor.cursor_row = row;
        self.editor.cursor_col = seam;
        self.vim_clamp_normal_col();
        self.editor.ensure_cursor_col_visible();
    }

    /// Join all the lines selected in Visual mode.
    pub(super) fn vim_visual_join_lines(&mut self) {
        self.vim_save_last_visual();
        self.vim_visual_line = false;
        if let Some(sel) = self.editor.selection {
            let ((first, _), (last, _)) = sel.normalised();
            self.editor.clear_selection();
            self.editor.cursor_row = first;
            self.vim_join_lines(last + 1 - first);
        }
        self.status.clear();
    }

    /// `s` / `{count}s`: delete `count` chars on the current line into the
    /// active register and enter Insert mode (inside the active undo group).
    pub(super) fn vim_substitute_chars(&mut self, count: usize) {
        let row = self.editor.cursor_row;
        if let Some(line) = self.editor.lines.get(row) {
            let chars: Vec<char> = line.chars().collect();
            let col = self.editor.cursor_col;
            let (end, _) = self
                .editor
                .next_grapheme_col_n_at(row, col, count.max(1), chars.len());
            if col < end {
                let deleted: String = chars[col..end].iter().collect();
                self.vim_write_register(&deleted, false);
                self.editor.selection = Some(crate::widgets::editor::EditorSelection {
                    anchor: (row, col),
                    head: (row, end),
                });
                self.editor.delete_selection();
            } else {
                self.vim_extra.active_register = None;
            }
        }
        self.status = String::from("-- INSERT --");
    }

    /// `~` / `{count}~` in Normal mode: toggle case of `count` chars under
    /// cursor and advance cursor across them.
    pub(super) fn vim_swap_case_chars(&mut self, count: usize) {
        let row = self.editor.cursor_row;
        let col = self.editor.cursor_col;
        let len = self.vim_line_len(row);
        if col >= len {
            return;
        }
        let (end, _) = self
            .editor
            .next_grapheme_col_n_at(row, col, count.max(1), len);
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: (row, col),
            head: (row, end),
        });
        let text = self.editor.selection_text();
        if !text.is_empty() {
            let swapped = swap_case_str(&text);
            self.editor.begin_undo_group();
            self.editor.delete_selection();
            self.editor.insert_str(&swapped);
            self.editor.end_undo_group();
        }
        self.editor.clear_selection();
        self.editor.cursor_row = row;
        self.vim_clamp_normal_col();
        self.editor.ensure_cursor_col_visible();
    }

    /// Save the current Visual selection so `gv` can reselect it later.
    pub(super) fn vim_save_last_visual(&mut self) {
        self.vim_watch_buffer();
        if let Some(anchor) = self.vim.visual_anchor().or(self.vim_extra.block_anchor) {
            self.vim_extra.last_visual = Some(VimLastVisual {
                buffer: self.vim_buffer(),
                anchor,
                head: (self.editor.cursor_row, self.editor.cursor_col),
                linewise: self.vim_visual_line,
                blockwise: self.vim_extra.block_anchor.is_some(),
            });
        } else if let Some(sel) = self.editor.selection {
            self.vim_extra.last_visual = Some(VimLastVisual {
                buffer: self.vim_buffer(),
                anchor: if sel.anchor > sel.head {
                    (
                        sel.anchor.0,
                        self.editor.prev_grapheme_col_at(sel.anchor.0, sel.anchor.1),
                    )
                } else if self.vim_visual_line && self.editor.cursor_row == sel.anchor.0 {
                    sel.head
                } else {
                    sel.anchor
                },
                head: (self.editor.cursor_row, self.editor.cursor_col),
                linewise: self.vim_visual_line,
                blockwise: self.vim_extra.block_anchor.is_some(),
            });
        }
    }

    /// `vi"` / `va(` / `vip` / `vit` / ...: select a text object in Visual
    /// mode.
    pub(super) fn vim_visual_select_object(&mut self, obj: TextObject, count: usize) {
        let row = self.editor.cursor_row;
        let col = self.editor.cursor_col;
        let Some(span) = find_text_object(&self.editor.lines, row, col, obj, count) else {
            self.status = String::from("Vim text object not found");
            return;
        };
        if span.linewise {
            self.vim_visual_line = true;
            self.vim
                .set_visual_mode(VimMode::VisualLine, (span.start.0, 0));
            self.editor.cursor_row = span.end.0;
            self.editor.cursor_col = span.end.1;
            self.vim_sync_visual_selection();
            self.status = String::from("-- VISUAL LINE --");
            return;
        }
        if span.start >= span.end {
            return;
        }
        let head = if span.end.1 > 0 {
            (
                span.end.0,
                self.editor.prev_grapheme_col_at(span.end.0, span.end.1),
            )
        } else if span.end.0 > span.start.0 {
            (span.end.0 - 1, self.vim_line_len(span.end.0 - 1))
        } else {
            span.start
        };
        self.vim_visual_line = false;
        self.vim.set_visual_mode(VimMode::Visual, span.start);
        self.editor.cursor_row = head.0;
        self.editor.cursor_col = head.1;
        self.vim_sync_visual_selection();
        self.editor.ensure_cursor_col_visible();
        self.status = String::from("-- VISUAL --");
    }

    /// Visual `o`: swap anchor and cursor end of the active visual selection.
    pub(super) fn vim_visual_swap_ends(&mut self) {
        let Some(anchor) = self.vim.visual_anchor() else {
            return;
        };
        let head = (self.editor.cursor_row, self.editor.cursor_col);
        self.vim.set_visual_anchor(head.0, head.1);
        let anchor = self.vim_endpoint(anchor);
        self.editor.cursor_row = anchor.0;
        self.editor.cursor_col = anchor.1;
        self.vim_sync_visual_selection();
        self.editor.ensure_cursor_col_visible();
    }

    /// `gv`: re-enter Visual / VisualLine with the previous selection bounds.
    pub(super) fn vim_reselect_visual(&mut self) {
        let Some(last) = self
            .vim_extra
            .last_visual
            .clone()
            .filter(|v| v.buffer == self.vim_buffer())
        else {
            self.status = String::from("No previous Visual selection in this buffer");
            return;
        };
        let (ar, ac) = self.vim_endpoint(last.anchor);
        let (hr, hc) = self.vim_endpoint(last.head);
        self.vim_visual_line = last.linewise;
        let mode = if last.linewise {
            VimMode::VisualLine
        } else if last.blockwise {
            VimMode::VisualBlock
        } else {
            VimMode::Visual
        };
        self.vim.set_visual_mode(mode, (ar, ac));
        self.editor.cursor_row = hr;
        self.editor.cursor_col = hc;
        self.vim_sync_visual_selection();
        self.editor.ensure_cursor_col_visible();
        self.status = String::from(if last.blockwise {
            "-- VISUAL BLOCK --"
        } else if last.linewise {
            "-- VISUAL LINE --"
        } else {
            "-- VISUAL --"
        });
    }

    /// Vim `Ctrl+D/U/F/B/E/Y` scrolling commands.
    pub(super) fn vim_scroll(&mut self, kind: ScrollKind, count: usize) {
        let n = count.clamp(1, self.editor.lines.len().max(1));
        let page = self.editor.page_size().max(1);
        let half = (page / 2).max(1);
        let last_row = self.editor.lines.len().saturating_sub(1);
        match kind {
            ScrollKind::HalfPageDown | ScrollKind::HalfPageUp => {
                let delta = if n == 1 { half } else { n };
                // The viewport scroll already brings an off-screen caret
                // back into view. Move from the original row exactly once.
                let (row, col) = (self.editor.cursor_row, self.editor.cursor_col);
                let target = if kind == ScrollKind::HalfPageDown {
                    self.editor.scroll_down(delta);
                    row.saturating_add(delta).min(last_row)
                } else {
                    self.editor.scroll_up(delta);
                    row.saturating_sub(delta)
                };
                let (r, c) = self.vim_endpoint((target, col));
                self.editor.cursor_row = r;
                self.editor.cursor_col = c;
                self.editor.ensure_cursor_col_visible();
            }
            ScrollKind::PageDown | ScrollKind::PageUp => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.scroll);
                    if kind == ScrollKind::PageDown {
                        self.editor.page_down_one_screen();
                    } else {
                        self.editor.page_up_one_screen();
                    }
                    if before == (self.editor.cursor_row, self.editor.scroll) {
                        break;
                    }
                }
            }
            ScrollKind::LineDown => {
                self.editor.scroll_down(n);
                if self.editor.cursor_row < self.editor.scroll {
                    self.editor.cursor_row = self.editor.scroll.min(last_row);
                    self.editor.cursor_col = self
                        .editor
                        .cursor_col
                        .min(self.vim_line_len(self.editor.cursor_row));
                }
            }
            ScrollKind::LineUp => {
                self.editor.scroll_up(n);
                let bottom = (self.editor.scroll + page.saturating_sub(1)).min(last_row);
                if self.editor.cursor_row > bottom {
                    self.editor.cursor_row = bottom;
                    self.editor.cursor_col = self
                        .editor
                        .cursor_col
                        .min(self.vim_line_len(self.editor.cursor_row));
                }
            }
        }
        self.vim_clamp_normal_col();
        self.vim_sync_visual_selection();
    }

    fn resolve_ex_addr(&self, addr: ExAddr) -> Result<usize, String> {
        let last = self.editor.lines.len().saturating_sub(1);
        match addr {
            ExAddr::Current => Ok(self.editor.cursor_row.min(last)),
            ExAddr::Last => Ok(last),
            ExAddr::Line(n) => Ok(n.saturating_sub(1).min(last)),
            ExAddr::Mark(m) => self
                .vim_lookup_local_mark(m)
                .map(|(r, _)| r)
                .ok_or_else(|| format!("Mark '{m}' not set")),
        }
    }

    fn resolve_ex_range(
        &self,
        range: Option<ExRange>,
        default_whole_file: bool,
    ) -> Result<(usize, usize), String> {
        let (lo, hi) = self
            .editor
            .symbol_clip()
            .unwrap_or((0, self.editor.lines.len().max(1)));
        let max_row = hi.saturating_sub(1);
        let (a, b) = match range {
            Some(r) => {
                if [r.start, r.end]
                    .into_iter()
                    .any(|addr| matches!(addr, ExAddr::Line(n) if n > self.editor.lines.len()))
                {
                    return Err(String::from("Invalid Vim range"));
                }
                (self.resolve_ex_addr(r.start)?, self.resolve_ex_addr(r.end)?)
            }
            None if default_whole_file => (lo, max_row),
            None => (self.editor.cursor_row, self.editor.cursor_row),
        };
        // An invalid range must never silently target the nearest line.
        if a > b || b < lo || a > max_row {
            return Err(String::from("Invalid Vim range"));
        }
        Ok((a.max(lo), b.min(max_row)))
    }

    fn resolve_ex_path(&self, raw: &str, prefer_active_parent: bool) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            return p.to_path_buf();
        }
        if prefer_active_parent
            && let Some(parent) = self.editor.path.as_deref().and_then(Path::parent)
        {
            return parent.join(p);
        }
        let ws = self.workspace_root().join(p);
        if ws.exists() {
            return ws;
        }
        if let Some(parent) = self.editor.path.as_deref().and_then(Path::parent) {
            let beside = parent.join(p);
            if beside.exists() {
                return beside;
            }
        }
        ws
    }

    /// Execute a parsed Ex command (called from `App::vim_run_ex`).
    pub(super) fn vim_run_ex_extended(&mut self, cmd: &str) {
        match parse_ex_command(cmd) {
            ExCommand::Goto(addr) => match self.resolve_ex_addr(addr) {
                Ok(row) => {
                    self.vim_record_jump();
                    self.editor.goto_line(row + 1);
                }
                Err(e) => self.status = e,
            },
            ExCommand::Write { path: None, .. } => self.save(),
            ExCommand::Write {
                path: Some(raw),
                force,
            } => {
                let target = self.resolve_ex_path(&raw, true);
                // The tab's own file, by any name: an ordinary save, which
                // stops when someone else changed it on disk.
                if self
                    .editor
                    .path
                    .as_deref()
                    .is_some_and(|own| is_same_file(own, &target))
                {
                    self.force_save_armed |= force && !self.owner_saves_active_file();
                    self.save();
                    return;
                }
                if !force && target.exists() {
                    self.status = format!("{raw} exists (add ! to override)");
                    return;
                }
                if let Err(e) = self.save_as(&target) {
                    self.status = e;
                }
            }
            ExCommand::WriteAll => self.save_all(),
            ExCommand::Quit { force: false } => {
                self.request_close_tab(self.editor.active_index());
            }
            ExCommand::Quit { force: true } => {
                // vim's `!` is the answer to "discard the changes?" given up
                // front, so `:q!` never asks (#862).
                self.close_tab_now(self.editor.active_index());
            }
            ExCommand::WriteQuit { .. } => {
                self.save();
                // A save that did not land (a disk conflict, a format still
                // running) leaves the tab dirty, and the close asks.
                self.request_close_tab(self.editor.active_index());
            }
            ExCommand::QuitAll { force: false } => {
                self.guard_unsaved(UnsavedExit::Quit);
            }
            ExCommand::QuitAll { force: true } => {
                self.clear_hot_exit();
                self.quit = true;
            }
            ExCommand::Edit { path: None, .. } => {
                self.open_file_finder();
            }
            ExCommand::Edit {
                path: Some(raw), ..
            } => {
                let target = self.resolve_ex_path(&raw, false);
                self.vim_record_jump();
                let pinned = self.keep_preview_open_for_navigation_to(&target);
                if let Err(e) = self.open_at(&target, 0, 0) {
                    self.restore_preview_after_failed_navigation(pinned);
                    self.status = format!("Cannot open {raw}: {e}");
                }
            }
            ExCommand::Split { vertical: false } => {
                self.split_editor_dir(editor_layout::SplitDir::Vertical, true);
            }
            ExCommand::Split { vertical: true } => {
                self.split_editor();
            }
            ExCommand::BufNext => {
                let n = self.editor.tab_count();
                if n > 1 {
                    let next = (self.editor.active_index() + 1) % n;
                    self.editor.select(next);
                }
            }
            ExCommand::BufPrev => {
                let n = self.editor.tab_count();
                if n > 1 {
                    let prev = (self.editor.active_index() + n - 1) % n;
                    self.editor.select(prev);
                }
            }
            ExCommand::Set(options) => self.vim_set_options(&options),
            ExCommand::NoHighlight => {
                self.editor
                    .set_search_highlight(None, crate::search::SearchOpts::default());
                self.editor.active_search_match = None;
                self.status.clear();
            }
            ExCommand::Delete { range } => match self.resolve_ex_range(range, false) {
                Ok((first, last)) => {
                    self.vim_operate_lines(Op::Delete, first, last + 1 - first);
                }
                Err(e) => self.status = e,
            },
            ExCommand::Substitute {
                range,
                pattern,
                replacement,
                global,
                ignore_case,
                count_only,
            } => {
                let (first, last) = match self.resolve_ex_range(range, false) {
                    Ok(r) => r,
                    Err(e) => {
                        self.status = e;
                        return;
                    }
                };
                let pat = if pattern.is_empty() {
                    match self.vim.last_search_pattern() {
                        Some(prev) => prev.to_string(),
                        None => {
                            self.status = String::from("No previous search pattern");
                            return;
                        }
                    }
                } else {
                    pattern
                };
                let result = run_substitute_on_lines(
                    &self.editor.lines,
                    first,
                    last,
                    &pat,
                    &replacement,
                    global,
                    ignore_case,
                );
                if result.is_ok() {
                    self.vim.set_last_search(SearchDir::Forward, pat.clone());
                }
                match result {
                    Ok(outcome) if outcome.replacements == 0 => {
                        self.status = format!("Pattern not found: {pat}");
                    }
                    Ok(outcome) if count_only => {
                        self.status = format!(
                            "{} match(es) on {} line(s)",
                            outcome.replacements, outcome.touched_lines
                        );
                    }
                    Ok(outcome) => {
                        let reps = outcome.replacements;
                        let touched = outcome.touched_lines;
                        if outcome.lines != self.editor.lines {
                            self.editor.replace_all_lines(outcome.lines);
                            self.vim_clamp_normal_col();
                        }
                        self.status = format!("{reps} substitution(s) on {touched} line(s)");
                    }
                    Err(e) => self.status = e,
                }
            }
            ExCommand::GlobalDelete {
                range,
                pattern,
                invert,
            } => {
                let (first, last) = match self.resolve_ex_range(range, true) {
                    Ok(r) => r,
                    Err(e) => {
                        self.status = e;
                        return;
                    }
                };
                let pat = if pattern.is_empty() {
                    match self.vim.last_search_pattern() {
                        Some(prev) => prev.to_string(),
                        None => {
                            self.status = String::from("No previous search pattern");
                            return;
                        }
                    }
                } else {
                    pattern
                };
                let result =
                    run_global_delete_on_lines(&self.editor.lines, first, last, &pat, invert);
                if result.is_ok() {
                    self.vim.set_last_search(SearchDir::Forward, pat.clone());
                }
                match result {
                    Ok((_, 0)) => self.status = format!("Pattern not found: {pat}"),
                    Ok((new_lines, deleted)) => {
                        self.editor.replace_all_lines(new_lines);
                        self.vim_clamp_normal_col();
                        self.status = format!("{deleted} line(s) deleted");
                    }
                    Err(e) => self.status = e,
                }
            }
            ExCommand::Unknown(other) => {
                self.status = format!("Unknown command: {other}");
            }
        }
    }

    /// Apply supported `:set` options for this session. Validate the complete
    /// command before changing any setting so a typo leaves the view intact.
    fn vim_set_options(&mut self, options: &str) {
        use crate::widgets::editor::LineNumbers;
        let mut numbers = self.line_numbers;
        let original = self.editor.indent_style();
        let mut indent = original;
        let mut wrap = self.editor.wrap_enabled();
        for option in options.split_whitespace() {
            match option {
                "nu" | "number" | "nornu" | "norelativenumber" => numbers = LineNumbers::On,
                "nonu" | "nonumber" => numbers = LineNumbers::Off,
                "rnu" | "relativenumber" => numbers = LineNumbers::Relative,
                "et" | "expandtab" => indent.use_spaces = true,
                "noet" | "noexpandtab" => indent.use_spaces = false,
                "wrap" => wrap = true,
                "nowrap" => wrap = false,
                "nu?" | "number?" | "rnu?" | "relativenumber?" | "wrap?" | "et?" | "expandtab?"
                | "ts?" | "tabstop?" | "sw?" | "shiftwidth?" => {}
                _ => match option.split_once('=') {
                    Some(("ts" | "tabstop" | "sw" | "shiftwidth", width)) => {
                        let Ok(width @ 1..=16) = width.parse::<u32>() else {
                            self.status = String::from("Vim indentation width must be 1 to 16");
                            return;
                        };
                        indent.width = width;
                    }
                    _ => {
                        self.status = format!("Unknown Vim option: {option}");
                        return;
                    }
                },
            }
        }
        if numbers != self.line_numbers {
            self.line_numbers = numbers;
            self.apply_view_prefs();
        }
        if wrap != self.editor.wrap_enabled() {
            self.editor.toggle_wrap();
        }
        if indent != original {
            self.editor.set_indent_style(indent);
        }
        let numbering = match numbers {
            LineNumbers::On => "number",
            LineNumbers::Off => "nonumber",
            LineNumbers::Relative => "relativenumber",
            LineNumbers::Interval => "interval",
        };
        let tabs = if indent.use_spaces {
            "expandtab"
        } else {
            "noexpandtab"
        };
        let wrapping = if self.editor.wrap_enabled() {
            "wrap"
        } else {
            "nowrap"
        };
        self.status = format!("{numbering} {wrapping} {tabs} tabstop={}", indent.width);
    }
}

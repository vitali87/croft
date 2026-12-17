//! What Enter does: auto-indent, continuing comments and lists, the per-language Enter
//! rules (Markdown, YAML and others), and re-indenting a paste.

use super::*;

impl Editor {
    pub(super) fn insert_newline_raw(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let byte = self.byte_index(row, col);
        let right = self.lines[row].split_off(byte);
        self.lines.insert(row + 1, right);
        self.cursor_row += 1;
        self.cursor_col = 0;
        self.mark_buffer_changed();
    }

    pub fn insert_newline(&mut self) {
        // Enter again on a line Enter only indented leaves that line blank
        // (#956): the indentation moves down with the caret, and the clear
        // is part of this Enter's undo step.
        let blank = self
            .auto_indent
            .take()
            .filter(|&(row, len, seq)| {
                seq == self.edit_seq
                    && row == self.cursor_row
                    && self.selection.is_none()
                    && self.is_auto_indent_line(row, len)
            })
            .map(|(row, ..)| row);
        self.pin_on_edit();
        self.push_undo(EditKind::Newline);
        self.delete_selection_inner();
        self.smart_insert_newline_inner();
        if let Some(row) = blank
            && row < self.cursor_row
            && self.lines[row].chars().all(|c| c == ' ' || c == '\t')
            && !self.lines[row].is_empty()
        {
            self.lines[row].clear();
            self.remap_carets(|p| p);
            self.mark_buffer_changed();
        }
        self.note_auto_indent();
        self.recompute_highlights();
        // Newline is an on-type trigger for several servers (#254).
        self.last_typed = Some(('\n', self.edit_seq));
    }

    /// Remember the caret's line when Enter left it holding nothing but the
    /// indentation it inserted, caret at its end (#956).
    pub(super) fn note_auto_indent(&mut self) {
        let row = self.cursor_row;
        self.auto_indent = self.lines.get(row).and_then(|line| {
            let len = line.chars().count();
            (len > 0 && self.cursor_col == len && line.chars().all(|c| c == ' ' || c == '\t'))
                .then_some((row, len, self.edit_seq))
        });
    }

    /// Whether `row` still holds exactly the `len` characters of
    /// indentation Enter gave it and nothing else.
    pub(super) fn is_auto_indent_line(&self, row: usize, len: usize) -> bool {
        self.lines.get(row).is_some_and(|line| {
            line.chars().count() == len && line.chars().all(|c| c == ' ' || c == '\t')
        })
    }

    /// Clear the indentation Enter put on a line the caret has since left
    /// with nothing typed on it (#956), so a blank line between statements
    /// is saved blank rather than as `"    "` that every linter flags. Called
    /// after each key and click, with `tab_left` set for every tab but the
    /// one being typed in: switching away from a tab leaves its line too.
    /// It takes no undo step of its own: the step on top is still the one
    /// before the Enter, so one Ctrl+Z still undoes the Enter.
    pub fn trim_auto_indent(&mut self, tab_left: bool) {
        let Some((row, len, seq)) = self.auto_indent else {
            return;
        };
        if seq == self.edit_seq && row == self.cursor_row && !tab_left {
            return;
        }
        self.auto_indent = None;
        // Anything typed or edited since, here or elsewhere, keeps the line.
        if seq != self.edit_seq || !self.is_auto_indent_line(row, len) {
            return;
        }
        self.lines[row].clear();
        // A selection end or an extra caret on the line stays on it, at
        // its new end, not past it.
        self.remap_carets(|p| p);
        let pos = self.last_edit_pos;
        self.mark_buffer_changed();
        self.last_edit_pos = pos;
        self.recompute_highlights();
    }

    pub(super) fn smart_insert_newline_inner(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        if let Some(rule) = on_enter_rule(self.lang, &self.lines, row, self.byte_index(row, col)) {
            self.apply_on_enter(rule);
            return;
        }
        let line = self.lines[row].clone();

        // Inside a doc comment the new line continues it (#1443).
        let below = self.lines.get(row + 1..).unwrap_or(&[]);
        if let Some(enter) = comment_on_enter(self.lang, &line, col, below) {
            self.continue_comment(enter);
            return;
        }

        let leading: String = line
            .chars()
            .take(col)
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();

        let prefix_chars: Vec<char> = line.chars().take(col).collect();
        let last_non_ws = prefix_chars
            .iter()
            .rev()
            .find(|c| !c.is_whitespace())
            .copied();
        let next_char = line.chars().nth(col);

        let unit = self.indent_unit();
        let byte_col = self.byte_index(row, col);
        let tag_pair_split = is_tag_pair_split(self.lang, &self.lines, row, byte_col);
        let extra = if tag_pair_split
            || extra_indent_triggered(self.lang, last_non_ws)
            || opening_tag_extra_indent(self.lang, &self.lines, row, byte_col)
        {
            unit.as_str()
        } else {
            ""
        };
        let pair_split = tag_pair_split || is_bracket_pair_split(self.lang, last_non_ws, next_char);

        let new_indent = if self.lang == Some(LangKind::Yaml) {
            let prefix: String = prefix_chars.iter().collect();
            yaml_newline_indent(&prefix, &unit)
        } else if self.lang == Some(LangKind::Python) {
            let prefix: String = prefix_chars.iter().collect();
            let after: String = line.chars().skip(col).collect();
            let in_multiline = self
                .earlier_construct_end(row, self.byte_index(row, col))
                .is_none();
            python_newline_indent(
                &self.lines,
                row,
                &prefix,
                &after,
                &leading,
                &unit,
                in_multiline,
            )
        } else {
            format!("{leading}{extra}")
        };

        self.insert_newline_raw();

        for c in new_indent.chars() {
            self.insert_char_raw(c);
        }

        if pair_split {
            self.insert_newline_raw();
            for c in leading.chars() {
                self.insert_char_raw(c);
            }
            self.cursor_row -= 1;
            self.cursor_col = new_indent.chars().count();
        }
    }

    /// Carry out a Markdown Enter rule (#1495). The text after
    /// the caret moves to the new line behind the continuation, without the
    /// blanks that separated it from the caret.
    pub(super) fn apply_on_enter(&mut self, rule: OnEnter) {
        let row = self.cursor_row;
        match rule {
            OnEnter::EndList => {
                self.lines[row].clear();
                self.cursor_col = 0;
                self.mark_buffer_changed();
            }
            OnEnter::Continue(text) => {
                self.insert_newline_raw();
                let rest = self.lines[row + 1]
                    .trim_start_matches([' ', '\t'])
                    .to_string();
                self.lines[row + 1] = format!("{text}{rest}");
                self.cursor_col = text.chars().count();
                self.mark_buffer_changed();
            }
        }
    }

    /// Break the line at the caret into a comment's next line (#1443): the
    /// new line starts with `enter.start`, and a `/**` just opened is closed
    /// on a line below, the caret staying on the line between.
    pub(super) fn continue_comment(&mut self, enter: CommentEnter) {
        let start_len = enter.start.chars().count();
        if let CommentBelow::MoveCloser(_) = &enter.below {
            // The `*/` right after the caret goes to the closing line, so
            // the space before it goes with the break.
            while self.lines[self.cursor_row]
                .chars()
                .nth(self.cursor_col)
                .is_some_and(|c| c == ' ' || c == '\t')
            {
                self.delete_forward_raw();
            }
        }
        self.insert_newline_raw();
        for c in enter.start.chars() {
            self.insert_char_raw(c);
        }
        match enter.below {
            CommentBelow::Nothing => {}
            CommentBelow::MoveCloser(indent) => {
                self.insert_newline_raw();
                for c in indent.chars() {
                    self.insert_char_raw(c);
                }
                self.cursor_row -= 1;
                self.cursor_col = start_len;
            }
            CommentBelow::AddCloser(closer) => {
                let (row, col) = (self.cursor_row, self.cursor_col);
                self.cursor_col = self.line_char_len(row);
                self.insert_newline_raw();
                for c in closer.chars() {
                    self.insert_char_raw(c);
                }
                self.cursor_row = row;
                self.cursor_col = col;
            }
        }
    }

    /// Auto-dedent a Python `else:` / `elif ...:` / `except ...:` / `finally:`
    /// line to its matching opener's indentation when typing `:` completes the
    /// clause header (#1067). Runs inside the `:` keystroke's undo step so one
    /// Undo restores what was typed.
    pub(super) fn maybe_dedent_python_clause(&mut self) {
        if self.lang != Some(LangKind::Python) || !self.carets.is_empty() {
            return;
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let Some(line) = self.lines.get(row) else {
            return;
        };
        if self
            .earlier_construct_end(row, self.byte_index(row, col))
            .is_none()
            || python_in_multiline_string(&self.lines, row)
        {
            return;
        }
        let (code, in_quote) = python_code_before_comment(line);
        if in_quote {
            return;
        }
        let code_trimmed = code.trim_end();
        if !code_trimmed.ends_with(':') || col != code_trimmed.chars().count() {
            return;
        }
        let before_colon = &code_trimmed[..code_trimmed.len() - 1];
        if !python_brackets_balanced(before_colon) {
            return;
        }
        let Some(clause) = python_dedent_clause(before_colon) else {
            return;
        };
        let tab_width = self.indent_preference().0.max(1) as usize;
        let Some(target_ws) = python_matching_opener_indent(&self.lines, row, clause, tab_width)
        else {
            return;
        };
        let cur_ws = leading_ws(line);
        if target_ws == cur_ws {
            return;
        }
        let old_bytes = cur_ws.len();
        let old_chars = cur_ws.chars().count();
        let new_chars = target_ws.chars().count();
        self.lines[row].replace_range(..old_bytes, &target_ws);
        self.cursor_col = col.saturating_sub(old_chars) + new_chars;
        self.last_edit_pos = Some((row, self.cursor_col));
    }
}

/// Number of leading whitespace bytes to strip for one outdent step, matching
/// VS Code's tab-stop-aligned `unshiftIndent`. A leading tab counts as one
/// level (strip it). For spaces, strip back to the previous tab stop: with a
/// width-4 unit, 4 -> remove 4, 6 -> remove 2, 3 -> remove 3, 1 -> remove 1.
/// All leading whitespace here is ASCII (`' '` / `'\t'`), so byte count equals
/// char count.
pub(super) fn leading_outdent_chars(line: &str, unit_w: usize) -> usize {
    if unit_w == 0 {
        return 0;
    }
    if line.starts_with('\t') {
        return 1;
    }
    let spaces = line.chars().take_while(|c| *c == ' ').count();
    if spaces == 0 {
        0
    } else {
        ((spaces - 1) % unit_w) + 1
    }
}

/// What Enter types inside a doc comment (#1443), after VS Code's
/// `onEnterRules`.
#[derive(Debug, PartialEq)]
pub(super) struct CommentEnter {
    /// The new line's text, ahead of whatever followed the caret.
    start: String,
    /// What happens on the line below the new one.
    below: CommentBelow,
}

#[derive(Debug, PartialEq)]
pub(super) enum CommentBelow {
    Nothing,
    /// A `/**` was just opened with nothing closing it: this line closes it.
    AddCloser(String),
    /// The caret sat right before the `*/` of `/** */`: that `*/` moves to
    /// a line of its own, indented by this.
    MoveCloser(String),
}

/// The languages whose doc comments are `/** … */` blocks.
pub(super) fn has_block_doc_comments(lang: Option<LangKind>) -> bool {
    matches!(
        lang,
        Some(
            LangKind::JavaScript
                | LangKind::TypeScript
                | LangKind::Tsx
                | LangKind::C
                | LangKind::Cpp
                | LangKind::Java
                | LangKind::CSharp
                | LangKind::Rust
        )
    )
}

/// How Enter at char `col` of `line` continues a doc comment (#1443), or
/// None where it is a plain line break:
/// - `/**` opening a block gives ` * `, closing the block below when
///   nothing does yet;
/// - a ` * …` line inside the block gives the next ` * ` at the same
///   column;
/// - a ` */` line steps back to the column of its `/**`;
/// - in Rust, a `///` or `//!` line gives the next `/// ` or `//! `.
///
/// A plain `//` comment, as in VS Code, is not continued.
pub(super) fn comment_on_enter(
    lang: Option<LangKind>,
    line: &str,
    col: usize,
    below: &[String],
) -> Option<CommentEnter> {
    let before: String = line.chars().take(col).collect();
    let after: String = line.chars().skip(col).collect();
    let indent: String = before
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let body = &before[indent.len()..];
    let nothing = |start: String| {
        Some(CommentEnter {
            start,
            below: CommentBelow::Nothing,
        })
    };
    if lang == Some(LangKind::Rust) && !body.starts_with("////") {
        for intro in ["///", "//!"] {
            if body.starts_with(intro) {
                return nothing(format!("{indent}{intro} "));
            }
        }
    }
    if !has_block_doc_comments(lang) {
        return None;
    }
    let closer_next = after.trim_start().starts_with("*/");
    if let Some(rest) = body.strip_prefix("/**")
        && !rest.starts_with('/')
        && !rest.contains("*/")
    {
        let below = if closer_next {
            CommentBelow::MoveCloser(format!("{indent} "))
        } else if after.contains("*/") || block_closed_below(below) {
            // Already closed, on this line or further down.
            CommentBelow::Nothing
        } else {
            CommentBelow::AddCloser(format!("{indent} */"))
        };
        return Some(CommentEnter {
            start: format!("{indent} * "),
            below,
        });
    }
    // Only a `*` set in from its line's start is a block's continuation, as
    // VS Code's rule has it.
    if !indent.ends_with(' ') {
        return None;
    }
    if let Some(rest) = body.strip_prefix('*')
        && (rest.is_empty() || rest.starts_with(' '))
        && !rest.contains("*/")
        && !closer_next
    {
        return nothing(format!("{indent}* "));
    }
    if body.trim_end() == "*/" && after.trim().is_empty() {
        return nothing(indent[..indent.len() - 1].to_string());
    }
    None
}

/// Whether the lines below an opened block comment close it: a `*/`
/// comes before any further `/*` would open another block.
pub(super) fn block_closed_below(below: &[String]) -> bool {
    for line in below {
        match (line.find("/*"), line.find("*/")) {
            (open, Some(close)) if open.is_none_or(|open| close < open) => return true,
            (Some(_), _) => return false,
            _ => {}
        }
    }
    false
}

pub(super) fn extra_indent_triggered(lang: Option<LangKind>, last_non_ws: Option<char>) -> bool {
    let Some(last) = last_non_ws else {
        return false;
    };
    match lang {
        // Markdown prose uses `(note)`, `[link]` and `{...}` without block indentation (#1021).
        Some(LangKind::Markdown) => false,
        Some(LangKind::Python) => matches!(last, ':' | '(' | '[' | '{'),
        _ => matches!(last, '(' | '[' | '{'),
    }
}

/// Clause keywords that auto-dedent in Python when `:` completes them (#1067).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PythonClause {
    Elif,
    Except,
    Finally,
    Else,
}

fn leading_ws(line: &str) -> &str {
    let bytes = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..bytes]
}

fn visual_indent_width(ws: &str, tab_width: usize) -> usize {
    let mut w = 0;
    for b in ws.bytes() {
        match b {
            b' ' => w += 1,
            b'\t' => w += tab_width - (w % tab_width),
            _ => break,
        }
    }
    w
}

/// Split a Python line at the first `#` outside string literals, returning
/// `(code_portion, ended_inside_string)` (#1067).
fn python_code_before_comment(s: &str) -> (&str, bool) {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<(u8, bool)> = None; // (quote byte, triple)
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((q, triple)) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if triple {
                if i + 2 < bytes.len() && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    quote = None;
                    i += 3;
                    continue;
                }
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'#' => return (&s[..i], false),
            b'\'' | b'"' => {
                if i + 2 < bytes.len() && bytes[i + 1] == b && bytes[i + 2] == b {
                    quote = Some((b, true));
                    i += 3;
                } else {
                    quote = Some((b, false));
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    (s, quote.is_some())
}

/// Whether `()[]{}` brackets outside Python string literals are balanced in
/// `code` (so typing `:` inside `elif items[1:` does not prematurely dedent).
fn python_brackets_balanced(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut quote: Option<(u8, bool)> = None;
    let mut depth = 0isize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((q, triple)) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if triple {
                if i + 2 < bytes.len() && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    quote = None;
                    i += 3;
                    continue;
                }
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                if i + 2 < bytes.len() && bytes[i + 1] == b && bytes[i + 2] == b {
                    quote = Some((b, true));
                    i += 3;
                } else {
                    quote = Some((b, false));
                    i += 1;
                }
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    depth == 0
}

/// The identifier `s` starts with, empty when it starts with none. A name
/// runs on through every XID_Continue character, as Python's grammar
/// defines identifiers, so `passé` and `elifé` are whole names and never
/// the keyword they start with (#1067).
fn python_ident_prefix(s: &str) -> &str {
    let end = s
        .find(|c: char| !unicode_ident::is_xid_continue(c))
        .unwrap_or(s.len());
    &s[..end]
}

/// Leading Python statement keyword on `line`, resolving `async def` /
/// `async for` / `async with` to their inner keyword.
fn python_leading_keyword(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let word = python_ident_prefix(trimmed);
    if word.is_empty() {
        return None;
    }
    if word == "async" {
        let next = python_ident_prefix(trimmed[word.len()..].trim_start());
        if matches!(next, "def" | "for" | "with") {
            return Some(next);
        }
    }
    Some(word)
}

fn is_python_block_keyword(kw: &str) -> bool {
    matches!(
        kw,
        "def"
            | "class"
            | "if"
            | "elif"
            | "else"
            | "for"
            | "while"
            | "try"
            | "except"
            | "finally"
            | "with"
            | "match"
            | "case"
    )
}

/// Classify a Python clause header (the code portion before its trailing `:`)
/// as a dedentable clause (`else`, `elif`, `except`, `finally`).
fn python_dedent_clause(before_colon: &str) -> Option<PythonClause> {
    let trimmed = before_colon.trim();
    let word = python_ident_prefix(trimmed);
    // The name ran on as far as it could, so `rest` never continues it.
    let rest = &trimmed[word.len()..];
    match word {
        "else" if rest.trim().is_empty() => Some(PythonClause::Else),
        "finally" if rest.trim().is_empty() => Some(PythonClause::Finally),
        "elif" if !rest.is_empty() => Some(PythonClause::Elif),
        "except" if rest.is_empty() || rest.starts_with([' ', '\t', '*', '(']) => {
            Some(PythonClause::Except)
        }
        _ => None,
    }
}

/// Per-line string state for `0..=upto_row`: `starts[r]` is the quote byte of
/// the Python triple-quoted string (`"""` or `'''`) that physical line `r`
/// begins inside, opened on an earlier line, or None (#1067). Independent of
/// background syntax highlighting, so auto-dedent / Enter never rewrite
/// string contents or pick fake openers inside multiline strings.
fn python_multiline_string_starts(lines: &[String], upto_row: usize) -> Vec<Option<u8>> {
    let count = lines.len().min(upto_row.saturating_add(1));
    let mut starts = Vec::with_capacity(count);
    let mut triple: Option<u8> = None;
    for line in lines.iter().take(count) {
        starts.push(triple);
        let Some(mut i) = python_string_close(line, triple) else {
            continue;
        };
        triple = None;
        let bytes = line.as_bytes();
        let mut single: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = triple {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if i + 2 < bytes.len() && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    triple = None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = single {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    single = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'#' => break,
                b'\'' | b'"' => {
                    if i + 2 < bytes.len() && bytes[i + 1] == b && bytes[i + 2] == b {
                        triple = Some(b);
                        i += 3;
                    } else {
                        single = Some(b);
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
    }
    starts
}

/// Whether `row` begins inside an unclosed Python triple-quoted string (#1067).
fn python_in_multiline_string(lines: &[String], row: usize) -> bool {
    python_multiline_string_starts(lines, row)
        .get(row)
        .is_some_and(Option::is_some)
}

/// Byte offset on `line` where its code starts, given `entry`, the quote of
/// a triple-quoted string the line begins inside (#1067): 0 with no such
/// string, just past the quotes that close it, or None while it runs on
/// past the line's end.
fn python_string_close(line: &str, entry: Option<u8>) -> Option<usize> {
    let Some(q) = entry else {
        return Some(0);
    };
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i..].starts_with(&[q, q, q]) {
            return Some(i + 3);
        }
        i += 1;
    }
    None
}

/// The code on `line`, which begins inside the triple-quoted string `entry`
/// when that is set, read from where that string closes up to a `#`
/// comment, and whether it ends inside a string (#1067). A line the string
/// runs on past has no code.
fn python_line_code(line: &str, entry: Option<u8>) -> (&str, bool) {
    match python_string_close(line, entry) {
        Some(start) => python_code_before_comment(&line[start..]),
        None => ("", true),
    }
}

/// The code on physical line `r` (see [`python_line_code`]), with `in_str`
/// its string state from [`python_multiline_string_starts`].
fn python_code_at<'a>(lines: &'a [String], in_str: &[Option<u8>], r: usize) -> &'a str {
    python_line_code(&lines[r], in_str.get(r).copied().flatten()).0
}

/// If `code`, the code on physical line `row`, closes more brackets (`)`,
/// `]`, `}`) than it opens, walk backward over earlier code lines to find the
/// opening line where the bracket balance returns to `<= 0` (#1067). The walk
/// goes as far back as the opener is, so a header of any length resolves.
fn python_bracket_header_start(
    lines: &[String],
    in_str: &[Option<u8>],
    row: usize,
    code: &str,
) -> Option<usize> {
    let mut balance = python_bracket_close_minus_open(code);
    if balance <= 0 {
        return None;
    }
    for r in (0..row).rev() {
        balance += python_bracket_close_minus_open(python_code_at(lines, in_str, r));
        if balance <= 0 {
            return Some(r);
        }
    }
    None
}

/// The first physical line of the statement that physical line `row`, whose
/// code is `code`, ends or continues (#1067): back over the lines a bracket
/// closed on `row` was opened on, over lines that end in a `\`
/// continuation, and over a triple-quoted string the line begins inside to
/// the line that opened it. So the closing `):` of an `if (` header, an
/// `enabled:` line after `if ready and \` and the `data""":` that closes
/// the string of `if value == """expected` all resolve to their `if` line.
/// A line inside a triple-quoted string is never taken for a `\`
/// continuation.
fn python_statement_start(
    lines: &[String],
    in_str: &[Option<u8>],
    row: usize,
    code: &str,
) -> usize {
    let mut start = row;
    let mut code = code;
    loop {
        start = python_bracket_header_start(lines, in_str, start, code).unwrap_or(start);
        let Some(prev) = start.checked_sub(1) else {
            break;
        };
        let prev_code = python_code_at(lines, in_str, prev);
        let continues_string = in_str.get(start).copied().flatten().is_some();
        if !continues_string && !prev_code.trim_end().ends_with('\\') {
            break;
        }
        start = prev;
        code = prev_code;
    }
    start
}

/// Whether `kw` is a direct opener for `clause` (#1067).
fn python_clause_matches_opener(clause: PythonClause, kw: Option<&str>) -> bool {
    match clause {
        PythonClause::Elif => matches!(kw, Some("if" | "elif")),
        PythonClause::Except | PythonClause::Finally => matches!(kw, Some("try" | "except")),
        PythonClause::Else => {
            matches!(kw, Some("if" | "elif" | "for" | "while" | "try" | "except"))
        }
    }
}

/// Leading whitespace of the nearest enclosing Python block header that
/// `clause` on `row` belongs to (#1067). Preserves a clause already aligned
/// with its nearest matching opener (e.g. after Enter outdented past `return`)
/// before searching strictly shallower lines, skips lines inside triple-quoted
/// strings, and walks back across bracketed multiline headers (`if (\n...\n):`).
fn python_matching_opener_indent(
    lines: &[String],
    row: usize,
    clause: PythonClause,
    tab_width: usize,
) -> Option<String> {
    let cur_ws = leading_ws(lines.get(row)?);
    let cur_w = visual_indent_width(cur_ws, tab_width);
    if cur_w == 0 {
        return None;
    }
    let in_str = python_multiline_string_starts(lines, row);
    // First check whether a matching opener already sits at `cur_w` with no
    // shallower non-comment line between it and `row` (e.g. Enter after
    // `return` already outdented to the inner `if`'s column).
    let mut r = row;
    while r > 0 {
        r -= 1;
        let code = python_code_at(lines, &in_str, r);
        if code.trim().is_empty() {
            continue;
        }
        r = python_statement_start(lines, &in_str, r, code);
        let line = &lines[r];
        let ws = leading_ws(line);
        let w = visual_indent_width(ws, tab_width);
        if w > cur_w {
            continue;
        }
        if w < cur_w {
            break;
        }
        let kw = python_leading_keyword(line);
        if python_clause_matches_opener(clause, kw) {
            return Some(ws.to_string());
        }
        if clause == PythonClause::Finally && kw == Some("else") {
            continue;
        }
        break;
    }
    let mut min_w = cur_w;
    let mut try_sibling_w: Option<usize> = None;
    let mut r = row;
    while r > 0 {
        r -= 1;
        let code = python_code_at(lines, &in_str, r);
        if code.trim().is_empty() {
            continue;
        }
        r = python_statement_start(lines, &in_str, r, code);
        let line = &lines[r];
        let ws = leading_ws(line);
        let w = visual_indent_width(ws, tab_width);
        if let Some(tw) = try_sibling_w {
            if w > tw {
                continue;
            }
            if w == tw {
                let kw = python_leading_keyword(line);
                if matches!(kw, Some("try" | "except")) {
                    return Some(ws.to_string());
                }
                if kw == Some("else") {
                    continue;
                }
                try_sibling_w = None;
                if matches!(kw, Some("def" | "class")) {
                    return None;
                }
                continue;
            }
            try_sibling_w = None;
        }
        if w >= min_w {
            continue;
        }
        let kw = python_leading_keyword(line);
        if python_clause_matches_opener(clause, kw) {
            return Some(ws.to_string());
        }
        if clause == PythonClause::Finally && kw == Some("else") {
            min_w = w;
            try_sibling_w = Some(w);
            continue;
        }
        if matches!(kw, Some("def" | "class")) {
            return None;
        }
        min_w = w;
    }
    None
}

/// Net closing (`)`, `]`, `}`) minus opening (`(`, `[`, `{`) bracket count
/// outside string literals in `code` (#1067).
fn python_bracket_close_minus_open(code: &str) -> isize {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut quote: Option<(u8, bool)> = None;
    let mut delta = 0isize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((q, triple)) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if triple {
                if i + 2 < bytes.len() && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    quote = None;
                    i += 3;
                    continue;
                }
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                if i + 2 < bytes.len() && bytes[i + 1] == b && bytes[i + 2] == b {
                    quote = Some((b, true));
                    i += 3;
                } else {
                    quote = Some((b, false));
                    i += 1;
                }
            }
            b')' | b']' | b'}' => {
                delta += 1;
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                delta -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    delta
}

/// Whether `code_trimmed` (ending in `:`), the code on `row` up to the caret,
/// opens a Python suite, including multi-line headers whose closing `):`,
/// `]:`, or `}:` sits on a continuation line, headers continued with a
/// trailing `\`, and headers whose triple-quoted string closes on the
/// colon's line (#1067). `in_str` is the string state of lines `0..=row`.
fn python_colon_opens_block(
    lines: &[String],
    in_str: &[Option<u8>],
    row: usize,
    code_trimmed: &str,
) -> bool {
    // On a line that closes a string, the code after it continues the
    // statement that opened the string rather than starting one.
    let continues_string = in_str.get(row).copied().flatten().is_some();
    if !continues_string
        && python_leading_keyword(code_trimmed).is_some_and(is_python_block_keyword)
    {
        return true;
    }
    let header_r = python_statement_start(lines, in_str, row, code_trimmed);
    if header_r == row {
        return false;
    }
    python_leading_keyword(python_code_at(lines, in_str, header_r))
        .is_some_and(is_python_block_keyword)
}

/// Compute the indentation for the line Enter opens in Python (#1067):
/// - reads the caret's line from where a triple-quoted string it begins
///   inside closes, keeping the indentation while the caret is still in a
///   string;
/// - strips trailing `# …` comments outside strings so `# note:` does not
///   indent and `if ok:  # check` does;
/// - indents after opening brackets (`(`, `[`, `{`) or compound-statement
///   headers ending in `:`;
/// - outdents one level after a complete `return` / `pass` / `raise` /
///   `break` / `continue` statement.
pub(super) fn python_newline_indent(
    lines: &[String],
    row: usize,
    prefix: &str,
    after: &str,
    leading: &str,
    unit: &str,
    in_multiline: bool,
) -> String {
    if in_multiline {
        return leading.to_string();
    }
    let in_str = python_multiline_string_starts(lines, row);
    let (code, in_quote) = python_line_code(prefix, in_str.get(row).copied().flatten());
    if in_quote {
        return leading.to_string();
    }
    let code_trimmed = code.trim_end();
    if let Some(last) = code_trimmed.chars().next_back()
        && (matches!(last, '(' | '[' | '{')
            || (last == ':' && python_colon_opens_block(lines, &in_str, row, code_trimmed)))
    {
        return format!("{leading}{unit}");
    }
    let after_is_trailing = {
        let (after_code, _) = python_code_before_comment(after);
        after_code.trim().is_empty()
    };
    if !leading.is_empty()
        && after_is_trailing
        && !code_trimmed.ends_with('\\')
        && python_brackets_balanced(code_trimmed)
        && matches!(
            python_leading_keyword(code_trimmed),
            Some("return" | "pass" | "raise" | "break" | "continue")
        )
    {
        let unit_w = if unit.starts_with('\t') {
            1
        } else {
            unit.len().max(1)
        };
        let cut = leading_outdent_chars(leading, unit_w);
        return leading[..leading.len().saturating_sub(cut)].to_string();
    }
    leading.to_string()
}

/// What Enter does on a line a per-language rule recognises, in place of
/// copying the indent (#1495), as the Markdown editors people come from do.
/// Doc comments (#1443) go through `comment_on_enter`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum OnEnter {
    /// Open a new line starting with this text: the indent plus the list
    /// marker or quote that continues the line.
    Continue(String),
    /// Enter on a list item or quote that holds only its marker: clear the
    /// marker, which ends the list.
    EndList,
}

/// The Enter rule for the caret at byte `col` of `lines[row]`, if any.
pub(super) fn on_enter_rule(
    lang: Option<LangKind>,
    lines: &[String],
    row: usize,
    col: usize,
) -> Option<OnEnter> {
    let line = lines.get(row)?;
    match lang? {
        LangKind::Markdown if !in_markdown_fence(lines, row) => markdown_on_enter(line, col),
        _ => None,
    }
}

/// True when `row` sits inside a fenced code block opened above it. A fence
/// opens with three or more `` ` `` or `~` and closes only on a line of the
/// same character, at least as long, with nothing after it.
pub(super) fn in_markdown_fence(lines: &[String], row: usize) -> bool {
    let mut open: Option<(char, usize)> = None;
    for l in &lines[..row] {
        let t = l.trim_start();
        let Some(ch) = t.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let width = t.len() - t.trim_start_matches(ch).len();
        if width < 3 {
            continue;
        }
        match open {
            None => open = Some((ch, width)),
            Some((c, w)) if c == ch && width >= w && t[width..].trim().is_empty() => open = None,
            Some(_) => {}
        }
    }
    open.is_some()
}

/// Enter on a Markdown list item, task item or blockquote (#1495): the next
/// line repeats the indent, the `>` quotes and the marker, with an ordered
/// number counted on and a task box left unticked. An item that is only its
/// marker ends the list instead. A caret inside the marker, a thematic break
/// (`* * *`) or emphasis (`**bold**`) is no list.
pub(super) fn markdown_on_enter(line: &str, col: usize) -> Option<OnEnter> {
    let trimmed = line.trim();
    if trimmed.len() >= 3
        && let Some(first) = trimmed.chars().next()
        && matches!(first, '-' | '*' | '_')
        && trimmed.chars().all(|c| c == first || c == ' ' || c == '\t')
    {
        return None;
    }
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let mut i = indent;
    let mut quote = String::new();
    while line[i..].starts_with('>') {
        quote.push('>');
        i += 1;
        if line[i..].starts_with(' ') {
            quote.push(' ');
            i += 1;
        }
    }
    let spaced = |at: usize| line[at..].starts_with([' ', '\t']);
    let rest = &line[i..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let mut marker = None;
    if rest.starts_with(['-', '*', '+']) && spaced(i + 1) {
        marker = Some(rest[..1].to_string());
        i += 1;
    } else if (1..=9).contains(&digits)
        && rest[digits..].starts_with(['.', ')'])
        && spaced(i + digits + 1)
    {
        let n: u64 = rest[..digits].parse().ok()?;
        marker = Some(format!("{}{}", n + 1, &rest[digits..=digits]));
        i += digits + 1;
    }
    let mut next = format!("{}{quote}", &line[..indent]);
    if let Some(marker) = marker {
        let gap = line[i..].len() - line[i..].trim_start_matches([' ', '\t']).len();
        next.push_str(&marker);
        next.push_str(&line[i..i + gap]);
        i += gap;
        let after = &line[i..];
        if matches!(after.get(..3), Some("[ ]" | "[x]" | "[X]"))
            && (after.len() == 3 || spaced(i + 3))
        {
            next.push_str("[ ] ");
            i += 3;
            i += line[i..].len() - line[i..].trim_start_matches([' ', '\t']).len();
        }
    } else if quote.is_empty() {
        return None;
    }
    if col < i.min(line.trim_end().len()) {
        return None;
    }
    if line[i.min(line.len())..].trim().is_empty() {
        return Some(OnEnter::EndList);
    }
    Some(OnEnter::Continue(next))
}

/// The indent for the line Enter opens after `prefix` in YAML (#1309).
/// A key with no value (`services:`), a block scalar (`run: |`) or an open
/// flow collection (`args: [`) starts a nested block one `unit` deeper. In a
/// list item (`- name: x`) the base column is the item's content, so the
/// next key lines up with `name`; anything else keeps the line's indent.
pub(super) fn yaml_newline_indent(prefix: &str, unit: &str) -> String {
    let leading: String = prefix
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let mut content = &prefix[leading.len()..];
    let mut base = leading.clone();
    while let Some(rest) = content.strip_prefix('-')
        && (rest.is_empty() || rest.starts_with(' '))
    {
        let after = rest.trim_start_matches(' ');
        base.push_str(&" ".repeat(content.len() - after.len()));
        content = after;
    }
    let content = yaml_strip_comment(content).trim_end();
    let Some(colon) = yaml_key_colon(content) else {
        return leading;
    };
    let mut value = content[colon + 1..].trim();
    // An anchor or tag (`&defaults`, `!!map`) comes before the node it names,
    // so `.defaults: &defaults` still opens the mapping below it, as shared
    // blocks in GitLab CI, compose and Helm values are written.
    while let Some(prop) = value.split_whitespace().next()
        && prop.starts_with(['&', '!'])
    {
        value = value[prop.len()..].trim_start();
    }
    let opens_block = value.is_empty()
        || value.ends_with('[')
        || value.ends_with('{')
        || (value.starts_with(['|', '>'])
            && value[1..]
                .chars()
                .all(|c| matches!(c, '-' | '+') || c.is_ascii_digit()));
    if opens_block {
        format!("{base}{unit}")
    } else {
        base
    }
}

/// `line` up to a `#` comment: a `#` at the start or after whitespace,
/// outside quotes.
pub(super) fn yaml_strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut prev_ws = true;
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '#' && prev_ws => return &line[..i],
            None => {}
        }
        prev_ws = c.is_whitespace();
    }
    line
}

/// Byte offset of the `:` that ends a mapping key in `content`: the first
/// one outside quotes followed by a space or the end of the line.
pub(super) fn yaml_key_colon(content: &str) -> Option<usize> {
    let mut quote = None;
    let mut chars = content.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if (c == '\'' || c == '"') && i == 0 => quote = Some(c),
            None if c == ':' && chars.peek().is_none_or(|(_, n)| n.is_whitespace()) => {
                return Some(i);
            }
            None => {}
        }
    }
    None
}

pub(super) fn is_bracket_pair_split(
    lang: Option<LangKind>,
    prev: Option<char>,
    next: Option<char>,
) -> bool {
    if lang == Some(LangKind::Markdown) {
        return false;
    }
    matches!(
        (prev, next),
        (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
    )
}

/// If `before_trimmed` ends with a non-self-closing opening tag `<name ...>`
/// (or `<>` in JS/TSX), return `(byte_offset_of_lt, tag_name)` (#1021).
fn opening_tag_at_end(before_trimmed: &str, lang: Option<LangKind>) -> Option<(usize, &str)> {
    if !before_trimmed.ends_with('>') {
        return None;
    }
    let jsx_like = matches!(lang, Some(LangKind::Tsx | LangKind::JavaScript));
    let has_braces = jsx_like || lang == Some(LangKind::Svelte);
    let mut in_tag: Option<usize> = None;
    let mut quote: Option<char> = None;
    let mut brace_depth = 0usize;
    let mut escaped = false;
    let mut last_tag: Option<(usize, usize)> = None;
    for (i, c) in before_trimmed.char_indices() {
        if in_tag.is_some() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if jsx_like && c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            } else if brace_depth > 0 {
                match c {
                    '"' | '\'' | '`' => quote = Some(c),
                    '{' => brace_depth += 1,
                    '}' => brace_depth -= 1,
                    _ => {}
                }
            } else {
                match c {
                    '"' | '\'' => quote = Some(c),
                    '{' if has_braces => brace_depth += 1,
                    '<' => in_tag = Some(i),
                    '>' => {
                        if let Some(start) = in_tag.take() {
                            last_tag = Some((start, i));
                        }
                    }
                    _ => {}
                }
            }
        } else if c == '<' {
            in_tag = Some(i);
            quote = None;
            brace_depth = 0;
            escaped = false;
        }
    }
    let (start, end) = last_tag?;
    if end + 1 != before_trimmed.len() {
        return None;
    }
    let inner = &before_trimmed[start + 1..end];
    if inner.trim_end().ends_with('/') || inner.starts_with(['/', '!', '?']) {
        return None;
    }
    if jsx_like && ends_in_script_string_or_comment(&before_trimmed[..start]) {
        return None;
    }
    if inner.is_empty() {
        return jsx_like.then_some((start, ""));
    }
    // No "`<` may not follow a word character" rule here, unlike the `>`
    // auto-close: a tag may follow text directly (`<p>Hello<strong>`), and
    // neither caller needs it to rule out generics or comparisons. The
    // pair split also needs the matching `</name>` right after the caret,
    // which `foo<T>` or `a<b>` never has, and the bare-open indent runs
    // only in markup, where a `<` in text is always a tag.
    let name_len = inner
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')))
        .unwrap_or(inner.len());
    let name = &inner[..name_len];
    if !name
        .chars()
        .next()
        .is_some_and(|f| f.is_alphabetic() || f == '_')
    {
        return None;
    }
    let rest = &inner[name_len..];
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    if jsx_like {
        let attrs = rest.trim_start();
        let first = attrs
            .split(|c: char| c.is_whitespace() || c == '=')
            .next()
            .unwrap_or("");
        if attrs.starts_with('=') || first == "extends" {
            return None;
        }
    }
    Some((start, name))
}

/// If `after` begins with a closing tag `</name>` (or `</>` in JS/TSX), return
/// `name` (#1021).
fn closing_tag_at_start(after: &str, lang: Option<LangKind>) -> Option<&str> {
    let rest = after.strip_prefix("</")?;
    let jsx_like = matches!(lang, Some(LangKind::Tsx | LangKind::JavaScript));
    if rest.starts_with('>') {
        return jsx_like.then_some("");
    }
    let name_len = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')))
        .unwrap_or(rest.len());
    let name = &rest[..name_len];
    if !name
        .chars()
        .next()
        .is_some_and(|f| f.is_alphabetic() || f == '_')
    {
        return None;
    }
    rest[name_len..]
        .trim_start()
        .starts_with('>')
        .then_some(name)
}

/// Whether Enter at `(row, byte_col)` sits between a matching opening and
/// closing markup/JSX tag (`<tag ...>|</tag>`) and should split onto an
/// indented line with `</tag>` at the outer indent (#1021).
pub(super) fn is_tag_pair_split(
    lang: Option<LangKind>,
    lines: &[String],
    row: usize,
    byte_col: usize,
) -> bool {
    if !lang_auto_closes_tags(lang) {
        return false;
    }
    let Some(line) = lines.get(row) else {
        return false;
    };
    let (Some(before), Some(after)) = (line.get(..byte_col), line.get(byte_col..)) else {
        return false;
    };
    let Some((open_start, open_name)) = opening_tag_at_end(before.trim_end(), lang) else {
        return false;
    };
    if matches!(lang, Some(LangKind::Vue | LangKind::Svelte))
        && in_sfc_script_or_style(lines, row, open_start)
    {
        return false;
    }
    let Some(close_name) = closing_tag_at_start(after, lang) else {
        return false;
    };
    if lang == Some(LangKind::Html) {
        open_name.eq_ignore_ascii_case(close_name)
    } else {
        open_name == close_name
    }
}

/// Whether Enter after an unclosed non-void opening tag in a markup file
/// (`<body>|`) should indent the next line one step (#1021).
pub(super) fn opening_tag_extra_indent(
    lang: Option<LangKind>,
    lines: &[String],
    row: usize,
    byte_col: usize,
) -> bool {
    if !matches!(
        lang,
        Some(LangKind::Html | LangKind::Xml | LangKind::Vue | LangKind::Svelte)
    ) {
        return false;
    }
    let Some(line) = lines.get(row) else {
        return false;
    };
    let (Some(before), Some(after)) = (line.get(..byte_col), line.get(byte_col..)) else {
        return false;
    };
    if !after.trim().is_empty() {
        return false;
    }
    let Some((open_start, open_name)) = opening_tag_at_end(before.trim_end(), lang) else {
        return false;
    };
    if matches!(lang, Some(LangKind::Vue | LangKind::Svelte))
        && in_sfc_script_or_style(lines, row, open_start)
    {
        return false;
    }
    if matches!(
        lang,
        Some(LangKind::Html | LangKind::Vue | LangKind::Svelte)
    ) && VOID_ELEMENTS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(open_name))
    {
        return false;
    }
    true
}

/// Shift highlight spans left by `byte_start`, dropping spans that fall
/// entirely before the cut and clamping spans straddling the cut.
/// Split file text into buffer lines the way the LSP spec / VS Code / Zed do:
/// `\r\n`, a lone `\r`, and `\n` are all line terminators. Rust's `str::lines`
/// only breaks on `\n` (stripping a trailing `\r`), so a stray lone `\r` would
/// leave croft's line count one short of the language server's. Every LSP
/// position past that `\r` (semantic tokens, diagnostics, hover, definition)
/// would then resolve one row off. Normalizing first keeps the two in lockstep
/// and is a no-op for clean `\n`-only files.
pub(crate) fn split_into_lines(text: &str) -> Vec<String> {
    // Most text has no `\r` at all; skip the two whole-text copies that
    // normalising would make (#371 splits a 35k-line file per scrub step).
    if !text.contains('\r') {
        return text.lines().map(str::to_string).collect();
    }
    normalize_newlines(text)
        .lines()
        .map(|s| s.to_string())
        .collect()
}

/// The edits that re-indent a paste of `text` made at `(row, col)` (#1218):
/// every later line moves under `base` (the caret line's indentation) by its
/// indentation relative to the least-indented line, written in the buffer's
/// style. The first line counts toward that least indentation when the paste
/// starts in the caret line's leading whitespace, and then keeps only its
/// indentation beyond that least (the caret's column already indents it). Lines that are
/// only whitespace are emptied; a final segment that is only whitespace is
/// left alone, as the rest of the caret's line follows it.
pub(super) fn paste_reindent_edits(
    text: &str,
    row: usize,
    col: usize,
    base: &str,
    at_indent: bool,
    tab: u32,
    spaces: bool,
) -> Vec<TextSpanEdit> {
    let tab = tab.max(1) as usize;
    let segs: Vec<&str> = text.split('\n').collect();
    let n = segs.len() - 1;
    let ws_of = |l: &str| -> (usize, usize) {
        let mut chars = 0;
        let mut width = 0;
        for c in l.chars() {
            match c {
                ' ' => width += 1,
                '\t' => width += tab - width % tab,
                _ => break,
            }
            chars += 1;
        }
        (chars, width)
    };
    let blank = |l: &str| l.trim().is_empty();
    let counted = segs
        .iter()
        .enumerate()
        .filter(|(i, l)| (*i > 0 || at_indent) && !blank(l))
        .map(|(_, l)| ws_of(l).1);
    let Some(least) = counted.min() else {
        return Vec::new();
    };
    let render = |width: usize| match spaces {
        true => " ".repeat(width),
        false => format!("{}{}", "\t".repeat(width / tab), " ".repeat(width % tab)),
    };
    let edit = |r: usize, from: usize, to: usize, new_text: String| TextSpanEdit {
        start: (r, from),
        end: (r, to),
        new_text,
        utf16: false,
    };
    let mut edits = Vec::new();
    let (first_chars, first_width) = ws_of(segs[0]);
    if at_indent && first_chars > 0 {
        let keep = match blank(segs[0]) {
            true => String::new(),
            false => render(first_width - least),
        };
        if segs[0].chars().take(first_chars).collect::<String>() != keep {
            edits.push(edit(row, col, col + first_chars, keep));
        }
    }
    for (i, seg) in segs.iter().enumerate().skip(1) {
        let (chars, width) = ws_of(seg);
        let new_ws = match blank(seg) {
            true if i == n => continue,
            true => String::new(),
            false => format!("{base}{}", render(width - least)),
        };
        let whole = if blank(seg) {
            seg.chars().count()
        } else {
            chars
        };
        if seg.chars().take(whole).collect::<String>() != new_ws {
            edits.push(edit(row + i, 0, whole, new_ws));
        }
    }
    edits
}

//! Keeping a symbol tab pointed at its symbol while the file changes (#369).
//!
//! A symbol tab is a VIEW over a byte range of the live buffer, not a copy of
//! it — that is what makes edits, LSP, diagnostics, undo and collab work
//! without a second pipeline. The cost is that every edit to the file can
//! move the range, and the tab has to follow.
//!
//! # The three cases, and why the middle one is the hard one
//!
//! An edit lands ABOVE the symbol: the whole range shifts by the net change.
//! An edit lands BELOW it: nothing moves. Both are arithmetic.
//!
//! An edit lands INSIDE the symbol — the common case, since a symbol tab
//! exists to be typed in — and the range must GROW OR SHRINK rather than
//! shift, because the symbol is still the same symbol. Getting this wrong by
//! shifting instead of resizing makes the tab slide off the end of its own
//! function as the user types in it.
//!
//! # What is deliberately not attempted
//!
//! An edit that STRADDLES the boundary — replacing a span that starts inside
//! the symbol and ends after it — leaves the range meaningless, because the
//! text that defined the end is gone. That reports `Gone` rather than
//! guessing a new end: closing the tab with a notice is honest, and a tab
//! silently re-anchored to half a function plus whatever followed it is not.

/// Where a symbol tab is pointing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymbolRange {
    /// Byte offset of the symbol's first character.
    pub start: usize,
    /// Byte offset one past its last character.
    pub end: usize,
}

/// What an edit did to a symbol range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeAfterEdit {
    /// The symbol survives, here.
    At(SymbolRange),
    /// The edit removed or straddled the symbol: the tab should close with a
    /// notice rather than re-anchor to something that is not the symbol.
    Gone,
}

impl SymbolRange {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Whether the range covers no bytes.
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    /// Follow an edit that replaced `removed` bytes at `at` with `inserted`
    /// bytes.
    ///
    /// One function for all three cases so the boundaries cannot disagree:
    /// splitting it into `shift_if_above` and `grow_if_inside` invites two
    /// definitions of "inside", and an edit landing exactly on the start or
    /// end offset would then be handled twice or not at all.
    pub fn after_edit(self, at: usize, removed: usize, inserted: usize) -> RangeAfterEdit {
        let edit_end = at.saturating_add(removed);

        // Entirely BELOW the symbol: nothing moves.
        if at >= self.end {
            return RangeAfterEdit::At(self);
        }

        // Entirely ABOVE it: the whole range slides by the net change.
        //
        // A DELETION or replacement ending exactly at `start` is above: the
        // text it consumed was not the symbol's. But a zero-width INSERTION
        // at `start` is inside, because the typed bytes land at the symbol's
        // first position and are part of it — treating it as above would
        // make a character typed at the very top of the function push the
        // tab down and off it. The two cases share an `edit_end` and are
        // told apart by whether anything was removed, which is why this is
        // one condition rather than a `<=`.
        if edit_end <= self.start && !(removed == 0 && at == self.start) {
            let delta_start = self.start + inserted - removed;
            return RangeAfterEdit::At(SymbolRange::new(
                delta_start,
                self.end + inserted - removed,
            ));
        }

        // The edit covers the whole symbol: it is gone, not resized.
        if at <= self.start && edit_end >= self.end {
            return RangeAfterEdit::Gone;
        }

        // STRADDLES either boundary: part of the symbol was replaced along
        // with text outside it, so the surviving range would be half a
        // symbol glued to whatever the edit left behind. Reported gone
        // rather than guessed.
        if at < self.start || edit_end > self.end {
            return RangeAfterEdit::Gone;
        }

        // Wholly INSIDE: the symbol is still the same symbol, so the range
        // grows or shrinks rather than moving. This is the case a shift
        // would break — typing in the tab would slide it off its own
        // function.
        RangeAfterEdit::At(SymbolRange::new(self.start, self.end + inserted - removed))
    }
}

/// Who made an edit, and whether its inserted text ends a line: the two
/// facts a byte diff cannot recover and `after_attributed_edit` needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditOrigin {
    /// The edit was typed in the symbol tab itself, whose caret never leaves
    /// the symbol: an insertion at either edge is the symbol's.
    pub own: bool,
    /// The inserted text ends with a newline, so an insertion at the
    /// symbol's first byte pushes that whole line down rather than joining
    /// it.
    pub opens_line: bool,
}

impl SymbolRange {
    /// [`Self::after_edit`], with the two edge cases a pure insertion leaves
    /// ambiguous settled by who typed it.
    ///
    /// At the END: `after_edit` puts it below, since from another tab it is
    /// the start of whatever follows. Typed in the symbol tab, it is Enter or
    /// a paste on the symbol's last line, and the symbol grows: otherwise a
    /// function could never gain a trailing line from its own tab.
    ///
    /// At the START: `after_edit` keeps it inside, since a character typed
    /// before `fn` joins the symbol's first line. A new LINE typed there
    /// from another tab (Enter at column 0 of the first line) belongs above,
    /// or the tab would gain a blank line it never had.
    pub fn after_attributed_edit(
        self,
        at: usize,
        removed: usize,
        inserted: usize,
        origin: EditOrigin,
    ) -> RangeAfterEdit {
        if removed == 0 && inserted > 0 {
            if origin.own && at == self.end {
                return RangeAfterEdit::At(SymbolRange::new(self.start, self.end + inserted));
            }
            if !origin.own && origin.opens_line && at == self.start {
                return RangeAfterEdit::At(SymbolRange::new(
                    self.start + inserted,
                    self.end + inserted,
                ));
            }
        }
        self.after_edit(at, removed, inserted)
    }
}

/// Place a [`single_edit_span`] where the caret says the edit happened.
///
/// A diff cannot tell WHERE in a run of equal bytes an edit landed: Enter at
/// the end of the line above a symbol (`}` + `\n`) and Enter at column 0 of
/// the symbol's first line produce the same texts, and the longest-prefix
/// diff always reports the later one, inside the symbol. The caret sits
/// just past the inserted text after any typed edit, so `caret - inserted`
/// is where it began; that placement is used when it describes the same
/// edit, and the diff's own placement otherwise (a paste far from the
/// caret, a replace-all).
pub fn settle_on_caret(
    old: &str,
    new: &str,
    (at, removed, inserted): (usize, usize, usize),
    caret: usize,
) -> (usize, usize, usize) {
    let Some(q) = caret.checked_sub(inserted) else {
        return (at, removed, inserted);
    };
    let fits = q != at
        && q + removed <= old.len()
        && q + inserted <= new.len()
        && new.is_char_boundary(q)
        && old.is_char_boundary(q)
        && old.as_bytes()[..q] == new.as_bytes()[..q]
        && old.as_bytes()[q + removed..] == new.as_bytes()[q + inserted..];
    if fits {
        (q, removed, inserted)
    } else {
        (at, removed, inserted)
    }
}

/// Byte offset of (`row`, `col`), `col` a CHAR index, in `text` whose lines
/// `\n` separates. Past the end clamps to the end.
pub fn caret_offset(text: &str, row: usize, col: usize) -> usize {
    let mut line_start = 0;
    for (i, line) in text.split('\n').enumerate() {
        if i == row {
            return line_start + line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
        }
        line_start += line.len() + 1;
    }
    text.len()
}

/// The innermost symbol whose line range encloses `line`, if any.
///
/// INNERMOST, so a method inside an `impl` wins over the `impl` — a symbol
/// tab opened from inside a method should show the method, and the enclosing
/// block is almost never what was meant. "Innermost" is decided by the
/// narrowest line span rather than by depth, because two symbols can share a
/// depth while one contains the other.
///
/// On a TIE the LAST match wins, matching `OutlinePanel::follow_caret`'s
/// `span <= best_span`. Symbols arrive parents-before-children, so keeping
/// the first would return the parent — and then the same cursor position
/// would highlight one symbol in the Outline and open a different one as a
/// tab. Two pickers disagreeing about "innermost" is worse than either
/// answer, so this follows the one that already ships.
pub fn enclosing_symbol(
    symbols: &[crate::lsp::manager::OutlineSymbol],
    line: u32,
) -> Option<&crate::lsp::manager::OutlineSymbol> {
    symbols
        .iter()
        .filter(|s| s.range_start_line <= line && line <= s.range_end_line)
        .rev()
        .min_by_key(|s| s.range_end_line.saturating_sub(s.range_start_line))
}

/// The one span an edit replaced, as `(at, removed, inserted)`: the longest
/// common prefix and suffix of the two texts, and whatever differs between
/// them. `None` when the texts are equal.
///
/// This is how a LOCAL edit reports itself. The editor mutates through
/// line/column APIs that carry no byte span, and there are dozens of them,
/// so rather than teach each one to report, the view diffs the text it last
/// saw against the text now. One keystroke, paste, undo or reformat of one
/// region is exactly one span. Several regions changed at once (a
/// replace-all) collapse into one span covering them all, which may straddle
/// the symbol; `SymbolView::follow` re-anchors by name, kind and depth when
/// that happens.
///
/// Both ends back off to a char boundary so the span never splits a UTF-8
/// sequence (`é` -> `è` shares its lead byte).
pub fn single_edit_span(old: &str, new: &str) -> Option<(usize, usize, usize)> {
    if old == new {
        return None;
    }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    // The suffix may not reach back into the prefix on either side.
    let room = a.len().min(b.len()) - prefix;
    let mut suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    while !old.is_char_boundary(a.len() - suffix) || !new.is_char_boundary(b.len() - suffix) {
        suffix -= 1;
    }
    Some((prefix, a.len() - suffix - prefix, b.len() - suffix - prefix))
}

/// The byte range of lines `first..=last` of `text`, in croft's offset model:
/// `\n` SEPARATES lines, so an N-line buffer has no trailing newline and the
/// last line's range stops at the end of the text rather than a byte past it.
pub fn range_for_lines(text: &str, first: usize, last: usize) -> SymbolRange {
    let mut start = text.len();
    let mut end = text.len();
    let mut line_start = 0;
    for (i, line) in text.split('\n').enumerate() {
        if i == first {
            start = line_start;
        }
        if i == last {
            end = line_start + line.len();
            break;
        }
        line_start += line.len() + 1;
    }
    SymbolRange::new(start.min(end), end)
}

/// The 0-based lines a range covers: the line holding `start`, through the
/// line `end` sits on. `end` is exclusive and sits on the separator after
/// the last line, or at the start of that line when it is empty (a symbol
/// that just gained a blank last line), so both count the same way.
pub fn lines_of(text: &str, range: SymbolRange) -> (usize, usize) {
    let newlines = |upto: usize| {
        text.as_bytes()[..upto.min(text.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
    };
    let first = newlines(range.start);
    let last = if range.end > range.start {
        newlines(range.end)
    } else {
        first
    };
    (first, last)
}

/// A symbol tab's clip over its file (#369): which symbol it shows, and the
/// text it last saw so the next edit can be measured against it.
///
/// The tab holds the WHOLE file, as a split does, so LSP positions, save,
/// diagnostics and go-to-definition all work in true file coordinates. This
/// is only the window onto it.
#[derive(Clone, Debug)]
pub struct SymbolView {
    /// Title name, as the picker that opened the tab spelled it.
    pub name: String,
    pub range: SymbolRange,
    /// First and last visible line, derived from `range`.
    pub first: usize,
    pub last: usize,
    /// The editor's `edit_seq` when `text` was captured.
    pub seen_seq: u64,
    text: String,
    /// The tree-sitter outline's name for the symbol, the identity a rename
    /// or a lost range is resolved against. Kept apart from `name` because
    /// an LSP outline may spell the same symbol differently.
    syntax_name: Option<String>,
    /// The tree-sitter symbol's kind and depth: a lost range re-anchors only
    /// to a symbol with the same name AND these, so deleting one of several
    /// `fn new` does not land the tab on another impl's.
    syntax_shape: Option<(crate::lsp::manager::OutlineKind, u16)>,
    /// Byte offset of the line the tree-sitter symbol starts on. An LSP
    /// outline's range includes doc comments and attributes, the tree-sitter
    /// one starts at the item, so this is often past `range.start`. Kept as
    /// an offset so lines added or removed above it inside the range carry
    /// it along.
    head_at: usize,
}

/// Where a caret was when the edit a view follows was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub row: usize,
    /// A CHAR index into the row, as the editor keeps it.
    pub col: usize,
    /// The edit was made in this view's own tab.
    pub own: bool,
}

/// What an edit did to a symbol tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewUpdate {
    /// Still showing its symbol, possibly moved or resized.
    Kept,
    /// The symbol was renamed; carries the OLD title name.
    Renamed(String),
    /// The symbol is gone from the file; the tab should close.
    Gone,
}

/// A symbol as the tree-sitter outline knows it: name, kind, depth, and
/// the line its item starts on (after any doc comments or attributes).
pub type SyntaxIdentity = (String, crate::lsp::manager::OutlineKind, u16, usize);

/// The tree-sitter identity of the symbol a picker names `name` on lines
/// `first..=last` of `text`: what tells two tabs apart when the pickers
/// spell one symbol differently (an LSP outline's `impl Foo` is
/// tree-sitter's `Foo`) or start it on different lines (an LSP range
/// includes doc comments). `None` without a grammar or match.
pub fn syntax_identity(
    text: &str,
    kind: Option<crate::highlight::LangKind>,
    name: &str,
    first: usize,
    last: usize,
) -> Option<SyntaxIdentity> {
    let symbols = crate::outline_syntax::symbols_for(kind?, text.as_bytes());
    syntax_symbol_heading(&symbols, name, first, last)
        .map(|s| (s.name.clone(), s.kind, s.depth, s.range_start_line as usize))
}

impl SymbolView {
    /// Whether this tab shows the symbol a picker names `name` starting on
    /// line `first`, whose tree-sitter identity is `identity`. With an
    /// identity on both sides they are compared by it, item line included,
    /// so the pickers' spellings and first lines do not matter; else by
    /// first line and spelling.
    pub fn shows(&self, name: &str, first: usize, identity: Option<&SyntaxIdentity>) -> bool {
        match (&self.syntax_name, self.syntax_shape, identity) {
            (Some(n), Some((k, d)), Some((on, ok, od, oline))) => {
                n == on && k == *ok && d == *od && self.head_line() == *oline
            }
            _ => self.first == first && self.name == name,
        }
    }

    /// The line the tree-sitter item starts on (see `head_at`).
    fn head_line(&self) -> usize {
        lines_of(&self.text, SymbolRange::new(self.head_at, self.head_at)).0
    }

    pub fn new(
        name: String,
        text: String,
        first: usize,
        last: usize,
        seq: u64,
        kind: Option<crate::highlight::LangKind>,
    ) -> Self {
        let range = range_for_lines(&text, first, last);
        let (first, last) = lines_of(&text, range);
        let symbols = kind
            .map(|k| crate::outline_syntax::symbols_for(k, text.as_bytes()))
            .unwrap_or_default();
        let sym = syntax_symbol_heading(&symbols, &name, first, last);
        Self {
            syntax_name: sym.map(|s| s.name.clone()),
            syntax_shape: sym.map(|s| (s.kind, s.depth)),
            head_at: sym.map_or(range.start, |s| {
                let line = s.range_start_line as usize;
                range_for_lines(&text, line, line).start
            }),
            name,
            range,
            first,
            last,
            seen_seq: seq,
            text,
        }
    }

    /// Follow the buffer to `text`, now at `seq`.
    ///
    /// The byte arithmetic in `after_edit` handles the common cases. The
    /// outline is consulted only when it has something to say: an edit
    /// touching the heading line may have renamed the symbol, and a lost
    /// range (a straddling or multi-region edit) is re-found by name, kind
    /// and depth where it overlaps the old lines carried through the edit.
    /// Parsing only then keeps per-keystroke cost to a diff.
    pub fn follow(
        &mut self,
        text: String,
        seq: u64,
        kind: Option<crate::highlight::LangKind>,
        caret: Option<Caret>,
    ) -> ViewUpdate {
        self.seen_seq = seq;
        let Some(span) = single_edit_span(&self.text, &text) else {
            return ViewUpdate::Kept;
        };
        let (at, removed, inserted) = match caret {
            Some(c) => settle_on_caret(&self.text, &text, span, caret_offset(&text, c.row, c.col)),
            None => span,
        };
        let origin = EditOrigin {
            own: caret.is_some_and(|c| c.own),
            opens_line: text.as_bytes()[..at + inserted].ends_with(b"\n") && inserted > 0,
        };
        // An own insertion past the range's end but still on its last line
        // (another tab typed after the closing `}` first) is typed at the
        // symbol's end as the user sees it: reach the range to it, so Enter
        // there grows the symbol rather than landing outside the clip.
        if origin.own
            && removed == 0
            && inserted > 0
            && at > self.range.end
            && self
                .text
                .get(self.range.end..at)
                .is_some_and(|gap| !gap.contains('\n'))
        {
            self.range = SymbolRange::new(self.range.start, at);
        }
        let (old_first, old_last) = (self.first, self.last);
        let mut update = ViewUpdate::Kept;
        match self
            .range
            .after_attributed_edit(at, removed, inserted, origin)
        {
            RangeAfterEdit::At(moved) => {
                self.range = moved;
                (self.first, self.last) = lines_of(&text, moved);
                self.head_at = if at + removed <= self.head_at {
                    // Wholly before the head line's start (an insertion AT
                    // it opens lines above it): the head moves with it.
                    self.head_at + inserted - removed
                } else if at < self.head_at {
                    // The edit swallowed the head line's start.
                    at
                } else {
                    self.head_at
                }
                .clamp(moved.start, moved.end);
                // Only an edit on the symbol's own head line can rename it.
                let head_line = lines_of(&text, SymbolRange::new(self.head_at, self.head_at)).0;
                let head_start = range_for_lines(&text, head_line, head_line);
                if at >= head_start.start
                    && at <= head_start.end
                    && let Some(kind) = kind
                {
                    let symbols = crate::outline_syntax::symbols_for(kind, text.as_bytes());
                    // The same kind of symbol at the same depth: a nested
                    // item that now starts on this line is not a rename.
                    let sym = symbols
                        .iter()
                        .filter(|s| {
                            s.range_start_line as usize == head_line
                                && self
                                    .syntax_shape
                                    .is_none_or(|shape| shape == (s.kind, s.depth))
                        })
                        .min_by_key(|s| s.range_end_line.saturating_sub(s.range_start_line));
                    if let Some(sym) = sym
                        && self.syntax_name.as_deref() != Some(sym.name.as_str())
                    {
                        let renamed = self.syntax_name.is_some();
                        self.syntax_name = Some(sym.name.clone());
                        self.syntax_shape = Some((sym.kind, sym.depth));
                        if renamed {
                            update = ViewUpdate::Renamed(std::mem::replace(
                                &mut self.name,
                                sym.name.clone(),
                            ));
                        }
                    }
                }
            }
            RangeAfterEdit::Gone => {
                // Re-found only as the same kind of symbol at the same depth,
                // overlapping the lines it held: another item that merely
                // shares the name is not this symbol. Those lines are carried
                // through the edit first, since lines it added or removed
                // above them shift where they are now.
                let line_at = |t: &str, byte: usize| {
                    t.as_bytes()[..byte.min(t.len())]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count()
                };
                let (edit_first, old_edit_last, new_edit_last) = (
                    line_at(&self.text, at),
                    line_at(&self.text, at + removed),
                    line_at(&text, at + inserted),
                );
                let carry = |line: usize, inside: usize| {
                    if line < edit_first {
                        line
                    } else if line > old_edit_last {
                        line - old_edit_last + new_edit_last
                    } else {
                        inside
                    }
                };
                let old_head_line = line_at(&self.text, self.head_at);
                let old_first = carry(old_first, edit_first);
                let old_last = carry(old_last, new_edit_last);
                let symbols = kind
                    .map(|k| crate::outline_syntax::symbols_for(k, text.as_bytes()))
                    .unwrap_or_default();
                let found = self.syntax_name.as_deref().and_then(|want| {
                    symbols
                        .iter()
                        .filter(|s| {
                            s.name == want
                                && Some((s.kind, s.depth)) == self.syntax_shape
                                && (s.range_start_line as usize) <= old_last
                                && (s.range_end_line as usize) >= old_first
                        })
                        .min_by_key(|s| (s.range_start_line as usize).abs_diff(old_first))
                        .cloned()
                });
                if let Some(sym) = found {
                    self.range = range_for_lines(
                        &text,
                        sym.range_start_line as usize,
                        sym.range_end_line as usize,
                    );
                    (self.first, self.last) = lines_of(&text, self.range);
                    self.head_at = self.range.start;
                } else if let (Some(k), Some(old_name), Some(shape)) =
                    (kind, self.syntax_name.as_deref(), self.syntax_shape)
                {
                    // A multi-site rename (F2 Rename Symbol, Replace All) turns
                    // into one spanning edit that straddles the symbol's range
                    // end and lands here. Re-anchor to the same-shape symbol
                    // sitting on the carried head line when it is a genuinely
                    // new occurrence of that name (`new_count > old_count`): a
                    // sibling method already bearing that name in another impl
                    // does not block the rename, while a neighbour sliding onto
                    // this line after deletion keeps the count unchanged and
                    // still reports `Gone` (#1047).
                    let want_head = if old_edit_last == new_edit_last {
                        Some(old_head_line)
                    } else if old_head_line == edit_first {
                        Some(edit_first)
                    } else {
                        None
                    };
                    let renamed_sym = want_head.and_then(|head_line| {
                        let candidates: Vec<_> = symbols
                            .iter()
                            .filter(|s| {
                                (s.kind, s.depth) == shape
                                    && s.range_start_line as usize == head_line
                                    && s.name != old_name
                            })
                            .collect();
                        if candidates.is_empty() {
                            return None;
                        }
                        let old_symbols =
                            crate::outline_syntax::symbols_for(k, self.text.as_bytes());
                        let mut new_candidates = candidates.into_iter().filter(|candidate| {
                            let old_count = old_symbols
                                .iter()
                                .filter(|o| o.name == candidate.name && (o.kind, o.depth) == shape)
                                .count();
                            let new_count = symbols
                                .iter()
                                .filter(|s| s.name == candidate.name && (s.kind, s.depth) == shape)
                                .count();
                            new_count > old_count
                        });
                        let only = new_candidates.next()?;
                        // Multiple newly introduced same-shape symbols on the
                        // same head line (e.g. `fn foo() {} fn foobar() {}`
                        // after Replace All `foo` -> `bar`) are ambiguous:
                        // reject rather than silently adopting the wrong symbol.
                        if new_candidates.next().is_some() {
                            return None;
                        }
                        Some(only.clone())
                    });
                    match renamed_sym {
                        Some(sym) => {
                            self.range = range_for_lines(
                                &text,
                                sym.range_start_line as usize,
                                sym.range_end_line as usize,
                            );
                            (self.first, self.last) = lines_of(&text, self.range);
                            self.head_at = self.range.start;
                            self.syntax_name = Some(sym.name.clone());
                            update =
                                ViewUpdate::Renamed(std::mem::replace(&mut self.name, sym.name));
                        }
                        None => update = ViewUpdate::Gone,
                    }
                } else {
                    update = ViewUpdate::Gone;
                }
            }
        }
        self.text = text;
        update
    }
}

/// The tree-sitter symbol a tab over lines `first..=last` shows: the one
/// starting on `first`, else, for an LSP range that opens with doc comments
/// or attributes, the outermost one named `name` starting inside the range.
fn syntax_symbol_heading<'a>(
    symbols: &'a [crate::lsp::manager::OutlineSymbol],
    name: &str,
    first: usize,
    last: usize,
) -> Option<&'a crate::lsp::manager::OutlineSymbol> {
    // Two symbols can start on one line (`impl S { fn m() {} }`): the one
    // named as asked wins, then the innermost.
    symbols
        .iter()
        .find(|s| s.range_start_line as usize == first && s.name == name)
        .or_else(|| syntax_symbol_starting_at(symbols, first))
        .or_else(|| {
            symbols
                .iter()
                .filter(|s| {
                    s.name == name && (first..=last).contains(&(s.range_start_line as usize))
                })
                .min_by_key(|s| s.range_start_line)
        })
}

/// The innermost outline symbol whose range starts on `line`: the one a
/// symbol tab spanning from that line is showing.
fn syntax_symbol_starting_at(
    symbols: &[crate::lsp::manager::OutlineSymbol],
    line: usize,
) -> Option<&crate::lsp::manager::OutlineSymbol> {
    symbols
        .iter()
        .filter(|s| s.range_start_line as usize == line)
        .rev()
        .min_by_key(|s| s.range_end_line.saturating_sub(s.range_start_line))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fn f` occupying bytes 100..200 of some buffer.
    fn sym() -> SymbolRange {
        SymbolRange::new(100, 200)
    }

    fn outline(name: &str, from: u32, to: u32) -> crate::lsp::manager::OutlineSymbol {
        crate::lsp::manager::OutlineSymbol {
            name: String::from(name),
            detail: None,
            kind: crate::lsp::manager::OutlineKind::Function,
            depth: 0,
            line: from,
            character: 0,
            range_start_line: from,
            range_end_line: to,
            range_start_character: 0,
            range_end_character: u32::MAX,
        }
    }

    /// The INNERMOST enclosing symbol wins.
    ///
    /// Opening a symbol tab from inside a method should show the method, not
    /// the `impl` that contains it — the enclosing block is almost never
    /// what was meant. Decided by the narrowest span rather than by depth,
    /// since two symbols can share a depth while one contains the other.
    #[test]
    fn the_innermost_enclosing_symbol_wins() {
        let syms = vec![
            outline("impl Foo", 10, 60),
            outline("fn render", 20, 30),
            outline("fn other", 40, 50),
        ];
        let at = |line: u32| enclosing_symbol(&syms, line).map(|s| s.name.as_str());

        assert_eq!(at(25), Some("fn render"), "the method, not its impl");
        assert_eq!(at(45), Some("fn other"));
        // Between the methods but inside the impl: the impl is the answer,
        // because it really is the innermost thing containing that line.
        assert_eq!(at(35), Some("impl Foo"));
        // The boundary lines belong to the symbol they open and close.
        assert_eq!(at(20), Some("fn render"));
        assert_eq!(at(30), Some("fn render"));
        // Outside everything.
        assert_eq!(at(5), None);
        assert_eq!(at(99), None);
        assert_eq!(enclosing_symbol(&[], 1).map(|s| s.name.as_str()), None);

        // IDENTICAL spans: the LAST wins, matching `follow_caret`'s
        // `span <= best_span`. Symbols arrive parents-before-children, so
        // keeping the first would return the parent — and the same cursor
        // would then highlight one symbol in the Outline and open a
        // different one as a tab. Neither answer is obviously right; two
        // pickers disagreeing is definitely wrong.
        let tied = vec![outline("impl Tiny", 7, 7), outline("fn tiny", 7, 7)];
        assert_eq!(
            enclosing_symbol(&tied, 7).map(|s| s.name.as_str()),
            Some("fn tiny"),
            "on a tie the child wins, as the Outline already decides"
        );
    }

    /// An edit inside the symbol RESIZES it; the tab stays on its function.
    ///
    /// This is the case a shift would break, and it is the common one — a
    /// symbol tab exists to be typed in. Shifting instead of resizing slides
    /// the range off the end of the very function it is showing.
    #[test]
    fn typing_inside_the_symbol_grows_it_rather_than_moving_it() {
        // Insert 10 bytes in the middle.
        assert_eq!(
            sym().after_edit(150, 0, 10),
            RangeAfterEdit::At(SymbolRange::new(100, 210)),
            "the start must not move when the edit is inside"
        );
        // Delete 20 from the middle.
        assert_eq!(
            sym().after_edit(150, 20, 0),
            RangeAfterEdit::At(SymbolRange::new(100, 180))
        );
        // Replace 20 with 5.
        assert_eq!(
            sym().after_edit(150, 20, 5),
            RangeAfterEdit::At(SymbolRange::new(100, 185))
        );
        // Right at the inner edge of the start: still inside.
        assert_eq!(
            sym().after_edit(100, 0, 7),
            RangeAfterEdit::At(SymbolRange::new(100, 207))
        );
    }

    /// An edit above shifts the whole range; one below moves nothing.
    #[test]
    fn an_edit_above_shifts_and_one_below_does_nothing() {
        assert_eq!(
            sym().after_edit(10, 0, 30),
            RangeAfterEdit::At(SymbolRange::new(130, 230)),
            "an insertion above slides the symbol down"
        );
        assert_eq!(
            sym().after_edit(10, 30, 0),
            RangeAfterEdit::At(SymbolRange::new(70, 170)),
            "a deletion above slides it up"
        );
        assert_eq!(
            sym().after_edit(500, 40, 3),
            RangeAfterEdit::At(sym()),
            "an edit past the end must not move the symbol at all"
        );
        // Exactly at the end offset is BELOW: text appended after the
        // symbol's last byte belongs to what follows it.
        assert_eq!(sym().after_edit(200, 0, 12), RangeAfterEdit::At(sym()));
    }

    /// An edit ending exactly at the start is ABOVE, not inside.
    ///
    /// Text inserted at the boundary belongs to whatever precedes the
    /// symbol. Counting it as inside would make every keystroke on the line
    /// above silently extend the tab upward until it showed the neighbouring
    /// function too.
    #[test]
    fn the_start_boundary_belongs_to_what_precedes_the_symbol() {
        assert_eq!(
            sym().after_edit(100, 0, 5),
            RangeAfterEdit::At(SymbolRange::new(100, 205)),
            "an insertion AT the start is inside — it lands within the symbol"
        );
        assert_eq!(
            sym().after_edit(90, 10, 0),
            RangeAfterEdit::At(SymbolRange::new(90, 190)),
            "a deletion ending exactly at the start is above"
        );
        // Replacing bytes 95..100 with 20 bytes is a net +15, so the symbol
        // slides by 15 rather than by the inserted count. My first
        // expectation here said 110, which is the length of the insertion
        // rather than the delta — the arithmetic the code does is right.
        assert_eq!(
            sym().after_edit(95, 5, 20),
            RangeAfterEdit::At(SymbolRange::new(115, 215)),
            "a replacement ending at the start shifts by the NET change"
        );
    }

    /// A symbol that was deleted, or half-deleted, closes rather than
    /// re-anchoring.
    ///
    /// The straddle case is the one worth being strict about: the surviving
    /// range would be part of a function glued to whatever the edit left,
    /// and a tab titled `render · app.rs` showing that is a lie. Closing
    /// with a notice is honest.
    #[test]
    fn a_deleted_or_straddled_symbol_reports_gone() {
        // Exactly covering it.
        assert_eq!(sym().after_edit(100, 100, 0), RangeAfterEdit::Gone);
        // Covering more than it.
        assert_eq!(sym().after_edit(50, 300, 0), RangeAfterEdit::Gone);
        // Straddling the START: begins above, ends inside.
        assert_eq!(sym().after_edit(90, 30, 5), RangeAfterEdit::Gone);
        // Straddling the END: begins inside, ends below.
        assert_eq!(sym().after_edit(180, 40, 5), RangeAfterEdit::Gone);
        // Replaced by something, rather than deleted: still gone.
        assert_eq!(sym().after_edit(100, 100, 60), RangeAfterEdit::Gone);
    }

    /// The arithmetic holds for a symbol at the very start of a file, where
    /// a naive `start - removed` would underflow.
    #[test]
    fn a_symbol_at_offset_zero_survives_edits_around_it() {
        let head = SymbolRange::new(0, 50);
        assert_eq!(
            head.after_edit(10, 5, 0),
            RangeAfterEdit::At(SymbolRange::new(0, 45)),
            "an inside deletion shrinks it"
        );
        assert_eq!(
            head.after_edit(0, 0, 9),
            RangeAfterEdit::At(SymbolRange::new(0, 59)),
            "an insertion at byte 0 is inside a symbol starting there"
        );
        assert_eq!(head.after_edit(0, 50, 0), RangeAfterEdit::Gone);
        assert_eq!(head.len(), 50);
        assert!(!head.is_empty());
    }

    fn rust() -> Option<crate::highlight::LangKind> {
        crate::highlight::lang_for_extension("rs")
    }

    /// Replace the first `from` in `text` with `to`: one local edit.
    fn edit(text: &str, from: &str, to: &str) -> String {
        text.replacen(from, to, 1)
    }

    /// The diff reports exactly the replaced span, and never splits a char.
    #[test]
    fn a_single_edit_span_is_the_replaced_bytes() {
        assert_eq!(single_edit_span("abc", "abc"), None);
        assert_eq!(single_edit_span("abc", "aXbc"), Some((1, 0, 1)), "insert");
        assert_eq!(single_edit_span("abc", "ac"), Some((1, 1, 0)), "delete");
        assert_eq!(single_edit_span("abc", "aXc"), Some((1, 1, 1)), "replace");
        // A repeated letter: prefix and suffix must not overlap, or the
        // lengths go negative.
        assert_eq!(single_edit_span("aa", "aaa"), Some((2, 0, 1)));
        assert_eq!(single_edit_span("aaa", "aa"), Some((2, 1, 0)));
        // `é` (C3 A9) -> `è` (C3 A8): the shared lead byte stays inside the
        // span on both ends.
        let (at, removed, inserted) = single_edit_span("xéy", "xèy").unwrap();
        assert_eq!((at, removed, inserted), (1, 2, 2));
        assert!("xéy".is_char_boundary(at) && "xéy".is_char_boundary(at + removed));
    }

    /// The last line has no separator after it, so its range stops at the
    /// end of the text: a byte further would run off the buffer.
    #[test]
    fn line_ranges_follow_the_separator_model() {
        let text = "a\nbb\nccc";
        assert_eq!(range_for_lines(text, 1, 1), SymbolRange::new(2, 4));
        assert_eq!(range_for_lines(text, 1, 2), SymbolRange::new(2, 8));
        assert_eq!(range_for_lines(text, 2, 2).end, text.len());
        assert_eq!(lines_of(text, SymbolRange::new(2, 8)), (1, 2));
        assert_eq!(lines_of(text, SymbolRange::new(2, 4)), (1, 1));
        assert_eq!(lines_of(text, SymbolRange::new(0, 1)), (0, 0));
    }

    const SRC: &str = "fn alpha() {\n    1\n}\n\nfn beta() {\n    2\n}";

    fn beta_view() -> SymbolView {
        SymbolView::new(String::from("beta"), String::from(SRC), 4, 6, 1, rust())
    }

    /// Lines typed above the symbol move the clip down; lines typed inside
    /// grow it; a line below leaves it alone.
    #[test]
    fn a_symbol_view_follows_local_edits() {
        let mut v = beta_view();
        assert_eq!((v.first, v.last), (4, 6));

        let above = edit(SRC, "    1\n", "    1\n    0\n");
        assert_eq!(v.follow(above.clone(), 2, rust(), None), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (5, 7), "moved down one line");

        let inside = edit(&above, "    2\n", "    2\n    3\n");
        assert_eq!(v.follow(inside.clone(), 3, rust(), None), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (5, 8), "grew by one line");

        let below = format!("{inside}\n\nfn gamma() {{}}");
        assert_eq!(v.follow(below, 4, rust(), None), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (5, 8), "untouched by text below");
        assert_eq!(v.seen_seq, 4);
    }

    /// Renaming the symbol on its own first line retitles the tab.
    #[test]
    fn renaming_the_symbol_retitles_its_view() {
        let mut v = beta_view();
        let renamed = edit(SRC, "fn beta", "fn betamax");
        assert_eq!(
            v.follow(renamed, 2, rust(), None),
            ViewUpdate::Renamed(String::from("beta"))
        );
        assert_eq!(v.name, "betamax");
        assert_eq!((v.first, v.last), (4, 6));
    }

    /// Deleting the symbol closes its view; replacing text that straddles
    /// it, while the symbol survives by name, re-anchors instead.
    #[test]
    fn a_lost_range_reanchors_by_name_or_reports_gone() {
        let mut v = beta_view();
        // One edit spanning from inside alpha into beta's body, leaving a
        // fresh `fn beta` behind: the byte range straddles, the name finds it.
        let straddled = edit(
            SRC,
            "    1\n}\n\nfn beta() {\n    2",
            "    9\n}\nfn beta() {\n    8",
        );
        assert_eq!(v.follow(straddled, 2, rust(), None), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (3, 5));

        let mut v = beta_view();
        let gone = edit(SRC, "\n\nfn beta() {\n    2\n}", "");
        assert_eq!(v.follow(gone, 2, rust(), None), ViewUpdate::Gone);
    }

    /// A caret in another tab (`own: false`) at (`row`, `col`).
    fn there(row: usize, col: usize) -> Option<Caret> {
        Some(Caret {
            row,
            col,
            own: false,
        })
    }

    /// Enter at the end of the line ABOVE a symbol, from another tab, puts
    /// the new line above it; what is then typed there stays out of it, and
    /// does not retitle it.
    #[test]
    fn a_line_opened_just_above_a_symbol_stays_above_it() {
        let mut v = beta_view();
        // Enter after the blank line 3: the caret lands on the new line 4.
        let opened = edit(SRC, "}\n\nfn beta", "}\n\n\nfn beta");
        assert_eq!(
            v.follow(opened.clone(), 2, rust(), there(4, 0)),
            ViewUpdate::Kept
        );
        assert_eq!(
            (v.first, v.last),
            (5, 7),
            "moved down, no blank line gained"
        );

        let typed = edit(&opened, "\n\nfn beta", "\nfn c() {}\nfn beta");
        assert_eq!(v.follow(typed, 3, rust(), there(4, 9)), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (5, 7));
        assert_eq!(v.name, "beta");
    }

    /// Enter at column 0 of a symbol's first line, from another tab, pushes
    /// the whole symbol down.
    #[test]
    fn a_line_opened_before_a_symbol_from_another_tab_is_above_it() {
        let mut v = beta_view();
        let opened = edit(SRC, "fn beta", "\nfn beta");
        assert_eq!(v.follow(opened, 2, rust(), there(5, 0)), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (5, 7));
    }

    /// Enter on a symbol's last line, typed in its own tab, grows it: the
    /// new line is the symbol's, not the start of what follows.
    #[test]
    fn a_line_opened_at_a_symbols_end_from_its_own_tab_grows_it() {
        let mut v = beta_view();
        let opened = format!("{SRC}\n");
        let own = Some(Caret {
            row: 7,
            col: 0,
            own: true,
        });
        assert_eq!(v.follow(opened.clone(), 2, rust(), own), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (4, 7));

        // The same text from another tab is below the symbol.
        let mut v = beta_view();
        assert_eq!(v.follow(opened, 2, rust(), there(7, 0)), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (4, 6));
    }

    /// A foreign tab typing after the closing `}` leaves the range short of
    /// the line's end; Enter at that end from the symbol's own tab still
    /// grows it.
    #[test]
    fn own_enter_after_foreign_text_on_the_last_line_still_grows_it() {
        let mut v = beta_view();
        let typed = format!("{SRC} // x");
        assert_eq!(
            v.follow(typed.clone(), 2, rust(), there(6, 6)),
            ViewUpdate::Kept
        );
        assert_eq!((v.first, v.last), (4, 6));
        let opened = format!("{typed}\n");
        let own = Some(Caret {
            row: 7,
            col: 0,
            own: true,
        });
        assert_eq!(v.follow(opened, 3, rust(), own), ViewUpdate::Kept);
        assert_eq!((v.first, v.last), (4, 7));
    }

    /// Enter at the start of the heading, typed in the symbol's own tab,
    /// carries the heading down with it: renaming it afterwards still
    /// retitles the tab.
    #[test]
    fn a_line_opened_before_the_heading_carries_it_down() {
        let mut v = beta_view();
        let opened = edit(SRC, "\n\nfn beta", "\n\n\nfn beta");
        let own = Some(Caret {
            row: 5,
            col: 0,
            own: true,
        });
        assert_eq!(v.follow(opened.clone(), 2, rust(), own), ViewUpdate::Kept);
        let renamed = edit(&opened, "fn beta", "fn betamax");
        assert_eq!(
            v.follow(renamed, 3, rust(), None),
            ViewUpdate::Renamed(String::from("beta"))
        );
    }

    /// A lost range does not re-anchor to another symbol that only shares
    /// the name: deleting `B::new` closes its tab rather than moving it to
    /// `A::new`.
    #[test]
    fn a_deleted_symbol_does_not_reanchor_to_a_namesake() {
        let src = "impl A {\n    fn new() {}\n}\nimpl B {\n    fn new() {}\n}";
        let mut v = SymbolView::new(String::from("new"), String::from(src), 4, 4, 1, rust());
        let gone = edit(src, "impl B {\n    fn new() {}\n}", "impl B {\n}");
        assert_eq!(v.follow(gone, 2, rust(), None), ViewUpdate::Gone);
    }

    /// A range that opens with a doc comment, as an LSP outline's does,
    /// still finds its symbol, so a rename retitles the tab.
    #[test]
    fn a_documented_symbol_still_follows_a_rename() {
        let src = "fn alpha() {}\n/// Doc.\n#[inline]\nfn beta() {\n    2\n}";
        let mut v = SymbolView::new(String::from("beta"), String::from(src), 1, 5, 1, rust());
        let renamed = edit(src, "fn beta", "fn betamax");
        assert_eq!(
            v.follow(renamed, 2, rust(), None),
            ViewUpdate::Renamed(String::from("beta"))
        );
        assert_eq!((v.first, v.last), (1, 5));
    }

    /// Lines removed above the heading inside the range carry the heading
    /// with them: an edit on what is now a nested item's line is not a
    /// rename, and a rename on the heading's new line still is.
    #[test]
    fn the_heading_moves_with_lines_removed_above_it() {
        let src = "/// Doc.\nmod m {\n    fn a() {}\n}";
        let mut v = SymbolView::new(String::from("m"), String::from(src), 0, 3, 1, rust());
        let undocumented = edit(src, "/// Doc.\n", "");
        assert_eq!(
            v.follow(undocumented.clone(), 2, rust(), None),
            ViewUpdate::Kept
        );
        let nested = edit(&undocumented, "fn a", "fn ab");
        assert_eq!(v.follow(nested.clone(), 3, rust(), None), ViewUpdate::Kept);
        assert_eq!(
            v.follow(edit(&nested, "mod m", "mod mm"), 4, rust(), None),
            ViewUpdate::Renamed(String::from("m"))
        );
    }

    /// A straddling edit that also collapses more lines above the symbol
    /// than it has (a formatter's merged edit) still re-finds it where it
    /// now is.
    #[test]
    fn a_straddling_edit_that_shifts_the_symbol_far_re_anchors_it() {
        let src = "fn alpha(\n    a: u8,\n    b: u8,\n    c: u8,\n    d: u8,\n    e: u8,\n) {}\nfn beta() {\n    2\n}";
        let mut v = SymbolView::new(String::from("beta"), String::from(src), 7, 9, 1, rust());
        let formatted = "fn alpha(a: u8, b: u8, c: u8, d: u8, e: u8) {}\nfn beta() {\n    3\n}";
        assert_eq!(
            v.follow(String::from(formatted), 2, rust(), None),
            ViewUpdate::Kept
        );
        assert_eq!((v.first, v.last), (1, 3));
    }

    /// The caret moves an ambiguous span to where it was typed, and leaves
    /// one that does not fit (a paste elsewhere) alone.
    #[test]
    fn the_caret_settles_an_ambiguous_span() {
        let (old, new) = ("}\n\nfn", "}\n\n\nfn");
        let span = single_edit_span(old, new).unwrap();
        assert_eq!(span, (3, 0, 1));
        assert_eq!(settle_on_caret(old, new, span, 2), (1, 0, 1));
        assert_eq!(settle_on_caret(old, new, span, 6), span, "does not fit");
        assert_eq!(caret_offset("ab\nçd", 1, 1), 5, "char col, byte offset");
        assert_eq!(caret_offset("ab", 5, 0), 2, "past the end clamps");
    }

    /// #1047: Rename Symbol (F2) or Replace All renames both the definition
    /// and call sites outside the symbol's range in one step; the spanning
    /// edit must re-anchor and report `Renamed` instead of closing the tab.
    #[test]
    fn multi_site_rename_keeps_and_retitles_symbol_tab() {
        let py = || Some(crate::highlight::LangKind::Python);
        let src = "\
def subtotal(lines):
    return sum(q * p for q, p in lines)


def grand_total(lines, discount=0.0):
    base = subtotal(lines)
    return round(base - discount, 2)


def format_invoice(lines):
    return f\"Total: {grand_total(lines):.2f}\"
";
        // Call site below the definition (the issue repro).
        let mut v = SymbolView::new(
            String::from("grand_total"),
            String::from(src),
            4,
            6,
            1,
            py(),
        );
        let renamed = src.replace("grand_total", "invoice_total");
        assert_eq!(
            v.follow(renamed, 2, py(), None),
            ViewUpdate::Renamed(String::from("grand_total"))
        );
        assert_eq!(v.name, "invoice_total");
        assert_eq!((v.first, v.last), (4, 6));

        // Call sites both above AND below the definition.
        let src_both = "\
def header(lines):
    return grand_total(lines)


def grand_total(lines):
    return sum(lines)


def footer(lines):
    return grand_total(lines)
";
        let mut v2 = SymbolView::new(
            String::from("grand_total"),
            String::from(src_both),
            4,
            5,
            1,
            py(),
        );
        let renamed2 = src_both.replace("grand_total", "invoice_total");
        assert_eq!(
            v2.follow(renamed2, 2, py(), None),
            ViewUpdate::Renamed(String::from("grand_total"))
        );
        assert_eq!(v2.name, "invoice_total");
        assert_eq!((v2.first, v2.last), (4, 5));

        // Negative: deleting `beta` so `gamma` slides onto `beta`'s line must
        // still report `Gone`, not pretend `beta` was renamed to `gamma`.
        let src_del = "\
def alpha():
    return 1

def beta():
    return 2

def gamma():
    return 3
";
        let mut v3 = SymbolView::new(String::from("beta"), String::from(src_del), 3, 4, 1, py());
        let deleted = "\
def alpha():
    return 1

def gamma():
    return 3
";
        assert_eq!(
            v3.follow(String::from(deleted), 2, py(), None),
            ViewUpdate::Gone
        );

        // Method rename whose target name already exists on another type in the
        // same file (`Widget::display` -> `render` while `Gadget::render`
        // exists) must still keep and retitle the tab.
        let src_method = "\
impl Widget {
    fn display(&self) {}
}

impl Gadget {
    fn render(&self) {}
}

fn use_widget(w: &Widget) {
    w.display();
}
";
        let mut v4 = SymbolView::new(
            String::from("display"),
            String::from(src_method),
            1,
            1,
            1,
            rust(),
        );
        let renamed_method = src_method.replace("display", "render");
        assert_eq!(
            v4.follow(renamed_method, 2, rust(), None),
            ViewUpdate::Renamed(String::from("display"))
        );
        assert_eq!(v4.name, "render");
        assert_eq!((v4.first, v4.last), (1, 1));

        // Negative: deleting `Widget::display` so a neighbouring `Widget::render`
        // slides onto its line still reports `Gone`, even when `Gadget::render`
        // also exists.
        let src_method_del = "\
impl Widget {
    fn display(&self) {}
    fn render(&self) {}
}

impl Gadget {
    fn render(&self) {}
}
";
        let mut v5 = SymbolView::new(
            String::from("display"),
            String::from(src_method_del),
            1,
            1,
            1,
            rust(),
        );
        let deleted_method = src_method_del.replace("    fn display(&self) {}\n", "");
        assert_eq!(v5.follow(deleted_method, 2, rust(), None), ViewUpdate::Gone);

        // Negative: two same-shape symbols sharing the head line that BOTH
        // rename under Replace All (`fn foo() {} fn foobar() {}` ->
        // `fn bar() {} fn barbar() {}`) are ambiguous, so the tab reports
        // `Gone` instead of silently switching identity to the other function.
        let src_same_line = "\
fn foo() {} fn foobar() {}

fn caller() {
    foo();
    foobar();
}
";
        let mut v6 = SymbolView::new(
            String::from("foobar"),
            String::from(src_same_line),
            0,
            0,
            1,
            rust(),
        );
        let replaced_both = src_same_line.replace("foo", "bar");
        assert_eq!(v6.follow(replaced_both, 2, rust(), None), ViewUpdate::Gone);
    }
}

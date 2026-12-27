//! Stage or unstage one hunk of the HEAD-to-working-tree diff, or some of its
//! lines, against whatever the index already holds (#1090).
//!
//! The Source Control diff compares HEAD with the working tree, but Stage and
//! Unstage write the index, which may already hold part of the change (an
//! earlier Stage Selected Ranges, or `git add -p`). A patch cut from the
//! HEAD-to-working-tree rows only applies while the index still equals HEAD
//! there. So the index's own text for the hunk is found first, between lines
//! that HEAD, the index and the working tree all agree on, and only that
//! stretch of the index is rewritten: to the working tree's lines (Stage), to
//! HEAD's (Unstage), or, for selected lines, to what the index holds now with
//! just those rows switched. Wherever the index's text cannot be placed or
//! read that way, the action is refused with the reason instead of guessed.

use super::*;
use crate::diff::DiffRow;

/// One version of a file, split the way hunk staging compares it: each line
/// without its `\n` (nor the `\r` of a `\r\n`), which lines ended in `\r\n`,
/// and whether the last line has no newline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileLines {
    pub lines: Vec<String>,
    pub crlf: Vec<bool>,
    pub no_final_nl: bool,
}

impl FileLines {
    /// Split `raw` into lines. A `\r` before a `\n` is the line ending, not
    /// text; one ending an unterminated last line stays in its text.
    pub fn parse(raw: &str) -> Self {
        if raw.is_empty() {
            return Self::default();
        }
        let no_final_nl = !raw.ends_with('\n');
        let body = raw.strip_suffix('\n').unwrap_or(raw);
        let pieces: Vec<&str> = body.split('\n').collect();
        let last = pieces.len() - 1;
        let mut lines = Vec::with_capacity(pieces.len());
        let mut crlf = Vec::with_capacity(pieces.len());
        for (i, piece) in pieces.into_iter().enumerate() {
            let terminated = i < last || !no_final_nl;
            match piece.strip_suffix('\r') {
                Some(text) if terminated => {
                    lines.push(text.to_string());
                    crlf.push(true);
                }
                _ => {
                    lines.push(piece.to_string());
                    crlf.push(false);
                }
            }
        }
        Self {
            lines,
            crlf,
            no_final_nl,
        }
    }

    fn len(&self) -> usize {
        self.lines.len()
    }

    /// Line `i` as this file holds it.
    fn line(&self, i: usize) -> Line {
        Line {
            text: self.lines[i].clone(),
            cr: self.crlf.get(i).copied().unwrap_or(false),
            open: i + 1 == self.lines.len() && self.no_final_nl,
        }
    }
}

/// One line of a file: its text, whether it ends in `\r\n`, and whether it
/// is the file's last line with no newline after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    text: String,
    cr: bool,
    open: bool,
}

impl Line {
    /// Two versions hold "the same line" when the text and the missing final
    /// newline agree; `\r\n` against `\n` is a checkout spelling, which the
    /// diff the reader picks from does not show either.
    fn same_as(&self, other: &Line) -> bool {
        self.text == other.text && self.open == other.open
    }
}

/// Which way a hunk action moves the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkAction {
    /// Make the index hold the working tree's lines.
    Stage,
    /// Make the index hold HEAD's lines again.
    Unstage,
}

/// What to stage or unstage, read off a HEAD-to-working-tree diff.
pub struct HunkRequest<'a> {
    /// The path relative to the repository top level, for the patch header.
    pub rel: &'a str,
    /// The file at HEAD, the left side of `rows`.
    pub head: &'a FileLines,
    /// The file in the working tree, the right side of `rows`.
    pub work: &'a FileLines,
    /// The diff's rows.
    pub rows: &'a [DiffRow],
    /// Inclusive row range: a hunk, or the reader's selection.
    pub picked: (usize, usize),
    /// True for the whole hunk(s) `picked` touches, false for only the
    /// changed rows inside `picked` (Stage Selected Ranges).
    pub whole_hunks: bool,
    pub action: HunkAction,
}

/// What a hunk action does to the index.
#[derive(Debug, PartialEq, Eq)]
pub enum IndexEdit {
    /// The index already holds what the action asks for.
    Unchanged,
    /// A patch of the index, exact against its current text, for
    /// `git apply --cached`.
    Patch(String),
}

/// Neighbouring lines of the hunk are changed in the index itself.
pub const REFUSE_NEIGHBOURS: &str = "The index has a change next to this hunk that the diff does not show: stage or unstage the whole file instead";
/// The index holds a version of the hunk that is neither HEAD's nor the
/// working tree's lines.
pub const REFUSE_EDITED: &str = "The staged text of this hunk differs from both HEAD and the file: stage or unstage the whole hunk instead";
/// Repeated lines leave it open which of them the index holds.
pub const REFUSE_AMBIGUOUS: &str = "Cannot tell which of this hunk's repeated lines are staged: stage or unstage the whole hunk instead";
/// The line-by-line search would be too slow to run on a keypress.
pub const REFUSE_TOO_LARGE: &str =
    "This hunk is too large to stage line by line: stage or unstage the whole hunk instead";
/// The rows do not describe the two texts (a stale view).
pub const REFUSE_STALE: &str =
    "The file or HEAD changed since this diff was drawn: check the updated diff and try again";

/// Most cells the selected-lines search may visit (rows times index lines)
/// before the action is refused rather than block the keypress.
const MAX_SEARCH_CELLS: usize = 1 << 21;

/// Lines of context around each change in the patch, as `git diff` writes.
const CONTEXT: usize = 3;

/// A request with how `git add` spells this path's working-tree lines.
struct Plan<'a> {
    req: &'a HunkRequest<'a>,
    /// `git add` turns this path's `\r\n` into `\n`.
    clean_cr: bool,
}

impl<'a> std::ops::Deref for Plan<'a> {
    type Target = HunkRequest<'a>;
    fn deref(&self) -> &Self::Target {
        self.req
    }
}

/// The patch that applies `req` to an index holding `index`, or why it is
/// refused. `clean_cr` says `git add` turns this path's `\r\n` into `\n`,
/// so working-tree lines go into the index spelled that way.
pub fn plan_index_edit(
    req: &HunkRequest,
    index: &FileLines,
    clean_cr: bool,
) -> Result<IndexEdit, String> {
    let req = &Plan { req, clean_cr };
    let rows = req.rows;
    if rows.is_empty() {
        return Ok(IndexEdit::Unchanged);
    }
    check_rows(req)?;
    let is_change = |i: usize| !matches!(rows[i], DiffRow::Equal { .. });
    let lo = req.picked.0.min(req.picked.1);
    let hi = req.picked.0.max(req.picked.1).min(rows.len() - 1);
    // Every change run (hunk) the picked rows touch.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = lo;
    while i <= hi {
        if !is_change(i) {
            i += 1;
            continue;
        }
        let mut s = i;
        while s > 0 && is_change(s - 1) {
            s -= 1;
        }
        let mut e = i;
        while e + 1 < rows.len() && is_change(e + 1) {
            e += 1;
        }
        runs.push((s, e));
        i = e + 1;
    }
    if runs.is_empty() {
        return Ok(IndexEdit::Unchanged);
    }
    let head_to_index = equal_lines(req.head, index);
    let work_to_index = equal_lines(req.work, index);
    // The index line an Equal row's two lines both sit on, when the three
    // versions agree about it: the only lines a hunk can be placed between.
    let anchor = |row: usize| match rows[row] {
        DiffRow::Equal { left, right } => {
            let at = head_to_index[left]?;
            (work_to_index[right] == Some(at)).then_some(at)
        }
        _ => None,
    };
    let mut edits: Vec<Edit> = Vec::new();
    for (s, e) in runs {
        let start = if s == 0 {
            0
        } else {
            anchor(s - 1).ok_or(REFUSE_NEIGHBOURS)? + 1
        };
        let end = if e + 1 == rows.len() {
            index.len()
        } else {
            anchor(e + 1).ok_or(REFUSE_NEIGHBOURS)?
        };
        if end < start {
            return Err(REFUSE_NEIGHBOURS.into());
        }
        let run = &rows[s..=e];
        let mut picked: Vec<bool> = (s..=e)
            .map(|r| req.whole_hunks || (lo..=hi).contains(&r))
            .collect();
        // A line whose only change is its final newline goes with any
        // picked row of its hunk (#1232): the lines added after it need
        // that newline, and a deletion before it needs the line to lose it.
        if picked.iter().any(|&p| p) {
            for (k, row) in run.iter().enumerate() {
                if newline_only(req, row) {
                    picked[k] = true;
                }
            }
        }
        let region: Vec<Line> = (start..end).map(|i| index.line(i)).collect();
        let lines = if picked.iter().all(|&p| p) {
            run.iter().filter_map(|row| target_line(req, row)).collect()
        } else {
            mixed_region(req, run, &picked, &region)?
        };
        let at_eof = end == index.len();
        if lines
            .iter()
            .enumerate()
            .any(|(k, l)| l.open && !(at_eof && k + 1 == lines.len()))
        {
            // Only the file's last line may lack a newline.
            return Err(REFUSE_EDITED.into());
        }
        if lines.len() == region.len() && lines.iter().zip(&region).all(|(a, b)| a.same_as(b)) {
            continue;
        }
        edits.push(Edit { start, end, lines });
    }
    if edits.is_empty() {
        return Ok(IndexEdit::Unchanged);
    }
    Ok(IndexEdit::Patch(index_patch(req.rel, index, edits)))
}

/// Refuse rows that do not describe `head` and `work` line for line, in
/// order: a hunk located with them would land on the wrong lines.
fn check_rows(req: &HunkRequest) -> Result<(), String> {
    let (mut l, mut r) = (0usize, 0usize);
    for row in req.rows {
        let (left, right) = match *row {
            DiffRow::Equal { left, right } | DiffRow::Replaced { left, right } => {
                (Some(left), Some(right))
            }
            DiffRow::Removed { left } => (Some(left), None),
            DiffRow::Added { right } => (None, Some(right)),
        };
        if let Some(left) = left {
            if left != l || left >= req.head.len() {
                return Err(REFUSE_STALE.into());
            }
            l += 1;
        }
        if let Some(right) = right {
            if right != r || right >= req.work.len() {
                return Err(REFUSE_STALE.into());
            }
            r += 1;
        }
    }
    if l != req.head.len() || r != req.work.len() {
        return Err(REFUSE_STALE.into());
    }
    Ok(())
}

/// For each line of `from`, the line of `to` a diff of the two pairs it
/// with unchanged, if any.
fn equal_lines(from: &FileLines, to: &FileLines) -> Vec<Option<usize>> {
    let (rows, _) =
        crate::diff::build_diff_rows_within(&from.lines, &to.lines, crate::diff::DIFF_DEADLINE);
    let mut map = vec![None; from.len()];
    for row in rows {
        if let DiffRow::Equal { left, right } = row
            && from.line(left).same_as(&to.line(right))
        {
            map[left] = Some(right);
        }
    }
    map
}

/// A row whose two lines differ only in the final newline (#1232).
fn newline_only(req: &Plan, row: &DiffRow) -> bool {
    match *row {
        DiffRow::Replaced { left, right } => req.head.lines[left] == req.work.lines[right],
        _ => false,
    }
}

/// A row's line in HEAD (`None` for an added row).
fn head_line(req: &Plan, row: &DiffRow) -> Option<Line> {
    match *row {
        DiffRow::Removed { left } | DiffRow::Replaced { left, .. } => Some(req.head.line(left)),
        _ => None,
    }
}

/// A row's line in the working tree (`None` for a removed row), spelled the
/// way `git add` would store it.
fn work_line(req: &Plan, row: &DiffRow) -> Option<Line> {
    match *row {
        DiffRow::Added { right } | DiffRow::Replaced { right, .. } => {
            let mut line = req.work.line(right);
            if req.clean_cr {
                line.cr = false;
            }
            Some(line)
        }
        _ => None,
    }
}

/// The line a picked row leaves in the index.
fn target_line(req: &Plan, row: &DiffRow) -> Option<Line> {
    match req.action {
        HunkAction::Stage => work_line(req, row),
        HunkAction::Unstage => head_line(req, row),
    }
}

/// The hunk's new index text when only some of its rows are picked: each
/// unpicked row keeps the line the index holds for it now, each picked row
/// takes its target line. Which line the index holds for a row is read by
/// splitting the index's text into the rows' HEAD or working-tree lines, in
/// order; when no split exists, or more than one puts different text on an
/// unpicked row, the hunk is refused rather than guessed.
fn mixed_region(
    req: &Plan,
    run: &[DiffRow],
    picked: &[bool],
    region: &[Line],
) -> Result<Vec<Line>, String> {
    let k = run.len();
    let m = region.len();
    if (k + 1).saturating_mul(m + 1) > MAX_SEARCH_CELLS {
        return Err(REFUSE_TOO_LARGE.into());
    }
    let options: Vec<[Option<Line>; 2]> = run
        .iter()
        .map(|row| [head_line(req, row), work_line(req, row)])
        .collect();
    // How many index lines an option takes at `p`, if it fits there.
    let fits = |opt: &Option<Line>, p: usize| -> Option<usize> {
        match opt {
            None => Some(0),
            Some(line) => (p < m && line.same_as(&region[p])).then_some(1),
        }
    };
    let cell = |j: usize, p: usize| j * (m + 1) + p;
    // reach[j][p]: rows before j can spell region[..p].
    let mut reach = vec![false; (k + 1) * (m + 1)];
    reach[cell(0, 0)] = true;
    for j in 0..k {
        for p in 0..=m {
            if !reach[cell(j, p)] {
                continue;
            }
            for opt in &options[j] {
                if let Some(n) = fits(opt, p) {
                    reach[cell(j + 1, p + n)] = true;
                }
            }
        }
    }
    // rest[j][p]: rows from j on can spell region[p..].
    let mut rest = vec![false; (k + 1) * (m + 1)];
    rest[cell(k, m)] = true;
    for j in (0..k).rev() {
        for p in 0..=m {
            rest[cell(j, p)] = options[j]
                .iter()
                .any(|opt| fits(opt, p).is_some_and(|n| rest[cell(j + 1, p + n)]));
        }
    }
    if !rest[cell(0, 0)] {
        return Err(REFUSE_EDITED.into());
    }
    let mut out = Vec::new();
    for j in 0..k {
        // Only uniqueness matters. Stop at the second distinct
        // (index line, count), even for thousands of repeated lines.
        let mut ways = Vec::with_capacity(2);
        'positions: for p in 0..=m {
            if !reach[cell(j, p)] {
                continue;
            }
            for opt in &options[j] {
                if let Some(n) = fits(opt, p)
                    && rest[cell(j + 1, p + n)]
                    && ways.last() != Some(&(p, n))
                {
                    ways.push((p, n));
                    if ways.len() == 2 {
                        break 'positions;
                    }
                }
            }
        }
        if picked[j] {
            let target = target_line(req, &run[j]);
            // Already as asked: keep the index's own spelling of it.
            match (ways.as_slice(), &target) {
                ([(p, 1)], Some(line)) if line.same_as(&region[*p]) => {
                    out.push(region[*p].clone());
                }
                _ => out.extend(target),
            }
        } else {
            match ways.as_slice() {
                [(p, n)] => out.extend(region[*p..*p + *n].iter().cloned()),
                _ => return Err(REFUSE_AMBIGUOUS.into()),
            }
        }
    }
    Ok(out)
}

/// The index lines `start..end` become `lines`.
struct Edit {
    start: usize,
    end: usize,
    lines: Vec<Line>,
}

/// A unified diff turning `old` (the index) into `old` with `edits` made,
/// each with up to [`CONTEXT`] lines of the index around it, and exact line
/// numbers so `git apply` finds every hunk where it was cut.
fn index_patch(rel: &str, old: &FileLines, mut edits: Vec<Edit>) -> String {
    const NO_NL: &str = "\\ No newline at end of file";
    // Trim what each edit leaves byte-for-byte as it is.
    for edit in &mut edits {
        let same_head = edit
            .lines
            .iter()
            .zip(edit.start..edit.end)
            .take_while(|(line, i)| **line == old.line(*i))
            .count();
        edit.start += same_head;
        edit.lines.drain(..same_head);
        while edit.start < edit.end
            && edit
                .lines
                .last()
                .is_some_and(|l| *l == old.line(edit.end - 1))
        {
            edit.end -= 1;
            edit.lines.pop();
        }
    }
    let new_no_final_nl = match edits.last() {
        Some(last) if last.end == old.len() => match last.lines.last() {
            Some(line) => line.open,
            // The line before the edit (if any) ends the file now; it had a
            // newline, since lines followed it.
            None => false,
        },
        _ => old.no_final_nl,
    };
    let new_len = edits
        .iter()
        .fold(old.len(), |n, e| n + e.lines.len() - (e.end - e.start));
    let body = |l: &Line| format!("{}{}", l.text, if l.cr { "\r" } else { "" });
    let mut out = format!("--- a/{rel}\n+++ b/{rel}\n");
    // Edits whose context windows meet go in one `@@` hunk.
    let mut groups: Vec<Vec<&Edit>> = Vec::new();
    for edit in &edits {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|prev| edit.start <= prev.end + 2 * CONTEXT) =>
            {
                group.push(edit)
            }
            _ => groups.push(vec![edit]),
        }
    }
    // New-file lines minus old-file lines of every hunk written so far.
    let mut shift: isize = 0;
    for group in groups {
        let first = group[0];
        let last = group[group.len() - 1];
        let from = first.start.saturating_sub(CONTEXT);
        let to = (last.end + CONTEXT).min(old.len());
        let mut lines: Vec<String> = Vec::new();
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let new_from = (from as isize + shift) as usize;
        let push_context = |i: usize, lines: &mut Vec<String>, new_at: usize| {
            lines.push(format!(" {}", body(&old.line(i))));
            if i + 1 == old.len() && old.no_final_nl && new_at + 1 == new_len {
                lines.push(NO_NL.into());
            }
        };
        let mut i = from;
        for edit in &group {
            while i < edit.start {
                push_context(i, &mut lines, new_from + new_count);
                old_count += 1;
                new_count += 1;
                i += 1;
            }
            for k in edit.start..edit.end {
                lines.push(format!("-{}", body(&old.line(k))));
                if k + 1 == old.len() && old.no_final_nl {
                    lines.push(NO_NL.into());
                }
                old_count += 1;
            }
            for line in &edit.lines {
                lines.push(format!("+{}", body(line)));
                if new_from + new_count + 1 == new_len && new_no_final_nl {
                    lines.push(NO_NL.into());
                }
                new_count += 1;
            }
            i = edit.end;
            shift += edit.lines.len() as isize - (edit.end - edit.start) as isize;
        }
        while i < to {
            push_context(i, &mut lines, new_from + new_count);
            old_count += 1;
            new_count += 1;
            i += 1;
        }
        // A side with no lines names the line before the hunk (`-N,0`).
        let old_start = if old_count == 0 { from } else { from + 1 };
        let new_start = if new_count == 0 {
            new_from
        } else {
            new_from + 1
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{}\n",
            lines.join("\n")
        ));
    }
    out
}

/// Stage or unstage `req` in the index of the repository at `root`: read
/// the index's text for the path, plan the edit and apply it. `Ok` tells
/// whether the index changed.
pub fn apply_hunk_to_index(root: &Path, req: &HunkRequest) -> Result<IndexEdit, String> {
    apply_hunk_at_snapshot(root, req, None)
}

/// The exact bytes behind an index-relative gutter, including line endings.
pub fn index_fingerprint(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

pub const REFUSE_INDEX: &str =
    "The index changed since the gutter was drawn. Review the updated changes and try again.";

/// A deletion picked from the gutter must still refer to the same index
/// contents, even if a different deletion now occupies the same row.
pub fn apply_hunk_at_snapshot(
    root: &Path,
    req: &HunkRequest,
    expected: Option<[u8; 32]>,
) -> Result<IndexEdit, String> {
    // A filtered file (Git LFS) keeps a pointer in the index, not the text
    // the diff shows, so only the whole file can be staged (#1238).
    if let Some(filter) = path_filter(root, req.rel) {
        let verb = match req.action {
            HunkAction::Stage => "stage",
            HunkAction::Unstage => "unstage",
        };
        return Err(format!(
            "{} uses the {filter} filter: {verb} the whole file, not a part",
            req.rel
        ));
    }
    let index = read_file_at_stage(root, req.rel, 0).map_err(|err| {
        format!(
            "Could not read {} from the index ({}): stage the whole file instead",
            req.rel,
            error_line(&err)
        )
    })?;
    if expected.is_some_and(|id| index_fingerprint(index.as_bytes()) != id) {
        return Err(REFUSE_INDEX.into());
    }
    let index = FileLines::parse(&index);
    // Only a staged working-tree line can carry a `\r` git would clean.
    let clean_cr = req.action == HunkAction::Stage
        && req.work.crlf.iter().any(|&cr| cr)
        && super::patches::strips_cr_on_add(root, req.rel);
    let edit = plan_index_edit(req, &index, clean_cr)?;
    if let IndexEdit::Patch(patch) = &edit {
        // Planning can be expensive. Check again before giving the exact
        // patch to Git, which checks its context under the index lock.
        if let Some(id) = expected
            && !read_file_at_stage(root, req.rel, 0)
                .is_ok_and(|text| index_fingerprint(text.as_bytes()) == id)
        {
            return Err(REFUSE_INDEX.into());
        }
        super::patches::apply_patch_to_index(root, patch)?;
    }
    Ok(edit)
}

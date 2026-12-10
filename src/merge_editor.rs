//! Three-way merge editor state (#253): VS Code's merge-editor model
//! adapted to the TUI. Current (ours) and Incoming (theirs) render as
//! read-only panes above an editable Result, with Base toggleable.
//!
//! The three-way computation diffs base→ours and base→theirs, clusters
//! overlapping hunks into conflict regions, and auto-resolves everything
//! else straight into the initial Result — the main UX win over the
//! in-buffer marker flow, where every hunk needs a click. The Result
//! buffer itself is the host editor's ordinary text buffer; this module
//! only tracks where each conflict region lives inside it and what state
//! the region is in.

use crate::diff::{DIFF_DEADLINE, DiffRow, build_diff_rows, build_diff_rows_within};
use crate::merge::ConflictBlock;

/// What the user decided for one conflict region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictState {
    /// Untouched: the Result still holds the base text for this region.
    Unresolved,
    /// Accept Current (ours).
    Current,
    /// Accept Incoming (theirs).
    Incoming,
    /// Accept Combination: ours then theirs.
    Both,
    /// Accept Combination: theirs then ours.
    BothReverse,
    /// Ignore: explicitly keep the base text.
    Base,
    /// The user edited the region by hand in the Result pane.
    Manual,
}

impl ConflictState {
    /// Counts toward "N of M resolved" — everything except Unresolved.
    pub fn resolved(self) -> bool {
        self != ConflictState::Unresolved
    }
}

/// One conflict region: the three-side content plus its current span in
/// the Result buffer. Side `*_start` fields index into the full side
/// texts, anchoring pane scroll during conflict navigation.
#[derive(Clone, Debug)]
pub struct MergeConflict {
    pub base: Vec<String>,
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
    /// First line of the region in the base / ours / theirs full texts.
    pub base_start: usize,
    pub ours_start: usize,
    pub theirs_start: usize,
    /// Current span in the Result buffer, maintained across accepts and
    /// (heuristically) across manual edits.
    pub result_start: usize,
    pub result_len: usize,
    pub state: ConflictState,
}

impl MergeConflict {
    /// The Result lines an accept action splices in for `state`.
    pub fn replacement(&self, state: ConflictState) -> Vec<String> {
        match state {
            ConflictState::Current => self.ours.clone(),
            ConflictState::Incoming => self.theirs.clone(),
            ConflictState::Both => {
                let mut v = self.ours.clone();
                v.extend(self.theirs.iter().cloned());
                v
            }
            ConflictState::BothReverse => {
                let mut v = self.theirs.clone();
                v.extend(self.ours.iter().cloned());
                v
            }
            ConflictState::Base | ConflictState::Unresolved | ConflictState::Manual => {
                self.base.clone()
            }
        }
    }

    /// True when `row` (a Result line index) falls inside this region.
    /// A zero-length region claims its boundary row so an accept that
    /// emptied the region can still be re-accepted differently.
    pub fn contains_result_row(&self, row: usize) -> bool {
        if self.result_len == 0 {
            row == self.result_start
        } else {
            row >= self.result_start && row < self.result_start + self.result_len
        }
    }
}

/// Which pane a per-conflict checkbox belongs to (mouse hit-testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckSide {
    Current,
    Incoming,
}

/// The merge editor's whole state, hung off `Editor.merge`. The Result
/// text itself lives in the host editor's `lines`.
pub struct MergeView {
    pub base: Vec<String>,
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
    pub conflicts: Vec<MergeConflict>,
    /// "Show Base" — a third source pane when there's room.
    pub show_base: bool,
    /// Conflict index the last navigation landed on; accept actions fall
    /// back to it when the cursor is not inside any region.
    pub active: usize,
    /// Source-pane viewports, re-anchored by conflict navigation and
    /// nudged together by Alt+Up / Alt+Down.
    pub ours_scroll: usize,
    pub theirs_scroll: usize,
    pub base_scroll: usize,
    /// True when the sides were synthesized from conflict markers rather
    /// than read from git index stages.
    pub from_markers: bool,
    /// Manual-edit sync bookkeeping: the Result length and `edit_seq`
    /// this view last reconciled against (see `sync_with_buffer`).
    pub synced_len: usize,
    pub synced_seq: u64,
    /// Per-frame checkbox hit rects: (screen y, x range, conflict, side).
    pub check_spans: Vec<(u16, std::ops::Range<u16>, usize, CheckSide)>,
    /// Per-frame accept-button hit rects (#1169): (screen y, x range,
    /// conflict, the state the button sets).
    pub action_spans: Vec<(u16, std::ops::Range<u16>, usize, ConflictState)>,
    /// Per-frame rect of the source-pane area (mouse routing).
    pub last_panes_area: ratatui::layout::Rect,
    /// The side that deleted the file in a modify/delete conflict (#1244):
    /// its pane is empty because the file is gone there, not because it was
    /// emptied, and taking it means removing the file.
    pub deleted: Option<CheckSide>,
    /// The agent whose proposal this merges with a tab's unsaved edits
    /// (#1353), when it is that merge rather than a git conflict: saving
    /// the Result approves it, and nothing is staged.
    pub proposal_from: Option<String>,
}

impl MergeView {
    /// Build the view plus the initial Result: non-overlapping hunks from
    /// either side are applied automatically; overlapping clusters become
    /// conflict regions holding the base text until acted on.
    pub fn new(
        base: Vec<String>,
        ours: Vec<String>,
        theirs: Vec<String>,
        from_markers: bool,
    ) -> (Self, Vec<String>) {
        let (result, conflicts) = three_way(&base, &ours, &theirs);
        let view = MergeView {
            base,
            ours,
            theirs,
            conflicts,
            show_base: false,
            active: 0,
            ours_scroll: 0,
            theirs_scroll: 0,
            base_scroll: 0,
            from_markers,
            synced_len: result.len().max(1),
            synced_seq: 0,
            check_spans: Vec::new(),
            action_spans: Vec::new(),
            last_panes_area: ratatui::layout::Rect::default(),
            deleted: None,
            proposal_from: None,
        };
        (view, result)
    }

    pub fn resolved_count(&self) -> usize {
        self.conflicts.iter().filter(|c| c.state.resolved()).count()
    }

    pub fn unresolved_count(&self) -> usize {
        self.conflicts.len() - self.resolved_count()
    }

    /// The conflict containing `row` in the Result, if any.
    pub fn conflict_at_result_row(&self, row: usize) -> Option<usize> {
        self.conflicts
            .iter()
            .position(|c| c.contains_result_row(row))
    }

    /// The next conflict strictly after / before `row` in the Result,
    /// wrapping — F7's jump order, matching the in-buffer flow.
    pub fn next_conflict(&self, row: usize, backwards: bool) -> Option<usize> {
        if self.conflicts.is_empty() {
            return None;
        }
        if backwards {
            self.conflicts
                .iter()
                .rposition(|c| c.result_start < row)
                .or_else(|| Some(self.conflicts.len() - 1))
        } else {
            self.conflicts
                .iter()
                .position(|c| c.result_start > row)
                .or(Some(0))
        }
    }

    /// Bookkeeping for a programmatic accept: region `idx` was replaced
    /// by `new_len` lines and is now in `state`; later regions shift by
    /// the length delta. The caller performed the actual buffer splice
    /// and passes the post-edit `len`/`seq` so `sync_with_buffer` treats
    /// this edit as already reconciled.
    pub fn note_accept(
        &mut self,
        idx: usize,
        new_len: usize,
        state: ConflictState,
        buffer_len: usize,
        edit_seq: u64,
    ) {
        let old_len = self.conflicts[idx].result_len;
        let delta = new_len as isize - old_len as isize;
        self.conflicts[idx].result_len = new_len;
        self.conflicts[idx].state = state;
        for c in self.conflicts.iter_mut().skip(idx + 1) {
            c.result_start = (c.result_start as isize + delta).max(0) as usize;
        }
        self.active = idx;
        self.synced_len = buffer_len;
        self.synced_seq = edit_seq;
    }

    /// Reconcile with a manual buffer edit the view didn't perform
    /// itself. `edit_row` is where the edit happened (the cursor row at
    /// undo-push time); the length delta shifts regions after it, grows
    /// or shrinks the region containing it, and an edit inside a region
    /// marks that conflict manually resolved. Heuristic by design: one
    /// keystroke per frame is the norm, and drift self-limits to region
    /// boundaries — content is never touched.
    pub fn sync_with_buffer(&mut self, buffer_len: usize, edit_seq: u64, edit_row: usize) {
        if edit_seq == self.synced_seq {
            return;
        }
        let delta = buffer_len as isize - self.synced_len as isize;
        let base_len = self.base.len();
        for c in self.conflicts.iter_mut() {
            // An empty region sits AT the row of the line after it, so an
            // edit to that next line read as an edit inside the conflict:
            // it was marked resolved, and Complete Merge dropped both sides.
            // Only text inserted at that row goes into an empty region.
            // An empty region with no base text after it (a conflict at the
            // end of the file, or a whole-file one) has no next line: the row
            // it sits at is the buffer's filler line, so typing there IS
            // typing into the conflict.
            let trailing = c.base_start + c.base.len() >= base_len;
            let inside = if c.result_len == 0 {
                c.result_start == edit_row && (delta > 0 || trailing)
            } else {
                c.contains_result_row(edit_row)
            };
            if inside {
                c.result_len = (c.result_len as isize + delta).max(0) as usize;
                c.state = ConflictState::Manual;
            } else if c.result_start > edit_row {
                c.result_start = (c.result_start as isize + delta).max(0) as usize;
            }
        }
        self.synced_len = buffer_len;
        self.synced_seq = edit_seq;
    }

    /// Re-anchor all source-pane viewports on conflict `idx`, keeping a
    /// couple of context lines above.
    pub fn anchor_panes_on(&mut self, idx: usize) {
        const CTX: usize = 2;
        let Some(c) = self.conflicts.get(idx) else {
            return;
        };
        self.active = idx;
        self.ours_scroll = c.ours_start.saturating_sub(CTX);
        self.theirs_scroll = c.theirs_start.saturating_sub(CTX);
        self.base_scroll = c.base_start.saturating_sub(CTX);
    }

    /// Scroll all source panes together by `delta` (Alt+Up / Alt+Down).
    pub fn scroll_panes(&mut self, delta: isize) {
        let apply = |s: usize, max: usize| -> usize {
            (s as isize + delta).clamp(0, max.saturating_sub(1) as isize) as usize
        };
        self.ours_scroll = apply(self.ours_scroll, self.ours.len());
        self.theirs_scroll = apply(self.theirs_scroll, self.theirs.len());
        self.base_scroll = apply(self.base_scroll, self.base.len());
    }

    /// Settle what a view built from the index stages opens on, given the
    /// working file `current` as the user left it (#906); `result` is the
    /// Result the stages give. A file with no markers left was resolved by
    /// hand (or by rerere, or `git checkout --ours`), so it IS the Result
    /// and each conflict takes the state its text there reads as. A file
    /// still exactly as git marked it loses nothing to the stages' Result.
    /// Anything else, such as resolved blocks or lines typed around them,
    /// opens on the markers left in it, so none of that work is lost.
    /// Returns the view plus the Result to put in the buffer, or None when
    /// `current` already is it.
    pub fn open_on_file(
        mut self,
        result: Vec<String>,
        current: &[String],
    ) -> (MergeView, Option<Vec<String>>) {
        let blocks = crate::merge::find_conflicts(current);
        if blocks.is_empty() {
            self.adopt_result(&result, current);
            return (self, None);
        }
        if self.marked_up_as(&result, current, &blocks) {
            return (self, Some(result));
        }
        view_from_markers(current).map_or((self, Some(result)), |(view, r)| (view, Some(r)))
    }

    /// Take the marker-free `current` as the Result in place of `result`:
    /// each conflict region is bounded by the nearest lines the two texts
    /// share, and its state is the side (or both sides) the text there
    /// matches, Unresolved while it still reads as base, else Manual.
    fn adopt_result(&mut self, result: &[String], current: &[String]) {
        self.adopt_result_within(result, current, DIFF_DEADLINE);
    }

    /// [`Self::adopt_result`] with the line diff bounded by `budget`. A
    /// diff cut short by it (#1152) matches only the lines the two texts
    /// open and close with, so a region's nearest shared line can lie past
    /// the next conflict: a region not pinned on both sides by the lines
    /// around it in `result` then takes no lines, and reads as Manual, so
    /// an accept on it cannot replace hand-resolved text it does not own.
    fn adopt_result_within(
        &mut self,
        result: &[String],
        current: &[String],
        budget: std::time::Duration,
    ) {
        let (rows, coarse) = build_diff_rows_within(result, current, budget);
        let shared: Vec<(usize, usize)> = rows
            .into_iter()
            .filter_map(|row| match row {
                DiffRow::Equal { left, right } => Some((left, right)),
                _ => None,
            })
            .collect();
        let mut floor = 0;
        for c in &mut self.conflicts {
            let before = shared.partition_point(|&(l, _)| l < c.result_start);
            let after = shared.partition_point(|&(l, _)| l < c.result_start + c.result_len);
            let start = before
                .checked_sub(1)
                .map_or(0, |i| shared[i].1 + 1)
                .max(floor);
            let end = shared
                .get(after)
                .map_or(current.len(), |&(_, r)| r)
                .max(start);
            let c_end = c.result_start + c.result_len;
            let pinned = before
                .checked_sub(1)
                .map_or(c.result_start == 0, |i| shared[i].0 + 1 == c.result_start)
                && shared
                    .get(after)
                    .map_or(c_end == result.len(), |&(l, _)| l == c_end);
            if coarse && !pinned {
                c.state = ConflictState::Manual;
                c.result_start = start;
                c.result_len = 0;
                floor = start;
                continue;
            }
            let text = &current[start..end];
            c.state = if text == c.base.as_slice() {
                ConflictState::Unresolved
            } else {
                [
                    ConflictState::Current,
                    ConflictState::Incoming,
                    ConflictState::Both,
                    ConflictState::BothReverse,
                ]
                .into_iter()
                .find(|&s| c.replacement(s) == text)
                .unwrap_or(ConflictState::Manual)
            };
            c.result_start = start;
            c.result_len = end - start;
            floor = end;
        }
    }

    /// True when `current` is this merge as git writes it to the working
    /// file: `result` with each conflict region shown as a marker block.
    /// Both are read once as all-ours and once as all-theirs, so a block
    /// git narrowed (its default and zdiff3 styles move the lines both
    /// sides share outside the markers) still matches, while a resolved
    /// block or any line the user typed does not.
    fn marked_up_as(
        &self,
        result: &[String],
        current: &[String],
        blocks: &[ConflictBlock],
    ) -> bool {
        [true, false].into_iter().all(|ours| {
            let regions: Vec<_> = self
                .conflicts
                .iter()
                .map(|c| {
                    let side = if ours { &c.ours } else { &c.theirs };
                    (
                        c.result_start,
                        c.result_start + c.result_len,
                        side.as_slice(),
                    )
                })
                .collect();
            let marked: Vec<_> = blocks
                .iter()
                .map(|b| {
                    let side = if ours {
                        &current[b.ours_start + 1..b.base_start.unwrap_or(b.sep)]
                    } else {
                        &current[b.sep + 1..b.theirs_end]
                    };
                    (b.ours_start, b.theirs_end + 1, side)
                })
                .collect();
            splice_spans(result, &regions) == splice_spans(current, &marked)
        })
    }
}

/// One maximal changed run from a two-way diff: base rows
/// `[base_lo, base_hi)` were replaced by derived rows
/// `[derived_lo, derived_hi)`.
#[derive(Clone, Copy, Debug)]
struct Hunk {
    base_lo: usize,
    base_hi: usize,
    derived_lo: usize,
    derived_hi: usize,
}

/// Collapse a `DiffRow` alignment into maximal non-Equal runs.
fn hunks(base: &[String], derived: &[String]) -> Vec<Hunk> {
    let rows = build_diff_rows(base, derived);
    let mut out: Vec<Hunk> = Vec::new();
    // Row cursors advance through both sides; a changed row extends the
    // open hunk (or opens one), an Equal row closes it.
    let mut b = 0usize;
    let mut d = 0usize;
    let mut open: Option<Hunk> = None;
    for row in &rows {
        let changed = !matches!(row, DiffRow::Equal { .. });
        if changed && open.is_none() {
            open = Some(Hunk {
                base_lo: b,
                base_hi: b,
                derived_lo: d,
                derived_hi: d,
            });
        }
        if !changed && let Some(h) = open.take() {
            out.push(h);
        }
        match *row {
            DiffRow::Equal { .. } => {
                b += 1;
                d += 1;
            }
            DiffRow::Removed { .. } => b += 1,
            DiffRow::Added { .. } => d += 1,
            DiffRow::Replaced { .. } => {
                b += 1;
                d += 1;
            }
        }
        if let Some(h) = open.as_mut() {
            h.base_hi = b;
            h.derived_hi = d;
        }
    }
    if let Some(h) = open.take() {
        out.push(h);
    }
    out
}

/// Which side a hunk came from during clustering.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Ours,
    Theirs,
}

/// The three-way computation: diff base→ours and base→theirs, cluster
/// transitively overlapping hunks, then walk the base emitting auto-
/// resolved replacements and conflict regions (holding base text).
///
/// Overlap uses doubled coordinates so a pure insertion at base row `p`
/// occupies `(2p, 2p+1)` instead of the empty `[p, p)`: two insertions at
/// the same point conflict, while a hunk ending exactly where the other
/// side's begins stays independent (git's adjacency rule).
fn three_way(
    base: &[String],
    ours: &[String],
    theirs: &[String],
) -> (Vec<String>, Vec<MergeConflict>) {
    let a = hunks(base, ours);
    let b = hunks(base, theirs);
    let mut all: Vec<(Side, Hunk)> = a
        .iter()
        .map(|h| (Side::Ours, *h))
        .chain(b.iter().map(|h| (Side::Theirs, *h)))
        .collect();
    all.sort_by_key(|(_, h)| (h.base_lo, h.base_hi));
    let scaled = |h: &Hunk| -> (usize, usize) {
        if h.base_lo == h.base_hi {
            (2 * h.base_lo, 2 * h.base_lo + 1)
        } else {
            (2 * h.base_lo, 2 * h.base_hi)
        }
    };

    // Cluster transitively overlapping hunks (in scaled coordinates).
    let mut clusters: Vec<Vec<(Side, Hunk)>> = Vec::new();
    let mut cluster_hi = 0usize;
    for (side, h) in all {
        let (lo, hi) = scaled(&h);
        match clusters.last_mut() {
            Some(cur) if lo < cluster_hi => {
                cur.push((side, h));
                cluster_hi = cluster_hi.max(hi);
            }
            _ => {
                clusters.push(vec![(side, h)]);
                cluster_hi = hi;
            }
        }
    }

    // Cumulative side offsets: how far each side's text has drifted from
    // base line numbers before a given cluster, for `*_start` anchors.
    let mut result: Vec<String> = Vec::new();
    let mut conflicts: Vec<MergeConflict> = Vec::new();
    let mut base_pos = 0usize; // next base row not yet emitted
    let mut delta_ours = 0isize;
    let mut delta_theirs = 0isize;
    for cluster in clusters {
        let lo = cluster.iter().map(|(_, h)| h.base_lo).min().unwrap_or(0);
        let hi = cluster
            .iter()
            .map(|(_, h)| h.base_hi)
            .max()
            .unwrap_or(lo)
            .max(lo);
        result.extend(base[base_pos..lo].iter().cloned());
        let ours_in: Vec<&Hunk> = cluster
            .iter()
            .filter(|(s, _)| *s == Side::Ours)
            .map(|(_, h)| h)
            .collect();
        let theirs_in: Vec<&Hunk> = cluster
            .iter()
            .filter(|(s, _)| *s == Side::Theirs)
            .map(|(_, h)| h)
            .collect();
        let both = !ours_in.is_empty() && !theirs_in.is_empty();
        if both {
            // Conflict: Result holds the base slice until the user acts.
            let ours_slice = apply_hunks(base, ours, lo, hi, &ours_in);
            let theirs_slice = apply_hunks(base, theirs, lo, hi, &theirs_in);
            conflicts.push(MergeConflict {
                base: base[lo..hi].to_vec(),
                ours: ours_slice,
                theirs: theirs_slice,
                base_start: lo,
                ours_start: (lo as isize + delta_ours).max(0) as usize,
                theirs_start: (lo as isize + delta_theirs).max(0) as usize,
                result_start: result.len(),
                result_len: hi - lo,
                state: ConflictState::Unresolved,
            });
            result.extend(base[lo..hi].iter().cloned());
        } else {
            // One-sided cluster: auto-resolve into the Result.
            let (derived, hunks_in) = if theirs_in.is_empty() {
                (ours, &ours_in)
            } else {
                (theirs, &theirs_in)
            };
            result.extend(apply_hunks(base, derived, lo, hi, hunks_in));
        }
        for h in &ours_in {
            delta_ours += (h.derived_hi - h.derived_lo) as isize - (h.base_hi - h.base_lo) as isize;
        }
        for h in &theirs_in {
            delta_theirs +=
                (h.derived_hi - h.derived_lo) as isize - (h.base_hi - h.base_lo) as isize;
        }
        base_pos = hi;
    }
    result.extend(base[base_pos..].iter().cloned());
    (result, conflicts)
}

/// Apply `hunks_in` (sorted, all within base `[lo, hi)`) onto that base
/// slice, yielding the derived side's text for the region.
fn apply_hunks(
    base: &[String],
    derived: &[String],
    lo: usize,
    hi: usize,
    hunks_in: &[&Hunk],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = lo;
    let mut sorted: Vec<&&Hunk> = hunks_in.iter().collect();
    sorted.sort_by_key(|h| h.base_lo);
    for h in sorted {
        out.extend(base[pos..h.base_lo.max(pos)].iter().cloned());
        out.extend(derived[h.derived_lo..h.derived_hi].iter().cloned());
        pos = h.base_hi.max(pos);
    }
    out.extend(base[pos..hi.max(pos)].iter().cloned());
    out
}

/// Build the view (plus the initial Result) straight from a marker-filled
/// buffer, so the merge editor also works on a plain conflicted file
/// outside any git merge. Context outside blocks is shared verbatim;
/// inside a block each side gets its own section, base gets the diff3
/// `|||||||` section when present, and the Result holds the base section
/// until the block is acted on. Every block becomes a conflict BY
/// CONSTRUCTION rather than by re-diffing the synthesized sides: markers
/// mean git already judged the block unresolved, and a textual three-way
/// cannot — a block with one empty section and no diff3 base makes that
/// side indistinguishable from the (unknown) base, and the other side
/// would silently auto-apply. Returns None when there are no blocks.
pub fn view_from_markers(lines: &[String]) -> Option<(MergeView, Vec<String>)> {
    let blocks = crate::merge::find_conflicts(lines);
    if blocks.is_empty() {
        return None;
    }
    let mut base = Vec::new();
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    let mut result = Vec::new();
    let mut conflicts = Vec::new();
    let mut pos = 0usize;
    for b in &blocks {
        for l in &lines[pos..b.ours_start] {
            base.push(l.clone());
            ours.push(l.clone());
            theirs.push(l.clone());
            result.push(l.clone());
        }
        let ours_end = b.base_start.unwrap_or(b.sep);
        let ours_sec = lines[b.ours_start + 1..ours_end].to_vec();
        let base_sec = b
            .base_start
            .map(|bs| lines[bs + 1..b.sep].to_vec())
            .unwrap_or_default();
        let theirs_sec = lines[b.sep + 1..b.theirs_end].to_vec();
        conflicts.push(MergeConflict {
            base: base_sec.clone(),
            ours: ours_sec.clone(),
            theirs: theirs_sec.clone(),
            base_start: base.len(),
            ours_start: ours.len(),
            theirs_start: theirs.len(),
            result_start: result.len(),
            result_len: base_sec.len(),
            state: ConflictState::Unresolved,
        });
        base.extend(base_sec.iter().cloned());
        ours.extend(ours_sec);
        result.extend(base_sec);
        theirs.extend(theirs_sec);
        pos = b.theirs_end + 1;
    }
    for l in &lines[pos..] {
        base.push(l.clone());
        ours.push(l.clone());
        theirs.push(l.clone());
        result.push(l.clone());
    }
    let view = MergeView {
        base,
        ours,
        theirs,
        conflicts,
        show_base: false,
        active: 0,
        ours_scroll: 0,
        theirs_scroll: 0,
        base_scroll: 0,
        from_markers: true,
        synced_len: result.len().max(1),
        synced_seq: 0,
        check_spans: Vec::new(),
        action_spans: Vec::new(),
        last_panes_area: ratatui::layout::Rect::default(),
        deleted: None,
        proposal_from: None,
    };
    Some((view, result))
}

/// `lines` with each `(start, end, text)` span, in order, replaced by `text`.
fn splice_spans<'a>(
    lines: &'a [String],
    spans: &[(usize, usize, &'a [String])],
) -> Vec<&'a String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut pos = 0;
    for &(start, end, text) in spans {
        out.extend(&lines[pos..start]);
        out.extend(text);
        pos = end;
    }
    out.extend(&lines[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(strs: &[&str]) -> Vec<String> {
        strs.iter().map(|s| s.to_string()).collect()
    }

    /// Three-way merge auto-resolves non-overlapping and adjacent hunks,
    /// clusters overlapping edits and same-point insertions into conflicts
    /// (with zero-length boundary ownership), and resolves every `replacement`.
    #[test]
    fn three_way_merges_and_conflict_replacements() {
        // Distant non-overlapping hunks auto-resolve cleanly.
        let (view, result) = MergeView::new(
            lines(&["a", "b", "c", "d", "e"]),
            lines(&["A", "b", "c", "d", "e"]),
            lines(&["a", "b", "c", "d", "E"]),
            false,
        );
        assert!(view.conflicts.is_empty(), "distant edits merge cleanly");
        assert_eq!(result, lines(&["A", "b", "c", "d", "E"]));

        // Adjacent edits auto-resolve, while same-point insertions conflict
        // and produce a zero-length region that still claims its boundary row.
        let base = lines(&["a", "b"]);
        let (view, result) =
            MergeView::new(base.clone(), lines(&["A", "b"]), lines(&["a", "B"]), false);
        assert!(view.conflicts.is_empty(), "adjacent hunks stay independent");
        assert_eq!(result, lines(&["A", "B"]));

        let (view, _) = MergeView::new(
            base,
            lines(&["a", "X", "b"]),
            lines(&["a", "Y", "b"]),
            false,
        );
        assert_eq!(view.conflicts.len(), 1, "double insert at one point");
        let zero = &view.conflicts[0];
        assert_eq!((zero.result_start, zero.result_len), (1, 0));
        assert!(zero.contains_result_row(1));
        assert!(!zero.contains_result_row(0));
        assert!(!zero.contains_result_row(2));

        // Overlapping edits hold base and support every ConflictState replacement.
        let (view, result) = MergeView::new(
            lines(&["a", "mid", "z"]),
            lines(&["a", "one", "z"]),
            lines(&["a", "two", "z"]),
            false,
        );
        assert_eq!(view.conflicts.len(), 1);
        let c = &view.conflicts[0];
        assert_eq!(c.base, lines(&["mid"]));
        assert_eq!(c.ours, lines(&["one"]));
        assert_eq!(c.theirs, lines(&["two"]));
        assert_eq!((c.result_start, c.result_len), (1, 1));
        assert_eq!(result, lines(&["a", "mid", "z"]), "conflict keeps base");
        for (state, expected) in [
            (ConflictState::Current, &["one"][..]),
            (ConflictState::Incoming, &["two"][..]),
            (ConflictState::Both, &["one", "two"][..]),
            (ConflictState::BothReverse, &["two", "one"][..]),
            (ConflictState::Base, &["mid"][..]),
        ] {
            assert_eq!(c.replacement(state), lines(expected), "{state:?}");
        }
    }

    /// Conflict navigation wraps forward and backward, and `note_accept`
    /// updates resolution counts while shifting later regions by the delta.
    #[test]
    fn accept_and_navigation_update_spans_and_wrap() {
        let base = lines(&["a", "x", "b", "c", "y", "d"]);
        let ours = lines(&["a", "O1", "O2", "b", "c", "OY", "d"]);
        let theirs = lines(&["a", "T", "b", "c", "TY", "d"]);
        let (mut view, result) = MergeView::new(base, ours, theirs, false);
        assert_eq!(view.conflicts.len(), 2);

        let starts: Vec<usize> = view.conflicts.iter().map(|c| c.result_start).collect();
        assert_eq!(
            view.next_conflict(0, false),
            (starts[0] > 0).then_some(0).or(Some(1))
        );
        assert_eq!(
            view.next_conflict(starts[1], false),
            Some(0),
            "wraps forward"
        );
        assert_eq!(
            view.next_conflict(starts[0], true),
            Some(1),
            "wraps backward"
        );

        // Accept ours (2 lines) over base (1 line): +1 delta.
        view.note_accept(0, 2, ConflictState::Current, result.len() + 1, 1);
        assert_eq!(view.conflicts[0].state, ConflictState::Current);
        assert_eq!(view.conflicts[1].result_start, starts[1] + 1);
        assert_eq!(view.resolved_count(), 1);
        assert_eq!(view.unresolved_count(), 1);
    }

    /// `sync_with_buffer` marks edited regions manual, shifts later regions,
    /// ignores edits outside conflicts, and handles empty non-trailing vs
    /// trailing regions properly.
    #[test]
    fn sync_with_buffer_tracks_manual_edits_and_empty_regions() {
        let base = lines(&["a", "x", "b", "c", "y", "d"]);
        let ours = lines(&["a", "OX", "b", "c", "OY", "d"]);
        let theirs = lines(&["a", "TX", "b", "c", "TY", "d"]);
        let (mut view, result) = MergeView::new(base, ours, theirs, false);
        assert_eq!(view.conflicts.len(), 2);
        let first = view.conflicts[0].result_start;
        let second_before = view.conflicts[1].result_start;
        // Enter inside region 0 (+1 line) marks Manual and shifts region 1.
        view.sync_with_buffer(result.len() + 1, 1, first);
        assert_eq!(view.conflicts[0].state, ConflictState::Manual);
        assert_eq!(view.conflicts[0].result_len, 2);
        assert_eq!(view.conflicts[1].result_start, second_before + 1);
        // Edit outside every region resolves nothing further.
        view.sync_with_buffer(result.len() + 1, 2, 0);
        assert_eq!(view.resolved_count(), 1);

        // Empty non-trailing region: editing the line after it (delta 0) leaves
        // it unresolved, while inserting a line at that row resolves it.
        let (mut view, result) = MergeView::new(
            lines(&["a", "b"]),
            lines(&["a", "o", "b"]),
            lines(&["a", "t", "b"]),
            false,
        );
        assert_eq!(view.conflicts.len(), 1);
        assert_eq!(view.conflicts[0].result_len, 0);
        let row = view.conflicts[0].result_start;
        view.sync_with_buffer(result.len(), 1, row);
        assert_eq!(view.unresolved_count(), 1, "still a conflict");
        view.sync_with_buffer(result.len() + 1, 2, row);
        assert_eq!(view.unresolved_count(), 0);

        // Empty trailing (whole-file) region: typing on the filler line (delta 0)
        // resolves it because no base line follows.
        let (mut view, _) = MergeView::new(vec![], lines(&["o"]), lines(&["t"]), false);
        assert_eq!(view.conflicts.len(), 1);
        let row = view.conflicts[0].result_start;
        let len = view.synced_len;
        view.sync_with_buffer(len, 1, row);
        assert_eq!(view.unresolved_count(), 0);
    }

    /// `view_from_markers` reconstructs diff3 blocks, leaves base empty for
    /// 2-way blocks, preserves unresolved blocks with an empty side (#253),
    /// and returns `None` for marker-free buffers.
    #[test]
    fn view_from_markers_handles_diff3_two_way_empty_side_and_plain() {
        assert!(view_from_markers(&lines(&["plain", "text"])).is_none());

        let diff3 = lines(&[
            "top",
            "<<<<<<< HEAD",
            "ours line",
            "||||||| merged common ancestors",
            "base line",
            "=======",
            "theirs line",
            ">>>>>>> feature",
            "bottom",
        ]);
        let (view, _) = view_from_markers(&diff3).unwrap();
        assert_eq!(view.base, lines(&["top", "base line", "bottom"]));
        assert_eq!(view.ours, lines(&["top", "ours line", "bottom"]));
        assert_eq!(view.theirs, lines(&["top", "theirs line", "bottom"]));
        assert_eq!(view.conflicts.len(), 1);
        assert_eq!(view.conflicts[0].base, lines(&["base line"]));
        assert_eq!(
            (view.conflicts[0].result_start, view.conflicts[0].result_len),
            (1, 1)
        );
        assert!(view.from_markers);

        let two_way = lines(&["<<<<<<< HEAD", "mine", "=======", "yours", ">>>>>>> br"]);
        let (view, result) = view_from_markers(&two_way).unwrap();
        assert_eq!(view.conflicts.len(), 1);
        assert!(view.conflicts[0].base.is_empty());
        assert_eq!(view.conflicts[0].ours, lines(&["mine"]));
        assert_eq!(view.conflicts[0].theirs, lines(&["yours"]));
        assert!(result.is_empty(), "conflict region starts as empty base");

        // #253 review: an ours-only block without diff3 must not auto-apply.
        let empty_side = lines(&["<<<<<<< HEAD", "added by us", "=======", ">>>>>>> br"]);
        let (view, result) = view_from_markers(&empty_side).unwrap();
        assert_eq!(view.conflicts.len(), 1);
        assert_eq!(view.conflicts[0].ours, lines(&["added by us"]));
        assert!(view.conflicts[0].theirs.is_empty());
        assert_eq!(view.conflicts[0].state, ConflictState::Unresolved);
        assert!(result.is_empty(), "nothing was auto-applied");
        assert_eq!(view.unresolved_count(), 1);
    }

    /// #906: the repro's config.toml, where both branches changed `timeout`.
    fn timeout_merge() -> (MergeView, Vec<String>) {
        MergeView::new(
            lines(&["retries = 3", "timeout = 10", "log = info"]),
            lines(&["retries = 3", "timeout = 20", "log = info"]),
            lines(&["retries = 3", "timeout = 30", "log = info"]),
            false,
        )
    }

    /// #906: `open_on_file` adopts marker-free hand resolutions with inferred
    /// state, keeps git's untouched marker files (including narrowed blocks)
    /// on the index stages, and falls back to markers when the user edited
    /// around them.
    #[test]
    fn open_on_file_reconciles_hand_resolved_git_markers_and_edited_markers() {
        for (region, state) in [
            (&["timeout = 45"][..], ConflictState::Manual),
            (&["timeout = 20"][..], ConflictState::Current),
            (
                &["timeout = 30", "timeout = 20"][..],
                ConflictState::BothReverse,
            ),
            (&["timeout = 10"][..], ConflictState::Unresolved),
        ] {
            let mut file = lines(&["# added", "retries = 3"]);
            file.extend(lines(region));
            file.push("log = info".into());
            let (view, result) = timeout_merge();
            let (view, splice) = view.open_on_file(result, &file);
            assert!(splice.is_none(), "{region:?}: the file stays as it is");
            let c = &view.conflicts[0];
            assert_eq!(
                (c.state, c.result_start, c.result_len),
                (state, 2, region.len())
            );
        }

        // Untouched git marker file stays on the index stages.
        let (view, result) = timeout_merge();
        let git_file = lines(&[
            "retries = 3",
            "<<<<<<< HEAD",
            "timeout = 20",
            "=======",
            "timeout = 30",
            ">>>>>>> feature",
            "log = info",
        ]);
        let (view, splice) = view.open_on_file(result.clone(), &git_file);
        assert!(!view.from_markers);
        assert_eq!(splice, Some(result));

        // Git's default style moves shared lines out of the block; still untouched.
        let (view, result) = MergeView::new(
            lines(&["a", "b"]),
            lines(&["x", "mine"]),
            lines(&["x", "yours"]),
            false,
        );
        let narrowed = lines(&["x", "<<<<<<< HEAD", "mine", "=======", "yours", ">>>>>>> f"]);
        let (view, splice) = view.open_on_file(result.clone(), &narrowed);
        assert!(!view.from_markers);
        assert_eq!(splice, Some(result));

        // Marker file with user edits opens on its markers so edits survive.
        let (view, result) = timeout_merge();
        let edited = lines(&[
            "# reviewed",
            "retries = 3",
            "<<<<<<< HEAD",
            "timeout = 20",
            "=======",
            "timeout = 30",
            ">>>>>>> feature",
            "log = info",
        ]);
        let (view, splice) = view.open_on_file(result, &edited);
        assert!(view.from_markers);
        assert_eq!(view.conflicts.len(), 1);
        assert_eq!(
            splice.unwrap(),
            lines(&["# reviewed", "retries = 3", "log = info"])
        );
    }

    /// #906: a diff cut short by its deadline matches only the shared
    /// first and last lines, so the first conflict's nearest shared line
    /// after it was the file's last, and its region swallowed the line
    /// between the conflicts and the second conflict's hand resolution. A
    /// region the cut-short diff cannot pin takes nothing instead.
    #[test]
    fn a_cut_short_diff_leaves_no_region_over_text_it_does_not_own() {
        let (base, ours, theirs) = (
            lines(&["a", "x = 1", "b", "y = 1", "c"]),
            lines(&["a", "x = 2", "b", "y = 2", "c"]),
            lines(&["a", "x = 3", "b", "y = 3", "c"]),
        );
        let file = lines(&["a", "x = 9", "b", "y = 9", "c"]);
        let spans = |budget| {
            let (mut view, result) =
                MergeView::new(base.clone(), ours.clone(), theirs.clone(), false);
            view.adopt_result_within(&result, &file, budget);
            view.conflicts
                .iter()
                .map(|c| (c.result_start, c.result_len, c.state))
                .collect::<Vec<_>>()
        };
        let manual = ConflictState::Manual;
        assert_eq!(
            spans(DIFF_DEADLINE),
            [(1, 1, manual), (3, 1, manual)],
            "the full diff pins each region on the lines around it"
        );
        let cut = spans(std::time::Duration::ZERO);
        assert!(
            cut.iter()
                .all(|&(start, len, _)| !(start..start + len).contains(&2)),
            "no region owns `b`: {cut:?}"
        );
        assert!(
            cut.iter()
                .all(|&(_, len, state)| len <= 1 && state == manual),
            "{cut:?}"
        );
    }
}

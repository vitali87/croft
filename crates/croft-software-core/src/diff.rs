//! The line diff under every diff croft shows: which lines of two texts
//! pair up as equal, removed, added or replaced, within a time budget, and
//! which characters of a replaced line changed. The diff tab's own state
//! (`widgets::diff::DiffData`), the merge editor, SARIF fixes and fleet all
//! build on it; nothing here draws.

/// The changed characters of a replaced line against its new version
/// (#1351), as `(start, end)` char ranges for the old and the new line:
/// what is left once the common prefix and suffix are trimmed, which marks
/// the usual edit (a value, a name, an inserted argument) exactly. `None`
/// when the lines are equal, or share under 30% of the longer one, so a
/// rewritten line keeps its plain tint rather than turning into confetti.
pub fn changed_char_ranges(old: &str, new: &str) -> Option<((usize, usize), (usize, usize))> {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    if a == b {
        return None;
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let longer = a.len().max(b.len());
    if (prefix + suffix) * 10 < longer * 3 {
        return None;
    }
    Some(((prefix, a.len() - suffix), (prefix, b.len() - suffix)))
}

/// One visual row in a side-by-side diff view. The left column shows
/// `left_lines[left]` (or blank when `Added`) and the right column shows
/// `right_lines[right]` (or blank when `Removed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRow {
    Equal {
        left: usize,
        right: usize,
    },
    Removed {
        left: usize,
    },
    Added {
        right: usize,
    },
    /// A line that was replaced: both columns paint, left in `left_lines`
    /// and right in `right_lines`. Produced by pairing consecutive
    /// Delete + Insert hunks so the visual rows align without forcing a
    /// pure-add or pure-remove zigzag.
    Replaced {
        left: usize,
        right: usize,
    },
}

/// How long a line diff may search for the smallest edit script (#1152).
/// Myers' cost grows with file length times lines changed: a 200k-line
/// lockfile with half its lines changed ran for minutes on the UI thread.
/// Past the deadline the rest of the change is reported as plain removals
/// and additions: coarser, but still exactly the two texts, so staging a
/// hunk stays correct. VS Code caps its diff the same way.
pub const DIFF_DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);

/// Run a line-level diff over `left` vs `right` and emit one DiffRow per
/// visual row. Adjacent Delete + Insert runs are paired (so a one-line
/// "edit" becomes a single Replaced row, not a Removed row above an Added
/// row), which is what makes the side-by-side alignment readable.
pub fn build_diff_rows<L: AsRef<str>, R: AsRef<str>>(left: &[L], right: &[R]) -> Vec<DiffRow> {
    build_diff_rows_within(left, right, DIFF_DEADLINE).0
}

/// [`build_diff_rows`] with its search bounded by `budget`; the flag is
/// true when the budget ran out and the rows are the coarser diff.
pub fn build_diff_rows_within<L: AsRef<str>, R: AsRef<str>>(
    left: &[L],
    right: &[R],
    budget: std::time::Duration,
) -> (Vec<DiffRow>, bool) {
    use similar::{ChangeTag, TextDiff};
    let l_len = left.len();
    let r_len = right.len();
    // Strip identical leading and trailing lines before running Myers diff.
    // Unmodified or locally edited large files shrink to just the changed band.
    let prefix = left
        .iter()
        .zip(right.iter())
        .take_while(|(a, b)| a.as_ref() == b.as_ref())
        .count();
    if prefix == l_len && prefix == r_len {
        let rows = (0..l_len)
            .map(|i| DiffRow::Equal { left: i, right: i })
            .collect();
        return (rows, false);
    }
    let max_suffix = l_len.min(r_len) - prefix;
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a.as_ref() == b.as_ref())
        .count();
    let l_mid_end = l_len - suffix;
    let r_mid_end = r_len - suffix;
    let l: Vec<&str> = left[prefix..l_mid_end].iter().map(AsRef::as_ref).collect();
    let r: Vec<&str> = right[prefix..r_mid_end].iter().map(AsRef::as_ref).collect();
    let started = std::time::Instant::now();
    let diff = TextDiff::configure().timeout(budget).diff_slices(&l, &r);
    let coarse = started.elapsed() >= budget;
    let changes: Vec<_> = diff.iter_all_changes().collect();
    let mut rows = Vec::with_capacity(prefix + suffix + changes.len());
    for i in 0..prefix {
        rows.push(DiffRow::Equal { left: i, right: i });
    }
    let mut li = prefix;
    let mut ri = prefix;
    let mut i = 0usize;
    while i < changes.len() {
        match changes[i].tag() {
            ChangeTag::Equal => {
                rows.push(DiffRow::Equal {
                    left: li,
                    right: ri,
                });
                li += 1;
                ri += 1;
                i += 1;
            }
            _ => {
                let mut removed: Vec<usize> = Vec::new();
                while i < changes.len() && changes[i].tag() == ChangeTag::Delete {
                    removed.push(li);
                    li += 1;
                    i += 1;
                }
                let mut added: Vec<usize> = Vec::new();
                while i < changes.len() && changes[i].tag() == ChangeTag::Insert {
                    added.push(ri);
                    ri += 1;
                    i += 1;
                }
                let pair = removed.len().min(added.len());
                for k in 0..pair {
                    rows.push(DiffRow::Replaced {
                        left: removed[k],
                        right: added[k],
                    });
                }
                for &left in removed.iter().skip(pair) {
                    rows.push(DiffRow::Removed { left });
                }
                for &right in added.iter().skip(pair) {
                    rows.push(DiffRow::Added { right });
                }
            }
        }
    }
    for k in 0..suffix {
        rows.push(DiffRow::Equal {
            left: l_mid_end + k,
            right: r_mid_end + k,
        });
    }
    (rows, coarse)
}

/// Result of diffing two line slices together with raw line-ending metadata
/// (`\r\n` flags and missing trailing newlines).
pub struct LineEndingDiff {
    pub rows: Vec<DiffRow>,
    pub coarse: bool,
    pub left_crlf: Vec<bool>,
    pub left_no_final_nl: bool,
    pub right_crlf: Vec<bool>,
    pub right_no_final_nl: bool,
    pub bytes_differ_but_lines_equal: bool,
}

/// Build visual diff rows together with raw line-ending metadata so unified
/// hunk patches stay byte-exact for CRLF files and missing trailing newlines.
pub fn build_rows_with_line_endings(
    left_lines: &[String],
    right_lines: &[String],
    left_raw: Option<&str>,
    right_raw: Option<&str>,
) -> LineEndingDiff {
    build_rows_with_budget(left_lines, right_lines, left_raw, right_raw, DIFF_DEADLINE)
}

/// Use the remaining time budget when realigning an editable diff.
pub fn build_rows_with_budget(
    left_lines: &[String],
    right_lines: &[String],
    left_raw: Option<&str>,
    right_raw: Option<&str>,
    budget: std::time::Duration,
) -> LineEndingDiff {
    let (mut rows, coarse) = build_diff_rows_within(left_lines, right_lines, budget);
    let side_meta = |raw: Option<&str>, lines: usize| -> (Vec<bool>, bool) {
        match raw {
            Some(t) => (
                t.split('\n')
                    .take(lines)
                    .map(|l| l.ends_with('\r'))
                    .collect(),
                !t.is_empty() && !t.ends_with('\n'),
            ),
            None => (Vec::new(), false),
        }
    };
    let (left_crlf, left_no_final_nl) = side_meta(left_raw, left_lines.len());
    let (right_crlf, right_no_final_nl) = side_meta(right_raw, right_lines.len());
    for row in &mut rows {
        if let DiffRow::Equal { left, right } = *row {
            let left_open = left_no_final_nl && left + 1 == left_lines.len();
            let right_open = right_no_final_nl && right + 1 == right_lines.len();
            if left_open != right_open {
                *row = DiffRow::Replaced { left, right };
            }
        }
    }
    let bytes_differ_but_lines_equal = match (left_raw, right_raw) {
        (Some(l), Some(r)) => l != r && rows.iter().all(|r| matches!(r, DiffRow::Equal { .. })),
        _ => false,
    };
    LineEndingDiff {
        rows,
        coarse,
        left_crlf,
        left_no_final_nl,
        right_crlf,
        right_no_final_nl,
        bytes_differ_but_lines_equal,
    }
}

/// Inclusive row range of the contiguous change hunk containing `row`.
/// A `row` sitting on context falls forward to the next hunk. `None` when no
/// change hunk exists at or after `row`.
pub fn hunk_range_at(rows: &[DiffRow], row: usize) -> Option<(usize, usize)> {
    if rows.is_empty() {
        return None;
    }
    let is_change = |i: usize| !matches!(rows.get(i), Some(DiffRow::Equal { .. }) | None);
    let anchor = row.min(rows.len() - 1);
    let start = if is_change(anchor) {
        anchor
    } else {
        (anchor..rows.len()).find(|&i| is_change(i))?
    };
    let mut s = start;
    while s > 0 && is_change(s - 1) {
        s -= 1;
    }
    let mut e = start;
    while e + 1 < rows.len() && is_change(e + 1) {
        e += 1;
    }
    Some((s, e))
}

/// Build a minimal unified diff containing only the hunk at `range` plus up to
/// three lines of surrounding context, in the exact shape `git apply` accepts.
#[allow(clippy::too_many_arguments)]
pub fn hunk_patch(
    rows: &[DiffRow],
    left_lines: &[String],
    right_lines: &[String],
    left_crlf: &[bool],
    left_no_final_nl: bool,
    right_crlf: &[bool],
    right_no_final_nl: bool,
    rel_path: &str,
    range: (usize, usize),
) -> String {
    const CTX: usize = 3;
    let (hs, he) = range;
    let s = hs.saturating_sub(CTX).max(
        (0..hs)
            .rev()
            .take(CTX)
            .take_while(|&i| matches!(rows.get(i), Some(DiffRow::Equal { .. })))
            .last()
            .unwrap_or(hs),
    );
    let e = {
        let mut e = he;
        for (i, r) in rows.iter().enumerate().skip(he + 1) {
            if i > he + CTX || !matches!(r, DiffRow::Equal { .. }) {
                break;
            }
            e = i;
        }
        e
    };
    let mut old_start: Option<usize> = None;
    let mut new_start: Option<usize> = None;
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    let mut body: Vec<String> = Vec::new();
    const NO_NL: &str = "\\ No newline at end of file";
    let left_line = |sig: char, i: usize| {
        let cr = if left_crlf.get(i).copied().unwrap_or(false) {
            "\r"
        } else {
            ""
        };
        format!("{sig}{}{cr}", left_lines[i])
    };
    let right_line = |sig: char, i: usize| {
        let cr = if right_crlf.get(i).copied().unwrap_or(false) {
            "\r"
        } else {
            ""
        };
        format!("{sig}{}{cr}", right_lines[i])
    };
    let left_last = |i: usize| i + 1 == left_lines.len() && left_no_final_nl;
    let right_last = |i: usize| i + 1 == right_lines.len() && right_no_final_nl;
    let mut minus: Vec<String> = Vec::new();
    let mut plus: Vec<String> = Vec::new();
    for &row in &rows[s..=e] {
        match row {
            DiffRow::Equal { left, right } => {
                body.append(&mut minus);
                body.append(&mut plus);
                old_start.get_or_insert(left + 1);
                new_start.get_or_insert(right + 1);
                old_count += 1;
                new_count += 1;
                body.push(left_line(' ', left));
                if left_last(left) && right_last(right) {
                    body.push(NO_NL.into());
                }
            }
            DiffRow::Removed { left } => {
                old_start.get_or_insert(left + 1);
                old_count += 1;
                minus.push(left_line('-', left));
                if left_last(left) {
                    minus.push(NO_NL.into());
                }
            }
            DiffRow::Added { right } => {
                new_start.get_or_insert(right + 1);
                new_count += 1;
                plus.push(right_line('+', right));
                if right_last(right) {
                    plus.push(NO_NL.into());
                }
            }
            DiffRow::Replaced { left, right } => {
                old_start.get_or_insert(left + 1);
                new_start.get_or_insert(right + 1);
                old_count += 1;
                new_count += 1;
                minus.push(left_line('-', left));
                if left_last(left) {
                    minus.push(NO_NL.into());
                }
                plus.push(right_line('+', right));
                if right_last(right) {
                    plus.push(NO_NL.into());
                }
            }
        }
    }
    body.append(&mut minus);
    body.append(&mut plus);
    let old_start = old_start.unwrap_or_else(|| {
        (e + 1..rows.len())
            .find_map(|i| match rows.get(i) {
                Some(DiffRow::Equal { left, .. })
                | Some(DiffRow::Removed { left })
                | Some(DiffRow::Replaced { left, .. }) => Some(*left),
                _ => None,
            })
            .unwrap_or(left_lines.len())
    });
    let new_start = new_start.unwrap_or_else(|| {
        (e + 1..rows.len())
            .find_map(|i| match rows.get(i) {
                Some(DiffRow::Equal { right, .. })
                | Some(DiffRow::Added { right })
                | Some(DiffRow::Replaced { right, .. }) => Some(*right),
                _ => None,
            })
            .unwrap_or(right_lines.len())
    });
    format!(
        "--- a/{rel_path}\n+++ b/{rel_path}\n@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{}\n",
        body.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1351: the changed characters of a paired line, by common prefix
    /// and suffix: `1.5` → `2.5` is just `1` and `2`.
    #[test]
    fn changed_chars_trim_the_common_prefix_and_suffix() {
        assert_eq!(
            changed_char_ranges("backoff=1.5", "backoff=2.5"),
            Some(((8, 9), (8, 9)))
        );
        assert_eq!(
            changed_char_ranges("abc", "abXc"),
            Some(((2, 2), (2, 3))),
            "an insertion marks only the new side"
        );
    }

    /// #1351 negative: identical lines and lines sharing too little have no
    /// ranges.
    #[test]
    fn changed_chars_are_none_for_equal_or_rewritten_lines() {
        assert_eq!(changed_char_ranges("same", "same"), None);
        assert_eq!(
            changed_char_ranges("alpha beta gamma", "quite other words"),
            None
        );
    }

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn identical_inputs_yield_only_equal_rows() {
        let rows = build_diff_rows(
            &lines(&["alpha", "beta", "gamma"]),
            &lines(&["alpha", "beta", "gamma"]),
        );
        assert_eq!(rows.len(), 3);
        for r in rows {
            assert!(matches!(r, DiffRow::Equal { .. }));
        }
    }

    #[test]
    fn pure_addition_emits_added_rows() {
        let rows = build_diff_rows(&lines(&[]), &lines(&["new1", "new2"]));
        assert_eq!(
            rows,
            vec![DiffRow::Added { right: 0 }, DiffRow::Added { right: 1 },]
        );
    }

    #[test]
    fn pure_removal_emits_removed_rows() {
        let rows = build_diff_rows(&lines(&["old1", "old2"]), &lines(&[]));
        assert_eq!(
            rows,
            vec![DiffRow::Removed { left: 0 }, DiffRow::Removed { left: 1 },]
        );
    }

    #[test]
    fn one_line_edit_is_paired_into_a_single_replaced_row() {
        let rows = build_diff_rows(
            &lines(&["alpha", "beta", "gamma"]),
            &lines(&["alpha", "BETA", "gamma"]),
        );
        assert_eq!(
            rows,
            vec![
                DiffRow::Equal { left: 0, right: 0 },
                DiffRow::Replaced { left: 1, right: 1 },
                DiffRow::Equal { left: 2, right: 2 },
            ]
        );
    }

    #[test]
    fn unequal_run_lengths_pair_what_they_can_then_overflow() {
        // 3 removed + 1 added → 1 replaced + 2 removed (added-side runs out).
        let rows = build_diff_rows(&lines(&["a", "b", "c", "d"]), &lines(&["A"]));
        let kinds: Vec<&'static str> = rows
            .iter()
            .map(|r| match r {
                DiffRow::Equal { .. } => "eq",
                DiffRow::Replaced { .. } => "rep",
                DiffRow::Removed { .. } => "rm",
                DiffRow::Added { .. } => "add",
            })
            .collect();
        assert_eq!(kinds, vec!["rep", "rm", "rm", "rm"]);
    }
}

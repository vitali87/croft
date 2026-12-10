//! Find and Replace inside one buffer's lines, what the editor's Find bar and
//! the log view search with: each line's matches, the count, the next and
//! previous match from a position, Replace All, and a replacement's case and
//! escapes, each optionally limited to a range (Find in Selection). Nothing
//! here draws; the Find bar is `widgets/editor_find.rs`.

use crate::search::{Pattern, SearchOpts, split_for_highlight};

/// A buffer range as `(start, end)` `(row, char column)` positions.
pub type FindRange = ((usize, usize), (usize, usize));

/// `range` held inside `lines`: rows past the end come back to the last
/// line, columns past a line's end to that end, and the ends in order.
pub fn clamp_range(lines: &[String], range: FindRange) -> FindRange {
    let last = lines.len().saturating_sub(1);
    let fit = |(r, c): (usize, usize)| {
        let r = r.min(last);
        let len = lines.get(r).map_or(0, |l| l.chars().count());
        (r, c.min(len))
    };
    let (a, b) = (fit(range.0), fit(range.1));
    if a <= b { (a, b) } else { (b, a) }
}

/// The char columns of row `row` a find limited to `range` covers
/// (#1577): `None` with no range (the whole line), `Some((0, 0))` for a row
/// outside it.
pub fn find_window(range: Option<FindRange>, row: usize) -> Option<(usize, usize)> {
    let ((r0, c0), (r1, c1)) = range?;
    if row < r0 || row > r1 {
        return Some((0, 0));
    }
    Some((
        if row == r0 { c0 } else { 0 },
        if row == r1 { c1 } else { usize::MAX },
    ))
}

/// Whether the match at `(col, len)` lies wholly inside `window`.
fn in_window(window: Option<(usize, usize)>, col: usize, len: usize) -> bool {
    window.is_none_or(|(lo, hi)| col >= lo && col + len <= hi)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchPos {
    pub row: usize,
    pub col_chars: usize,
    pub len_chars: usize,
}

pub fn line_matches(line: &str, opts: SearchOpts, needle: &str) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut col_chars = 0usize;
    for (chunk, is_match) in split_for_highlight(line, needle, opts) {
        let chunk_chars = chunk.chars().count();
        // Zero-width matches are invisible: nothing to paint, count, or
        // step to — the find bar's layer skips them even though the split
        // now reports them (the workspace replace preview needs them).
        if is_match && chunk_chars > 0 {
            out.push((col_chars, chunk_chars));
        }
        col_chars = col_chars.saturating_add(chunk_chars);
    }
    out
}

/// [`line_matches`] kept to those wholly inside `window` (see
/// [`find_window`]). The line is matched whole, so a word or line boundary
/// is judged on the real text, never on one the window cut (#1577).
pub fn line_matches_in(
    line: &str,
    opts: SearchOpts,
    needle: &str,
    window: Option<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut out = line_matches(line, opts, needle);
    out.retain(|&(col, len)| in_window(window, col, len));
    out
}

pub fn count_matches(lines: &[String], needle: &str, opts: SearchOpts) -> usize {
    count_matches_in(lines, needle, opts, None)
}

/// [`count_matches`] limited to `range` of `lines` (Find in Selection).
pub fn count_matches_in(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    range: Option<FindRange>,
) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut total = 0usize;
    for (r, line) in lines.iter().enumerate() {
        total =
            total.saturating_add(line_matches_in(line, opts, needle, find_window(range, r)).len());
    }
    total
}

pub fn find_next_match(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    from_row: usize,
    from_col_chars: usize,
    skip_current: bool,
) -> Option<MatchPos> {
    find_next_match_in(
        lines,
        needle,
        opts,
        None,
        from_row,
        from_col_chars,
        skip_current,
    )
}

/// [`find_next_match`] over the matches inside `range` of `lines` only.
pub fn find_next_match_in(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    range: Option<FindRange>,
    from_row: usize,
    from_col_chars: usize,
    skip_current: bool,
) -> Option<MatchPos> {
    if needle.is_empty() || lines.is_empty() {
        return None;
    }
    let n = lines.len();
    for delta in 0..=n {
        let row = (from_row + delta) % n;
        let matches = line_matches_in(&lines[row], opts, needle, find_window(range, row));
        for (col, len) in matches {
            if delta == 0 && row == from_row {
                let cmp = if skip_current {
                    col <= from_col_chars
                } else {
                    col < from_col_chars
                };
                if cmp {
                    continue;
                }
            }
            return Some(MatchPos {
                row,
                col_chars: col,
                len_chars: len,
            });
        }
        if delta == n {
            break;
        }
    }
    None
}

pub fn find_prev_match(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    from_row: usize,
    from_col_chars: usize,
    skip_current: bool,
) -> Option<MatchPos> {
    find_prev_match_in(
        lines,
        needle,
        opts,
        None,
        from_row,
        from_col_chars,
        skip_current,
    )
}

/// [`find_prev_match`] over the matches inside `range` of `lines` only.
pub fn find_prev_match_in(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    range: Option<FindRange>,
    from_row: usize,
    from_col_chars: usize,
    skip_current: bool,
) -> Option<MatchPos> {
    if needle.is_empty() || lines.is_empty() {
        return None;
    }
    let n = lines.len();
    for delta in 0..=n {
        let row = (from_row + n - (delta % n)) % n;
        let matches = line_matches_in(&lines[row], opts, needle, find_window(range, row));
        let mut best: Option<(usize, usize)> = None;
        for (col, len) in matches {
            if delta == 0 && row == from_row {
                let cmp = if skip_current {
                    col >= from_col_chars
                } else {
                    col > from_col_chars
                };
                if cmp {
                    continue;
                }
            }
            best = Some((col, len));
        }
        if let Some((col, len)) = best {
            return Some(MatchPos {
                row,
                col_chars: col,
                len_chars: len,
            });
        }
        if delta == n {
            break;
        }
    }
    None
}

/// Compile the find query + `SearchOpts` into the pattern
/// `split_for_highlight` matches with (no trimming — a query with leading /
/// trailing spaces matches literally, like the highlighter), look-around and
/// backreferences included (#1552), so replace touches precisely what the
/// find bar shows.
fn build_find_regex(needle: &str, opts: SearchOpts) -> Option<Pattern> {
    if needle.is_empty() {
        return None;
    }
    let body = if opts.use_regex {
        needle.to_string()
    } else {
        regex::escape(needle)
    };
    Pattern::for_find(&body, opts)
}

/// Expand what the match at `(col_chars, len_chars)` in `line` should be
/// replaced with. Literal mode returns `replacement` verbatim; regex mode
/// expands `$1` / `${name}` capture references against that exact match,
/// like VS Code. Returns `None` when no match starts at `col_chars` with
/// that length (a stale position), so callers never splice blindly.
pub fn expand_replacement(
    line: &str,
    col_chars: usize,
    len_chars: usize,
    needle: &str,
    replacement: &str,
    opts: SearchOpts,
) -> Option<String> {
    // Literal mode asks the find bar's own matcher, which is what put the
    // match on screen. Its whole-word test accepts `$x` in `a $x b`, where
    // the regex's `\b` (between a space and `$`) never matches, so Replace
    // on `$var` or `@user` jumped without ever replacing.
    if !opts.use_regex {
        return line_matches(line, opts, needle)
            .contains(&(col_chars, len_chars))
            .then(|| shaped(line, col_chars, len_chars, replacement.to_string(), opts));
    }
    let re = build_find_regex(needle, opts)?;
    for (start, end) in re.spans(line) {
        if line[..start].chars().count() != col_chars {
            continue;
        }
        if line[start..end].chars().count() != len_chars {
            return None;
        }
        return re
            .expand_at(line, start, end, replacement)
            .map(|dst| shaped(line, col_chars, len_chars, dst, opts));
    }
    None
}

/// `replacement` in the case of the `len_chars` characters at `col_chars`
/// when Preserve Case is on (#1612), as typed otherwise.
fn shaped(
    line: &str,
    col_chars: usize,
    len_chars: usize,
    replacement: String,
    opts: SearchOpts,
) -> String {
    if !opts.preserve_case {
        return replacement;
    }
    let matched: String = line.chars().skip(col_chars).take(len_chars).collect();
    crate::search::preserve_case(&matched, &replacement)
}

/// `replacement` shaped after `matched` under Preserve Case (#1612).
fn case_of(matched: &str, replacement: &str, opts: SearchOpts) -> String {
    if opts.preserve_case {
        crate::search::preserve_case(matched, replacement)
    } else {
        replacement.to_string()
    }
}

/// Replace every match of `needle` across `lines` — exactly the matches
/// the find bar counts, paints, and navigates: all of them enumerate via
/// [`split_for_highlight`], so Replace All can never rewrite text the bar
/// refused to show (zero-width regex matches, case foldings the literal
/// scanner cannot map back into the line). Regex replacements expand `$n`
/// capture references and VS Code's `\n`/`\t` escapes; a replacement
/// newline splits the line. Returns `None` when the needle is empty or
/// the pattern can't compile, so callers leave the buffer untouched.
#[cfg(test)]
pub fn replace_all_in_lines(
    lines: &[String],
    needle: &str,
    replacement: &str,
    opts: SearchOpts,
) -> Option<(Vec<String>, usize)> {
    replace_all_in_lines_in(lines, needle, replacement, opts, None)
}

/// [`replace_all_in_lines`] touching only the matches wholly inside `range`
/// of `lines`, found on the whole lines (#1577).
pub fn replace_all_in_lines_in(
    lines: &[String],
    needle: &str,
    replacement: &str,
    opts: SearchOpts,
    range: Option<FindRange>,
) -> Option<(Vec<String>, usize)> {
    if needle.is_empty() {
        return None;
    }
    let re = if opts.use_regex {
        Some(build_find_regex(needle, opts)?)
    } else {
        None
    };
    let mut total = 0usize;
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (r, line) in lines.iter().enumerate() {
        let window = find_window(range, r);
        let segs = split_for_highlight(line, needle, opts);
        if !segs.iter().any(|(_, is_match)| *is_match) {
            out.push(line.clone());
            continue;
        }
        let mut new = String::new();
        // Byte offset of the current segment in `line`, for captures_at.
        let mut pos = 0usize;
        // Char column of the current segment, for the window test.
        let mut col = 0usize;
        for (chunk, is_match) in &segs {
            let chunk_chars = chunk.chars().count();
            let inside = in_window(window, col, chunk_chars);
            col += chunk_chars;
            if !is_match || chunk.is_empty() || !inside {
                // Zero-width matches stay unreplaced in the find bar (the
                // highlighter shows nothing there); the empty chunk still
                // contributes no text.
                new.push_str(chunk);
            } else {
                total += 1;
                match &re {
                    // The segment came from this same pattern (the two
                    // builders emit identical regexes), so re-running it at
                    // the segment's offset recovers the capture groups. The
                    // guard falls back to the original text rather than
                    // ever splicing a mismatched span.
                    Some(re) => match re.expand_at(line, pos, pos + chunk.len(), replacement) {
                        Some(expanded) => new.push_str(&case_of(chunk, &expanded, opts)),
                        None => new.push_str(chunk),
                    },
                    // Literal replacement goes in verbatim: no capture
                    // references, no escapes.
                    None => new.push_str(&case_of(chunk, replacement, opts)),
                }
            }
            pos += chunk.len();
        }
        out.extend(
            crate::text_edit::normalize_newlines(&new)
                .split('\n')
                .map(str::to_string),
        );
    }
    Some((out, total))
}

/// 1-based "N of M" for the current cursor + first match at-or-after.
pub fn match_index_at(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    target_row: usize,
    target_col_chars: usize,
) -> Option<usize> {
    match_index_at_in(lines, needle, opts, None, target_row, target_col_chars)
}

/// [`match_index_at`] numbering only the matches inside `range` of `lines`.
pub fn match_index_at_in(
    lines: &[String],
    needle: &str,
    opts: SearchOpts,
    range: Option<FindRange>,
    target_row: usize,
    target_col_chars: usize,
) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    for (r, line) in lines.iter().enumerate() {
        for (col, _len) in line_matches_in(line, opts, needle, find_window(range, r)) {
            idx += 1;
            if r == target_row && col == target_col_chars {
                return Some(idx);
            }
            if r > target_row {
                return None;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(strs: &[&str]) -> Vec<String> {
        strs.iter().map(|s| s.to_string()).collect()
    }

    /// Counting and navigating matches across lines handle empty/absent
    /// needles, wrap-around in both directions, nearest-previous selection,
    /// and case sensitivity.
    #[test]
    fn count_and_navigate_matches_across_lines() {
        let default = SearchOpts::default();
        assert_eq!(count_matches(&lines(&["alpha", "beta"]), "", default), 0);
        assert_eq!(
            count_matches(
                &lines(&["alpha alpha", "beta", "alpha gamma"]),
                "alpha",
                default
            ),
            3
        );

        // Next match: same line after cursor, then wrap around to top.
        let m = find_next_match(&lines(&["the quick brown fox"]), "o", default, 0, 0, false)
            .expect("same-line next");
        assert_eq!((m.row, m.col_chars), (0, 12));

        let multi = lines(&["alpha", "beta", "alpha"]);
        let m = find_next_match(&multi, "alpha", default, 2, 5, true).expect("next wraps");
        assert_eq!((m.row, m.col_chars), (0, 0));

        // Previous match: closest before cursor (not leftmost), then wrap to bottom.
        let m = find_prev_match(&lines(&["alpha beta alpha"]), "alpha", default, 0, 12, true)
            .expect("prev nearest");
        assert_eq!(
            (m.row, m.col_chars),
            (0, 11),
            "nearest match before cursor (col 11) must win over leftmost"
        );
        let m = find_prev_match(&multi, "alpha", default, 0, 0, true).expect("prev wraps");
        assert_eq!((m.row, m.col_chars), (2, 0));

        // Absent needle returns None in both directions.
        let pair = lines(&["alpha", "beta"]);
        assert!(find_next_match(&pair, "zzz", default, 0, 0, true).is_none());
        assert!(find_prev_match(&pair, "zzz", default, 0, 0, true).is_none());

        // Case-sensitive search skips mismatched casing.
        let cs = SearchOpts {
            case_sensitive: true,
            ..default
        };
        let m = find_next_match(&lines(&["Alpha alpha"]), "alpha", cs, 0, 0, false)
            .expect("case-sensitive match");
        assert_eq!(
            m.col_chars, 6,
            "case-sensitive 'alpha' must skip the leading 'Alpha'"
        );
    }

    /// #1577: Find-in-Selection clamps stale/inverted ranges, computes per-row
    /// column windows, counts only inside the range, and replaces without
    /// altering surrounding text.
    #[test]
    fn find_in_selection_range_clamping_window_and_replace() {
        let small = lines(&["ab", "cd"]);
        assert_eq!(clamp_range(&small, ((9, 9), (0, 1))), ((0, 1), (1, 2)));

        let range = Some(((2, 4), (4, 3)));
        for (label, r, row, want) in [
            ("no range", None, 9, None),
            ("above", range, 1, Some((0, 0))),
            ("first row", range, 2, Some((4, usize::MAX))),
            ("middle row", range, 3, Some((0, usize::MAX))),
            ("last row", range, 4, Some((0, 3))),
            ("below", range, 5, Some((0, 0))),
        ] {
            assert_eq!(find_window(r, row), want, "{label}");
        }

        let src = lines(&[
            "def a(x):",
            "    return x + 1",
            "def b(x):",
            "    return x * 2",
        ]);
        let default = SearchOpts::default();
        assert_eq!(
            count_matches_in(&src, "x", default, Some(((2, 0), (3, 16)))),
            2
        );
        assert_eq!(
            count_matches_in(&src, "x", default, Some(((1, 11), (1, 12)))),
            1
        );
        assert_eq!(
            count_matches_in(&src, "x", default, Some(((0, 6), (1, 4)))),
            1
        );
        assert_eq!(count_matches_in(&src, "x", default, None), 4);

        let edit_src = lines(&["x = x", "y = x + x", "z = x"]);
        let (out, n) =
            replace_all_in_lines_in(&edit_src, "x", "long", default, Some(((0, 4), (1, 5))))
                .unwrap();
        assert_eq!(n, 2);
        assert_eq!(out, lines(&["x = long", "y = long + x", "z = x"]));
    }

    /// #1577: matches are found on the whole lines, so the range's edges are
    /// no word or line boundary: selecting `foo` out of `foobar` finds no
    /// whole word `foo` and no `^foo$`, as the highlighter shows none.
    #[test]
    fn a_range_edge_is_not_a_word_or_line_boundary() {
        let src = lines(&["foobar", "foo"]);
        let range = Some(((0, 0), (0, 3)));
        let word = SearchOpts {
            whole_word: true,
            ..SearchOpts::default()
        };
        assert_eq!(count_matches_in(&src, "foo", word, range), 0);
        let re = SearchOpts {
            use_regex: true,
            ..SearchOpts::default()
        };
        assert_eq!(count_matches_in(&src, "^foo$", re, range), 0);
        assert_eq!(
            replace_all_in_lines_in(&src, "foo", "X", word, range).map(|(_, n)| n),
            Some(0)
        );
        assert_eq!(
            find_next_match_in(&src, "foo", word, range, 0, 0, false),
            None
        );
        // The same text selected whole is a word and a line.
        assert_eq!(
            count_matches_in(&src, "foo", word, Some(((1, 0), (1, 3)))),
            1
        );
    }

    /// `expand_replacement` handles literal verbatim text (including `$`),
    /// default case-insensitivity, whole-word symbol matches, regex capture
    /// expansion, and refuses stale positions.
    #[test]
    fn expand_replacement_handles_literal_regex_whole_word_case_and_stale_positions() {
        let lit = SearchOpts::default();
        let word = SearchOpts {
            whole_word: true,
            ..lit
        };
        let re = SearchOpts {
            use_regex: true,
            ..lit
        };
        assert_eq!(line_matches("a $x b", word, "$x"), vec![(2, 2)]);

        let cases = [
            (
                "literal verbatim",
                "let alpha = 1;",
                4,
                5,
                "alpha",
                "beta",
                lit,
                Some("beta"),
            ),
            (
                "literal keeps $",
                "price",
                0,
                5,
                "price",
                "$total",
                lit,
                Some("$total"),
            ),
            (
                "case-insensitive default",
                "Alpha beta",
                0,
                5,
                "alpha",
                "gamma",
                lit,
                Some("gamma"),
            ),
            (
                "whole-word symbol",
                "a $x b",
                2,
                2,
                "$x",
                "$y",
                word,
                Some("$y"),
            ),
            (
                "regex captures",
                "foo(1, 2)",
                0,
                9,
                r"foo\((\d), (\d)\)",
                "foo($2, $1)",
                re,
                Some("foo(2, 1)"),
            ),
            ("stale position", "alpha", 1, 5, "alpha", "beta", lit, None),
        ];
        for (label, line, col, len, needle, replacement, opts, want) in cases {
            assert_eq!(
                expand_replacement(line, col, len, needle, replacement, opts).as_deref(),
                want,
                "{label}"
            );
        }
    }

    /// `replace_all_in_lines` handles multi-line literal replacement,
    /// whole-word boundaries, per-match regex captures, and empty needles.
    #[test]
    fn replace_all_in_lines_handles_literal_whole_word_regex_and_empty_needle() {
        let lit = SearchOpts::default();
        let (out, n) =
            replace_all_in_lines(&lines(&["alpha alpha", "beta", "alpha"]), "alpha", "x", lit)
                .unwrap();
        assert_eq!((out, n), (lines(&["x x", "beta", "x"]), 3));

        let word = SearchOpts {
            whole_word: true,
            ..lit
        };
        let (out, n) =
            replace_all_in_lines(&lines(&["cat catalog cat"]), "cat", "dog", word).unwrap();
        assert_eq!(
            (out, n),
            (lines(&["dog catalog dog"]), 2),
            "'catalog' must survive a whole-word replace"
        );

        let re = SearchOpts {
            use_regex: true,
            ..lit
        };
        let (out, n) =
            replace_all_in_lines(&lines(&["a=1 b=2"]), r"(\w)=(\d)", "$2:$1", re).unwrap();
        assert_eq!((out, n), (lines(&["1:a 2:b"]), 2));

        assert!(replace_all_in_lines(&lines(&["alpha"]), "", "x", lit).is_none());
    }

    /// Replace All touches only what `split_for_highlight` highlights:
    /// zero-width regex matches are skipped, and non-ASCII case folds (`ẞ`,
    /// `İ`, Kelvin sign `U+212A`) neither panic nor shift offsets.
    #[test]
    fn replace_all_aligns_with_highlighter_on_zero_width_and_non_ascii_case_folds() {
        let re = SearchOpts {
            use_regex: true,
            ..SearchOpts::default()
        };
        assert_eq!(
            replace_all_in_lines(&lines(&["banana"]), "a*", "-", re),
            Some((lines(&["b-n-n-"]), 3)),
            "zero-width matches are not replaced"
        );
        assert_eq!(
            replace_all_in_lines(&lines(&["banana"]), "^", "// ", re),
            Some((lines(&["banana"]), 0)),
            "an all-zero-width pattern replaces nothing"
        );

        let lit = SearchOpts::default();
        let fold_lines = lines(&["ẞ foo İ", "\u{212A} foo İİ"]);
        assert_eq!(count_matches(&fold_lines, "foo", lit), 2);
        assert_eq!(
            replace_all_in_lines(&fold_lines, "foo", "X", lit),
            Some((lines(&["ẞ X İ", "\u{212A} X İİ"]), 2))
        );

        let kelvin = "300\u{212A}";
        let segs = split_for_highlight(kelvin, "k", lit);
        assert!(segs.iter().any(|(t, m)| *m && t == "\u{212A}"), "{segs:?}");
        assert_eq!(
            replace_all_in_lines(&lines(&[kelvin]), "k", "x", lit),
            Some((lines(&["300x"]), 1))
        );
    }

    /// Regex replacements interpret `\n`, `\t`, `\r`, `\r\n`, and `\\` while
    /// keeping literal mode verbatim and never leaving bare `\r` in lines.
    #[test]
    fn regex_replacement_escapes_and_line_breaks() {
        let re = SearchOpts {
            use_regex: true,
            ..SearchOpts::default()
        };
        let lit = SearchOpts::default();
        let cases = [
            ("regex \\n splits line", r"x\ny", re, lines(&["ax", "yc"])),
            ("regex \\t inserts tab", r"x\ty", re, lines(&["ax\tyc"])),
            (
                "escaped backslash stays literal",
                r"x\\ny",
                re,
                lines(&[r"ax\nyc"]),
            ),
            (
                "literal mode stays verbatim",
                r"x\ny",
                lit,
                lines(&[r"ax\nyc"]),
            ),
            (
                "CRLF splits once without CR",
                r"x\r\ny",
                re,
                lines(&["ax", "yc"]),
            ),
            ("lone CR splits line", r"x\ry", re, lines(&["ax", "yc"])),
        ];
        for (label, replacement, opts, want) in cases {
            let (out, n) = replace_all_in_lines(&lines(&["abc"]), "b", replacement, opts).unwrap();
            assert_eq!((&out, n), (&want, 1), "{label}");
            for line in &out {
                assert!(!line.contains('\r'), "{label}: stray CR in {line:?}");
            }
        }
    }

    /// Regex capture references handle `$1_old`, `$$1`, backreferences
    /// (`#1552`), and keep unknown `$NAME` (`#1399`) and out-of-range numbered
    /// references (`#1636`) literal in both Replace and Replace All.
    #[test]
    fn regex_replacement_capture_references_and_backreferences() {
        let re = SearchOpts {
            use_regex: true,
            ..SearchOpts::default()
        };
        assert_eq!(
            replace_all_in_lines(&lines(&["foo bar"]), "(foo)", "$1_old", re),
            Some((lines(&["foo_old bar"]), 1))
        );
        assert_eq!(
            replace_all_in_lines(&lines(&["foo"]), "foo", "$$1", re),
            Some((lines(&["$1"]), 1))
        );

        // #1552: backreference works in both Replace and Replace All.
        assert_eq!(
            expand_replacement("saw the the cat", 4, 7, r"(\w+) \1", "[$1]", re).as_deref(),
            Some("[the]")
        );
        assert_eq!(
            replace_all_in_lines(
                &lines(&["saw the the cat", "ok ok", "one"]),
                r"(\w+) \1",
                r"$1\t",
                re
            ),
            Some((lines(&["saw the\t cat", "ok\t", "one"]), 2))
        );

        // #1399: unknown $NAME / ${NAME} stays literal while $1 expands.
        assert_eq!(
            expand_replacement("cp /opt/app", 3, 8, r"/opt/(\S+)", "$PREFIX/$1", re).as_deref(),
            Some("$PREFIX/app")
        );
        assert_eq!(
            replace_all_in_lines(
                &lines(&["cp /opt/app", "cp /opt/app.conf"]),
                r"/opt/(\S+)",
                "${PREFIX}/$1",
                re
            ),
            Some((lines(&["cp ${PREFIX}/app", "cp ${PREFIX}/app.conf"]), 2))
        );

        // #1636: numbered reference with no group stays literal.
        assert_eq!(
            expand_replacement("apple", 0, 5, "(apple)", "v$10 costs $5", re).as_deref(),
            Some("vapple0 costs $5")
        );
        assert_eq!(
            replace_all_in_lines(
                &lines(&["apple", "apple pie"]),
                "(apple)",
                "$1 costs $5",
                re
            ),
            Some((lines(&["apple costs $5", "apple costs $5 pie"]), 2))
        );
    }

    /// #1612: Replace / Replace All preserve each match's case when Preserve
    /// Case is on (literal and regex), stay as typed when off, and reject
    /// stale positions.
    #[test]
    fn find_bar_replace_preserves_each_match_s_case() {
        let opts = SearchOpts {
            preserve_case: true,
            ..SearchOpts::default()
        };
        let buf = lines(&["UserService USER_TABLE get_user"]);
        let (new_lines, n) = replace_all_in_lines(&buf, "user", "account", opts).unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            new_lines,
            lines(&["AccountService ACCOUNT_TABLE get_account"])
        );
        assert_eq!(
            expand_replacement("x USER_TABLE", 2, 4, "user", "account", opts).as_deref(),
            Some("ACCOUNT")
        );

        let re = SearchOpts {
            use_regex: true,
            ..opts
        };
        let (new_lines, _) =
            replace_all_in_lines(&lines(&["User_1"]), r"user_(\d)", "account_$1", re).unwrap();
        assert_eq!(new_lines, lines(&["Account_1"]));
        assert_eq!(
            expand_replacement("User_1", 0, 6, r"user_(\d)", "account_$1", re).as_deref(),
            Some("Account_1")
        );

        // Negative: Preserve Case off leaves replacement as typed; stale position returns None.
        let (new_lines, _) = replace_all_in_lines(
            &lines(&["UserService"]),
            "user",
            "account",
            SearchOpts::default(),
        )
        .unwrap();
        assert_eq!(new_lines, lines(&["accountService"]));
        assert_eq!(
            expand_replacement("UserService", 3, 4, "user", "x", opts),
            None
        );
    }

    /// #1019: regex replace in the editor supports VS Code's case modifiers
    /// (`\u`, `\l`, `\U`, `\L`), `$&`, escaped backslashes (`\\u`), and keeps
    /// literal mode verbatim.
    #[test]
    fn regex_replace_supports_case_modifiers_and_whole_match() {
        let re = SearchOpts {
            use_regex: true,
            ..SearchOpts::default()
        };
        let src = lines(&["user_name = get_user_name(user_id)"]);
        assert_eq!(
            replace_all_in_lines(&src, r"_(\w)", r"\u$1", re),
            Some((lines(&["userName = getUserName(userId)"]), 4))
        );
        assert_eq!(
            replace_all_in_lines(&src, r"(\w+)", r"\U$1", re),
            Some((lines(&["USER_NAME = GET_USER_NAME(USER_ID)"]), 3))
        );
        assert_eq!(
            replace_all_in_lines(&src, r"user_\w+", r"<$&>", re),
            Some((lines(&["<user_name> = get_<user_name>(<user_id>)"]), 3))
        );
        assert_eq!(
            replace_all_in_lines(&src, r"user_\w+", r"<$0>", re),
            Some((lines(&["<user_name> = get_<user_name>(<user_id>)"]), 3))
        );
        // Combined modifiers, lowercase modifiers, and escaped backslash before `u`.
        assert_eq!(
            replace_all_in_lines(&lines(&["fOO_BAR"]), r"(\w+)_(\w+)", r"\u\L$1_\l$2", re),
            Some((lines(&["Foo_bAR"]), 1))
        );
        assert_eq!(
            replace_all_in_lines(&lines(&["foo"]), r"(foo)", r"\\u$1", re),
            Some((lines(&[r"\ufoo"]), 1))
        );
        // Negative: literal mode leaves `\u$1` and `$&` untouched.
        assert_eq!(
            replace_all_in_lines(&lines(&["a"]), "a", r"\u$1$&", SearchOpts::default()),
            Some((lines(&[r"\u$1$&"]), 1))
        );
    }
}

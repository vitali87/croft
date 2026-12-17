//! Where a hit's line splits so its matches are highlighted, for a plain query and for a
//! regex.

use super::*;

use std::cell::RefCell;

struct CachedPattern {
    needle: String,
    opts: SearchOpts,
    pattern: Option<Pattern>,
}

thread_local! {
    static PATTERN_CACHE: RefCell<Option<CachedPattern>> = const { RefCell::new(None) };
}

fn with_cached_pattern<R>(
    needle: &str,
    opts: SearchOpts,
    f: impl FnOnce(Option<&Pattern>) -> R,
) -> R {
    PATTERN_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hit = slot
            .as_ref()
            .is_some_and(|c| c.opts == opts && c.needle == needle);
        if !hit {
            *slot = Some(CachedPattern {
                needle: needle.to_string(),
                opts,
                pattern: Pattern::for_find(needle, opts),
            });
        }
        f(slot.as_ref().and_then(|c| c.pattern.as_ref()))
    })
}

/// Split `line` into `(segment, is_match)` runs against `needle` honouring
/// the supplied `opts`, so highlights in result rows / the editor stay
/// consistent with what `collect_matches_in_text` would actually match.
/// Concatenating the segments reproduces the original line byte-for-byte.
/// Empty needle, no match, or invalid regex all return the whole line as
/// a single non-match segment.
pub fn split_for_highlight(line: &str, needle: &str, opts: SearchOpts) -> Vec<(String, bool)> {
    if needle.is_empty() {
        return vec![(line.to_string(), false)];
    }
    if opts.use_regex {
        return split_for_highlight_regex(line, needle, opts);
    }
    if opts.case_sensitive {
        return split_literal_borrowed(line, line, needle, opts.whole_word);
    }
    // Fast ASCII case-insensitive path avoids allocating lowercased copies
    // of every line and skips the per-char UTF-8 byte-length shift scan.
    if line.is_ascii() && needle.is_ascii() {
        return split_literal_ascii_ci(line, needle, opts.whole_word);
    }
    let shifts = |t: &str| {
        !t.is_ascii()
            && t.chars()
                .any(|c| c.to_lowercase().map(char::len_utf8).sum::<usize>() != c.len_utf8())
    };
    if shifts(line) || shifts(needle) {
        let literal = SearchOpts {
            use_regex: true,
            ..opts
        };
        return split_for_highlight_regex(line, &regex::escape(needle), literal);
    }
    let haystack = line.to_lowercase();
    let search_for = needle.to_lowercase();
    if search_for.is_empty() {
        return vec![(line.to_string(), false)];
    }
    split_literal_borrowed(line, &haystack, &search_for, opts.whole_word)
}

fn split_literal_borrowed(
    line: &str,
    haystack: &str,
    search_for: &str,
    whole_word: bool,
) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut last = 0usize;
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(search_for) {
        let abs = start + rel;
        let end = abs + search_for.len();
        if whole_word && !is_whole_word_match(haystack, abs, end) {
            start = end;
            continue;
        }
        if abs > last {
            out.push((line[last..abs].to_string(), false));
        }
        out.push((line[abs..end].to_string(), true));
        last = end;
        start = end;
    }
    if last < line.len() {
        out.push((line[last..].to_string(), false));
    }
    if out.is_empty() {
        out.push((line.to_string(), false));
    }
    out
}

/// Threshold above which ASCII case-insensitive literal search switches from
/// `memchr2` candidate verification to linear-time KMP to prevent quadratic
/// backtracking on long repetitive needles (e.g. `"a"*16384 + "b"`).
pub(crate) const ASCII_CI_KMP_THRESHOLD: usize = 32;

/// Build the Knuth-Morris-Pratt longest-proper-prefix-suffix table for an
/// ASCII-lowercased byte pattern.
pub(crate) fn build_kmp_lps(pat_lower: &[u8]) -> Vec<usize> {
    let mut lps = vec![0usize; pat_lower.len()];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < pat_lower.len() {
        if pat_lower[i] == pat_lower[len] {
            len += 1;
            lps[i] = len;
            i += 1;
        } else if len > 0 {
            len = lps[len - 1];
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    lps
}

/// Strictly O(`hay.len()`) ASCII case-insensitive substring search using KMP,
/// returning the byte offset of the first match within `hay`.
pub(crate) fn kmp_find_ascii_ci(hay: &[u8], pat_lower: &[u8], lps: &[usize]) -> Option<usize> {
    let m = pat_lower.len();
    if m == 0 {
        return Some(0);
    }
    if m > hay.len() {
        return None;
    }
    let mut j = 0usize;
    for (i, &b) in hay.iter().enumerate() {
        let lb = b.to_ascii_lowercase();
        while j > 0 && lb != pat_lower[j] {
            j = lps[j - 1];
        }
        if lb == pat_lower[j] {
            j += 1;
            if j == m {
                return Some(i + 1 - m);
            }
        }
    }
    None
}

fn split_literal_ascii_ci(line: &str, needle: &str, whole_word: bool) -> Vec<(String, bool)> {
    let hay = line.as_bytes();
    let pat = needle.as_bytes();
    if pat.len() > hay.len() {
        return vec![(line.to_string(), false)];
    }
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut last = 0usize;
    let mut start = 0usize;
    if pat.len() > ASCII_CI_KMP_THRESHOLD {
        let pat_lower: Vec<u8> = pat.iter().map(u8::to_ascii_lowercase).collect();
        let lps = build_kmp_lps(&pat_lower);
        while start + pat.len() <= hay.len() {
            let Some(rel) = kmp_find_ascii_ci(&hay[start..], &pat_lower, &lps) else {
                break;
            };
            let abs = start + rel;
            let end = abs + pat.len();
            if whole_word && !is_whole_word_match(line, abs, end) {
                start = end;
                continue;
            }
            if abs > last {
                out.push((line[last..abs].to_string(), false));
            }
            out.push((line[abs..end].to_string(), true));
            last = end;
            start = end;
        }
    } else {
        let first_lo = pat[0].to_ascii_lowercase();
        let first_hi = pat[0].to_ascii_uppercase();
        while start + pat.len() <= hay.len() {
            let rel = if first_lo == first_hi {
                memchr::memchr(first_lo, &hay[start..hay.len() - pat.len() + 1])
            } else {
                memchr::memchr2(first_lo, first_hi, &hay[start..hay.len() - pat.len() + 1])
            };
            let Some(rel) = rel else {
                break;
            };
            let abs = start + rel;
            let end = abs + pat.len();
            if !hay[abs..end].eq_ignore_ascii_case(pat) {
                start = abs + 1;
                continue;
            }
            if whole_word && !is_whole_word_match(line, abs, end) {
                start = end;
                continue;
            }
            if abs > last {
                out.push((line[last..abs].to_string(), false));
            }
            out.push((line[abs..end].to_string(), true));
            last = end;
            start = end;
        }
    }
    if last < line.len() {
        out.push((line[last..].to_string(), false));
    }
    if out.is_empty() {
        out.push((line.to_string(), false));
    }
    out
}

pub(super) fn split_for_highlight_regex(
    line: &str,
    needle: &str,
    opts: SearchOpts,
) -> Vec<(String, bool)> {
    with_cached_pattern(needle, opts, |re| {
        let Some(re) = re else {
            return vec![(line.to_string(), false)];
        };
        let mut out: Vec<(String, bool)> = Vec::new();
        let mut last = 0usize;
        for (start, end) in re.spans(line) {
            if start > last {
                out.push((line[last..start].to_string(), false));
            }
            // Zero-width matches (`\b`, `^`) still count as match positions —
            // the replace preview inserts the expansion there, mirroring what
            // `replace_in_text` writes — and `last` must advance regardless, or
            // the text before the NEXT match re-emits and the row doubles
            // ("foofoo" for `\b` on "foo"; #124 review).
            if end == start {
                out.push((String::new(), true));
                last = end;
                continue;
            }
            out.push((line[start..end].to_string(), true));
            last = end;
        }
        if last < line.len() {
            out.push((line[last..].to_string(), false));
        }
        if out.is_empty() {
            out.push((line.to_string(), false));
        }
        out
    })
}

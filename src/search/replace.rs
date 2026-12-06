//! Replace: a replacement's $1 and ${name} references and Preserve Case, and replacing in a
//! line, a text or a file.

use super::*;

/// Compile the search query + `SearchOpts` into a `regex::Regex`, mirroring
/// the pattern construction used by `split_for_highlight_regex` so replace
/// matches exactly what the highlighter shows. In literal (non-regex) mode the
/// query is escaped so metacharacters are matched verbatim. Returns `None` for
/// an empty query or an uncompilable pattern.
pub(super) fn build_replace_regex(query: &str, opts: SearchOpts) -> Option<Pattern> {
    let q = as_typed(query);
    if q.is_empty() {
        return None;
    }
    let body = if opts.use_regex {
        q.to_string()
    } else {
        regex::escape(q)
    };
    let mut pattern = String::new();
    if !opts.case_sensitive {
        pattern.push_str("(?i)");
    }
    // Applied to one line at a time (see `replace_in_text`), as the search
    // matches, so `^` and `$` are that line's ends. Whole-word is checked on
    // each match by the search's own rule, not `\b`, which never matches
    // beside a query that starts or ends with punctuation (`$var`, `@x`).
    pattern.push_str(&body);
    Pattern::new(&pattern)
}

/// Replace the matches in ONE line (no terminator), returning the new text
/// and how many were replaced. Matches are found by the SAME grep matcher
/// the search used, so replace touches exactly the hits it listed: the
/// `regex` crate's leftmost-first choice missed a whole-word match that
/// only a longer alternative (`foo|foobar` on `foobar`) satisfies. `full`
/// (the pattern anchored to a whole match) only expands capture groups.
/// An empty match is replaced unless it touches the previous replacement,
/// as `Regex::replace_all` does, so `^` inserts at every line start.
pub(super) fn replace_in_line(
    line: &str,
    matcher: &SearchMatcher,
    full: Option<&Pattern>,
    replacement: &str,
    opts: SearchOpts,
) -> (String, usize) {
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    let mut pos = 0;
    let mut count = 0;
    let mut prev_end: Option<usize> = None;
    while pos <= line.len() {
        let Ok(Some(m)) = matcher.find_at(line.as_bytes(), pos) else {
            break;
        };
        let (start, end) = (m.start(), m.end());
        if !line.is_char_boundary(start) || !line.is_char_boundary(end) {
            break;
        }
        let adjacent_empty = start == end && prev_end == Some(start);
        if !adjacent_empty {
            out.push_str(&line[last..start]);
            let expanded = full
                .filter(|_| opts.use_regex)
                .and_then(|re| re.expand_at(line, start, end, replacement))
                .unwrap_or_else(|| replacement.to_string());
            if opts.preserve_case {
                out.push_str(&preserve_case(&line[start..end], &expanded));
            } else {
                out.push_str(&expanded);
            }
            count += 1;
            last = end;
            prev_end = Some(end);
        }
        pos = if start == end {
            match line[end..].chars().next() {
                Some(c) => end + c.len_utf8(),
                None => break,
            }
        } else {
            end
        };
    }
    out.push_str(&line[last..]);
    (out, count)
}

/// How many matches ONE line holds, by exactly the rule `replace_in_line`
/// replaces them with, so the Search header's result count and the Replace
/// All confirmation always agree (#860).
pub(super) fn count_in_line(line: &str, matcher: &SearchMatcher) -> usize {
    replace_in_line(line, matcher, None, "", SearchOpts::default()).1
}

/// The leading context a result row keeps before its first match when that
/// match, and `need` cells with it (the match plus any replace preview), would
/// not fit in `avail` cells after `lead`; `None` when it fits, so a row whose
/// match shows is drawn exactly as its line reads (#860). The row then opens
/// on the last cells of `lead`, half the room the match leaves, so context
/// shows on both sides. Cut plainly, with no "…" marker: croft draws none.
pub(crate) fn trim_leading_context(lead: &str, avail: usize, need: usize) -> Option<String> {
    use unicode_width::UnicodeWidthChar;
    if lead.width() + need <= avail {
        return None;
    }
    let keep = avail.saturating_sub(need) / 2;
    let mut width = 0;
    let mut start = lead.len();
    for (i, c) in lead.char_indices().rev() {
        width += c.width().unwrap_or(0);
        if width > keep {
            break;
        }
        start = i;
    }
    Some(lead[start..].to_string())
}

/// Apply a sequence of VS Code case-modification operators (`u`, `l`, `U`, `L`)
/// to a single expanded capture group (#1019): `u`/`l` change the next
/// character and advance, while `U`/`L` change every remaining character of the
/// group.
fn push_with_case_ops(out: &mut String, text: &str, ops: &[char]) {
    if ops.is_empty() {
        out.push_str(text);
        return;
    }
    let mut op_idx = 0usize;
    let mut sticky: Option<char> = None;
    for ch in text.chars() {
        let mode = if let Some(s) = sticky {
            Some(s)
        } else if let Some(&op) = ops.get(op_idx) {
            match op {
                'U' | 'L' => {
                    sticky = Some(op);
                    Some(op)
                }
                'u' | 'l' => {
                    op_idx += 1;
                    Some(op)
                }
                _ => None,
            }
        } else {
            None
        };
        match mode {
            Some('u' | 'U') => {
                for c in ch.to_uppercase() {
                    out.push(c);
                }
            }
            Some('l' | 'L') => {
                for c in ch.to_lowercase() {
                    out.push(c);
                }
            }
            _ => out.push(ch),
        }
    }
}

/// Expand a regex `replacement` string using VS Code's `ReplacePattern` rules
/// (#1019, #1399, #1636), shared by both the editor find/replace bar and
/// workspace Search Replace All:
/// - `\n`, `\t`, `\r`, `\\` unescape to their characters;
/// - `\u`, `\l`, `\U`, `\L` immediately preceding a valid capture reference
///   modify the case of that captured group (`\u`/`\l` next char, `\U`/`\L`
///   rest of the group); if no valid capture follows, they pass through verbatim;
/// - `$&` and `$0`/`${0}` expand to the whole match; `$$` is a literal `$`;
/// - `$N` expands the longest digit prefix `< groups`, `${N}` requires `< groups`,
///   and `$NAME` / `${NAME}` / `$<NAME>` expand only when `has_group(NAME)` holds;
/// - any other `$` stays literal text so shell/PHP variables (`$PREFIX`) and
///   prices (`$5`) survive untouched.
pub(super) fn expand_regex_replacement<'a>(
    replacement: &str,
    groups: usize,
    has_group: impl Fn(&str) -> bool,
    get_index: impl Fn(usize) -> Option<&'a str>,
    get_name: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let is_name = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
    let mut out = String::with_capacity(replacement.len());
    let mut rest = replacement;
    let mut case_ops: Vec<char> = Vec::new();
    let flush_case_ops = |out: &mut String, ops: &mut Vec<char>| {
        for op in ops.drain(..) {
            out.push('\\');
            out.push(op);
        }
    };
    while !rest.is_empty() {
        let b = rest.as_bytes()[0];
        if b == b'\\' {
            let after = &rest[1..];
            let mut it = after.chars();
            match it.next() {
                Some(op @ ('u' | 'l' | 'U' | 'L')) => {
                    case_ops.push(op);
                    rest = it.as_str();
                }
                // `\E` terminates a `\U`/`\L` case-modification run (consumed
                // rather than emitted literally; `\\E` produces literal `\E`).
                Some('E') => {
                    case_ops.clear();
                    rest = it.as_str();
                }
                Some('n') => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\n');
                    rest = it.as_str();
                }
                Some('t') => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\t');
                    rest = it.as_str();
                }
                Some('r') => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\r');
                    rest = it.as_str();
                }
                Some('\\') => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\\');
                    rest = it.as_str();
                }
                // Keep a backslash before `$` literal without swallowing `$`,
                // so replacements like `C:\$1` still expand the capture group.
                Some('$') => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\\');
                    rest = after;
                }
                Some(other) => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\\');
                    out.push(other);
                    rest = it.as_str();
                }
                None => {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('\\');
                    rest = "";
                }
            }
            continue;
        }
        if b == b'$' {
            let after = &rest[1..];
            if let Some(tail) = after.strip_prefix('$') {
                flush_case_ops(&mut out, &mut case_ops);
                out.push('$');
                rest = tail;
                continue;
            }
            if let Some(tail) = after.strip_prefix('&') {
                push_with_case_ops(&mut out, get_index(0).unwrap_or(""), &case_ops);
                case_ops.clear();
                rest = tail;
                continue;
            }
            let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            if digits > 0 {
                let matched_len = (1..=digits)
                    .rev()
                    .find(|&n| after[..n].parse::<usize>().is_ok_and(|g| g < groups));
                if let Some(n) = matched_len {
                    let g = after[..n].parse::<usize>().unwrap_or(0);
                    push_with_case_ops(&mut out, get_index(g).unwrap_or(""), &case_ops);
                    case_ops.clear();
                    rest = &after[n..];
                } else {
                    flush_case_ops(&mut out, &mut case_ops);
                    out.push('$');
                    rest = after;
                }
                continue;
            }
            if let Some(braced_rest) = after.strip_prefix('{')
                && let Some(end) = braced_rest.find('}')
            {
                let name = &braced_rest[..end];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(g) = name.parse::<usize>()
                        && g < groups
                    {
                        push_with_case_ops(&mut out, get_index(g).unwrap_or(""), &case_ops);
                        case_ops.clear();
                        rest = &braced_rest[end + 1..];
                        continue;
                    }
                } else if !name.is_empty() && has_group(name) {
                    push_with_case_ops(&mut out, get_name(name).unwrap_or(""), &case_ops);
                    case_ops.clear();
                    rest = &braced_rest[end + 1..];
                    continue;
                }
                flush_case_ops(&mut out, &mut case_ops);
                out.push('$');
                rest = after;
                continue;
            }
            if let Some(angled_rest) = after.strip_prefix('<')
                && let Some(end) = angled_rest.find('>')
            {
                let name = &angled_rest[..end];
                if !name.is_empty() && has_group(name) {
                    push_with_case_ops(&mut out, get_name(name).unwrap_or(""), &case_ops);
                    case_ops.clear();
                    rest = &angled_rest[end + 1..];
                    continue;
                }
            }
            let name_len = after
                .chars()
                .take_while(is_name)
                .map(char::len_utf8)
                .sum::<usize>();
            if name_len > 0 && has_group(&after[..name_len]) {
                let name = &after[..name_len];
                push_with_case_ops(&mut out, get_name(name).unwrap_or(""), &case_ops);
                case_ops.clear();
                rest = &after[name_len..];
            } else {
                flush_case_ops(&mut out, &mut case_ops);
                out.push('$');
                rest = after;
            }
            continue;
        }
        flush_case_ops(&mut out, &mut case_ops);
        let next_special = rest.find(['\\', '$']).unwrap_or(rest.len());
        out.push_str(&rest[..next_special]);
        rest = &rest[next_special..];
    }
    flush_case_ops(&mut out, &mut case_ops);
    out
}

/// Replace every match of `query` (honouring `opts`) in `content` with
/// `replacement`, returning `(new_content, count)`. In regex mode the
/// replacement honours `$1` / `${name}` capture references, like VS Code; in
/// literal mode the replacement is inserted verbatim (a `$` in the replacement
/// is escaped so it is not treated as a capture reference). Returns `None` when
/// the query is empty or the pattern can't compile, so callers leave the file
/// untouched.
pub fn replace_in_text(
    content: &str,
    query: &str,
    replacement: &str,
    opts: SearchOpts,
) -> Option<(String, usize)> {
    let q = as_typed(query);
    let matcher = build_matcher(q, opts)?;
    // The pattern itself, for `$1` expansion only. Not wrapped in anything:
    // a `(?x)` query's trailing `# comment` swallowed a closing `)$`.
    let full = if opts.use_regex {
        let case = if opts.case_sensitive { "" } else { "(?i)" };
        Some(Pattern::new(&format!("{case}{q}"))?)
    } else {
        None
    };
    // Line by line, exactly as the search matched: over the whole file,
    // `[^;]*`, `\s` or `\W` ran across line breaks, so Replace All deleted
    // lines the search had never listed.
    let mut out = String::with_capacity(content.len());
    let mut count = 0;
    for piece in content.split_inclusive('\n') {
        let body = piece
            .strip_suffix("\r\n")
            .or_else(|| piece.strip_suffix('\n'))
            .unwrap_or(piece);
        let (line, n) = replace_in_line(body, &matcher, full.as_ref(), replacement, opts);
        out.push_str(&line);
        out.push_str(&piece[body.len()..]);
        count += n;
    }
    Some((out, count))
}

/// `replacement` in the case of `matched`, VS Code's Preserve Case rules
/// (`buildReplaceStringWithCasePreserved`): an all-upper match gives an
/// all-upper replacement, all-lower gives all-lower, and a capitalised one a
/// capitalised one. When both split into the same number of `-` (or `_`)
/// parts, each part is shaped by its own, so `User-Name` over `account-id`
/// gives `Account-Id`. Anything else goes in as typed (#1612).
pub fn preserve_case(matched: &str, replacement: &str) -> String {
    if matched.is_empty() {
        return replacement.to_string();
    }
    let splits = |sep: char| {
        matched.contains(sep)
            && replacement.contains(sep)
            && matched.split(sep).count() == replacement.split(sep).count()
    };
    let (hyphens, underscores) = (splits('-'), splits('_'));
    if hyphens != underscores {
        let sep = if hyphens { '-' } else { '_' };
        return matched
            .split(sep)
            .zip(replacement.split(sep))
            .map(|(m, r)| preserve_case(m, r))
            .collect::<Vec<_>>()
            .join(&sep.to_string());
    }
    if matched.to_uppercase() == matched {
        return replacement.to_uppercase();
    }
    if matched.to_lowercase() == matched {
        return replacement.to_lowercase();
    }
    let (Some(first), Some(lead)) = (matched.chars().next(), replacement.chars().next()) else {
        return replacement.to_string();
    };
    let rest = &replacement[lead.len_utf8()..];
    if first.is_uppercase() {
        lead.to_uppercase().chain(rest.chars()).collect()
    } else if first.is_lowercase() {
        lead.to_lowercase().chain(rest.chars()).collect()
    } else {
        replacement.to_string()
    }
}

/// Expand the replacement for ONE matched slice — regex capture references
/// (`$1`, `${name}`) honoured in regex mode, verbatim otherwise, then shaped
/// to the match's case under Preserve Case (#1612). Drives the result rows'
/// inline old→new preview (#123).
pub fn expand_replacement(
    matched: &str,
    query: &str,
    replacement: &str,
    opts: SearchOpts,
) -> String {
    let expanded = match build_replace_regex(query, opts) {
        Some(re) if opts.use_regex => re
            .spans(matched)
            .first()
            .and_then(|&(start, end)| {
                let expanded = re.expand_at(matched, start, end, replacement)?;
                Some(format!(
                    "{}{expanded}{}",
                    &matched[..start],
                    &matched[end..]
                ))
            })
            .unwrap_or_else(|| matched.to_string()),
        _ => replacement.to_string(),
    };
    if opts.preserve_case {
        preserve_case(matched, &expanded)
    } else {
        expanded
    }
}

/// Replace every match in the file at `path` on disk, writing the result back
/// only when at least one replacement was made. Returns the number of matches
/// replaced, or `None` when the file can't be read, the pattern can't compile,
/// or the write fails. Preserves files with no matches untouched (returns 0).
pub fn replace_in_file(
    path: &Path,
    query: &str,
    replacement: &str,
    opts: SearchOpts,
) -> Option<usize> {
    let content = std::fs::read_to_string(path).ok()?;
    let (new_content, count) = replace_in_text(&content, query, replacement, opts)?;
    if count == 0 {
        return Some(0);
    }
    // Written aside and renamed in, keeping the file's mode: written in
    // place, a failed write (a full disk) left the file truncated.
    crate::prefs::replace_file_contents(path, new_content.as_bytes()).ok()?;
    Some(count)
}

pub(super) fn is_whole_word_match(haystack: &str, start: usize, end: usize) -> bool {
    let prev_ok = start == 0
        || haystack[..start]
            .chars()
            .last()
            .map(|c| !is_word_char(c))
            .unwrap_or(true);
    let next_ok = end >= haystack.len()
        || haystack[end..]
            .chars()
            .next()
            .map(|c| !is_word_char(c))
            .unwrap_or(true);
    prev_ok && next_ok
}

pub(super) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

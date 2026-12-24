//! How a query matches text: the matcher built from the query and its Aa / ab / .*
//! toggles, the pattern the editor's Find bar shares, and the error an invalid query shows.

use super::*;

pub(super) fn build_matcher(query: &str, opts: SearchOpts) -> Option<SearchMatcher> {
    if query.is_empty() {
        return None;
    }
    compile_matcher(query, opts).ok()
}

/// Whether `query` under `opts` asks for multi-line matching (#1005): either
/// the query itself carries a literal newline, or regex mode is on and the
/// pattern contains an unescaped newline escape (`\n`, `\r`, `\x0a`, `\x0d`,
/// `\u000a`, `\u{a}`, ...) or an active dotall flag `(?s)`.
///
/// Ordinary single-line patterns such as `a[^;]*`, `foo\s+`, or an escaped
/// literal `\\n` stay single-line so Replace All never crosses line breaks
/// unexpectedly.
pub(super) fn is_multiline_query(query: &str, opts: SearchOpts) -> bool {
    if query.contains('\n') || query.contains('\r') {
        return true;
    }
    if !opts.use_regex {
        return false;
    }
    regex_mentions_newline(query)
}

/// Escape-aware scan for newline matchers in a regex pattern (#1005).
/// Tracks `(?x)` free-spacing comments and `[...]` character classes so
/// flag-like text inside a comment or character class does not trigger
/// whole-file matching.
fn regex_mentions_newline(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0;
    let mut class_depth: usize = 0;
    let mut class_start = false;
    let mut verbose = false;
    let mut verbose_stack: Vec<bool> = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if verbose && class_depth == 0 && b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\\' {
            class_start = false;
            let Some(&next) = bytes.get(i + 1) else {
                break;
            };
            match next {
                b'n' | b'r' => return true,
                b'x' | b'u' | b'U' => {
                    if bytes.get(i + 2) == Some(&b'{') {
                        if let Some(close) = bytes[i + 3..].iter().position(|&b| b == b'}') {
                            let hex = &pattern[i + 3..i + 3 + close];
                            if !hex.is_empty()
                                && hex.len() <= 6
                                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                                && u32::from_str_radix(hex, 16)
                                    .is_ok_and(|cp| cp == 0x0a || cp == 0x0d)
                            {
                                return true;
                            }
                            i += 4 + close;
                            continue;
                        }
                    } else {
                        let width = match next {
                            b'x' => 2,
                            b'u' => 4,
                            _ => 8,
                        };
                        if let Some(hex) = pattern.get(i + 2..i + 2 + width)
                            && hex.bytes().all(|b| b.is_ascii_hexdigit())
                            && u32::from_str_radix(hex, 16).is_ok_and(|cp| cp == 0x0a || cp == 0x0d)
                        {
                            return true;
                        }
                    }
                    i += 2;
                }
                // Escaped backslash or any other escape: consume both bytes so
                // `\\n` is recognised as literal `\n`, not a newline escape.
                _ => i += 2,
            }
            continue;
        }
        if class_depth > 0 {
            if b == b'[' && matches!(bytes.get(i + 1), Some(b':' | b'.' | b'=')) {
                let delim = bytes[i + 1];
                let mut j = i + 2;
                let mut closed = None;
                while j + 1 < bytes.len() {
                    if bytes[j] == delim && bytes[j + 1] == b']' {
                        closed = Some(j + 2);
                        break;
                    }
                    j += 1;
                }
                if let Some(next_i) = closed {
                    class_start = false;
                    i = next_i;
                    continue;
                }
                class_start = false;
                i += 1;
                continue;
            }
            if b == b'[' {
                class_depth += 1;
                class_start = true;
            } else if b == b']' && !class_start {
                class_depth -= 1;
            } else if !(class_start && b == b'^') {
                class_start = false;
            }
            i += 1;
            continue;
        }
        if b == b'[' {
            class_depth = 1;
            class_start = true;
            i += 1;
            continue;
        }
        if b == b'(' {
            // Inline flags `(?s)`, `(?is)`, `(?ms:...)`, `(?x)`, `(?-x:...)`.
            if bytes.get(i + 1) == Some(&b'?') {
                let mut j = i + 2;
                let mut neg = false;
                let mut next_verbose = verbose;
                let mut dotall_on = false;
                let mut ended_flags = None;
                while let Some(&fb) = bytes.get(j) {
                    match fb {
                        b'-' => neg = true,
                        b's' if !neg => dotall_on = true,
                        b'x' => next_verbose = !neg,
                        b'i' | b'm' | b's' | b'R' | b'U' | b'u' => {}
                        b':' | b')' => {
                            ended_flags = Some(fb);
                            break;
                        }
                        _ => break,
                    }
                    j += 1;
                }
                if let Some(delim) = ended_flags {
                    if dotall_on {
                        return true;
                    }
                    if delim == b')' {
                        verbose = next_verbose;
                    } else {
                        verbose_stack.push(verbose);
                        verbose = next_verbose;
                    }
                    i = j + 1;
                    continue;
                }
            }
            verbose_stack.push(verbose);
            i += 1;
            continue;
        }
        if b == b')' {
            if let Some(prev) = verbose_stack.pop() {
                verbose = prev;
            }
            i += 1;
            continue;
        }
        i += 1;
    }
    false
}

/// Flags shared by capture expansion and the fallback matcher.
pub(super) fn pattern_flags(opts: SearchOpts, multiline: bool) -> &'static str {
    match (opts.case_sensitive, multiline) {
        (true, false) => "",
        (false, false) => "(?i)",
        (true, true) => "(?m)",
        (false, true) => "(?im)",
    }
}

/// Non-overlapping UTF-8 spans, yielding `Err(())` if the fallback regex
/// engine aborts on a match error (e.g., backtracking limit) so Replace All
/// can fail closed instead of committing a partial rewrite.
pub(super) fn try_match_spans<'a>(
    text: &'a str,
    matcher: &'a SearchMatcher,
) -> impl Iterator<Item = Result<Match, ()>> + 'a {
    let mut pos = Some(0);
    let mut previous = None;
    std::iter::from_fn(move || {
        loop {
            let at = pos?;
            let m = match matcher {
                // The caller already has UTF-8. Validating the entire file
                // again at every match would make this quadratic.
                SearchMatcher::Fancy(re) => match re.find_from_pos(text, at) {
                    Ok(Some(m)) => Match::new(m.start(), m.end()),
                    Ok(None) => return None,
                    Err(_) => {
                        pos = None;
                        return Some(Err(()));
                    }
                },
                SearchMatcher::Fast(re) => match re.find_at(text.as_bytes(), at) {
                    Ok(Some(m)) => m,
                    Ok(None) => return None,
                    Err(_) => {
                        pos = None;
                        return Some(Err(()));
                    }
                },
            };
            let (start, end) = (m.start(), m.end());
            if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                return None;
            }
            pos = if start == end {
                text[end..].chars().next().map(|c| end + c.len_utf8())
            } else {
                Some(end)
            };
            if start != end || previous != Some(start) {
                previous = Some(end);
                return Some(Ok(m));
            }
        }
    })
}

/// The search's matcher: ripgrep's own engine, or, for a pattern it can't
/// compile because it needs look-around or a backreference, fancy-regex
/// (#1552), as ripgrep's `--engine auto` falls back to PCRE2 and so VS Code
/// runs `\d+ (?!USD)`, `(?<=@)\w+` and `(\w+) \1`. A pattern neither engine
/// takes keeps ripgrep's error (#1496).
pub(super) fn compile_matcher(
    query: &str,
    opts: SearchOpts,
) -> Result<SearchMatcher, grep_regex::Error> {
    let multiline = is_multiline_query(query, opts);
    let mut b = RegexMatcherBuilder::new();
    b.case_insensitive(!opts.case_sensitive);
    b.word(opts.whole_word);
    b.fixed_strings(!opts.use_regex);
    b.multi_line(multiline);
    match b.build(query) {
        Ok(m) => Ok(SearchMatcher::Fast(m)),
        Err(err) => {
            if !opts.use_regex {
                return Err(err);
            }
            let flags = pattern_flags(opts, multiline);
            let pattern = if opts.whole_word {
                format!(r"{flags}(?<!\w)(?:{query})(?!\w)")
            } else {
                format!("{flags}{query}")
            };
            fancy_regex::Regex::new(&pattern)
                .map(|re| SearchMatcher::Fancy(Arc::new(re)))
                .map_err(|_| err)
        }
    }
}

/// See [`compile_matcher`].
#[derive(Clone, Debug)]
pub(super) enum SearchMatcher {
    Fast(RegexMatcher),
    /// Look-around and backreferences, using the same scope as the fast engine.
    Fancy(Arc<fancy_regex::Regex>),
}

impl Matcher for SearchMatcher {
    type Captures = NoCaptures;

    type Error = NoError;

    fn find_at(&self, haystack: &[u8], at: usize) -> Result<Option<Match>, NoError> {
        match self {
            Self::Fast(m) => m.find_at(haystack, at),
            // Text that isn't UTF-8 can't be searched by a `str` engine;
            // it is a line with no match rather than an error. A pattern
            // that runs past its backtracking limit is the same.
            Self::Fancy(re) => Ok(std::str::from_utf8(haystack)
                .ok()
                .filter(|text| text.is_char_boundary(at))
                .and_then(|text| re.find_from_pos(text, at).ok().flatten())
                .map(|m| Match::new(m.start(), m.end()))),
        }
    }

    fn new_captures(&self) -> Result<NoCaptures, NoError> {
        Ok(NoCaptures::new())
    }

    fn shortest_match_at(&self, haystack: &[u8], at: usize) -> Result<Option<usize>, NoError> {
        match self {
            Self::Fast(m) => m.shortest_match_at(haystack, at),
            Self::Fancy(_) => Ok(self.find_at(haystack, at)?.map(|m| m.end())),
        }
    }

    fn is_match_at(&self, haystack: &[u8], at: usize) -> Result<bool, NoError> {
        match self {
            Self::Fast(m) => m.is_match_at(haystack, at),
            Self::Fancy(_) => Ok(self.find_at(haystack, at)?.is_some()),
        }
    }

    fn non_matching_bytes(&self) -> Option<&grep_matcher::ByteSet> {
        match self {
            Self::Fast(m) => m.non_matching_bytes(),
            Self::Fancy(_) => None,
        }
    }

    fn line_terminator(&self) -> Option<LineTerminator> {
        match self {
            Self::Fast(m) => m.line_terminator(),
            Self::Fancy(_) => None,
        }
    }

    fn find_candidate_line(&self, haystack: &[u8]) -> Result<Option<LineMatchKind>, NoError> {
        match self {
            Self::Fast(m) => m.find_candidate_line(haystack),
            Self::Fancy(_) => Ok(self.shortest_match(haystack)?.map(LineMatchKind::Confirmed)),
        }
    }
}

/// A pattern for what the matcher can't do itself, highlighting a row's
/// matches and expanding `$1` in a replacement: the `regex` crate's, or
/// fancy-regex's for a pattern that needs it (#1552), as [`compile_matcher`].
pub(crate) enum Pattern {
    Plain(regex::Regex),
    Fancy(fancy_regex::Regex),
}

impl Pattern {
    pub(super) fn new(pattern: &str) -> Option<Self> {
        match regex::Regex::new(pattern) {
            Ok(re) => Some(Self::Plain(re)),
            Err(_) => fancy_regex::Regex::new(pattern).ok().map(Self::Fancy),
        }
    }

    /// The regex `body` with the case and whole-word toggles, as the row
    /// highlighter and the editor Find bar match it. A fancy-only pattern
    /// takes whole-word by [`compile_matcher`]'s rule, `(?<!\w)` / `(?!\w)`,
    /// so a match that starts or ends with punctuation (`-(?= )`) is shown
    /// and replaced wherever the search counts it.
    pub(crate) fn for_find(body: &str, opts: SearchOpts) -> Option<Self> {
        let case = if opts.case_sensitive { "" } else { "(?i)" };
        if !opts.whole_word {
            return Self::new(&format!("{case}{body}"));
        }
        match regex::Regex::new(&format!(r"{case}\b(?:{body})\b")) {
            Ok(re) => Some(Self::Plain(re)),
            Err(_) => fancy_regex::Regex::new(&format!(r"{case}(?<!\w)(?:{body})(?!\w)"))
                .ok()
                .map(Self::Fancy),
        }
    }

    pub(super) fn has_group(&self, name: &str) -> bool {
        match self {
            Self::Plain(re) => re.capture_names().flatten().any(|n| n == name),
            Self::Fancy(re) => re.capture_names().flatten().any(|n| n == name),
        }
    }

    /// The number of capture groups, the whole match (group 0) included.
    pub(super) fn captures_len(&self) -> usize {
        match self {
            Self::Plain(re) => re.captures_len(),
            Self::Fancy(re) => re.captures_len(),
        }
    }

    /// Every match in `line`, as byte spans.
    pub(crate) fn spans(&self, line: &str) -> Vec<(usize, usize)> {
        match self {
            Self::Plain(re) => re.find_iter(line).map(|m| (m.start(), m.end())).collect(),
            Self::Fancy(re) => re
                .find_iter(line)
                .map_while(Result::ok)
                .map(|m| (m.start(), m.end()))
                .collect(),
        }
    }

    /// `replacement` expanded with the captures of the match spanning
    /// exactly `start..end` of `line`. Captured from the whole line at the
    /// match, so assertions like `\b` see the text around it (on the bare
    /// substring `\b(\.rs)` no longer matched and `$1` came out literally);
    /// the substring alone only as a fallback. None when neither holds a
    /// match of exactly that span.
    pub(crate) fn expand_at(
        &self,
        line: &str,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> Option<String> {
        let groups = self.captures_len();
        let has_group = |name: &str| self.has_group(name);
        match self {
            Self::Plain(re) => {
                let caps = re
                    .captures_at(line, start)
                    .filter(|c| {
                        c.get(0)
                            .is_some_and(|m| (m.start(), m.end()) == (start, end))
                    })
                    .or_else(|| {
                        re.captures(&line[start..end])
                            .filter(|c| c.get(0).is_some_and(|m| m.range() == (0..end - start)))
                    })?;
                Some(expand_regex_replacement(
                    replacement,
                    groups,
                    has_group,
                    |i| caps.get(i).map(|m| m.as_str()),
                    |name| caps.name(name).map(|m| m.as_str()),
                ))
            }
            Self::Fancy(re) => {
                let caps = re
                    .captures_from_pos(line, start)
                    .ok()
                    .flatten()
                    .filter(|c| {
                        c.get(0)
                            .is_some_and(|m| (m.start(), m.end()) == (start, end))
                    })
                    .or_else(|| {
                        re.captures(&line[start..end])
                            .ok()
                            .flatten()
                            .filter(|c| c.get(0).is_some_and(|m| m.range() == (0..end - start)))
                    })?;
                Some(expand_regex_replacement(
                    replacement,
                    groups,
                    has_group,
                    |i| caps.get(i).map(|m| m.as_str()),
                    |name| caps.name(name).map(|m| m.as_str()),
                ))
            }
        }
    }
}

/// Why the query can't run, for the sidebar to show where the result count
/// would be (#1496): every search path drops a pattern that fails to compile,
/// so without this an unclosed `(` or a look-ahead read as "0 results".
/// `None` for an empty query or one that compiles. The parser's multi-line
/// report (pattern, caret, `error: ...`) is cut to its `error:` line.
pub fn query_error(query: &str, opts: SearchOpts) -> Option<String> {
    let q = as_typed(query);
    if q.is_empty() {
        return None;
    }
    let err = compile_matcher(q, opts).err()?.to_string();
    let reason = err
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("error: "))
        .unwrap_or_else(|| err.lines().next().unwrap_or("").trim());
    Some(format!("Invalid regex: {reason}"))
}

pub(super) fn build_searcher() -> Searcher {
    SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .memory_map(MmapChoice::never())
        .build()
}

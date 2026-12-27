//! Pure text-object span resolution for Vim mode (`iw`/`aw`, quotes, brackets,
//! paragraphs, sentences, and HTML/XML tags).
//!
//! All coordinates are `(row, char_col)` pairs matching `Editor`'s cursor
//! addressing. Returned [`ObjectSpan`] ranges are half-open `[start, end)` for
//! charwise objects, and inclusive line bounds `(first_row, 0)..(last_row, len)`
//! with `linewise: true` for linewise objects (`ip`/`ap`).

use super::TextObject;

/// Resolved buffer span for a Vim text object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectSpan {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub linewise: bool,
}

/// Resolve `obj` around `(row, col)` in `lines`, expanding outward/forward by
/// `count` (at least 1). Returns `None` when no matching object exists.
pub fn find_text_object(
    lines: &[String],
    row: usize,
    col: usize,
    obj: TextObject,
    count: usize,
) -> Option<ObjectSpan> {
    if row >= lines.len() {
        return None;
    }
    let count = count.max(1);
    match obj {
        TextObject::InnerWord => find_word_object(lines, row, col, true, false, count),
        TextObject::AWord => find_word_object(lines, row, col, false, false, count),
        TextObject::InnerBigWord => find_word_object(lines, row, col, true, true, count),
        TextObject::ABigWord => find_word_object(lines, row, col, false, true, count),
        TextObject::InnerQuote(q) => find_quote_object(lines, row, col, q, true),
        TextObject::AQuote(q) => find_quote_object(lines, row, col, q, false),
        TextObject::InnerBracket(open, close) => {
            find_bracket_object(lines, row, col, open, close, true, count)
        }
        TextObject::ABracket(open, close) => {
            find_bracket_object(lines, row, col, open, close, false, count)
        }
        TextObject::InnerParagraph => find_paragraph_object(lines, row, true, count),
        TextObject::AParagraph => find_paragraph_object(lines, row, false, count),
        TextObject::InnerSentence => find_sentence_object(lines, row, col, true, count),
        TextObject::ASentence => find_sentence_object(lines, row, col, false, count),
        TextObject::InnerTag => find_tag_object(lines, row, col, true, count),
        TextObject::ATag => find_tag_object(lines, row, col, false, count),
    }
}

fn word_class(c: char, big_word: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big_word || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// Words and sentences both count whitespace as a separate inner object.
/// An outer object absorbs the following spaces when possible, falling
/// back to the preceding ones at end of line. On whitespace it starts there
/// and includes the following text.
fn counted_span(
    units: &[(usize, usize)],
    len: usize,
    col: usize,
    inner: bool,
    count: usize,
    stop_at_end: bool,
) -> Option<(usize, usize)> {
    let mut i = units.partition_point(|&(_, end)| end <= col);
    let gap = units.get(i).is_none_or(|&(start, _)| col < start);
    let previous_end = |i: usize| i.checked_sub(1).map_or(0, |j| units[j].1);
    let next_start = |i: usize| units.get(i).map_or(len, |u| u.0);
    let mut start = if gap { previous_end(i) } else { units[i].0 };
    let mut end = start;
    if inner {
        for _ in 0..count {
            if end < next_start(i) {
                end = next_start(i);
            } else if let Some(unit) = units.get(i) {
                end = unit.1;
                i += 1;
            } else if stop_at_end {
                break;
            } else {
                return None;
            }
        }
    } else if gap && i == units.len() {
        if count > 1 {
            return None;
        }
        end = len;
    } else {
        let last = i.saturating_add(count - 1);
        let last = if stop_at_end {
            last.min(units.len().checked_sub(1)?)
        } else {
            last
        };
        end = units.get(last)?.1;
        if !gap {
            if next_start(last + 1) > end {
                end = next_start(last + 1);
            } else {
                start = previous_end(i);
            }
        }
    }
    (start < end).then_some((start, end))
}

fn find_word_object(
    lines: &[String],
    row: usize,
    col: usize,
    inner: bool,
    big_word: bool,
    count: usize,
) -> Option<ObjectSpan> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut words = Vec::new();
    let (mut pos, mut class, mut start) = (0, 0, 0);
    for glyph in lines.get(row)?.graphemes(true) {
        let kind = word_class(glyph.chars().next()?, big_word);
        if kind != class {
            if class != 0 {
                words.push((start, pos));
            }
            class = kind;
            start = pos;
        }
        pos += glyph.chars().count();
    }
    if class != 0 {
        words.push((start, pos));
    }
    let (start, end) = counted_span(
        &words,
        pos,
        col.min(pos.saturating_sub(1)),
        inner,
        count,
        false,
    )?;
    Some(ObjectSpan {
        start: (row, start),
        end: (row, end),
        linewise: false,
    })
}

/// Same-line quote pair scan matching Vim's `i"` / `a"` (and `'`, `` ` ``).
///
/// Escaped quotes (`\"`, `\'`) inside an open quote do not close the pair. If
/// the cursor lies on or inside a pair, that pair wins; otherwise Vim looks
/// forward on the same line for the next complete pair.
fn find_quote_object(
    lines: &[String],
    row: usize,
    col: usize,
    quote: char,
    inner: bool,
) -> Option<ObjectSpan> {
    let chars: Vec<char> = lines.get(row)?.chars().collect();
    if chars.len() < 2 {
        return None;
    }
    let escape_aware = quote == '"' || quote == '\'';
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if escape_aware && open.is_some() && ch == '\\' {
            i += 2;
            continue;
        }
        if ch == quote {
            match open {
                None => open = Some(i),
                Some(o) => {
                    pairs.push((o, i));
                    open = None;
                }
            }
        }
        i += 1;
    }
    let (o, c) = pairs
        .iter()
        .copied()
        .find(|&(o, c)| col >= o && col <= c)
        .or_else(|| {
            // Between two strings the adjacent closing and opening quotes
            // delimit the selected text.
            pairs
                .windows(2)
                .find(|w| w[0].1 < col && col < w[1].0)
                .map(|w| (w[0].1, w[1].0))
        })
        .or_else(|| pairs.iter().copied().find(|&(o, _)| o > col))?;

    if inner {
        return Some(ObjectSpan {
            start: (row, o + 1),
            end: (row, c),
            linewise: false,
        });
    }

    let mut start = o;
    let mut end = c + 1;
    let mut trailing = end;
    while trailing < chars.len() && (chars[trailing] == ' ' || chars[trailing] == '\t') {
        trailing += 1;
    }
    if trailing > end {
        end = trailing;
    } else {
        while start > 0 && (chars[start - 1] == ' ' || chars[start - 1] == '\t') {
            start -= 1;
        }
    }
    Some(ObjectSpan {
        start: (row, start),
        end: (row, end),
        linewise: false,
    })
}

/// Multi-line balanced bracket pair scan for `i(`/`a(`, `i{`/`a{`, `i[`/`a[`,
/// and `i<`/`a<`.
///
/// Finds the innermost enclosing balanced pair around `(row, col)` (including
/// when the cursor sits directly on an opening or closing delimiter). When the
/// cursor is not inside any pair, searches forward on the current line for an
/// opening delimiter and matches it across lines. `count > 1` steps outward
/// `count - 1` enclosing pairs.
fn find_bracket_object(
    lines: &[String],
    row: usize,
    col: usize,
    open_ch: char,
    close_ch: char,
    inner: bool,
    count: usize,
) -> Option<ObjectSpan> {
    // Closing delimiters pop the innermost pair first. A count expands
    // outward when inside a pair and selects the nth opening delimiter
    // ahead on the line when outside every pair.
    let cursor = (row, col);
    let forward = lines[row]
        .chars()
        .enumerate()
        .filter(|&(i, c)| c == open_ch && i > col)
        .nth(count - 1)
        .map(|(i, _)| (row, i));
    let mut stack = Vec::new();
    let mut enclosing = 0;
    let mut ahead = None;
    let mut chosen = None;
    'pairs: for (r, line) in lines.iter().enumerate() {
        for (c, ch) in line.chars().enumerate() {
            let pos = (r, c);
            if ch == open_ch {
                stack.push(pos);
            } else if ch == close_ch
                && let Some(open) = stack.pop()
            {
                if open <= cursor && cursor <= pos {
                    enclosing += 1;
                    if enclosing == count {
                        chosen = Some((open, pos));
                        break 'pairs;
                    }
                } else if Some(open) == forward {
                    ahead = Some((open, pos));
                }
            }
        }
    }
    let (open_pos, close_pos) = if enclosing == 0 { ahead } else { chosen }?;
    if inner
        && open_ch == '{'
        && close_pos.0 > open_pos.0 + 1
        && lines[open_pos.0].chars().count() == open_pos.1 + 1
        && lines[close_pos.0]
            .chars()
            .take(close_pos.1)
            .all(char::is_whitespace)
    {
        let last = close_pos.0 - 1;
        return Some(ObjectSpan {
            start: (open_pos.0 + 1, 0),
            end: (last, lines[last].chars().count()),
            linewise: true,
        });
    }
    if inner {
        // Step one char past `open_pos` (staying on the same row; `open_col + 1`
        // is always valid because the opening bracket sits at `open_col`).
        let start = (open_pos.0, open_pos.1 + 1);
        Some(ObjectSpan {
            start,
            end: close_pos,
            linewise: false,
        })
    } else {
        Some(ObjectSpan {
            start: open_pos,
            end: (close_pos.0, close_pos.1 + 1),
            linewise: false,
        })
    }
}

fn is_blank_line(line: &str) -> bool {
    line.chars().all(char::is_whitespace)
}

/// Linewise paragraph object (`ip` / `ap`).
fn find_paragraph_object(
    lines: &[String],
    row: usize,
    inner: bool,
    count: usize,
) -> Option<ObjectSpan> {
    if lines.is_empty() || row >= lines.len() {
        return None;
    }
    let last_idx = lines.len() - 1;
    let cur_blank = is_blank_line(&lines[row]);

    let mut first = row;
    while first > 0 && is_blank_line(&lines[first - 1]) == cur_blank {
        first -= 1;
    }
    let mut last = row;
    while last < last_idx && is_blank_line(&lines[last + 1]) == cur_blank {
        last += 1;
    }

    // Every iteration must consume a new run. Stop immediately when a
    // count would cross EOF, including a saturated count.
    for _ in 1..count {
        if !inner && !cur_blank {
            while last < last_idx && is_blank_line(&lines[last + 1]) {
                last += 1;
            }
        } else if !inner {
            while last < last_idx && !is_blank_line(&lines[last + 1]) {
                last += 1;
            }
        }
        if last == last_idx {
            return None;
        }
        last += 1;
        let blank = is_blank_line(&lines[last]);
        while last < last_idx && is_blank_line(&lines[last + 1]) == blank {
            last += 1;
        }
    }
    if !inner {
        if last == last_idx && !cur_blank {
            while first > 0 && is_blank_line(&lines[first - 1]) {
                first -= 1;
            }
        } else {
            while last < last_idx && is_blank_line(&lines[last + 1]) != cur_blank {
                last += 1;
            }
        }
    }

    let end_col = lines[last].chars().count();
    Some(ObjectSpan {
        start: (first, 0),
        end: (last, end_col),
        linewise: true,
    })
}

/// Sentence text object (`is` / `as`) within the enclosing paragraph.
fn find_sentence_object(
    lines: &[String],
    row: usize,
    col: usize,
    inner: bool,
    count: usize,
) -> Option<ObjectSpan> {
    if row >= lines.len() || is_blank_line(&lines[row]) {
        return None;
    }
    let para = find_paragraph_object(lines, row, true, 1)?;
    let p_start = para.start.0;
    let p_end = para.end.0;

    // Flatten the paragraph into (row, col, char) entries, inserting a synthetic
    // newline separator between lines so sentence punctuation at EOL terminates.
    let mut flat: Vec<(usize, usize, char)> = Vec::new();
    let mut cursor_flat: Option<usize> = None;
    for (r, line) in lines.iter().enumerate().take(p_end + 1).skip(p_start) {
        let chars: Vec<char> = line.chars().collect();
        for (c, &ch) in chars.iter().enumerate() {
            if r == row && c == col {
                cursor_flat = Some(flat.len());
            }
            flat.push((r, c, ch));
        }
        if r == row && col >= chars.len() && cursor_flat.is_none() {
            cursor_flat = Some(flat.len().saturating_sub(1));
        }
        if r < p_end {
            flat.push((r, chars.len(), '\n'));
        }
    }
    if flat.is_empty() {
        return None;
    }
    let cur_idx = cursor_flat.unwrap_or(0).min(flat.len() - 1);

    let mut sentences = Vec::new();
    let mut i = 0;
    while i < flat.len() {
        while i < flat.len() && flat[i].2.is_whitespace() {
            i += 1;
        }
        if i >= flat.len() {
            break;
        }
        let s_start = i;
        let mut s_end = flat.len();
        while i < flat.len() {
            let ch = flat[i].2;
            if matches!(ch, '.' | '!' | '?') {
                let mut j = i + 1;
                while j < flat.len() && matches!(flat[j].2, ')' | ']' | '"' | '\'') {
                    j += 1;
                }
                if j == flat.len() || flat[j].2.is_whitespace() {
                    s_end = j;
                    break;
                }
            }
            i += 1;
        }
        sentences.push((s_start, s_end));
        i = s_end;
    }
    let (s_start, span_end) = counted_span(&sentences, flat.len(), cur_idx, inner, count, true)?;
    let start_pos = (flat[s_start].0, flat[s_start].1);
    let end_pos = if span_end < flat.len() {
        (flat[span_end].0, flat[span_end].1)
    } else {
        let last_entry = flat[flat.len() - 1];
        (last_entry.0, last_entry.1 + 1)
    };
    Some(ObjectSpan {
        start: start_pos,
        end: end_pos,
        linewise: false,
    })
}

/// HTML/XML tag text object (`it` / `at`) supporting multi-line and nested tags.
fn find_tag_object(
    lines: &[String],
    row: usize,
    col: usize,
    inner: bool,
    count: usize,
) -> Option<ObjectSpan> {
    #[derive(Debug)]
    struct TagToken {
        name: String,
        start: (usize, usize),
        end: (usize, usize), // exclusive (row, col)
    }

    // Flatten with line-break positions for simple single-pass tag scanning.
    let mut chars: Vec<(usize, usize, char)> = Vec::new();
    for (r, line) in lines.iter().enumerate() {
        for (c, ch) in line.chars().enumerate() {
            chars.push((r, c, ch));
        }
        chars.push((r, line.chars().count(), '\n'));
    }

    let cursor = (row, col.min(lines.get(row)?.chars().count()));
    let mut stack: Vec<TagToken> = Vec::new();
    let mut enclosing = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].2 != '<' {
            i += 1;
            continue;
        }
        // Skip HTML comments `<!-- ... -->`.
        if i + 3 < chars.len()
            && chars[i + 1].2 == '!'
            && chars[i + 2].2 == '-'
            && chars[i + 3].2 == '-'
        {
            i += 4;
            while i + 2 < chars.len()
                && !(chars[i].2 == '-' && chars[i + 1].2 == '-' && chars[i + 2].2 == '>')
            {
                i += 1;
            }
            i = (i + 3).min(chars.len());
            continue;
        }
        let open_idx = i;
        let mut j = i + 1;
        let is_closing = j < chars.len() && chars[j].2 == '/';
        if is_closing {
            j += 1;
        }
        let name_start = j;
        while j < chars.len()
            && (chars[j].2.is_ascii_alphanumeric() || matches!(chars[j].2, '-' | '_' | ':'))
        {
            j += 1;
        }
        if j == name_start {
            i += 1;
            continue;
        }
        let name: String = chars[name_start..j]
            .iter()
            .map(|&(_, _, ch)| ch.to_ascii_lowercase())
            .collect();

        // Advance to matching `>`, ignoring `>` inside quoted attribute values.
        let mut quote: Option<char> = None;
        while j < chars.len() {
            let ch = chars[j].2;
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => quote = Some(ch),
                None if ch == '>' => break,
                None if ch == '<' => break,
                None => {}
            }
            j += 1;
        }
        if j >= chars.len() || chars[j].2 != '>' {
            i += 1;
            continue;
        }
        let is_self_closing = !is_closing && j > open_idx + 1 && chars[j - 1].2 == '/';
        let start = (chars[open_idx].0, chars[open_idx].1);
        let end = (chars[j].0, chars[j].1 + 1);
        if is_closing {
            if let Some(pos) = stack.iter().rposition(|open| open.name == name) {
                // A closing tag ends its innermost matching opener, including
                // any unclosed void tags inside it (`br`, `img`).
                let open = &stack[pos];
                if open.start <= cursor && cursor < end {
                    enclosing += 1;
                    if enclosing == count {
                        return Some(ObjectSpan {
                            start: if inner { open.end } else { open.start },
                            end: if inner { start } else { end },
                            linewise: false,
                        });
                    }
                }
                stack.truncate(pos);
            }
        } else if !is_self_closing {
            stack.push(TagToken { name, start, end });
        }
        i = j + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ls(s: &[&str]) -> Vec<String> {
        s.iter().map(|l| (*l).to_string()).collect()
    }

    fn slice(lines: &[String], span: ObjectSpan) -> String {
        if span.linewise {
            return lines[span.start.0..=span.end.0].join("\n");
        }
        if span.start.0 == span.end.0 {
            return lines[span.start.0]
                .chars()
                .skip(span.start.1)
                .take(span.end.1.saturating_sub(span.start.1))
                .collect();
        }
        let mut out = String::new();
        let first: String = lines[span.start.0].chars().skip(span.start.1).collect();
        out.push_str(&first);
        for line in &lines[span.start.0 + 1..span.end.0] {
            out.push('\n');
            out.push_str(line);
        }
        out.push('\n');
        let last: String = lines[span.end.0].chars().take(span.end.1).collect();
        out.push_str(&last);
        out
    }

    #[test]
    fn counted_words_sentences_and_paragraphs_follow_vim_whitespace() {
        use TextObject::*;
        let line = ls(&["e\u{301}lan b.  Test   x"]);
        let select =
            |col, object, n| find_text_object(&line, 0, col, object, n).map(|s| slice(&line, s));
        assert_eq!(select(0, InnerWord, 2).as_deref(), Some("e\u{301}lan "));
        assert_eq!(select(2, AWord, 2).as_deref(), Some("e\u{301}lan b"));
        assert_eq!(select(6, ABigWord, 2).as_deref(), Some("b.  Test   "));
        assert_eq!(select(8, InnerSentence, 1).as_deref(), Some("  "));
        assert_eq!(select(8, ASentence, 1).as_deref(), Some("  Test   x"));
        assert!(select(6, InnerWord, usize::MAX).is_none());
        let paras = ls(&["one", "", "two", "", "three"]);
        let span = find_text_object(&paras, 2, 0, AParagraph, 2).unwrap();
        assert_eq!((span.start.0, span.end.0), (1, 4));
        assert!(find_text_object(&paras, 2, 0, AParagraph, usize::MAX).is_none());
    }

    #[test]
    fn quote_objects_inside_escaped_and_forward_seek() {
        let lines = ls(&[r#"code="SPRING""#]);
        let inner = find_text_object(&lines, 0, 7, TextObject::InnerQuote('"'), 1).unwrap();
        assert_eq!(slice(&lines, inner), "SPRING");
        // Cursor before the quote seeks forward on the same line.
        let seek = find_text_object(&lines, 0, 0, TextObject::InnerQuote('"'), 1).unwrap();
        assert_eq!(slice(&lines, seek), "SPRING");
        let around = find_text_object(&lines, 0, 7, TextObject::AQuote('"'), 1).unwrap();
        assert_eq!(slice(&lines, around), "\"SPRING\"");

        // Escaped quote inside double quotes does not end the pair.
        let esc = ls(&[r#"msg = "hi \"there\"!""#]);
        let inner = find_text_object(&esc, 0, 8, TextObject::InnerQuote('"'), 1).unwrap();
        assert_eq!(slice(&esc, inner), r#"hi \"there\"!"#);

        // `a"` includes trailing space if present, else leading space.
        let mid = ls(&[r#"foo "bar" baz"#]);
        let a_mid = find_text_object(&mid, 0, 5, TextObject::AQuote('"'), 1).unwrap();
        assert_eq!(slice(&mid, a_mid), "\"bar\" ");
        let eol = ls(&[r#"let s = "hello""#]);
        let a_eol = find_text_object(&eol, 0, 10, TextObject::AQuote('"'), 1).unwrap();
        assert_eq!(slice(&eol, a_eol), " \"hello\"");
    }

    #[test]
    fn bracket_objects_handle_nesting_multiline_and_count() {
        let lines = ls(&["fn f(a, (b, c)) {", "    body", "}"]);
        // Inside `(b, c)`.
        let i1 = find_text_object(&lines, 0, 10, TextObject::InnerBracket('(', ')'), 1).unwrap();
        assert_eq!(slice(&lines, i1), "b, c");
        // Count = 2 expands to outer `(a, (b, c))`.
        let i2 = find_text_object(&lines, 0, 10, TextObject::InnerBracket('(', ')'), 2).unwrap();
        assert_eq!(slice(&lines, i2), "a, (b, c)");
        let a2 = find_text_object(&lines, 0, 10, TextObject::ABracket('(', ')'), 2).unwrap();
        assert_eq!(slice(&lines, a2), "(a, (b, c))");
        // Multiline `{ ... }`.
        let ib = find_text_object(&lines, 1, 4, TextObject::InnerBracket('{', '}'), 1).unwrap();
        assert!(ib.linewise);
        assert_eq!(slice(&lines, ib), "    body");
        let ab = find_text_object(&lines, 1, 4, TextObject::ABracket('{', '}'), 1).unwrap();
        assert_eq!(slice(&lines, ab), "{\n    body\n}");
    }

    #[test]
    fn paragraph_objects_ip_and_ap() {
        let lines = ls(&["a1", "a2", "", "b1", "b2"]);
        let ip = find_text_object(&lines, 0, 0, TextObject::InnerParagraph, 1).unwrap();
        assert!(ip.linewise);
        assert_eq!((ip.start.0, ip.end.0), (0, 1));
        let ap = find_text_object(&lines, 0, 0, TextObject::AParagraph, 1).unwrap();
        assert_eq!((ap.start.0, ap.end.0), (0, 2));
        // Last paragraph absorbs preceding blank line on `ap`.
        let ap_last = find_text_object(&lines, 3, 0, TextObject::AParagraph, 1).unwrap();
        assert_eq!((ap_last.start.0, ap_last.end.0), (2, 4));
    }

    #[test]
    fn tag_objects_nested_and_attributes() {
        let lines = ls(&["<div class=\"x\"><span>hi</span></div>"]);
        let it_span = find_text_object(&lines, 0, 22, TextObject::InnerTag, 1).unwrap();
        assert_eq!(slice(&lines, it_span), "hi");
        let at_span = find_text_object(&lines, 0, 22, TextObject::ATag, 1).unwrap();
        assert_eq!(slice(&lines, at_span), "<span>hi</span>");
        let it_div = find_text_object(&lines, 0, 22, TextObject::InnerTag, 2).unwrap();
        assert_eq!(slice(&lines, it_div), "<span>hi</span>");
    }

    #[test]
    fn sentence_objects_is_and_as() {
        let lines = ls(&["Hello world. Second sentence! Third."]);
        let is1 = find_text_object(&lines, 0, 15, TextObject::InnerSentence, 1).unwrap();
        assert_eq!(slice(&lines, is1), "Second sentence!");
        let as1 = find_text_object(&lines, 0, 15, TextObject::ASentence, 1).unwrap();
        assert_eq!(slice(&lines, as1), "Second sentence! ");
    }
}

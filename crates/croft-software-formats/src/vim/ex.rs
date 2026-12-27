//! Pure Vim Ex command parser and linewise `:s` / `:g` execution helpers.
//!
//! Parsing and buffer transformations stay pure here so they are unit-tested
//! independently of `App`. The application layer (`app::vim_ops`) resolves
//! marks, applies buffer edits in a single undo step, and routes workspace
//! commands (`:e`, `:w`, `:wa`, `:sp`, `:vs`, `:bn`, `:bp`).

/// A single Ex line address (`.`, `$`, a 1-based line number, or `'a`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExAddr {
    Current,
    Last,
    Line(usize),
    Mark(char),
}

/// Inclusive line range parsed from an Ex prefix (`%`, `3,5`, `.,$`, etc.).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExRange {
    pub start: ExAddr,
    pub end: ExAddr,
}

/// Parsed Ex command after `:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExCommand {
    Goto(ExAddr),
    Write {
        path: Option<String>,
        force: bool,
    },
    WriteAll,
    Quit {
        force: bool,
    },
    WriteQuit {
        force: bool,
    },
    QuitAll {
        force: bool,
    },
    Edit {
        path: Option<String>,
        force: bool,
    },
    Split {
        vertical: bool,
    },
    BufNext,
    BufPrev,
    NoHighlight,
    Set(String),
    Delete {
        range: Option<ExRange>,
    },
    Substitute {
        range: Option<ExRange>,
        pattern: String,
        replacement: String,
        global: bool,
        ignore_case: Option<bool>,
        count_only: bool,
    },
    GlobalDelete {
        range: Option<ExRange>,
        pattern: String,
        invert: bool,
    },
    Unknown(String),
}

/// Outcome of running `:s` across a range of lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubstituteOutcome {
    pub lines: Vec<String>,
    pub replacements: usize,
    pub touched_lines: usize,
}

/// Parse an Ex command line (the text after `:`).
pub fn parse_ex_command(raw: &str) -> ExCommand {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ExCommand::Unknown(String::new());
    }

    let (range, rest) = parse_leading_range(trimmed);
    let rest = rest.trim_start();

    // Pure address (`:42`, `:$`, `:'a`) jumps to that line.
    if rest.is_empty() {
        return match range {
            Some(r) => ExCommand::Goto(r.end),
            None => ExCommand::Unknown(trimmed.to_string()),
        };
    }

    // Substitute: `s<delim>pat<delim>rep[<delim>[flags]]` or `substitute...`
    if let Some(sub_rest) = strip_substitute_verb(rest)
        && let Some((pattern, replacement, flags)) = parse_delimited_sub(sub_rest)
    {
        let mut global = false;
        let mut ignore_case = None;
        let mut count_only = false;
        let mut bad_flag = false;
        for f in flags.chars() {
            match f {
                'g' => global = true,
                'i' => ignore_case = Some(true),
                'I' => ignore_case = Some(false),
                'n' => count_only = true,
                _ => bad_flag = true,
            }
        }
        if !bad_flag {
            return ExCommand::Substitute {
                range,
                pattern,
                replacement,
                global,
                ignore_case,
                count_only,
            };
        }
    }

    // Global delete: `g/pat/d` or `v/pat/d` (also `global` / `vglobal`).
    if let Some((invert, pat)) = parse_global_delete(rest) {
        return ExCommand::GlobalDelete {
            range,
            pattern: pat,
            invert,
        };
    }

    // Range delete: `d`, `del`, `delete`.
    if matches!(rest, "d" | "del" | "delete") {
        return ExCommand::Delete { range };
    }

    // Commands that don't take a range prefix.
    if range.is_some() {
        return ExCommand::Unknown(trimmed.to_string());
    }

    // Split verb (plus optional `!`) and trailing argument.
    let (verb, arg) = split_verb_and_arg(rest);
    match verb {
        "w" | "write" => ExCommand::Write {
            path: arg,
            force: false,
        },
        "w!" | "write!" => ExCommand::Write {
            path: arg,
            force: true,
        },
        "wa" | "wall" | "wa!" | "wall!" if arg.is_none() => ExCommand::WriteAll,
        "q" | "quit" if arg.is_none() => ExCommand::Quit { force: false },
        "q!" | "quit!" if arg.is_none() => ExCommand::Quit { force: true },
        "wq" | "x" if arg.is_none() => ExCommand::WriteQuit { force: false },
        "wq!" | "x!" if arg.is_none() => ExCommand::WriteQuit { force: true },
        "qa" | "quitall" if arg.is_none() => ExCommand::QuitAll { force: false },
        "qa!" | "quitall!" if arg.is_none() => ExCommand::QuitAll { force: true },
        "e" | "edit" => ExCommand::Edit {
            path: arg,
            force: false,
        },
        "e!" | "edit!" => ExCommand::Edit {
            path: arg,
            force: true,
        },
        "sp" | "split" if arg.is_none() => ExCommand::Split { vertical: false },
        "vs" | "vsplit" if arg.is_none() => ExCommand::Split { vertical: true },
        "bn" | "bnext" if arg.is_none() => ExCommand::BufNext,
        "bp" | "bprev" | "bprevious" if arg.is_none() => ExCommand::BufPrev,
        "set" | "se" => ExCommand::Set(arg.unwrap_or_default()),
        "noh" | "nohlsearch" if arg.is_none() => ExCommand::NoHighlight,
        _ => ExCommand::Unknown(trimmed.to_string()),
    }
}

fn split_verb_and_arg(s: &str) -> (&str, Option<String>) {
    match s.find(char::is_whitespace) {
        Some(idx) => {
            let verb = &s[..idx];
            let arg = s[idx..].trim();
            (
                verb,
                if arg.is_empty() {
                    None
                } else {
                    Some(arg.to_string())
                },
            )
        }
        None => (s, None),
    }
}

fn parse_leading_range(s: &str) -> (Option<ExRange>, &str) {
    if let Some(rest) = s.strip_prefix('%') {
        return (
            Some(ExRange {
                start: ExAddr::Line(1),
                end: ExAddr::Last,
            }),
            rest,
        );
    }
    let Some((first, after_first)) = parse_addr(s) else {
        return (None, s);
    };
    if let Some(after_comma) = after_first.strip_prefix(',') {
        let Some((second, rest)) = parse_addr(after_comma.trim_start()) else {
            return (None, s);
        };
        return (
            Some(ExRange {
                start: first,
                end: second,
            }),
            rest,
        );
    }
    (
        Some(ExRange {
            start: first,
            end: first,
        }),
        after_first,
    )
}

fn parse_addr(s: &str) -> Option<(ExAddr, &str)> {
    if let Some(rest) = s.strip_prefix('.') {
        return Some((ExAddr::Current, rest));
    }
    if let Some(rest) = s.strip_prefix('$') {
        return Some((ExAddr::Last, rest));
    }
    if let Some(rest) = s.strip_prefix('\'') {
        let mut chars = rest.chars();
        let ch = chars.next()?;
        return Some((ExAddr::Mark(ch), chars.as_str()));
    }
    let digit_end = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end > 0 {
        let n = s[..digit_end].parse::<usize>().ok()?;
        return Some((ExAddr::Line(n), &s[digit_end..]));
    }
    None
}

fn strip_substitute_verb(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix("substitute")
        && rest.chars().next().is_some_and(is_sub_delimiter)
    {
        return Some(rest);
    }
    if let Some(rest) = s.strip_prefix('s')
        && rest.chars().next().is_some_and(is_sub_delimiter)
    {
        return Some(rest);
    }
    None
}

fn is_sub_delimiter(c: char) -> bool {
    !c.is_ascii_alphanumeric() && !c.is_whitespace() && c != '\\' && c != '"'
}

fn parse_delimited_sub(s: &str) -> Option<(String, String, String)> {
    let mut chars = s.chars();
    let delim = chars.next()?;
    let rest = chars.as_str();
    let (pattern, after_pat) = take_delimited(rest, delim)?;
    let (replacement, after_rep) = match take_delimited(after_pat, delim) {
        Some((rep, tail)) => (rep, tail),
        None => (unescape_delim(after_pat, delim), ""),
    };
    Some((pattern, replacement, after_rep.trim().to_string()))
}

fn take_delimited(s: &str, delim: char) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            if let Some(&(_, next_ch)) = chars.peek() {
                if next_ch == delim {
                    chars.next();
                    out.push(delim);
                } else {
                    out.push('\\');
                    if let Some((_, nc)) = chars.next() {
                        out.push(nc);
                    }
                }
                continue;
            }
            out.push('\\');
            continue;
        }
        if ch == delim {
            let next_byte = idx + ch.len_utf8();
            return Some((out, &s[next_byte..]));
        }
        out.push(ch);
    }
    None
}

fn unescape_delim(s: &str, delim: char) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && next == delim
        {
            chars.next();
            out.push(delim);
            continue;
        }
        out.push(ch);
    }
    out
}

fn parse_global_delete(s: &str) -> Option<(bool, String)> {
    let (invert, rest) = if let Some(r) = s.strip_prefix("vglobal") {
        (true, r)
    } else if let Some(r) = s.strip_prefix("global") {
        (false, r)
    } else if let Some(r) = s.strip_prefix("g!") {
        (true, r)
    } else if let Some(r) = s.strip_prefix('v') {
        (true, r)
    } else {
        (false, s.strip_prefix('g')?)
    };
    let mut chars = rest.chars();
    let delim = chars.next()?;
    if delim.is_ascii_alphanumeric() || delim.is_whitespace() || delim == '\\' {
        return None;
    }
    let (pattern, after_pat) = take_delimited(chars.as_str(), delim)?;
    if matches!(after_pat.trim(), "d" | "del" | "delete") {
        Some((invert, pattern))
    } else {
        None
    }
}

/// Expand Vim replacement tokens (`&`, `\0`..`\9`, `\&`, `\\`, `\r`, `\n`, `\t`)
/// against a regex capture set.
fn expand_vim_replacement(rep: &str, caps: &regex::Captures<'_>) -> String {
    let mut out = String::with_capacity(rep.len());
    let mut chars = rep.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => {
                if let Some(m) = caps.get(0) {
                    out.push_str(m.as_str());
                }
            }
            '\\' => match chars.next() {
                Some('&') => out.push('&'),
                Some('\\') => out.push('\\'),
                Some('n' | 'r') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(d) if d.is_ascii_digit() => {
                    let group = (d as u8 - b'0') as usize;
                    if let Some(m) = caps.get(group) {
                        out.push_str(m.as_str());
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            _ => out.push(ch),
        }
    }
    out
}

/// Run `:s/pattern/replacement/[g][i]` across inclusive 0-based rows
/// `first_row..=last_row`.
pub fn run_substitute_on_lines(
    lines: &[String],
    first_row: usize,
    last_row: usize,
    pattern: &str,
    replacement: &str,
    global: bool,
    ignore_case: Option<bool>,
) -> Result<SubstituteOutcome, String> {
    if pattern.is_empty() {
        return Err(String::from("No previous search pattern"));
    }
    let re = super::compile_search_with_case(pattern, ignore_case)?.regex;
    let mut out = Vec::with_capacity(lines.len());
    let mut replacements = 0usize;
    let mut touched_lines = 0usize;

    for (row, line) in lines.iter().enumerate() {
        if row < first_row || row > last_row {
            out.push(line.clone());
            continue;
        }
        let mut line_reps = 0usize;
        let replaced = if global {
            re.replace_all(line, |caps: &regex::Captures<'_>| {
                line_reps += 1;
                expand_vim_replacement(replacement, caps)
            })
            .into_owned()
        } else {
            re.replace(line, |caps: &regex::Captures<'_>| {
                line_reps += 1;
                expand_vim_replacement(replacement, caps)
            })
            .into_owned()
        };
        if line_reps > 0 {
            replacements += line_reps;
            touched_lines += 1;
            // Support `\n` in replacement splitting into multiple lines.
            for part in replaced.split('\n') {
                out.push(part.to_string());
            }
        } else {
            out.push(line.clone());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    Ok(SubstituteOutcome {
        lines: out,
        replacements,
        touched_lines,
    })
}

/// Run `:g/pattern/d` (or `:v/pattern/d` when `invert` is true) across
/// inclusive 0-based rows `first_row..=last_row`. Returns `(new_lines, deleted)`.
pub fn run_global_delete_on_lines(
    lines: &[String],
    first_row: usize,
    last_row: usize,
    pattern: &str,
    invert: bool,
) -> Result<(Vec<String>, usize), String> {
    if pattern.is_empty() {
        return Err(String::from("No previous search pattern"));
    }
    let re = super::compile_vim_search(pattern)?.regex;
    let mut out = Vec::with_capacity(lines.len());
    let mut deleted = 0usize;
    for (row, line) in lines.iter().enumerate() {
        if row >= first_row && row <= last_row {
            let matched = re.is_match(line);
            if matched != invert {
                deleted += 1;
                continue;
            }
        }
        out.push(line.clone());
    }
    if out.is_empty() {
        out.push(String::new());
    }
    Ok((out, deleted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges_substitutes_and_global_deletes() {
        assert_eq!(
            parse_ex_command("%s/item/entry/g"),
            ExCommand::Substitute {
                range: Some(ExRange {
                    start: ExAddr::Line(1),
                    end: ExAddr::Last,
                }),
                pattern: "item".into(),
                replacement: "entry".into(),
                global: true,
                ignore_case: None,
                count_only: false,
            }
        );
        assert_eq!(
            parse_ex_command("3,5d"),
            ExCommand::Delete {
                range: Some(ExRange {
                    start: ExAddr::Line(3),
                    end: ExAddr::Line(5),
                })
            }
        );
        assert_eq!(
            parse_ex_command("g/^#/d"),
            ExCommand::GlobalDelete {
                range: None,
                pattern: "^#".into(),
                invert: false,
            }
        );
        assert_eq!(parse_ex_command("$"), ExCommand::Goto(ExAddr::Last));
        assert_eq!(parse_ex_command("noh"), ExCommand::NoHighlight);
        assert_eq!(
            parse_ex_command("e src/main.rs"),
            ExCommand::Edit {
                path: Some("src/main.rs".into()),
                force: false,
            }
        );
        assert_eq!(
            parse_ex_command("w out.txt"),
            ExCommand::Write {
                path: Some("out.txt".into()),
                force: false,
            }
        );
        assert_eq!(parse_ex_command("wa"), ExCommand::WriteAll);
        assert_eq!(parse_ex_command("sp"), ExCommand::Split { vertical: false });
        assert_eq!(parse_ex_command("vs"), ExCommand::Split { vertical: true });
        assert_eq!(parse_ex_command("bn"), ExCommand::BufNext);
        assert_eq!(parse_ex_command("bp"), ExCommand::BufPrev);
    }

    #[test]
    fn substitute_supports_global_case_and_backreferences() {
        let lines = vec!["foo Foo foo".to_string(), "bar foo".to_string()];
        let one = run_substitute_on_lines(&lines, 0, 0, "foo", "baz", false, None).unwrap();
        assert_eq!(one.lines, vec!["baz Foo foo", "bar foo"]);
        assert_eq!((one.replacements, one.touched_lines), (1, 1));

        let all = run_substitute_on_lines(&lines, 0, 1, "foo", "[&]", true, Some(true)).unwrap();
        assert_eq!(all.lines, vec!["[foo] [Foo] [foo]", "bar [foo]"]);
        assert_eq!((all.replacements, all.touched_lines), (4, 2));

        let cap = run_substitute_on_lines(
            &["a=1 b=2".to_string()],
            0,
            0,
            r"\(\w\+\)=\(\d\+\)",
            r"\2:\1",
            true,
            None,
        )
        .unwrap();
        assert_eq!(cap.lines, vec!["1:a 2:b"]);
    }

    #[test]
    fn ex_and_search_share_vim_word_edges_and_case_flags() {
        let lines = vec!["id ids ID".to_string(), "ids".to_string()];
        let changed = run_substitute_on_lines(&lines, 0, 1, r"\<id\>\c", "x", true, None).unwrap();
        assert_eq!(changed.lines, ["x ids x", "ids"]);
        let changed =
            run_substitute_on_lines(&lines, 0, 1, r"\<id\>\c", "x", true, Some(false)).unwrap();
        assert_eq!(changed.lines, ["x ids ID", "ids"]);
        let (kept, _) = run_global_delete_on_lines(&lines, 0, 1, r"\<id\>", false).unwrap();
        assert_eq!(kept, ["ids"]);
    }

    #[test]
    fn global_delete_removes_matching_lines() {
        let lines = vec![
            "# comment".to_string(),
            "keep".to_string(),
            "# another".to_string(),
        ];
        let (after, deleted) = run_global_delete_on_lines(&lines, 0, 2, "^#", false).unwrap();
        assert_eq!(after, vec!["keep"]);
        assert_eq!(deleted, 2);
    }
}

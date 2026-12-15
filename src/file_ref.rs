//! File references (`path:line[:col]`) detected in terminal text.
//!
//! Powers Cmd/Ctrl+click on compiler / test / grep output in any terminal
//! pane: `src/merge.rs:127:19`, `./x.py:12`, `/abs/f.c:10`, `~/f.rs:3`, a
//! line range such as `tests/t.py:62-69` (as agents print them), and
//! Python's `File "x.py", line 12` traceback form all resolve to a jump
//! target. Because croft owns the PTY, this works for anything printed by
//! any command, with no per-tool "problem matcher" configuration.
//!
//! Structural sibling of `port_detect::url_at`: given one row of terminal
//! text and the clicked character column, return the reference under the
//! pointer. Path existence is the caller's problem (the app checks the
//! resolved path before opening, which also filters false positives like
//! `host.com:443`).

use std::sync::LazyLock;

use regex::Regex;

/// A `path:line[:col]` reference. `line` / `column` are 1-based, as printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRef {
    pub path: String,
    pub line: u32,
    pub column: Option<u32>,
    /// The last line of a `path:line-end` range (#804), 1-based and never
    /// before `line`.
    pub end_line: Option<u32>,
}

/// `path:line[:col]` or `path:line-end` where the path token contains a `/` or a `.` so bare
/// numbers (`12:30`) and shell timestamps never match. Path characters
/// mirror what compilers and grep print; quotes / brackets / whitespace
/// terminate the token.
static PATH_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?P<path> [~]? [\p{L}\p{N}_@+\-./]* [/.] [\p{L}\p{N}_@+\-./]* )
        : (?P<line> \d{1,7} )
        (?: - (?P<end> \d{1,7} ) | : (?P<col> \d{1,7} ) )?
    ",
    )
    .expect("path:line regex")
});

/// Pytest node ID form: `tests/test_pricing.py::test_total` or
/// `tests/test_pricing.py::TestCart::test_total[case-1]` (#991). Requiring a
/// file extension before `::` keeps Rust paths like `std::fmt::Display` from
/// matching.
static PYTEST_NODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?P<path> [~]? [\p{L}\p{N}_@+\-./]* \. [\p{L}\p{N}_]+ )
        :: (?P<node> [^\s\x22'()<>]+ )
    ",
    )
    .expect("pytest node regex")
});

/// Python traceback form: `File "src/x.py", line 12`.
static PY_TRACEBACK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"File "(?P<path>[^"]+)", line (?P<line>\d{1,7})"#).expect("traceback regex")
});

/// The file reference covering character index `col` in `text`, if any.
pub fn file_ref_at(text: &str, col: usize) -> Option<FileRef> {
    // Traceback form first: its span covers `File "…"` through the line
    // number, and a quoted path may contain characters the generic token
    // regex refuses (e.g. spaces).
    for c in PY_TRACEBACK_RE.captures_iter(text) {
        let m = c.get(0).expect("whole match");
        let start = text[..m.start()].chars().count();
        let end = start + m.as_str().chars().count();
        if col >= start && col < end {
            return Some(FileRef {
                path: c["path"].to_string(),
                line: c["line"].parse().ok()?,
                column: None,
                end_line: None,
            });
        }
    }
    for c in PATH_LINE_RE.captures_iter(text) {
        let m = c.get(0).expect("whole match");
        let start = text[..m.start()].chars().count();
        let end = start + m.as_str().chars().count();
        if col >= start && col < end {
            let line: u32 = c["line"].parse().ok()?;
            return Some(FileRef {
                path: c["path"].to_string(),
                line,
                column: c.name("col").and_then(|v| v.as_str().parse().ok()),
                end_line: c
                    .name("end")
                    .and_then(|v| v.as_str().parse().ok())
                    .filter(|&end| end >= line),
            });
        }
    }
    if let Some(node) = pytest_node_at(text, col) {
        return Some(FileRef {
            path: node.path,
            line: 1,
            column: None,
            end_line: None,
        });
    }
    None
}

/// A pytest node ID's parts (#991): its file, the classes the test sits
/// in (outermost first), and the test function, its parameter ID dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PytestNode {
    pub path: String,
    pub classes: Vec<String>,
    pub test: String,
}

/// The pytest node ID (`file.py::[Class::]test_fn[params]`) covering
/// character index `col` in `text` (#991). The parameter ID goes before the
/// node splits on `::`, since it may hold `::` itself
/// (`test_total[price::usd]`).
pub fn pytest_node_at(text: &str, col: usize) -> Option<PytestNode> {
    for c in PYTEST_NODE_RE.captures_iter(text) {
        let m = c.get(0).expect("whole match");
        let start = text[..m.start()].chars().count();
        let end = start + m.as_str().chars().count();
        if col >= start && col < end {
            let node = &c["node"];
            let node = node.split_once('[').map_or(node, |(name, _)| name);
            let node = node.trim_end_matches([',', ';', ':', '.', ')', ']', '}']);
            let mut names: Vec<String> = node
                .split("::")
                .filter(|name| !name.is_empty())
                .map(String::from)
                .collect();
            let test = names.pop().unwrap_or_default();
            return Some(PytestNode {
                path: c["path"].to_string(),
                classes: names,
                test,
            });
        }
    }
    None
}

/// The 0-based line in Python source `text` of `def <name>(` (or `async
/// def`) inside the classes `classes` names, outermost first, each looked
/// for within the one before (#991): two classes may each hold a
/// `test_total`, and `TestB::test_total` is TestB's. A test a class takes
/// from a base class is not in its body, so then the first such `def` in
/// the file.
pub fn python_def_line(text: &str, classes: &[String], name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let defines = |line: &str, keywords: &[&str], name: &str, opens: &[char]| {
        let trimmed = line.trim_start();
        keywords.iter().any(|kw| {
            trimmed
                .strip_prefix(kw)
                .and_then(|rest| rest.strip_prefix(name))
                .is_some_and(|after| after.trim_start().starts_with(opens))
        })
    };
    let def_in = |scope: std::ops::Range<usize>| {
        scope
            .clone()
            .find(|&i| defines(lines[i], &["def ", "async def "], name, &['(', '[']))
    };
    let mut scope = 0..lines.len();
    for class in classes {
        let Some(at) = scope
            .clone()
            .find(|&i| defines(lines[i], &["class "], class, &['(', ':', '[']))
        else {
            return def_in(0..lines.len());
        };
        // The body: every line after the header until one that is code
        // again at the header's indent or less.
        let body_end = (at + 1..scope.end)
            .find(|&i| {
                let trimmed = lines[i].trim_start();
                !trimmed.is_empty()
                    && !trimmed.starts_with('#')
                    && indent(lines[i]) <= indent(lines[at])
            })
            .unwrap_or(scope.end);
        scope = at + 1..body_end;
    }
    def_in(scope).or_else(|| def_in(0..lines.len()))
}

/// Candidate bare file paths covering character index `col` in `text`, in
/// priority order, for callers that verify existence on disk (#991). Handles
/// single/double-quoted paths with spaces (`'my file.py'`), bare filenames
/// (`Makefile`, `shop/cart.py`, `shop/données.py`), trailing punctuation, and
/// `git diff` `a/`/`b/` prefixes.
pub fn bare_path_candidates_at(text: &str, col: usize) -> Vec<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if col >= chars.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push_unique = |cand: &str| {
        let cand = cand.trim();
        if cand.is_empty() || cand == "." || cand == ".." || cand.contains('\0') {
            return;
        }
        if !out.iter().any(|existing: &String| existing == cand) {
            out.push(cand.to_string());
        }
    };

    // 1. Quoted path covering `col` (e.g. `ls` printing `'my file.py'`).
    for quote in ['\'', '"'] {
        let left = (0..col).rev().find(|&i| chars[i].1 == quote);
        let right = ((col + 1)..chars.len()).find(|&i| chars[i].1 == quote);
        if let (Some(l), Some(r)) = (left, right) {
            let start_b = chars[l].0 + quote.len_utf8();
            let end_b = chars[r].0;
            let inner = &text[start_b..end_b];
            if !inner.is_empty() && !inner.chars().any(char::is_control) {
                push_unique(inner);
                if let Some((before, _)) = inner.split_once("::") {
                    push_unique(before);
                }
            }
        }
    }

    // 2. Whitespace-delimited token covering `col`.
    if !chars[col].1.is_whitespace() {
        let mut l = col;
        while l > 0 && !chars[l - 1].1.is_whitespace() {
            l -= 1;
        }
        let mut r = col + 1;
        while r < chars.len() && !chars[r].1.is_whitespace() {
            r += 1;
        }
        let start_b = chars[l].0;
        let end_b = if r < chars.len() {
            chars[r].0
        } else {
            text.len()
        };
        let raw = &text[start_b..end_b];
        let trimmed = raw
            .trim_start_matches(['(', '[', '{', '<', '"', '\'', '`'])
            .trim_end_matches([')', ']', '}', '>', '"', '\'', '`', ',', ';', ':']);
        push_unique(trimmed);
        if let Some(no_dot) = trimmed.strip_suffix('.') {
            push_unique(no_dot);
        }
        if let Some((before, _)) = trimmed.split_once("::") {
            push_unique(before);
        }
        for prefix in ["a/", "b/"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                push_unique(rest);
            }
        }
    }

    out
}

/// Editors whose `scheme://file/<path>` deep links open here. A terminal
/// hyperlink can carry any URI while displaying unrelated text, so the
/// `file/` shape alone is not the gate: `https://file//etc/hosts` is a web
/// URL whose host happens to be `file`, not an editor link, and must fall
/// through to the caller's web-only rule.
const EDITOR_LINK_SCHEMES: [&str; 5] = ["vscode", "vscode-insiders", "cursor", "windsurf", "zed"];

/// An editor deep-link URI carried by a terminal hyperlink:
/// `scheme://file/<abs path>[:line[:col]]` (VS Code's shape, printed
/// identically by Cursor, Windsurf, and Zed — VS Code's canonical form
/// doubles the slash, `vscode://file//Users/…`, and the single-slash
/// variant appears in the wild too) or a plain `file://<abs path>`.
/// Croft is an editor, so these open here rather than launching the
/// scheme's own app. The path is percent-decoded; line/column stay
/// 1-based, defaulting to line 1 when the URI carries none.
pub fn editor_file_uri(url: &str) -> Option<FileRef> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if scheme.eq_ignore_ascii_case("file") {
        // file://[host]/abs/path — the scheme has no line-suffix convention.
        let path = decode_path(&rest[rest.find('/')?..])?;
        return Some(FileRef {
            path,
            line: 1,
            column: None,
            end_line: None,
        });
    }
    if !EDITOR_LINK_SCHEMES
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return None;
    }
    let tail = rest.strip_prefix("file/")?;
    let (raw_path, line, column) = split_line_suffix(tail);
    let mut path = decode_path(raw_path)?;
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    Some(FileRef {
        path,
        line,
        column,
        end_line: None,
    })
}

/// A two-file deep link from a report's group cell:
/// `diff://open?left=<enc path[:line[:col]]>&right=<enc …>` (cgr duplicates
/// emits this — single-file schemes like `vscode://file/` cannot carry a
/// pair). Values are fully percent-encoded; both sides must decode to
/// absolute paths.
pub fn diff_uri(url: &str) -> Option<(FileRef, FileRef)> {
    let rest = url.trim().strip_prefix("diff://")?;
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or(rest);
    let mut left = None;
    let mut right = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        let decoded = decode_path(value)?;
        let (path, line, column) = split_line_suffix(&decoded);
        if !path.starts_with('/') {
            return None;
        }
        let fr = FileRef {
            path: path.to_string(),
            line,
            column,
            end_line: None,
        };
        match key {
            "left" => left = Some(fr),
            "right" => right = Some(fr),
            _ => return None,
        }
    }
    Some((left?, right?))
}

/// Split a trailing `:line[:col]` off an editor URI path. Digit runs are
/// bounded like PATH_LINE_RE's, so an overlong run reads as path text —
/// and positions are 1-based, so a `:0` suffix reads as path text too.
fn split_line_suffix(s: &str) -> (&str, u32, Option<u32>) {
    let Some((head, last)) = numeric_suffix(s) else {
        return (s, 1, None);
    };
    match numeric_suffix(head) {
        Some((rest, line)) => (rest, line, Some(last)),
        None => (head, last, None),
    }
}

fn numeric_suffix(s: &str) -> Option<(&str, u32)> {
    let (head, tail) = s.rsplit_once(':')?;
    if tail.is_empty() || tail.len() > 7 || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((head, tail.parse().ok().filter(|&n| n > 0)?))
}

fn decode_path(raw: &str) -> Option<String> {
    let decoded =
        String::from_utf8(crate::shell_integration::percent_decode(raw.as_bytes())).ok()?;
    (!decoded.is_empty()).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, col: usize) -> Option<FileRef> {
        file_ref_at(text, col)
    }

    #[test]
    fn finds_a_rustc_style_reference_under_the_cursor() {
        let text = "  --> src/merge.rs:127:19";
        let r = at(text, 8).unwrap();
        assert_eq!(r.path, "src/merge.rs");
        assert_eq!(r.line, 127);
        assert_eq!(r.column, Some(19));
        // Clicking the line number is still inside the reference.
        assert!(at(text, 20).is_some());
        // Clicking the arrow is not.
        assert!(at(text, 3).is_none());
    }

    #[test]
    fn a_line_range_is_one_reference_with_its_last_line() {
        // #804: agents print ranges as `path:start-end`.
        let text = "see tests/test_ast_types.py:62-69 for the case";
        let r = at(text, 6).unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column, r.end_line),
            ("tests/test_ast_types.py", 62, None, Some(69))
        );
        // The end number is part of the clickable span.
        assert_eq!(at(text, 32).map(|r| r.end_line), Some(Some(69)));
        // A backwards range keeps the start and drops the end.
        assert_eq!(at("a.rs:9-3", 1).unwrap().end_line, None);
        assert_eq!(at("a.rs:9:3", 1).unwrap().end_line, None);
    }

    #[test]
    fn column_is_optional() {
        let r = at("g.py:12: error", 2).unwrap();
        assert_eq!((r.path.as_str(), r.line, r.column), ("g.py", 12, None));
    }

    #[test]
    fn absolute_dotted_and_home_paths_match() {
        assert_eq!(at("/a/b/f.c:10", 4).unwrap().path, "/a/b/f.c");
        assert_eq!(at("./rel/f.ts:3", 5).unwrap().path, "./rel/f.ts");
        assert_eq!(at("~/notes/todo.md:1", 5).unwrap().path, "~/notes/todo.md");
    }

    #[test]
    fn bare_numbers_and_timestamps_never_match() {
        assert!(at("12:30", 1).is_none());
        assert!(at("at 12:30:45 today", 5).is_none());
    }

    #[test]
    fn python_traceback_form_matches_anywhere_inside_it() {
        let text = r#"  File "src/app.py", line 42, in main"#;
        let r = at(text, 10).unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column),
            ("src/app.py", 42, None)
        );
        // The `line 42` words are part of the reference too.
        assert!(at(text, 24).is_some());
    }

    #[test]
    fn grep_output_with_trailing_text_keeps_only_the_location() {
        let r = at("src/x.rs:12:some matched text", 3).unwrap();
        assert_eq!((r.path.as_str(), r.line, r.column), ("src/x.rs", 12, None));
    }

    #[test]
    fn vscode_deep_link_with_doubled_slash_parses() {
        let r = editor_file_uri("vscode://file//Users/me/repo/a.py:42").unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column),
            ("/Users/me/repo/a.py", 42, None)
        );
    }

    #[test]
    fn single_slash_variant_and_column_parse() {
        let r = editor_file_uri("cursor://file/Users/me/a.rs:12:7").unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column),
            ("/Users/me/a.rs", 12, Some(7))
        );
    }

    #[test]
    fn lineless_deep_link_defaults_to_line_one() {
        let r = editor_file_uri("zed://file//tmp/x.txt").unwrap();
        assert_eq!((r.path.as_str(), r.line, r.column), ("/tmp/x.txt", 1, None));
    }

    #[test]
    fn percent_encoded_spaces_decode() {
        let r = editor_file_uri("vscode://file//My%20Repo/mod.py:7").unwrap();
        assert_eq!((r.path.as_str(), r.line), ("/My Repo/mod.py", 7));
    }

    #[test]
    fn plain_file_uri_parses_without_line() {
        let r = editor_file_uri("file:///etc/hosts").unwrap();
        assert_eq!((r.path.as_str(), r.line, r.column), ("/etc/hosts", 1, None));
        // An authority component is skipped, not read as the path.
        let r = editor_file_uri("file://localhost/etc/hosts").unwrap();
        assert_eq!(r.path, "/etc/hosts");
    }

    #[test]
    fn non_file_uris_are_refused() {
        assert!(editor_file_uri("https://example.com/a.py:3").is_none());
        assert!(editor_file_uri("vscode://settings/keybindings").is_none());
        assert!(editor_file_uri("mailto:a@b.c").is_none());
        assert!(editor_file_uri("vscode://file/").is_none());
    }

    #[test]
    fn foreign_schemes_with_a_file_host_are_refused() {
        // A web URL whose host is literally `file` matches the `file/`
        // shape but is not an editor link; only allowlisted schemes pass.
        assert!(editor_file_uri("https://file//etc/hosts").is_none());
        assert!(editor_file_uri("ftp://file//etc/hosts").is_none());
        assert!(editor_file_uri("notepad://file//etc/hosts").is_none());
    }

    #[test]
    fn zero_line_or_column_reads_as_path_text() {
        // Positions are 1-based: `:0` is not a position, so the suffix
        // stays in the path (which then fails the caller's is_file gate).
        let r = editor_file_uri("vscode://file//tmp/a.rs:0").unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column),
            ("/tmp/a.rs:0", 1, None)
        );
        let r = editor_file_uri("vscode://file//tmp/a.rs:12:0").unwrap();
        assert_eq!(
            (r.path.as_str(), r.line, r.column),
            ("/tmp/a.rs:12:0", 1, None)
        );
    }

    #[test]
    fn diff_uri_parses_both_sides_with_lines() {
        let url = "diff://open?left=%2Frepo%2Fa.py%3A5&right=%2Frepo%2Fb.py%3A8";
        let (l, r) = diff_uri(url).unwrap();
        assert_eq!((l.path.as_str(), l.line), ("/repo/a.py", 5));
        assert_eq!((r.path.as_str(), r.line), ("/repo/b.py", 8));
    }

    #[test]
    fn diff_uri_decodes_spaces_and_defaults_lines() {
        let url = "diff://open?left=%2FMy%20Repo%2Fa.py&right=%2FMy%20Repo%2Fb.py";
        let (l, r) = diff_uri(url).unwrap();
        assert_eq!((l.path.as_str(), l.line), ("/My Repo/a.py", 1));
        assert_eq!(r.path, "/My Repo/b.py");
    }

    #[test]
    fn diff_uri_refuses_partial_relative_or_foreign_forms() {
        // One side missing.
        assert!(diff_uri("diff://open?left=%2Fa.py%3A1").is_none());
        // Relative path.
        assert!(diff_uri("diff://open?left=a.py%3A1&right=%2Fb.py%3A2").is_none());
        // Unknown key.
        assert!(diff_uri("diff://open?left=%2Fa&middle=%2Fm&right=%2Fb").is_none());
        // Different scheme entirely.
        assert!(diff_uri("vscode://file//a.py:1").is_none());
    }

    /// #991: Unicode paths with `:line`, pytest `file.py::test` node IDs, and
    /// bare/quoted path candidates all parse cleanly while keeping non-path
    /// Rust `::` identifiers out of `file_ref_at`.
    #[test]
    fn unicode_paths_pytest_node_ids_and_bare_candidates_match() {
        let r = file_ref_at("see shop/données.py:2 and shop/cart.py:16", 12).unwrap();
        assert_eq!((r.path.as_str(), r.line), ("shop/données.py", 2));

        let node = pytest_node_at(
            "FAILED tests/test_pricing.py::TestCart::test_total[a] - assert",
            20,
        )
        .unwrap();
        assert_eq!(
            node,
            PytestNode {
                path: "tests/test_pricing.py".into(),
                classes: vec!["TestCart".into()],
                test: "test_total".into(),
            }
        );
        let r = file_ref_at("FAILED tests/test_pricing.py::test_total", 20).unwrap();
        assert_eq!((r.path.as_str(), r.line), ("tests/test_pricing.py", 1));
        assert!(file_ref_at("std::fmt::Display", 5).is_none());

        assert!(bare_path_candidates_at(" M Makefile", 5).contains(&String::from("Makefile")));
        assert!(
            bare_path_candidates_at(" M shop/cart.py", 8).contains(&String::from("shop/cart.py"))
        );
        assert!(
            bare_path_candidates_at("ls: 'my file.py' ok", 9).contains(&String::from("my file.py"))
        );
        assert!(
            bare_path_candidates_at("diff --git a/shop/cart.py b/shop/cart.py", 16)
                .contains(&String::from("shop/cart.py"))
        );
    }

    /// #991: a parameter ID holding `::` stays out of the test's name, and
    /// nested classes come out outermost first.
    #[test]
    fn a_pytest_node_keeps_its_classes_and_drops_its_parameter_id() {
        let node =
            pytest_node_at("FAILED tests/test_pricing.py::test_total[price::usd]", 10).unwrap();
        assert_eq!(node.path, "tests/test_pricing.py");
        assert!(node.classes.is_empty(), "{node:?}");
        assert_eq!(node.test, "test_total");
        let node = pytest_node_at(
            "tests/test_cart.py::TestOuter::TestInner::test_total[a::b-1] PASSED",
            5,
        )
        .unwrap();
        assert_eq!(node.classes, ["TestOuter", "TestInner"]);
        assert_eq!(node.test, "test_total");
    }

    /// #991: a class-qualified node finds the method in that class, not the
    /// first one of the name in the file.
    #[test]
    fn a_test_method_is_found_in_its_own_class() {
        let src = "\
class TestFirst:
    def test_total(self):
        assert True

# a comment at the class's own indent stays in its body
    def test_other(self):
        pass


class TestSecond(Base):
    async def test_total(self):
        assert True

    class TestInner:
        def test_total(self):
            pass


def test_total():
    pass
";
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            python_def_line(src, &names(&["TestFirst"]), "test_total"),
            Some(1)
        );
        assert_eq!(
            python_def_line(src, &names(&["TestFirst"]), "test_other"),
            Some(5)
        );
        assert_eq!(
            python_def_line(src, &names(&["TestSecond"]), "test_total"),
            Some(10)
        );
        assert_eq!(
            python_def_line(src, &names(&["TestSecond", "TestInner"]), "test_total"),
            Some(14)
        );
        assert_eq!(python_def_line(src, &[], "test_total"), Some(1));
        // A test the class inherits is not in its body: the file's first.
        assert_eq!(
            python_def_line(src, &names(&["TestSecond"]), "test_other"),
            Some(5)
        );
        assert_eq!(
            python_def_line(src, &names(&["TestMissing"]), "test_total"),
            Some(1)
        );
        assert_eq!(python_def_line(src, &[], "test_absent"), None);
        assert_eq!(python_def_line(src, &[], ""), None);
    }
}

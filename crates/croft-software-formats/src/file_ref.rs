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

    fn fref(path: &str, line: u32, column: Option<u32>, end_line: Option<u32>) -> FileRef {
        FileRef {
            path: path.to_string(),
            line,
            column,
            end_line,
        }
    }

    /// #804: `file_ref_at` extracts compiler, grep, line-range, and Python
    /// traceback references across the full clickable span and rejects noise.
    #[test]
    fn file_ref_at_matches_locations_ranges_tracebacks_and_rejects_noise() {
        let rustc = "  --> src/merge.rs:127:19";
        let range = "see tests/test_ast_types.py:62-69 for the case";
        let py = r#"  File "src/app.py", line 42, in main"#;

        for (label, text, col, expected) in [
            (
                "rustc path:line:col",
                rustc,
                8,
                Some(fref("src/merge.rs", 127, Some(19), None)),
            ),
            (
                "rustc click on line number",
                rustc,
                20,
                Some(fref("src/merge.rs", 127, Some(19), None)),
            ),
            ("rustc click outside on arrow", rustc, 3, None),
            (
                "line range start (#804)",
                range,
                6,
                Some(fref("tests/test_ast_types.py", 62, None, Some(69))),
            ),
            (
                "line range end (#804)",
                range,
                32,
                Some(fref("tests/test_ast_types.py", 62, None, Some(69))),
            ),
            (
                "backwards range drops end_line",
                "a.rs:9-3",
                1,
                Some(fref("a.rs", 9, None, None)),
            ),
            (
                "line:col sets column, not end_line",
                "a.rs:9:3",
                1,
                Some(fref("a.rs", 9, Some(3), None)),
            ),
            (
                "optional column",
                "g.py:12: error",
                2,
                Some(fref("g.py", 12, None, None)),
            ),
            (
                "absolute path",
                "/a/b/f.c:10",
                4,
                Some(fref("/a/b/f.c", 10, None, None)),
            ),
            (
                "dot-relative path",
                "./rel/f.ts:3",
                5,
                Some(fref("./rel/f.ts", 3, None, None)),
            ),
            (
                "home-relative path",
                "~/notes/todo.md:1",
                5,
                Some(fref("~/notes/todo.md", 1, None, None)),
            ),
            (
                "grep trailing text",
                "src/x.rs:12:some matched text",
                3,
                Some(fref("src/x.rs", 12, None, None)),
            ),
            (
                "python traceback path",
                py,
                10,
                Some(fref("src/app.py", 42, None, None)),
            ),
            (
                "python traceback line words",
                py,
                24,
                Some(fref("src/app.py", 42, None, None)),
            ),
            ("bare numbers", "12:30", 1, None),
            ("timestamp", "at 12:30:45 today", 5, None),
        ] {
            assert_eq!(file_ref_at(text, col), expected, "{label}");
        }
    }

    /// `editor_file_uri` decodes allowlisted editor deep-links (single and
    /// doubled slash, optional line/col, percent-encoding), plain `file://`
    /// URIs with or without an authority, and treats 0-based suffixes as path text.
    #[test]
    fn editor_file_uri_parses_supported_schemes_and_paths() {
        for (label, url, expected) in [
            (
                "vscode doubled slash",
                "vscode://file//Users/me/repo/a.py:42",
                fref("/Users/me/repo/a.py", 42, None, None),
            ),
            (
                "cursor single slash with col",
                "cursor://file/Users/me/a.rs:12:7",
                fref("/Users/me/a.rs", 12, Some(7), None),
            ),
            (
                "zed lineless defaults to 1",
                "zed://file//tmp/x.txt",
                fref("/tmp/x.txt", 1, None, None),
            ),
            (
                "percent-encoded spaces",
                "vscode://file//My%20Repo/mod.py:7",
                fref("/My Repo/mod.py", 7, None, None),
            ),
            (
                "plain file URI",
                "file:///etc/hosts",
                fref("/etc/hosts", 1, None, None),
            ),
            (
                "file URI skips authority host",
                "file://localhost/etc/hosts",
                fref("/etc/hosts", 1, None, None),
            ),
            (
                "zero line stays path text",
                "vscode://file//tmp/a.rs:0",
                fref("/tmp/a.rs:0", 1, None, None),
            ),
            (
                "zero column stays path text",
                "vscode://file//tmp/a.rs:12:0",
                fref("/tmp/a.rs:12:0", 1, None, None),
            ),
        ] {
            assert_eq!(editor_file_uri(url), Some(expected), "{label}");
        }
    }

    /// `editor_file_uri` refuses non-file URIs, empty editor paths, and
    /// non-allowlisted schemes even when their host is literally `file`.
    #[test]
    fn editor_file_uri_rejects_non_file_and_foreign_scheme_uris() {
        for url in [
            "https://example.com/a.py:3",
            "vscode://settings/keybindings",
            "mailto:a@b.c",
            "vscode://file/",
            "https://file//etc/hosts",
            "ftp://file//etc/hosts",
            "notepad://file//etc/hosts",
        ] {
            assert_eq!(editor_file_uri(url), None, "{url}");
        }
    }

    /// `diff_uri` decodes both percent-encoded absolute sides (with optional
    /// line suffixes) and refuses missing, relative, unknown-key, or foreign URIs.
    #[test]
    fn diff_uri_parses_encoded_pairs_and_rejects_invalid_forms() {
        assert_eq!(
            diff_uri("diff://open?left=%2Frepo%2Fa.py%3A5&right=%2Frepo%2Fb.py%3A8"),
            Some((
                fref("/repo/a.py", 5, None, None),
                fref("/repo/b.py", 8, None, None),
            ))
        );
        assert_eq!(
            diff_uri("diff://open?left=%2FMy%20Repo%2Fa.py&right=%2FMy%20Repo%2Fb.py"),
            Some((
                fref("/My Repo/a.py", 1, None, None),
                fref("/My Repo/b.py", 1, None, None),
            ))
        );

        for (label, url) in [
            ("missing right", "diff://open?left=%2Fa.py%3A1"),
            (
                "relative path",
                "diff://open?left=a.py%3A1&right=%2Fb.py%3A2",
            ),
            (
                "unknown query key",
                "diff://open?left=%2Fa&middle=%2Fm&right=%2Fb",
            ),
            ("foreign scheme", "vscode://file//a.py:1"),
        ] {
            assert_eq!(diff_uri(url), None, "{label}");
        }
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

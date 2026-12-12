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
        (?P<path> [~]? [A-Za-z0-9_@+\-./]* [/.] [A-Za-z0-9_@+\-./]* )
        : (?P<line> \d{1,7} )
        (?: - (?P<end> \d{1,7} ) | : (?P<col> \d{1,7} ) )?
    ",
    )
    .expect("path:line regex")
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
    None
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
}

//! Locate a test's source location by name. libtest's `--list` gives no file or
//! line (the JSON format that does is nightly-only), so we find the `fn` in the
//! source tree instead: walk the workspace (honouring `.gitignore` even outside
//! a git checkout, with `target`/`node_modules` always skipped), grep for
//! `fn <leaf>`, and rank candidates by how well the file path matches the
//! test's module path. Good enough to jump the editor there. pytest and JS
//! node IDs carry their file, so those skip the walk and grep just that file.

use std::path::{Path, PathBuf};

use grep_regex::RegexMatcher;
use grep_searcher::{BinaryDetection, MmapChoice, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;

const RUST_EXT: &str = "rs";

/// Records the first matching line in a file and stops scanning it.
struct FirstLine(Option<u64>);

impl Sink for FirstLine {
    type Error = std::io::Error;
    fn matched(&mut self, _s: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, std::io::Error> {
        self.0 = mat.line_number();
        Ok(false) // one hit is enough
    }
}

/// The source location `(path, line)` of the test named `full_name` (e.g.
/// `widgets::testing::tests::foo`), or `None` if no `fn` is found. `line` is
/// 0-based, ready for [`crate::app`]'s go-to-definition. pytest node IDs
/// (`tests/test_x.py::test_y`) carry their file, so those skip the walk and
/// grep just that file for the `def`. A CodeQL test id names its `.ql` or
/// `.qlref` file outright, so the jump lands on the file's first line.
pub fn find_test_source(root: &Path, full_name: &str) -> Option<(PathBuf, u32)> {
    if let Some(hit) = codeql_source(root, full_name) {
        return Some(hit);
    }
    if full_name.contains(".py::") {
        return pytest_source(root, full_name);
    }
    if let Some((pkg, _)) = full_name.split_once("::")
        && (pkg == "." || pkg.starts_with("./"))
    {
        return go_source(root, full_name);
    }
    if let Some((file, _)) = full_name.split_once("::")
        && crate::testing::parse::is_js_test_file(file)
    {
        return js_source(root, full_name);
    }
    let mut segments: Vec<&str> = full_name.split("::").collect();
    let leaf = segments.pop()?;
    // Module segments minus the conventional `tests` wrapper: these are what a
    // file path is scored against (e.g. `widgets::testing` -> src/widgets/testing.rs).
    let module: Vec<&str> = segments.into_iter().filter(|s| *s != "tests").collect();

    // `fn <leaf>` followed by `(`, `<` (generics) or whitespace. leaf is
    // escaped: it is normally a Rust identifier, but never trust a runner.
    let matcher =
        RegexMatcher::new(&format!(r"\bfn\s+{}\s*[(<\s]", super::regex_escape(leaf))).ok()?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .memory_map(MmapChoice::never())
        .build();

    let mut best: Option<(PathBuf, u32, usize)> = None; // (path, line, score)
    // `require_git(false)`: an extracted tarball or vendored drop has no
    // .git, but its .gitignore still marks the generated trees. target/ and
    // node_modules/ are skipped unconditionally — build output can define a
    // same-named fn and win the path score.
    for entry in WalkBuilder::new(root)
        .require_git(false)
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && matches!(e.file_name().to_str(), Some("target" | "node_modules")))
        })
        .build()
        .flatten()
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(RUST_EXT) {
            continue;
        }
        let mut sink = FirstLine(None);
        if searcher.search_path(&matcher, path, &mut sink).is_err() {
            continue;
        }
        let Some(line1) = sink.0 else { continue };
        let score = path_score(path, &module);
        let line0 = line1.saturating_sub(1) as u32;
        if best.as_ref().is_none_or(|(_, _, s)| score > *s) {
            best = Some((path.to_path_buf(), line0, score));
        }
    }
    best.map(|(p, l, _)| (p, l))
}

/// Resolve a CodeQL test id (`dir::Foo.qlref`, or a bare `Foo.ql` at the
/// root) to its file, when that file exists. Anything else — a title that
/// merely ends in `.ql` — is left to the other resolvers.
fn codeql_source(root: &Path, full_name: &str) -> Option<(PathBuf, u32)> {
    let leaf = full_name.rsplit("::").next()?;
    if !(leaf.ends_with(".ql") || leaf.ends_with(".qlref")) {
        return None;
    }
    let path = root.join(super::codeqltest::id_path(full_name));
    path.is_file().then_some((path, 0))
}

/// Resolve a pytest node ID: the segment before `.py::` is the file (relative
/// to the workspace root), the last segment the test name — its parametrize
/// suffix (`[1]`) stripped, since the source `def` carries no bracket.
fn pytest_source(root: &Path, full_name: &str) -> Option<(PathBuf, u32)> {
    let (file, _) = full_name.split_once(".py::")?;
    let path = root.join(format!("{file}.py"));
    let (_, leaf_full) = super::model::split_suite_and_leaf(full_name);
    let leaf = leaf_full.split('[').next()?;
    let matcher =
        RegexMatcher::new(&format!(r"\bdef\s+{}\s*\(", super::regex_escape(leaf))).ok()?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .memory_map(MmapChoice::never())
        .build();
    let mut sink = FirstLine(None);
    searcher.search_path(&matcher, &path, &mut sink).ok()?;
    let line1 = sink.0?;
    Some((path, line1.saturating_sub(1) as u32))
}

/// Resolve a Go test id (`./pkg::TestName`, a subtest `TestName/sub`): the
/// `func` of its top-level test in one of the package's `_test.go` files.
fn go_source(root: &Path, full_name: &str) -> Option<(PathBuf, u32)> {
    let (pkg, test) = full_name.split_once("::")?;
    let dir = super::gotest::package_dir(root, pkg)?;
    let top = test.split('/').next()?;
    let matcher = RegexMatcher::new(&format!(r"^func\s+{}\s*\(", super::regex_escape(top))).ok()?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .memory_map(MmapChoice::never())
        .build();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_test.go"))
        })
        .collect();
    files.sort();
    files.into_iter().find_map(|path| {
        let mut sink = FirstLine(None);
        searcher.search_path(&matcher, &path, &mut sink).ok()?;
        let line1 = sink.0?;
        Some((path, line1.saturating_sub(1) as u32))
    })
}

/// Resolve a JS node ID (`file::describe...::title`): the first segment is the
/// test file, the last the title — an arbitrary string, so it is escaped and
/// matched literally. The title alone can also live in a comment or fixture
/// above the test, so a `test(`/`it(` declaration carrying it wins; the bare
/// title is only a fallback (`xit`, a title split across lines).
fn js_source(root: &Path, full_name: &str) -> Option<(PathBuf, u32)> {
    let (file, rest) = full_name.split_once("::")?;
    let path = root.join(file);
    let leaf = rest.rsplit("::").next()?;
    let escaped = super::regex_escape(leaf);
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .memory_map(MmapChoice::never())
        .build();
    let decl = RegexMatcher::new(&format!(r#"\b(?:test|it)\b[^'"`]*['"`]{escaped}"#)).ok()?;
    let mut sink = FirstLine(None);
    searcher.search_path(&decl, &path, &mut sink).ok()?;
    let line1 = match sink.0 {
        Some(l) => l,
        None => {
            let bare = RegexMatcher::new(&escaped).ok()?;
            let mut sink = FirstLine(None);
            searcher.search_path(&bare, &path, &mut sink).ok()?;
            sink.0?
        }
    };
    Some((path, line1.saturating_sub(1) as u32))
}

/// The name of the nearest `fn` at or above `cursor_row` — the test the caret
/// sits in, for run-at-cursor. Scans upward and returns the first `fn <ident>`
/// it finds. `None` if the caret is above every function, or the buffer empty.
pub fn enclosing_fn_name(lines: &[String], cursor_row: usize) -> Option<String> {
    enclosing_fn_with_row(lines, cursor_row).map(|(name, _)| name)
}

/// Like [`enclosing_fn_name`], also returning the 0-based line index of the
/// matched function definition (#1071).
pub fn enclosing_fn_with_row(lines: &[String], cursor_row: usize) -> Option<(String, usize)> {
    let start = cursor_row.min(lines.len().checked_sub(1)?);
    for row in (0..=start).rev() {
        if let Some(name) = fn_name_in(&lines[row]) {
            return Some((name.to_owned(), row));
        }
    }
    None
}

/// Enclosing Python `class` names (outermost first) surrounding `def_row`, by
/// indentation (#1071). Tracks multiline parenthesized headers (e.g.
/// `class TestNet(\n    object,\n):`), triple-quoted strings, quoted strings
/// continued by an escaped newline, and backslash continuations so
/// unindented continuation lines never prematurely terminate an enclosing
/// class scope. Returns an empty vec for top-level functions.
pub fn enclosing_py_classes(lines: &[String], def_row: usize) -> Vec<String> {
    let indent_width = |line: &str| -> usize {
        let mut w = 0;
        for b in line.bytes() {
            match b {
                b' ' => w += 1,
                b'\t' => w += 4 - (w % 4),
                _ => break,
            }
        }
        w
    };
    let Some(def_line) = lines.get(def_row) else {
        return Vec::new();
    };
    let def_indent = indent_width(def_line);
    if def_indent == 0 {
        return Vec::new();
    }

    // Advance multiline Python lexical state across `line`: triple-quoted
    // strings, single-quoted strings continued by a `\` before the newline,
    // bracket/paren/brace nesting depth, and trailing `\` line continuations
    // (ignoring comments and string contents).
    let scan_line = |line: &str,
                     paren_depth: &mut usize,
                     triple_quote: &mut Option<[u8; 3]>,
                     quote_cont: &mut Option<u8>,
                     backslash_cont: &mut bool| {
        let bytes = line.as_bytes();
        let mut i = 0;
        // A quoted string whose line ended in `\` goes on here: its brackets
        // and `#` are string text, not code.
        let mut single_quote: Option<u8> = quote_cont.take();
        let mut last_code_byte: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(delim) = *triple_quote {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if i + 3 <= bytes.len() && bytes[i..i + 3] == delim {
                    *triple_quote = None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = single_quote {
                if b == b'\\' {
                    if i + 1 == bytes.len() {
                        // An escaped newline: the string goes on next line.
                        *quote_cont = Some(q);
                    }
                    i += 2;
                    continue;
                }
                if b == q {
                    single_quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'#' {
                break;
            }
            if !b.is_ascii_whitespace() {
                last_code_byte = Some(b);
            }
            if (b == b'"' || b == b'\'')
                && i + 3 <= bytes.len()
                && bytes[i + 1] == b
                && bytes[i + 2] == b
            {
                *triple_quote = Some([b, b, b]);
                i += 3;
                continue;
            }
            if b == b'"' || b == b'\'' {
                single_quote = Some(b);
                i += 1;
                continue;
            }
            match b {
                b'(' | b'[' | b'{' => *paren_depth += 1,
                b')' | b']' | b'}' => *paren_depth = paren_depth.saturating_sub(1),
                _ => {}
            }
            i += 1;
        }
        *backslash_cont = triple_quote.is_none() && last_code_byte == Some(b'\\');
    };

    let mut scope_stack: Vec<(usize, String)> = Vec::new();
    let mut paren_depth = 0usize;
    let mut triple_quote: Option<[u8; 3]> = None;
    let mut quote_cont: Option<u8> = None;
    let mut backslash_cont = false;

    for line in &lines[..def_row] {
        let in_continuation =
            paren_depth > 0 || triple_quote.is_some() || quote_cont.is_some() || backslash_cont;
        if !in_continuation {
            let trimmed = line.trim_start();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                let w = indent_width(line);
                while scope_stack.last().is_some_and(|(ind, _)| *ind >= w) {
                    scope_stack.pop();
                }
                if let Some(cls) = name_after(line, "class ") {
                    scope_stack.push((w, cls.to_owned()));
                }
            }
        }
        scan_line(
            line,
            &mut paren_depth,
            &mut triple_quote,
            &mut quote_cont,
            &mut backslash_cont,
        );
    }

    scope_stack
        .into_iter()
        .filter(|(ind, _)| *ind < def_indent)
        .map(|(_, name)| name)
        .collect()
}

/// The name of the TEST function whose definition starts on `lines[idx]`, or
/// `None` when the line defines no function or the function is not a test.
/// Backs the editor's gutter play glyph. Python follows pytest's collection
/// convention (`def test_*` in a `test_*.py` / `*_test.py` file); Rust
/// requires a `test` attribute (`#[test]`, `#[tokio::test]`, `#[rstest]`,
/// ...) in the contiguous attribute block directly above the `fn`. `path` is
/// the buffer's file: an unsaved buffer gets no beads (nothing could run
/// them), and the extension picks the language rules.
pub fn test_fn_on_line<'a>(
    path: Option<&Path>,
    lines: &'a [String],
    idx: usize,
) -> Option<&'a str> {
    let file = path?.file_name()?.to_str()?;
    let line = lines.get(idx)?;
    if file.ends_with(".py") {
        let name = name_after(line, "def ")?;
        // pytest's default collection reads test_*.py / *_test.py only: a
        // `def test_connection()` in production code gets no bead.
        let collectable = file.starts_with("test_") || file.ends_with("_test.py");
        return (collectable && name.starts_with("test")).then_some(name);
    }
    if file.ends_with("_test.go") {
        // `go test` runs the top-level `func Test…`/`Example…`/`Fuzz…` of a
        // `_test.go` file; a method (`func (s *S) TestX`) is not one.
        let name = line
            .strip_prefix("func ")
            .and_then(|_| name_after(line, "func "))?;
        let runnable = ["Test", "Example", "Fuzz"]
            .iter()
            .any(|p| name.starts_with(p));
        return runnable.then_some(name);
    }
    if !file.ends_with(".rs") {
        return None;
    }
    let name = name_after(line, "fn ")?;
    for above in lines[..idx].iter().rev() {
        let t = above.trim_start();
        if !t.starts_with("#[") {
            break;
        }
        if attr_marks_test(t) {
            return Some(name);
        }
    }
    None
}

/// Whether an attribute line marks a test fn: the attribute path's LAST
/// segment IS `test` (`#[test]`, `#[tokio::test]`, `#[googletest::test]`)
/// or `rstest` — never a mere suffix. `#[contest]`/`#[mytest]` are ordinary
/// attributes cargo does not collect, and a bead on them runs zero tests.
/// `#[cfg(test)]` and `#[cfg_attr(test, ...)]` are configuration (path
/// segment `cfg`/`cfg_attr`), and treating them as test markers put a play
/// bead on every `#[cfg(test)] fn helper()` in a codebase.
fn attr_marks_test(attr_line: &str) -> bool {
    let inner = attr_line.trim_start_matches("#[");
    let name_end = inner
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(inner.len());
    inner[..name_end]
        .rsplit("::")
        .next()
        .is_some_and(|seg| seg == "test" || seg == "rstest")
}

/// Extract the identifier after a function keyword (`fn ` for Rust, `def ` for
/// Python, `func ` for Go) in a single line, or `None`. Deliberately simple: it does not skip
/// keywords inside comments or strings, which is a rare enough case for a
/// run-at-cursor convenience that it isn't worth a parser.
fn fn_name_in(line: &str) -> Option<&str> {
    ["fn ", "def ", "func "]
        .iter()
        .find_map(|kw| name_after(line, kw))
}

fn name_after<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let idx = line.find(keyword)?;
    let rest = &line[idx + keyword.len()..];
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let name = &rest[..end];
    // The keyword must sit on a word boundary (start of line or after
    // whitespace), and the name non-empty — guards against `define_fn foo`.
    let before = &line[..idx];
    let boundary = before.is_empty() || before.ends_with(|c: char| c.is_whitespace());
    (boundary && !name.is_empty()).then_some(name)
}

/// How many module segments appear as components of `path` — the more, the more
/// likely this file defines the test (disambiguates same-named fns).
fn path_score(path: &Path, module: &[&str]) -> usize {
    let components: Vec<&str> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    module
        .iter()
        .filter(|seg| {
            // A module segment matches a path component, or the file stem (the
            // last module segment is usually the file name, e.g. `testing.rs`).
            components
                .iter()
                .any(|c| c == *seg || c.strip_suffix(".rs") == Some(seg))
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|s| (*s).to_string()).collect()
    }

    /// Rust test lookup ranks module-matching paths over decoys, skips `target`/`node_modules`
    /// even without `.gitignore`, honours `.gitignore` outside a `.git` repo, and returns `None`
    /// when absent.
    #[test]
    fn find_test_source_resolves_rust_tests_and_skips_ignored_and_build_dirs() {
        // Without .git or .gitignore: module ranking + unconditional skip of build/vendor dirs.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src/other")).unwrap();
        std::fs::create_dir_all(root.join("src/widgets")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("src/other/misc.rs"),
            "fn helper() {}\nfn target_test() { /* decoy */ }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/widgets/testing.rs"),
            "mod tests {\n    fn setup() {}\n    fn target_test() { assert!(true); }\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("target/debug/parse.rs"), "fn target_case() {}\n").unwrap();
        std::fs::write(
            root.join("node_modules/pkg/parse.rs"),
            "fn target_case() {}\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn target_case() {}\n").unwrap();

        let (path, line) = find_test_source(root, "widgets::testing::tests::target_test").unwrap();
        assert!(
            path.ends_with("src/widgets/testing.rs"),
            "the module-matching file wins over the decoy, got {path:?}"
        );
        assert_eq!(line, 2, "0-based line of `fn target_test` in testing.rs");

        let (path, _) = find_test_source(root, "widgets::parse::tests::target_case").unwrap();
        assert!(
            path.ends_with("src/lib.rs"),
            "build/vendor output must never win the jump target, got {path:?}"
        );
        assert!(find_test_source(root, "m::nope").is_none());

        // Outside a git checkout, .gitignore still excludes generated trees that outscore src/.
        let ignored_tmp = tempfile::tempdir().unwrap();
        let ignored_root = ignored_tmp.path();
        std::fs::write(ignored_root.join(".gitignore"), "gen/\n").unwrap();
        std::fs::create_dir_all(ignored_root.join("gen/widgets")).unwrap();
        std::fs::create_dir_all(ignored_root.join("src")).unwrap();
        std::fs::write(
            ignored_root.join("gen/widgets/parse.rs"),
            "fn target_case() {}\n",
        )
        .unwrap();
        std::fs::write(ignored_root.join("src/lib.rs"), "fn target_case() {}\n").unwrap();

        let (path, _) =
            find_test_source(ignored_root, "widgets::parse::tests::target_case").unwrap();
        assert!(
            path.ends_with("src/lib.rs"),
            "an ignored dir must never win the jump target, got {path:?}"
        );
    }

    /// Pytest node IDs resolve top-level defs, class methods, and parametrized suffixes, and
    /// return `None` when the file is missing.
    #[test]
    fn pytest_node_ids_resolve_to_the_def_in_their_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("tests/test_sample.py"),
            "import pytest\n\ndef test_passes():\n    assert True\n\nclass TestGroup:\n    def test_method(self):\n        assert True\n",
        )
        .unwrap();

        let (path, line) = find_test_source(root, "tests/test_sample.py::test_passes").unwrap();
        assert!(path.ends_with("tests/test_sample.py"), "got {path:?}");
        assert_eq!(line, 2, "0-based line of `def test_passes`");
        for (id, expected_line, label) in [
            (
                "tests/test_sample.py::TestGroup::test_method",
                6,
                "class method",
            ),
            (
                "tests/test_sample.py::test_passes[1]",
                2,
                "simple parametrize",
            ),
            (
                "tests/test_sample.py::test_passes[food::12]",
                2,
                "parametrize with ::",
            ),
            (
                "tests/test_sample.py::TestGroup::test_method[a::b-c]",
                6,
                "parametrized class method",
            ),
        ] {
            let (_, line) = find_test_source(root, id).unwrap();
            assert_eq!(line, expected_line, "{label}");
        }
        assert!(find_test_source(root, "tests/gone.py::test_x").is_none());
    }

    /// JS/TS test lookup escapes regex metacharacters, prefers `test(`/`it(` declarations over
    /// earlier comments or fixtures, and falls back to bare titles for exotic wrappers like `xit`.
    #[test]
    fn find_test_source_resolves_js_titles_preferring_declarations_over_comments() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/math.test.ts"),
            "import { test } from 'vitest'\n\ntest('adds (1 + 1)', () => {})\n\ntest('parses [ tokens', () => {})\n",
        )
        .unwrap();
        std::fs::write(
            root.join("math.test.js"),
            "// adds (1 + 1) covers the carry path\nconst fixture = 'adds (1 + 1)'\n\ntest('adds (1 + 1)', () => {})\n",
        )
        .unwrap();
        std::fs::write(
            root.join("a.test.js"),
            "xit('odd little title', () => {})\n",
        )
        .unwrap();

        let (path, line) = find_test_source(root, "src/math.test.ts::adds (1 + 1)").unwrap();
        assert!(path.ends_with("src/math.test.ts"), "got {path:?}");
        assert_eq!(line, 2, "0-based line of regex-metachar title");
        let (_, line) = find_test_source(root, "src/math.test.ts::suite::parses [ tokens").unwrap();
        assert_eq!(line, 4, "describe chain + unbalanced bracket");
        let (_, line) = find_test_source(root, "math.test.js::adds (1 + 1)").unwrap();
        assert_eq!(line, 3, "declaration wins over comment and fixture");
        let (_, line) = find_test_source(root, "a.test.js::odd little title").unwrap();
        assert_eq!(line, 0, "bare-title fallback resolves exotic `xit`");
    }

    /// CodeQL test IDs resolve directly to line 0 of their `.ql`/`.qlref` query file.
    #[test]
    fn codeql_test_ids_jump_to_their_query_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("test/Find")).unwrap();
        std::fs::write(root.join("test/Find/Find.qlref"), "Find.ql\n").unwrap();
        std::fs::write(root.join("Top.ql"), "select 1\n").unwrap();
        assert_eq!(
            find_test_source(root, "test/Find::Find.qlref"),
            Some((root.join("test/Find/Find.qlref"), 0))
        );
        assert_eq!(
            find_test_source(root, "Top.ql"),
            Some((root.join("Top.ql"), 0))
        );
        assert_eq!(find_test_source(root, "test/Find::Gone.ql"), None);
    }

    /// Go tests receive gutter beads only on top-level runnable funcs in `_test.go`, resolve
    /// enclosing funcs for run-at-cursor, and locate subtests and root-package tests.
    #[test]
    fn go_tests_get_beads_run_at_the_caret_and_locate_by_id() {
        let go_lines = lines(&[
            "package foo",
            "func TestAdd(t *testing.T) {",
            "\tt.Run(\"x\", func(t *testing.T) {})",
            "}",
            "func (s *S) TestMethod() {}",
            "func helper() {}",
            "func ExampleAdd() {}",
        ]);
        let go = Some(Path::new("foo/foo_test.go"));
        assert_eq!(test_fn_on_line(go, &go_lines, 1), Some("TestAdd"));
        assert_eq!(
            test_fn_on_line(go, &go_lines, 4),
            None,
            "a method is not a test"
        );
        assert_eq!(test_fn_on_line(go, &go_lines, 5), None);
        assert_eq!(test_fn_on_line(go, &go_lines, 6), Some("ExampleAdd"));
        assert_eq!(
            test_fn_on_line(Some(Path::new("foo/foo.go")), &go_lines, 1),
            None,
            "go test only runs _test.go files"
        );
        assert_eq!(enclosing_fn_name(&go_lines, 2).as_deref(), Some("TestAdd"));

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("foo")).unwrap();
        std::fs::write(tmp.path().join("foo/foo_test.go"), go_lines.join("\n")).unwrap();
        assert_eq!(
            find_test_source(tmp.path(), "./foo::TestAdd/x"),
            Some((tmp.path().join("foo/foo_test.go"), 1))
        );
        std::fs::write(
            tmp.path().join("root_test.go"),
            "package m\n\nfunc TestRoot(t *testing.T) {}\n",
        )
        .unwrap();
        assert_eq!(
            find_test_source(tmp.path(), ".::TestRoot"),
            Some((tmp.path().join("root_test.go"), 2))
        );
    }

    /// `enclosing_fn_name` scans upward across Rust `fn` and Python `def`, respects keyword word
    /// boundaries, and returns `None` cleanly on empty buffers.
    #[test]
    fn enclosing_fn_name_scans_upward_across_rust_python_and_empty_buffers() {
        // Empty buffer (Cmd+K Enter with no file open) must not panic.
        assert_eq!(enclosing_fn_name(&[], 0), None);
        assert_eq!(enclosing_fn_name(&[], 5), None);

        let rs_lines = lines(&[
            "mod tests {",
            "    fn first() {",
            "        assert!(true);",
            "    }",
            "    fn second() {",
            "        assert!(false);",
            "    }",
            "}",
        ]);
        assert_eq!(enclosing_fn_name(&rs_lines, 2).as_deref(), Some("first"));
        assert_eq!(enclosing_fn_name(&rs_lines, 5).as_deref(), Some("second"));
        assert_eq!(enclosing_fn_name(&rs_lines, 0), None, "above every fn");

        let noise = lines(&["let define_fn_thing = 3;"]);
        assert_eq!(enclosing_fn_name(&noise, 0), None, "word boundary guard");

        let py_lines = lines(&[
            "import pytest",
            "def test_first():",
            "    assert True",
            "class TestGroup:",
            "    def test_method(self):",
            "        assert True",
        ]);
        assert_eq!(
            enclosing_fn_name(&py_lines, 2).as_deref(),
            Some("test_first")
        );
        assert_eq!(
            enclosing_fn_name(&py_lines, 5).as_deref(),
            Some("test_method")
        );
        assert_eq!(enclosing_fn_name(&py_lines, 0), None);
    }

    /// `test_fn_on_line` detects Rust test attributes and collectable pytest `def test_*`,
    /// rejecting `#[cfg(test)]`/`#[cfg_attr(...)]`, suffix-named attributes, non-test files, and
    /// unsaved buffers.
    #[test]
    fn test_fn_on_line_detects_rust_and_pytest_tests_and_rejects_non_test_attrs() {
        let rs_lines = lines(&[
            "fn helper() {}",
            "#[test]",
            "fn plain_case() {}",
            "#[rstest]",
            "#[tokio::test(flavor = \"multi_thread\")]",
            "async fn async_case() {}",
            "#[googletest::test]",
            "fn qualified_case() {}",
            "#[derive(Debug)]",
            "fn derived_not_a_test() {}",
            "#[cfg(test)]",
            "pub fn clear_native() {}",
            "#[cfg(not(test))]",
            "fn scan() {}",
            "#[cfg_attr(test, derive(Clone))]",
            "fn configured() {}",
            "#[contest]",
            "fn fake_case() {}",
            "#[mytest]",
            "fn other_fake_case() {}",
        ]);
        let rs = Some(Path::new("a.rs"));
        for (idx, expected, label) in [
            (0, None, "no attribute"),
            (1, None, "attribute line defines no fn"),
            (2, Some("plain_case"), "plain #[test]"),
            (5, Some("async_case"), "stacked #[tokio::test] on async fn"),
            (7, Some("qualified_case"), "path-qualified exact `test`"),
            (9, None, "non-test #[derive]"),
            (11, None, "#[cfg(test)] is configuration"),
            (13, None, "#[cfg(not(test))] is configuration"),
            (15, None, "#[cfg_attr(test, ...)] is configuration"),
            (17, None, "#[contest] merely ends in `test`"),
            (19, None, "#[mytest] merely ends in `test`"),
        ] {
            assert_eq!(test_fn_on_line(rs, &rs_lines, idx), expected, "{label}");
        }

        let py_lines = lines(&[
            "def test_first():",
            "def helper():",
            "    async def test_inner(self):",
        ]);
        for (path, idx, expected, label) in [
            (Some("test_app.py"), 0, Some("test_first"), "test_*.py def"),
            (Some("test_app.py"), 1, None, "pytest skips non-test_*"),
            (Some("test_app.py"), 2, Some("test_inner"), "async method"),
            (Some("app_test.py"), 0, Some("test_first"), "*_test.py form"),
            (Some("app.py"), 0, None, "non-collectable production file"),
            (None, 0, None, "unsaved buffer"),
        ] {
            assert_eq!(
                test_fn_on_line(path.map(Path::new), &py_lines, idx),
                expected,
                "{label}"
            );
        }
    }

    #[test]
    fn enclosing_py_classes_handles_multiline_headers_and_docstrings() {
        let lines: Vec<String> = [
            "class TestNet(",
            "    object,",
            "):",
            "    \"\"\"",
            "unindented docstring line",
            "    \"\"\"",
            "    @pytest.mark.parametrize(",
            "        'x',",
            "        [1, 2],",
            "    )",
            "    def test_zero(self, x):",
            "        assert x > 0",
            "",
            "    class TestInner(",
            "        Base,",
            "    ):",
            "        def test_nested(self):",
            "            pass",
            "",
            "def test_top():",
            "    pass",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(enclosing_py_classes(&lines, 10), vec!["TestNet"]);
        assert_eq!(
            enclosing_py_classes(&lines, 16),
            vec!["TestNet", "TestInner"]
        );
        assert!(enclosing_py_classes(&lines, 19).is_empty());
    }

    /// #1071: a quoted string continued by `\` before the newline goes on
    /// onto the next line, so a bracket or `#` inside it is string text. The
    /// class after it still encloses its methods.
    #[test]
    fn enclosing_py_classes_keeps_a_quoted_string_across_an_escaped_newline() {
        let lines: Vec<String> = [
            "value = \"a\\",
            "(\"",
            "other = 'b\\",
            "# not a comment [\\",
            "{'",
            "class TestC:",
            "    def test_x(self):",
            "        assert True",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(enclosing_py_classes(&lines, 6), vec!["TestC"]);
    }
}

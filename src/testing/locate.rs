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

    #[test]
    fn finds_the_fn_and_prefers_the_module_matching_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A decoy in an unrelated file, and the real one under the module path.
        std::fs::create_dir_all(root.join("src/other")).unwrap();
        std::fs::create_dir_all(root.join("src/widgets")).unwrap();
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

        let (path, line) = find_test_source(root, "widgets::testing::tests::target_test").unwrap();
        assert!(
            path.ends_with("src/widgets/testing.rs"),
            "the module-matching file wins over the decoy, got {path:?}"
        );
        assert_eq!(line, 2, "0-based line of `fn target_test` in testing.rs");
    }

    #[test]
    fn enclosing_fn_scans_upward_to_the_nearest_fn() {
        let lines: Vec<String> = [
            "mod tests {",
            "    fn first() {",
            "        assert!(true);", // cursor here -> first
            "    }",
            "    fn second() {",
            "        assert!(false);", // cursor here -> second
            "    }",
            "}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        assert_eq!(enclosing_fn_name(&lines, 2).as_deref(), Some("first"));
        assert_eq!(enclosing_fn_name(&lines, 5).as_deref(), Some("second"));
        // Above every fn: nothing to run.
        assert_eq!(enclosing_fn_name(&lines, 0), None);
        // A word merely ending in "fn" is not a keyword boundary.
        let noise = vec![String::from("let define_fn_thing = 3;")];
        assert_eq!(enclosing_fn_name(&noise, 0), None);
    }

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
        let (_, line) =
            find_test_source(root, "tests/test_sample.py::TestGroup::test_method").unwrap();
        assert_eq!(line, 6, "class methods resolve through the last segment");
        // Parametrized IDs strip their bracket suffix before the lookup.
        let (_, line) = find_test_source(root, "tests/test_sample.py::test_passes[1]").unwrap();
        assert_eq!(line, 2);
        let (_, line) =
            find_test_source(root, "tests/test_sample.py::test_passes[food::12]").unwrap();
        assert_eq!(line, 2);
        let (_, line) =
            find_test_source(root, "tests/test_sample.py::TestGroup::test_method[a::b-c]").unwrap();
        assert_eq!(line, 6);
        // A node ID pointing at a missing file finds nothing.
        assert!(find_test_source(root, "tests/gone.py::test_x").is_none());
    }

    #[test]
    fn enclosing_fn_understands_python_defs() {
        let lines: Vec<String> = [
            "import pytest",
            "def test_first():",
            "    assert True", // cursor here -> test_first
            "class TestGroup:",
            "    def test_method(self):",
            "        assert True", // cursor here -> test_method
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(enclosing_fn_name(&lines, 2).as_deref(), Some("test_first"));
        assert_eq!(enclosing_fn_name(&lines, 5).as_deref(), Some("test_method"));
        assert_eq!(enclosing_fn_name(&lines, 0), None);
    }

    #[test]
    fn an_empty_buffer_has_no_enclosing_fn() {
        // Cmd+K Enter with no file open: Editor::new() holds zero lines, and
        // this must be a clean None, not a slice-range panic.
        assert_eq!(enclosing_fn_name(&[], 0), None);
        assert_eq!(enclosing_fn_name(&[], 5), None);
    }

    #[test]
    fn gitignore_is_honoured_even_outside_a_git_repo() {
        // An extracted tarball or vendored drop has no .git; its .gitignore
        // must still keep generated trees out of the jump-target search.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".gitignore"), "gen/\n").unwrap();
        std::fs::create_dir_all(root.join("gen/widgets")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        // The ignored decoy outscores the real file on the module path.
        std::fs::write(root.join("gen/widgets/parse.rs"), "fn target_case() {}\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn target_case() {}\n").unwrap();

        let (path, _) = find_test_source(root, "widgets::parse::tests::target_case").unwrap();
        assert!(
            path.ends_with("src/lib.rs"),
            "an ignored dir must never win the jump target, got {path:?}"
        );
    }

    #[test]
    fn build_output_dirs_are_skipped_even_without_a_gitignore() {
        // No .git AND no .gitignore: target/ and node_modules/ still hold
        // only generated or vendored code and must never be jump targets.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("target/debug/parse.rs"), "fn target_case() {}\n").unwrap();
        std::fs::write(
            root.join("node_modules/pkg/parse.rs"),
            "fn target_case() {}\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn target_case() {}\n").unwrap();

        let (path, _) = find_test_source(root, "widgets::parse::tests::target_case").unwrap();
        assert!(
            path.ends_with("src/lib.rs"),
            "build output must never win the jump target, got {path:?}"
        );
    }

    #[test]
    fn js_test_titles_resolve_to_their_file_and_line() {
        // vitest/jest node IDs carry their file like pytest's, and the title
        // is an arbitrary string: regex metacharacters are literals.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/math.test.ts"),
            "import { test } from 'vitest'\n\ntest('adds (1 + 1)', () => {})\n\ntest('parses [ tokens', () => {})\n",
        )
        .unwrap();

        let (path, line) = find_test_source(root, "src/math.test.ts::adds (1 + 1)").unwrap();
        assert!(path.ends_with("src/math.test.ts"), "got {path:?}");
        assert_eq!(line, 2, "0-based line of the first test title");
        // A describe chain still resolves through the last segment, and an
        // unbalanced bracket must not abort the regex build.
        let (_, line) = find_test_source(root, "src/math.test.ts::suite::parses [ tokens").unwrap();
        assert_eq!(line, 4);
    }

    #[test]
    fn a_title_in_a_comment_above_the_test_does_not_hijack_the_jump() {
        // The title text often appears before the declaration — a comment, a
        // fixture string — and the first bare match would land the jump
        // there. The `test(`/`it(` line carrying the title must win.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("math.test.js"),
            "// adds (1 + 1) covers the carry path\nconst fixture = 'adds (1 + 1)'\n\ntest('adds (1 + 1)', () => {})\n",
        )
        .unwrap();
        let (_, line) = find_test_source(root, "math.test.js::adds (1 + 1)").unwrap();
        assert_eq!(line, 3, "the declaration, not the comment or the fixture");
    }

    #[test]
    fn a_title_only_in_an_exotic_declaration_still_resolves() {
        // `xit(` has no `test`/`it` word boundary, so the declaration-shaped
        // match finds nothing; the bare-title fallback must still resolve
        // instead of reporting no source.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("a.test.js"),
            "xit('odd little title', () => {})\n",
        )
        .unwrap();
        let (_, line) = find_test_source(root, "a.test.js::odd little title").unwrap();
        assert_eq!(line, 0);
    }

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

    #[test]
    fn returns_none_when_the_fn_is_absent() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.rs"), "fn something_else() {}\n").unwrap();
        assert!(find_test_source(tmp.path(), "m::nope").is_none());
    }

    #[test]
    fn go_tests_get_beads_run_at_the_caret_and_locate_by_id() {
        let lines: Vec<String> = [
            "package foo",
            "func TestAdd(t *testing.T) {",
            "\tt.Run(\"x\", func(t *testing.T) {})",
            "}",
            "func (s *S) TestMethod() {}",
            "func helper() {}",
            "func ExampleAdd() {}",
        ]
        .map(String::from)
        .to_vec();
        let go = Some(Path::new("foo/foo_test.go"));
        assert_eq!(test_fn_on_line(go, &lines, 1), Some("TestAdd"));
        assert_eq!(
            test_fn_on_line(go, &lines, 4),
            None,
            "a method is not a test"
        );
        assert_eq!(test_fn_on_line(go, &lines, 5), None);
        assert_eq!(test_fn_on_line(go, &lines, 6), Some("ExampleAdd"));
        assert_eq!(
            test_fn_on_line(Some(Path::new("foo/foo.go")), &lines, 1),
            None,
            "go test only runs _test.go files"
        );
        assert_eq!(enclosing_fn_name(&lines, 2).as_deref(), Some("TestAdd"));

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("foo")).unwrap();
        std::fs::write(tmp.path().join("foo/foo_test.go"), lines.join("\n")).unwrap();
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

    #[test]
    fn test_fn_on_line_detects_rust_test_attributes() {
        let lines: Vec<String> = [
            "fn helper() {}",
            "#[test]",
            "fn plain_case() {}",
            "#[rstest]",
            "#[tokio::test(flavor = \"multi_thread\")]",
            "async fn async_case() {}",
            "#[derive(Debug)]",
            "fn derived_not_a_test() {}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let rs = Some(Path::new("a.rs"));
        assert_eq!(
            test_fn_on_line(rs, &lines, 0),
            None,
            "no attribute, no test"
        );
        assert_eq!(test_fn_on_line(rs, &lines, 2), Some("plain_case"));
        assert_eq!(
            test_fn_on_line(rs, &lines, 5),
            Some("async_case"),
            "tokio::test in a stacked attribute block must count"
        );
        assert_eq!(
            test_fn_on_line(rs, &lines, 7),
            None,
            "a non-test attribute above a fn must not count"
        );
        assert_eq!(
            test_fn_on_line(rs, &lines, 1),
            None,
            "attribute lines define no fn"
        );
    }

    #[test]
    fn cfg_test_is_configuration_not_a_test_attribute() {
        // croft's own source has dozens of `#[cfg(test)] fn helper()` sites
        // (clipboard.rs, port_detect.rs, overlay.rs...). A bead on those
        // runs `cargo test <helper_name>`, matches nothing, and wipes the
        // Testing tree with an empty run.
        let lines: Vec<String> = [
            "#[cfg(test)]",
            "pub fn clear_native() {}",
            "#[cfg(not(test))]",
            "fn scan() {}",
            "#[cfg_attr(test, derive(Clone))]",
            "fn configured() {}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let rs = Some(Path::new("a.rs"));
        assert_eq!(
            test_fn_on_line(rs, &lines, 1),
            None,
            "#[cfg(test)] gates compilation; it does not mark a test"
        );
        assert_eq!(test_fn_on_line(rs, &lines, 3), None);
        assert_eq!(
            test_fn_on_line(rs, &lines, 5),
            None,
            "cfg_attr is configuration"
        );
    }

    #[test]
    fn suffix_named_attributes_are_not_test_markers() {
        // `#[contest]` / `#[mytest]` are ordinary proc-macro attributes
        // cargo never collects; a play bead on them runs zero tests. Only
        // the exact `test` segment (bare or path-qualified) and `rstest`
        // mark a test.
        let lines: Vec<String> = [
            "#[contest]",
            "fn fake_case() {}",
            "#[mytest]",
            "fn other_fake_case() {}",
            "#[googletest::test]",
            "fn qualified_case() {}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let rs = Some(Path::new("a.rs"));
        assert_eq!(
            test_fn_on_line(rs, &lines, 1),
            None,
            "#[contest] merely ends in `test`"
        );
        assert_eq!(
            test_fn_on_line(rs, &lines, 3),
            None,
            "#[mytest] merely ends in `test`"
        );
        assert_eq!(
            test_fn_on_line(rs, &lines, 5),
            Some("qualified_case"),
            "a path-qualified exact `test` segment still counts"
        );
    }

    #[test]
    fn test_fn_on_line_detects_pytest_defs_by_name() {
        let lines: Vec<String> = [
            "def test_first():",
            "def helper():",
            "    async def test_inner(self):",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let tf = Some(Path::new("test_app.py"));
        assert_eq!(test_fn_on_line(tf, &lines, 0), Some("test_first"));
        assert_eq!(
            test_fn_on_line(tf, &lines, 1),
            None,
            "pytest only collects test_*"
        );
        assert_eq!(test_fn_on_line(tf, &lines, 2), Some("test_inner"));
        assert_eq!(
            test_fn_on_line(Some(Path::new("app_test.py")), &lines, 0),
            Some("test_first"),
            "the *_test.py collection form counts too"
        );
        assert_eq!(
            test_fn_on_line(Some(Path::new("app.py")), &lines, 0),
            None,
            "a def test_* in production code (non-collectable file) gets no bead"
        );
        assert_eq!(
            test_fn_on_line(None, &lines, 0),
            None,
            "an unsaved buffer has nothing a runner could target"
        );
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

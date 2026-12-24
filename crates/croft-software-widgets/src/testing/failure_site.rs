//! Where a failing test actually failed (#373).
//!
//! The runners all print the assertion's location, in their own shapes, and
//! that location is the only thing standing between "debug this test" and
//! "debug this test and stop where it broke". Parsing it is pure, so it is
//! here rather than tangled into the streaming worker.
//!
//! Two rules shape every matcher below:
//!
//! * **A location that is not the test's own code is worse than none.** A
//!   panic inside the standard library, or inside a dependency under
//!   `~/.cargo/registry`, names a file the user cannot usefully break on —
//!   and a breakpoint there fires on the way in, before the interesting
//!   state exists. Those are rejected, not offered.
//! * **Which location wins depends on the runner.** libtest prints
//!   exactly one panic line per failure, before its message, so the FIRST
//!   is the site — taking the last would let a test asserting on panic
//!   TEXT hand us a location out of its own diff. pytest and jest nest
//!   their frames outward-in, so for those the LAST is the assertion.

use std::path::{Path, PathBuf};

/// A parsed failure location: where the assertion that failed lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureSite {
    /// Path exactly as the runner printed it — relative to the workspace
    /// root for cargo and pytest, absolute for some jest reporters.
    pub file: PathBuf,
    /// 1-based line, as every runner reports it and as a breakpoint wants.
    pub line: u32,
}

impl FailureSite {
    /// The site as an absolute path under `root`, if the file exists. A
    /// location naming a file that is not there (a stale path, a container
    /// path from a remote run) yields `None` rather than a breakpoint the
    /// adapter would silently drop.
    pub fn resolve(&self, root: &Path) -> Option<(PathBuf, u32)> {
        // A `..` component would resolve outside the workspace; a runner
        // does not print one, so its presence means the path is not what
        // it appears to be.
        if self
            .file
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return None;
        }
        let abs = if self.file.is_absolute() {
            self.file.clone()
        } else {
            root.join(&self.file)
        };
        abs.is_file().then_some((abs, self.line))
    }
}

/// Whether `path` is somewhere a breakpoint would help. A dependency's
/// source or the standard library is not: the user cannot fix it there,
/// and stopping inside it buries the frame they wanted.
fn is_user_code(path: &str) -> bool {
    // Windows separators first: a `\node_modules\` path is as foreign as
    // its POSIX twin, and a slash-anchored needle would miss it entirely.
    let norm = path.replace('\\', "/");
    // Component-wise, so a directory the user happened to name `rustc` or
    // `site-packages-notes` is still their own code. A bare relative
    // `node_modules/expect/index.js` — what jest prints under --rootDir —
    // has no leading slash, so anchoring on one would miss it.
    const FOREIGN_DIRS: [&str; 5] = [
        "node_modules",
        "site-packages",
        "dist-packages",
        ".rustup",
        "rustc",
    ];
    let mut comps = norm.split('/').peekable();
    while let Some(c) = comps.next() {
        if FOREIGN_DIRS.contains(&c) {
            return false;
        }
        // `.cargo/registry` and `.cargo/git` only as a PAIR: a user
        // directory called `.cargo` holding their own sources is theirs.
        if c == ".cargo" && matches!(comps.peek(), Some(&"registry") | Some(&"git")) {
            return false;
        }
        // The interpreter's own standard library: `lib/python3.11/...`,
        // as a PAIR so a user's `lib/` or a project called `python3-shim`
        // is untouched.
        if c == "lib" && comps.peek().is_some_and(|n| n.starts_with("python3")) {
            return false;
        }
    }
    true
}

/// Parse a `file:line` pair out of `text`, rejecting foreign code. Accepts
/// a trailing `:column`, which every runner may or may not print.
///
/// A candidate that is prose rather than a path is refused here: a runner
/// prints a bare path, so whitespace or a quote inside it means the line
/// was matched by accident and the "path" is a sentence fragment.
fn site_from(file: &str, line: &str) -> Option<FailureSite> {
    let file = file.trim();
    if file.is_empty()
        || file.contains(char::is_whitespace)
        || file.contains('"')
        || file.contains('\'')
        || !is_user_code(file)
    {
        return None;
    }
    let line = line.trim();
    // `+5` and `007` parse as numbers but no runner prints either: the
    // field is not a line number and the match is spurious.
    if line.is_empty() || !line.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let line: u32 = line.parse().ok()?;
    // Line 0 is not a line: a runner printing it means it did not know.
    if line == 0 {
        return None;
    }
    Some(FailureSite {
        file: PathBuf::from(file),
        line,
    })
}

/// libtest's panic line: `thread 'x' panicked at src/lib.rs:42:5:`, with
/// the older `thread 'x' panicked at 'msg', src/lib.rs:42:5` form also
/// accepted, since a user's toolchain may predate the 2023 change.
fn parse_rust(line: &str) -> Option<FailureSite> {
    // Every libtest panic line opens `thread '<name>' panicked at`. A line
    // that merely CONTAINS the phrase is quoted data — a test asserting on
    // panic text, printed before or after the real failure — and the two
    // guards below do not catch an unquoted decoy on their own.
    if !line.trim_start().starts_with("thread '") {
        return None;
    }
    let rest = line.split_once(" panicked at ")?.1;
    // New form: the location runs to the trailing colon. Old form: the
    // location follows the quoted message.
    let loc = match rest.rsplit_once("', ") {
        Some((_, after)) => after,
        None => rest,
    };
    // `strip_suffix`, not `trim_end_matches`: libtest prints exactly one
    // trailing colon, and stripping a run of them would let `a.rs:42::::`
    // parse as a location.
    let loc = loc.trim();
    let loc = loc.strip_suffix(':').unwrap_or(loc);
    // Guard the WHOLE location before splitting. Checking only the file
    // field afterwards let a quoted decoy through: `rsplitn` consumed the
    // closing quote as the "column", leaving a quote-free file field that
    // passed every test — while still carrying a colon no real path from
    // this split ever has.
    if loc.contains('"') || loc.contains('\'') {
        return None;
    }
    let mut parts = loc.rsplitn(3, ':');
    let last = parts.next()?;
    let mid = parts.next()?;
    let head = parts.next();
    match head {
        // file:line:col — the file field cannot itself hold a colon here,
        // so one means the split landed inside something that is not a
        // location at all.
        Some(file) if !file.contains(':') => site_from(file, mid),
        Some(_) => None,
        // file:line
        None => site_from(mid, last),
    }
}

/// pytest's traceback frames: `path/to/test_x.py:42: AssertionError`, and
/// the `E   assert ...` marker's own `file:line: in func` frames.
fn parse_pytest(line: &str) -> Option<FailureSite> {
    let trimmed = line.trim();
    // `tests/test_a.py:12: AssertionError` — a frame line ends with the
    // exception name after the colon.
    let (loc, tail) = trimmed.rsplit_once(": ")?;
    if tail.is_empty() || tail.starts_with(' ') {
        return None;
    }
    let (file, num) = loc.rsplit_once(':')?;
    if !file.ends_with(".py") {
        return None;
    }
    site_from(file, num)
}

/// jest / vitest stack frames: `at Object.<anonymous> (src/a.test.ts:12:9)`
/// and the bare `src/a.test.ts:12:9` form some reporters print.
///
/// Anchored deliberately. An earlier version accepted ANY line ending
/// `:N:M` and treated the prefix as a filename, which made it a catch-all
/// for everything the other parsers rejected — including panic lines
/// naming a dependency, whose foreign path was then laundered into an
/// accepted "file" because it was no longer being read as a path.
fn parse_js(line: &str) -> Option<FailureSite> {
    let trimmed = line.trim();
    let inner = match (trimmed.rfind('('), trimmed.rfind(')')) {
        (Some(o), Some(c)) if c > o => &trimmed[o + 1..c],
        // A bare frame is the whole line, optionally with jest's `at `.
        _ => match trimmed.strip_prefix("at ") {
            Some(rest) => rest,
            // Only a line that IS a frame, not one that ends like one.
            None if !trimmed.contains(char::is_whitespace) => trimmed,
            None => return None,
        },
    };
    let inner = inner.trim();
    let inner = inner.strip_prefix("file://").unwrap_or(inner);
    // Both a line AND a column: a frame always carries both, and requiring
    // the pair is what stops a bare `file:line` elsewhere being read here.
    let mut parts = inner.rsplitn(3, ':');
    let col = parts.next()?;
    let num = parts.next()?;
    let file = parts.next()?;
    if !col.chars().all(|c| c.is_ascii_digit()) || col.is_empty() {
        return None;
    }
    // A source file has an extension; a `node:internal/...` pseudo-frame
    // and a prose fragment do not.
    let stem = file.rsplit(['/', '\\']).next().unwrap_or(file);
    if !stem.contains('.') {
        return None;
    }
    site_from(file, num)
}

/// Whether `line` is a runner's BANNER opening the failure block for the
/// test `name` (or its leaf).
///
/// Matching on a banner rather than on any mention is what stops the two
/// ways the scan otherwise goes wrong: libtest reprints every failing test
/// name in a trailing `failures:` summary, so "the last line mentioning
/// the name" is the summary entry and the block after it holds no panic
/// line at all; and a name that is a PREFIX of another test's name
/// (`adds` against `adds_two`) matches the wrong block in both
/// directions. The name is compared whole, against the banner's own
/// captured name.
pub fn is_failure_banner(line: &str, name: &str) -> bool {
    let leaf = super::leaf_name(name);
    let t = line.trim();
    // libtest: `---- tests::adds stdout ----`
    if let Some(rest) = t.strip_prefix("---- ")
        && let Some(named) = rest.split_whitespace().next()
    {
        // Compare whole names, and the banner's own LEAF against a leaf
        // the caller passed: `adds` must match `---- tests::adds ----`
        // but never `---- tests::adds_two ----`.
        let named_leaf = super::leaf_name(named);
        return named == name || (name == leaf && named_leaf == leaf);
    }
    // pytest: `___ test_adds ___` / `=== FAILURES ===` sections name the
    // test between underscore runs.
    let stripped = t.trim_matches(['_', '=', ' ']);
    if (t.starts_with('_') || t.starts_with('=')) && !stripped.is_empty() {
        // pytest prints `TestClass.test_adds` for class-based tests (a
        // DOT), `TestClass::test_adds` in a node id, or a bare function
        // name. Split only before `[` so colons or dots inside a parametrize
        // suffix (`test_parse_sku[food::12]`, `test_x[1.5]`) stay intact.
        let head_end = stripped.find('[').unwrap_or(stripped.len());
        let named = stripped[..head_end]
            .rfind(['.', ':'])
            .and_then(|i| stripped.get(i + 1..))
            .filter(|s| !s.is_empty())
            .unwrap_or(stripped);
        return stripped == name || named == leaf;
    }
    // jest / vitest: `● suite › test name` or `FAIL src/a.test.ts > name`
    if let Some(rest) = t.strip_prefix('\u{25cf}') {
        // Split on jest's own separator only. Splitting on `>` too broke
        // any test whose TITLE contains one (`handles a > b`), which is
        // ordinary in a comparison suite.
        let named = rest.rsplit('\u{203a}').next().unwrap_or(rest).trim();
        return named == name || named == leaf;
    }
    // jest/vitest also print `FAIL src/a.test.ts > name` and vitest's `x`.
    for prefix in ["FAIL ", "\u{d7} "] {
        if let Some(rest) = t.strip_prefix(prefix) {
            // The real separator only, for the same reason as the arm
            // above: a title containing `>` is ordinary.
            let named = rest.rsplit('\u{203a}').next().unwrap_or(rest).trim();
            return named == name || named == leaf;
        }
    }
    // `go test` prints `--- FAIL: TestName (0.00s)`.
    if let Some(rest) = t.strip_prefix("--- FAIL:")
        && let Some(named) = rest.split_whitespace().next()
    {
        return named == name || named == leaf;
    }
    false
}

/// Details of a failure in this invocation. Resolve paths on the worker,
/// once, before publishing them to the editor or the Problems panel.
#[derive(Clone, Debug)]
pub struct Failure {
    pub reason: String,
    pub site: Option<(PathBuf, u32)>,
}

impl Failure {
    /// A structured Jest or Vitest report can contain free-form error
    /// messages in addition to the familiar assertion formats.
    pub fn javascript(root: &Path, text: &str) -> Option<Self> {
        let text = &text[..text.floor_char_boundary(16 * 1024)];
        let detail = Self::read(root, text);
        if detail.as_ref().is_some_and(|d| d.reason != "Test failed") {
            return detail;
        }
        let clean = strip_ansi(text);
        let first = clean.lines().map(str::trim).find(|l| !l.is_empty())?;
        Some(Self {
            reason: first[..first.floor_char_boundary(240)].to_string(),
            site: detail.and_then(|d| d.site),
        })
    }

    pub fn read(root: &Path, text: &str) -> Option<Self> {
        let clean = strip_ansi(text);
        let site = failure_site(&clean)
            .and_then(|site| site.resolve(root))
            .filter(|(path, _)| {
                // A test controls its output. Never follow a printed absolute
                // path or a symlink outside the project when opening a failure.
                path.canonicalize()
                    .ok()
                    .zip(root.canonicalize().ok())
                    .is_some_and(|(file, base)| file.starts_with(base))
            });
        let reason = failure_reason(&clean)
            .or_else(|| site.as_ref().map(|_| String::from("Test failed")))?;
        Some(Self { reason, site })
    }
}

/// Cargo and pytest print failures in a section after the verdicts.
/// Vitest prints a TAP diagnostic block immediately after each failed row.
/// Keep only the current block, bounded even for very verbose assertions.
#[derive(Default)]
pub struct FailureLog {
    names: std::collections::HashMap<String, Option<String>>,
    current: Option<(String, String)>,
}

impl FailureLog {
    pub fn failed(&mut self, name: &str, tap: bool) {
        if tap {
            self.current = Some((name.to_owned(), String::new()));
            return;
        }
        // pytest's banner omits the file and uses dots for classes.
        // Decline ambiguous matches instead of assigning the same traceback
        // to two same-named tests from different files.
        let key = match name.split_once("::") {
            Some((file, rest)) if file.ends_with(".py") => {
                let (head, params) = rest.split_at(rest.find('[').unwrap_or(rest.len()));
                format!("{}{params}", head.replace("::", "."))
            }
            _ => name.to_owned(),
        };
        self.names
            .entry(key)
            .and_modify(|existing| {
                if existing.as_deref() != Some(name) {
                    *existing = None;
                }
            })
            .or_insert_with(|| Some(name.to_owned()));
    }

    pub fn line(&mut self, root: &Path, line: &str) -> Option<(String, Failure)> {
        if self.current.is_none() && self.names.is_empty() {
            return None;
        }
        let t = line.trim();
        let banner = t
            .strip_prefix("---- ")
            .and_then(|s| s.strip_suffix(" stdout ----"))
            .or_else(|| t.starts_with("___").then(|| t.trim_matches('_').trim()));
        if banner.is_some()
            || matches!(t, "failures:" | "...")
            || t.starts_with("test result:")
            || t.starts_with("===")
            || t.starts_with("ok ")
            || t.starts_with("not ok ")
        {
            let done = self.finish(root);
            if let Some(Some(name)) = banner.and_then(|key| self.names.get(key)) {
                self.current = Some((name.clone(), String::new()));
            }
            return done;
        }
        if let Some((_, block)) = &mut self.current {
            let remaining = (16 * 1024usize).saturating_sub(block.len());
            if remaining > 1 {
                block.push_str(&line[..line.floor_char_boundary(remaining - 1)]);
                block.push('\n');
            }
        }
        None
    }

    pub fn finish(&mut self, root: &Path) -> Option<(String, Failure)> {
        let (name, block) = self.current.take()?;
        Failure::read(root, &block).map(|failure| (name, failure))
    }
}

/// Strip ANSI CSI SGR sequences (e.g. `\x1b[31m`) so runner colors do not
/// leak into diagnostics, status lines, or tree summaries (#982).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else if c == '\x1b' && chars.peek() == Some(&']') {
            chars.next();
            while let Some(ch) = chars.next() {
                if ch == '\x07' || (ch == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        } else if !c.is_control() || matches!(c, '\n' | '\t') {
            out.push(c);
        }
    }
    out
}

/// Extract a concise, human-readable failure reason from a single failing
/// test's runner output block (#982): Cargo/libtest panic messages, pytest `E`
/// assertion lines, Jest/Vitest `AssertionError`/`Expected`/`Received` lines,
/// or `go test` failure lines.
fn failure_reason(block: &str) -> Option<String> {
    let lines: Vec<&str> = block.lines().collect();
    let mut parts: Vec<String> = Vec::new();

    // 1. Cargo / libtest panic block.
    if let Some(pidx) = lines
        .iter()
        .position(|l| l.trim_start().starts_with("thread '") && l.contains(" panicked at "))
    {
        let pline = lines[pidx];
        if let Some((_, rest)) = pline.split_once(" panicked at ")
            && let Some(quoted) = rest.strip_prefix('\'')
            && let Some((msg, _)) = quoted.rsplit_once("', ")
        {
            let m = msg.trim();
            if !m.is_empty() {
                parts.push(m.to_string());
            }
        }
        for line in lines.iter().skip(pidx + 1) {
            let t = line.trim();
            if t.is_empty() {
                if !parts.is_empty() {
                    break;
                }
                continue;
            }
            if t.starts_with("note: run with")
                || t.starts_with("stack backtrace:")
                || t == "failures:"
                || t.starts_with("test result:")
            {
                break;
            }
            parts.push(t.to_string());
            if parts.len() >= 3 {
                break;
            }
        }
    }

    // 2. pytest `E   ...` assertion lines.
    if parts.is_empty() {
        for line in &lines {
            if let Some(rest) = line
                .strip_prefix("E   ")
                .or_else(|| line.strip_prefix("E\t"))
            {
                let t = rest.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                    if parts.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }

    // 3. Jest / Vitest error / assertion lines.
    if parts.is_empty() {
        for line in &lines {
            let t = line.trim();
            if t.starts_with("AssertionError:")
                || t.starts_with("Error:")
                || t.starts_with("TypeError:")
                || t.starts_with("ReferenceError:")
                || t.starts_with("Expected:")
                || t.starts_with("Received:")
                || t.starts_with("expect(")
            {
                parts.push(t.to_string());
                if parts.len() >= 3 {
                    break;
                }
            }
        }
    }

    // Go test and Vitest TAP output, plus unstructured Jest assertions.
    if parts.is_empty() {
        for line in &lines {
            let t = line.trim();
            if let Some((_, message)) = go_frame(t) {
                parts.push(message.to_owned());
            } else if let Some(message) = t.strip_prefix("message:") {
                parts.push(message.trim().trim_matches(['\'', '"']).to_owned());
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut joined = parts.join(" | ").replace('\t', " ");
    joined.truncate(joined.floor_char_boundary(240));
    Some(joined)
}

fn go_frame(line: &str) -> Option<(FailureSite, &str)> {
    let (location, msg) = line.trim().split_once(": ")?;
    let (file, number) = location.rsplit_once(':')?;
    if !file.ends_with(".go") || msg.is_empty() {
        return None;
    }
    Some((site_from(file, number)?, msg))
}

/// The failure location from a runner's output, or `None` when it named
/// none in the user's own code.
///
/// libtest prints exactly ONE panic line per failure, before its message,
/// so the FIRST panic line is the site — taking the last would let a test
/// that asserts on panic TEXT (an ordinary thing to do: error formatting,
/// log output) hand us a location out of its own assertion diff. pytest
/// and jest genuinely nest their frames outward-in, so for those the last
/// match is the assertion. Hence: a panic line wins outright and early;
/// otherwise the last frame wins.
pub fn failure_site(output: &str) -> Option<FailureSite> {
    let mut frame = None;
    for line in output.lines() {
        if let Some(site) = parse_rust(line) {
            return Some(site);
        }
        if let Some(site) = parse_pytest(line)
            .or_else(|| parse_js(line))
            .or_else(|| go_frame(line).map(|(s, _)| s))
        {
            frame = Some(site);
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(f: &str, l: u32) -> Option<FailureSite> {
        Some(FailureSite {
            file: PathBuf::from(f),
            line: l,
        })
    }

    /// libtest, both the current and the pre-2023 panic shapes.
    #[test]
    fn rust_panic_lines_yield_the_assertion_site() {
        assert_eq!(
            failure_site("thread 'tests::adds' panicked at src/lib.rs:42:5:\nassertion failed"),
            site("src/lib.rs", 42)
        );
        // The older form, with the message inline before the location.
        assert_eq!(
            failure_site("thread 'main' panicked at 'assertion failed: x', src/a.rs:7:9"),
            site("src/a.rs", 7)
        );
        // No column.
        assert_eq!(
            failure_site("thread 'x' panicked at src/b.rs:3:"),
            site("src/b.rs", 3)
        );
    }

    /// pytest names the frame and the exception; the LAST frame is the
    /// assertion, not the helper that called it.
    #[test]
    fn pytest_tracebacks_take_the_innermost_frame() {
        let out = "\
tests/test_math.py:8: in test_adds
    helper()
tests/helpers.py:3: in helper
    assert 1 == 2
tests/helpers.py:3: AssertionError";
        assert_eq!(failure_site(out), site("tests/helpers.py", 3));
    }

    /// jest and vitest print bracketed stack frames.
    #[test]
    fn js_stack_frames_yield_the_last_user_frame() {
        let out = "\
    at Object.<anonymous> (src/sum.test.ts:12:9)
    at processTicksAndRejections (node:internal/process/task_queues:95:5)";
        // The node: internal frame has no path separator we accept, so the
        // user's own frame is what survives.
        assert_eq!(failure_site(out), site("src/sum.test.ts", 12));
        assert_eq!(failure_site("src/a.test.js:4:1"), site("src/a.test.js", 4));
    }

    /// The parsers must reject prose. An earlier version accepted any line
    /// ending `:N:M` as a jest frame, which made it a catch-all for
    /// everything the other parsers rejected — laundering a dependency's
    /// path into an accepted "file" because it was no longer read as one.
    #[test]
    fn prose_is_not_a_stack_frame() {
        for line in [
            // A Windows panic line: `rsplitn` on ':' would split the drive.
            r"thread 'x' panicked at C:\src\lib.rs:42:",
            // The same, naming a dependency — the laundering case.
            r"thread 'x' panicked at C:\Users\me\.cargo\registry\src\s\lib.rs:9:",
            // Overflow and negatives must not survive as part of a path.
            "thread 'x' panicked at src/a.rs:4294967296:1:",
            "thread 'x' panicked at src/a.rs:-5:1:",
            // A compile warning's arrow marker is not a frame.
            "  --> src/helper.rs:77:4",
            // A sentence that happens to end in numbers.
            "note: expected 3 items, found 2:1:1",
        ] {
            let got = failure_site(line);
            assert!(
                got.is_none(),
                "prose must not parse as a frame: {line:?} -> {got:?}"
            );
        }
        // The control: a real frame still parses, so the tightening did
        // not simply reject everything.
        assert_eq!(
            failure_site("    at f (src/a.test.ts:12:9)"),
            site("src/a.test.ts", 12)
        );
    }

    /// A test asserting on panic TEXT (error formatting, log output) prints
    /// locations inside its own diff. libtest prints exactly one panic line
    /// per failure, first, so the site is the first — taking the last hands
    /// the debugger a location out of the assertion's data.
    #[test]
    fn a_location_quoted_in_an_assertion_does_not_win() {
        let out = "\
thread 'tests::formats' panicked at src/render.rs:88:9:
assertion `left == right` failed
  left: \"thread 'w' panicked at /etc/passwd.rs:1:1:\"
 right: \"thread 'w' panicked at src/other.rs:2:2:\"";
        assert_eq!(failure_site(out), site("src/render.rs", 88));
    }

    /// A decoy with NO quote at all — `expected panicked at src/x.rs:5:1`
    /// — is caught by neither the quote guard nor the colon guard, only by
    /// the `thread '` anchor. Pinned separately so the anchor cannot be
    /// removed as redundant.
    #[test]
    fn an_unquoted_decoy_is_rejected_by_the_thread_anchor() {
        assert_eq!(
            failure_site("  expected panicked at src/decoy.rs:5:1"),
            None
        );
        assert_eq!(failure_site("note: it panicked at src/decoy.rs:5:1:"), None);
        // The control: a real panic line still parses, so the anchor did
        // not simply reject everything.
        assert_eq!(
            failure_site("thread 'tests::a' panicked at src/lib.rs:9:1:"),
            site("src/lib.rs", 9)
        );
    }

    /// A decoy printed BEFORE the real panic must not win either. The
    /// first-wins rule fixed the decoy-after case and opened this one:
    /// any test that prints to stdout before failing (a logging test, a
    /// snapshot test) can reach it.
    #[test]
    fn a_quoted_location_loses_from_either_side() {
        // Decoy first, real panic after.
        let out = "\
running 1 test
  saw: \"thread 'w' panicked at src/decoy.rs:1:1:\"
thread 'tests::logs' panicked at src/render.rs:88:9:
assertion failed";
        assert_eq!(failure_site(out), site("src/render.rs", 88));

        // Decoy only, with no real panic at all: nothing is offered.
        let only = "  left: \"thread 'w' panicked at src/decoy.rs:5:1:\"";
        assert_eq!(failure_site(only), None);

        // And the original direction still holds.
        let after = "\
thread 'tests::formats' panicked at src/render.rs:88:9:
  right: \"thread 'w' panicked at src/other.rs:2:2:\"";
        assert_eq!(failure_site(after), site("src/render.rs", 88));
    }

    /// Banners, not mentions: libtest reprints every failing name in its
    /// trailing summary, and a name that is a PREFIX of another test's
    /// must not match its block.
    #[test]
    fn banners_identify_a_block_by_its_whole_name() {
        assert!(is_failure_banner(
            "---- tests::adds stdout ----",
            "tests::adds"
        ));
        assert!(is_failure_banner("---- tests::adds stdout ----", "adds"));
        assert!(
            !is_failure_banner("---- tests::adds_two stdout ----", "tests::adds"),
            "a prefix of another test's name is not this test's banner"
        );
        assert!(
            !is_failure_banner("    tests::adds", "tests::adds"),
            "the trailing summary entry is not a banner"
        );
        assert!(
            !is_failure_banner("test tests::adds ... FAILED", "tests::adds"),
            "nor is the run line"
        );
        // pytest and jest shapes.
        assert!(is_failure_banner("____ test_adds ____", "test_adds"));
        // Class-based pytest prints a DOT, and is entirely idiomatic.
        assert!(is_failure_banner(
            "____ TestMath.test_adds ____",
            "tests/test_a.py::TestMath::test_adds"
        ));
        assert!(is_failure_banner(
            "____ TestMath.test_adds ____",
            "test_adds"
        ));
        assert!(!is_failure_banner(
            "____ TestMath.test_other ____",
            "test_adds"
        ));
        // A vitest title containing `>` is ordinary in a comparison suite.
        assert!(is_failure_banner(
            "\u{25cf} sum \u{203a} handles a > b",
            "handles a > b"
        ));
        assert!(is_failure_banner(
            "FAIL src/sum.test.ts \u{203a} adds",
            "adds"
        ));
        // The shapes that regressed silently once: a `>` in the TITLE must
        // survive all three, not just the bullet form.
        assert!(is_failure_banner(
            "FAIL src/a.test.ts \u{203a} handles a > b",
            "handles a > b"
        ));
        assert!(is_failure_banner(
            "\u{d7} sum \u{203a} handles a > b",
            "handles a > b"
        ));
        assert!(is_failure_banner(
            "\u{25cf} suite \u{203a} test_adds",
            "test_adds"
        ));
        assert!(!is_failure_banner("____ test_adds_two ____", "test_adds"));
        // Colons or dots inside pytest parametrize brackets stay part of the leaf.
        assert!(is_failure_banner(
            "____ test_parse_sku[food::12] ____",
            "tests/unit/test_pricing.py::test_parse_sku[food::12]"
        ));
        assert!(is_failure_banner(
            "____ TestPricing.test_parse_sku[food::12] ____",
            "tests/unit/test_pricing.py::TestPricing::test_parse_sku[food::12]"
        ));
    }

    /// A location the user cannot act on is worse than none: a breakpoint
    /// in a dependency fires on the way in, before the interesting state.
    #[test]
    fn foreign_code_is_rejected_rather_than_offered() {
        for line in [
            "thread 'x' panicked at /Users/me/.cargo/registry/src/serde-1.0/lib.rs:9:1:",
            "thread 'x' panicked at /rustc/abc123/library/core/src/option.rs:1:1:",
            "  at expect (/w/node_modules/expect/build/index.js:2:3)",
            "/usr/lib/python3.11/unittest/case.py:12: AssertionError",
        ] {
            assert_eq!(failure_site(line), None, "must reject: {line}");
        }
        // A test whose own path merely mentions a foreign-looking name is
        // still the user's code.
        assert_eq!(
            failure_site("thread 'x' panicked at src/node_modules_test.rs:5:1:"),
            site("src/node_modules_test.rs", 5)
        );
    }

    /// Output with no location at all, and shapes that must not be
    /// mistaken for one.
    #[test]
    fn output_without_a_usable_location_yields_none() {
        for text in [
            "",
            "test tests::adds ... FAILED",
            "assertion `left == right` failed",
            "thread 'x' panicked at src/lib.rs:0:0:",
            "note: run with `RUST_BACKTRACE=1`",
            "warning: unused variable: `x`",
        ] {
            assert_eq!(failure_site(text), None, "must not match: {text:?}");
        }
    }

    /// Resolution is against the workspace, and a path that is not there
    /// yields nothing rather than a breakpoint the adapter would drop.
    #[test]
    fn resolving_requires_the_file_to_exist() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let f = dir.path().join("src/lib.rs");
        std::fs::write(&f, "fn main() {}\n").unwrap();

        let s = FailureSite {
            file: PathBuf::from("src/lib.rs"),
            line: 42,
        };
        assert_eq!(s.resolve(dir.path()), Some((f.clone(), 42)));

        let missing = FailureSite {
            file: PathBuf::from("src/nope.rs"),
            line: 1,
        };
        assert_eq!(missing.resolve(dir.path()), None);

        // An absolute path is taken as-is rather than joined to the root.
        let abs = FailureSite {
            file: f.clone(),
            line: 3,
        };
        assert_eq!(abs.resolve(Path::new("/elsewhere")), Some((f, 3)));
    }

    #[test]
    fn failure_log_keeps_suites_separate_and_refuses_ambiguous_pytest_banners() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut log = FailureLog::default();
        for name in ["a::adds", "b::adds", "one.py::test_x", "two.py::test_x"] {
            log.failed(name, false);
        }
        log.line(root, "---- a::adds stdout ----");
        log.line(root, "thread 'a::adds' panicked at src/lib.rs:10:1:");
        log.line(root, "\x1b[31mmismatch α\x1b[0m");
        let (name, a) = log.line(root, "---- b::adds stdout ----").unwrap();
        assert_eq!(name, "a::adds");
        assert_eq!(a.reason, "mismatch α");
        log.line(root, "thread 'b::adds' panicked at src/lib.rs:30:1:");
        log.line(root, "different failure");
        assert_eq!(
            log.line(root, "failures:").unwrap().1.reason,
            "different failure"
        );
        log.line(root, "___ test_x ___");
        log.line(root, "E   assert wrong");
        assert!(log.finish(root).is_none());

        log.failed("src/a.test.ts::passes", true);
        log.line(root, "    message: 'expected 4 to equal 5'");
        assert_eq!(
            log.line(root, "  ...").unwrap().1.reason,
            "expected 4 to equal 5"
        );
    }

    #[test]
    fn failure_details_never_open_files_outside_the_test_root() {
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("foreign.rs");
        std::fs::write(&file, "foreign").unwrap();
        let failure = Failure::read(
            project.path(),
            &format!("thread 'x' panicked at {}:4:1:\nno", file.display()),
        )
        .unwrap();
        assert!(failure.site.is_none());
        assert_eq!(failure.reason, "no");
    }

    /// Reasons come from the matching assertion, without terminal escapes.
    #[test]
    fn failure_reason_extracts_messages_across_runners() {
        let cargo_lines = [
            "---- tests::adds_wrong stdout ----",
            "thread 'tests::adds_wrong' panicked at src/lib.rs:20:9:",
            "assertion `left == right` failed: math is broken",
            "  left: 4",
            " right: 5",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
            "",
            "failures:",
            "    tests::adds_wrong",
        ];
        let block = cargo_lines.join("\n");
        assert_eq!(
            failure_reason(&block).as_deref(),
            Some("assertion `left == right` failed: math is broken | left: 4 | right: 5")
        );
        assert_eq!(failure_site(&block), site("src/lib.rs", 20));

        let pytest_lines = [
            "_____________ test_adds _____________",
            "    def test_adds():",
            ">       assert 2 + 2 == 5",
            "E       assert 4 == 5",
            "tests/test_math.py:4: AssertionError",
        ];
        let pblock = pytest_lines.join("\n");
        assert_eq!(failure_reason(&pblock).as_deref(), Some("assert 4 == 5"));

        let js_lines = [
            "● math › adds",
            "    AssertionError: expected 4 to deeply equal 5",
            "    Expected: 5",
            "    Received: 4",
        ];
        let jblock = js_lines.join("\n");
        assert_eq!(
            failure_reason(&jblock).as_deref(),
            Some("AssertionError: expected 4 to deeply equal 5 | Expected: 5 | Received: 4")
        );

        let go_lines = [
            "--- FAIL: TestAdds (0.00s)",
            "    math_test.go:14: got 4, want 5",
        ];
        let gblock = go_lines.join("\n");
        assert_eq!(failure_reason(&gblock).as_deref(), Some("got 4, want 5"));
    }
}

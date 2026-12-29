//! The search engine's own tests, moved beside it from the Search view's (#2062).

use super::*;
use std::fs;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn write(p: &Path, s: &str) {
    fs::write(p, s).unwrap();
}

fn regex_opts() -> SearchOpts {
    SearchOpts {
        use_regex: true,
        ..SearchOpts::default()
    }
}

fn hit_lines(content: &str, query: &str, opts: SearchOpts) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    collect_matches_in_text(Path::new("a.py"), content, query, opts, &mut hits);
    hits.into_iter().map(|h| (h.line_no, h.line_text)).collect()
}

fn highlighted(hit: &SearchHit, query: &str, opts: SearchOpts) -> Vec<String> {
    split_for_highlight(&hit.line_text, as_typed(query), opts)
        .into_iter()
        .filter(|(_, m)| *m)
        .map(|(t, _)| t)
        .collect()
}

/// #1648's repro: a git repo with `SECRET_TOKEN` in a source file, in
/// dotfiles and under a dot-directory, and in gitignored copies.
fn dotfile_repo() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let ok = crate::test_git::test_git_command()
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".github/workflows")).unwrap();
    fs::create_dir_all(root.join("node_modules/x")).unwrap();
    write(&root.join(".gitignore"), "node_modules/\n*.log\n");
    write(&root.join("src/app.js"), "const SECRET_TOKEN = 1;\n");
    write(&root.join(".env"), "SECRET_TOKEN=abc\n");
    write(&root.join(".github/workflows/ci.yml"), "SECRET_TOKEN\n");
    write(&root.join("node_modules/x/index.js"), "SECRET_TOKEN\n");
    write(&root.join("debug.log"), "SECRET_TOKEN\n");
    write(&root.join(".git/SECRET_TOKEN_NOTE"), "SECRET_TOKEN\n");
    tmp
}

fn hit_paths(root: &Path, query: &str) -> Vec<String> {
    let mut paths: Vec<String> = search_workspace(root, query, SearchOpts::default())
        .into_iter()
        .map(|h| {
            h.path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    paths.sort();
    paths
}

/// Search run `run` for `query` with the default options.
fn query_request(run: u64, query: &str) -> SearchRequest {
    SearchRequest::Query {
        run,
        query: query.into(),
        opts: SearchOpts::default(),
    }
}

/// The events up to the first `Done`: the run the last event was for, the
/// hits, and whether the `Done` came.
fn collect_until_done(
    rx: &Receiver<SearchEvent>,
    deadline: Duration,
) -> (Option<u64>, Vec<SearchHit>, bool) {
    let until = Instant::now() + deadline;
    let mut last_run: Option<u64> = None;
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut saw_done = false;
    while Instant::now() < until {
        let remaining = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining.max(Duration::from_millis(50))) {
            Ok(SearchEvent::Hits(run, batch)) => {
                last_run = Some(run);
                hits.extend(batch);
            }
            Ok(SearchEvent::Done(run)) => {
                last_run = Some(run);
                saw_done = true;
                break;
            }
            Ok(
                SearchEvent::Cancelled(run)
                | SearchEvent::Crashed(run)
                | SearchEvent::Truncated(run),
            ) => last_run = Some(run),
            Err(_) => break,
        }
    }
    (last_run, hits, saw_done)
}

fn check_filter(
    label: &str,
    root: &str,
    include: &str,
    exclude: &str,
    allowed: &[&str],
    denied: &[&str],
) -> PathFilter {
    let f = PathFilter::new(include, exclude);
    let root = Path::new(root);
    for p in allowed {
        assert!(f.allows(root, Path::new(p)), "{label}: should allow {p}");
    }
    for p in denied {
        assert!(!f.allows(root, Path::new(p)), "{label}: should deny {p}");
    }
    f
}

/// `collect_matches_in_text` across case-insensitive default, case-sensitive,
/// whole-word, regex, regex+case-sensitive, invalid regex, and overlong-line
/// truncation without an ellipsis.
#[test]
fn collect_matches_modes_and_truncation() {
    let cs = SearchOpts {
        case_sensitive: true,
        ..SearchOpts::default()
    };
    let ww = SearchOpts {
        whole_word: true,
        ..SearchOpts::default()
    };
    let re_cs = SearchOpts {
        case_sensitive: true,
        ..regex_opts()
    };

    let check =
        |label: &str, content: &str, query: &str, opts: SearchOpts, expected: &[(usize, &str)]| {
            let want: Vec<_> = expected.iter().map(|&(l, s)| (l, s.to_string())).collect();
            assert_eq!(hit_lines(content, query, opts), want, "{label}");
        };
    check(
        "default case-insensitive",
        "Hello World\nfoo bar\nHELLO again\nno match here",
        "hello",
        SearchOpts::default(),
        &[(1, "Hello World"), (3, "HELLO again")],
    );
    check(
        "case-sensitive",
        "Hello World\nhello again\nHELLO loud",
        "hello",
        cs,
        &[(2, "hello again")],
    );
    check(
        "whole-word",
        "cat sat\ncategory animal\ncat\nbobcat sleeps",
        "cat",
        ww,
        &[(1, "cat sat"), (3, "cat")],
    );
    check(
        "regex pattern class",
        "let x = 42;\nlet y = abc;\nlet z = 13;\nno number",
        r"\d+",
        regex_opts(),
        &[(1, "let x = 42;"), (3, "let z = 13;")],
    );
    check(
        "regex + case-sensitive",
        "Foo\nfoo\nFOO",
        r"foo",
        re_cs,
        &[(2, "foo")],
    );
    check(
        "invalid regex returns empty",
        "anything\nat all",
        r"[unclosed",
        regex_opts(),
        &[],
    );

    // Overlong lines are cut to MAX_LINE_LEN with no trailing ellipsis.
    let mut out = Vec::new();
    let long_line = "x".repeat(MAX_LINE_LEN + 50) + "needle";
    collect_matches_in_text(
        Path::new("a.txt"),
        &long_line,
        "needle",
        SearchOpts::default(),
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert!(!out[0].line_text.contains('…'));
    assert_eq!(out[0].line_text.chars().count(), MAX_LINE_LEN);
}

/// Leading indent is preserved when a literal or regex match starts inside it
/// so the preview keeps its highlight, and trimmed when the match starts after
/// the indent.
#[test]
fn indent_preservation_keeps_highlight_when_matched_and_trims_otherwise() {
    for (content, query, opts, expected_hl) in [
        (
            "\tleading word\n",
            "\tleading",
            SearchOpts::default(),
            "\tleading",
        ),
        (
            "    spaced out\n",
            "  spaced",
            SearchOpts::default(),
            "  spaced",
        ),
        ("x\n      \n", "   ", SearchOpts::default(), "   "),
        ("    foo()\n", r"^\s+foo", regex_opts(), "    foo"),
    ] {
        let mut out = Vec::new();
        collect_matches_in_text(Path::new("a.txt"), content, query, opts, &mut out);
        assert_eq!(out.len(), 1, "{query:?}");
        assert_eq!(
            highlighted(&out[0], query, opts)
                .first()
                .map(String::as_str),
            Some(expected_hl),
            "{query:?} in {:?}",
            out[0].line_text
        );
    }

    // Negative: matches past the indent still get the compact trimmed preview.
    assert_eq!(
        hit_lines("        let x = 1;\n\t\tx  y\n", "x", SearchOpts::default()),
        [(1, String::from("let x = 1;")), (2, String::from("x  y"))]
    );
    assert_eq!(
        hit_lines("\tif a  b {\n", "  b", SearchOpts::default()),
        [(1, String::from("if a  b {"))]
    );
}

/// `split_for_highlight` across empty/no-match queries, case-insensitive runs,
/// start/end matches, and zero-width regex boundaries.
#[test]
fn split_for_highlight_literal_and_zero_width_regex() {
    let def = SearchOpts::default();
    let check =
        |label: &str, line: &str, needle: &str, opts: SearchOpts, expected: &[(&str, bool)]| {
            let segs = split_for_highlight(line, needle, opts);
            let want: Vec<_> = expected.iter().map(|&(s, m)| (s.to_string(), m)).collect();
            assert_eq!(segs, want, "{label}");
            let joined: String = segs.iter().map(|(s, _)| s.as_str()).collect();
            assert_eq!(joined, line, "{label}: round-trip");
        };
    check(
        "empty needle",
        "hello world",
        "",
        def,
        &[("hello world", false)],
    );
    check(
        "no match",
        "hello world",
        "xyz",
        def,
        &[("hello world", false)],
    );
    check(
        "case-insensitive preserves original case",
        "The Quick brown fox jumps over the QUICK fence",
        "quick",
        def,
        &[
            ("The ", false),
            ("Quick", true),
            (" brown fox jumps over the ", false),
            ("QUICK", true),
            (" fence", false),
        ],
    );
    check(
        "start and end matches",
        "foo bar foo",
        "foo",
        def,
        &[("foo", true), (" bar ", false), ("foo", true)],
    );
    check(
        "zero-width regex does not double text",
        "foo",
        r"\b",
        regex_opts(),
        &[("", true), ("foo", false), ("", true)],
    );
}

/// #1496 & #1552: uncompilable regexes report `Invalid regex: ...`, while
/// valid patterns, literal queries, and empty boxes carry no error.
#[test]
fn query_error_reports_invalid_regex_and_accepts_valid_or_literal() {
    let re = regex_opts();
    assert_eq!(
        query_error("foo(", re).as_deref(),
        Some("Invalid regex: unclosed group")
    );
    let typo = query_error(r"(?<=@)\w+(", re).unwrap();
    assert!(typo.starts_with("Invalid regex: "), "{typo}");

    let whole_word = SearchOpts {
        whole_word: true,
        ..re
    };
    for (label, query, opts) in [
        ("escaped paren", r"foo\(", re),
        ("valid capture group", r"get_(user_\w+)", re),
        ("empty regex box", "", re),
        (
            "literal paren with regex off",
            "foo(",
            SearchOpts::default(),
        ),
        ("whole-word regex", "foo", whole_word),
    ] {
        assert_eq!(query_error(query, opts), None, "{label}");
    }
}

/// #1552: look-ahead, look-behind, and backreferences select the fancy engine
/// only when needed, honour case/whole-word toggles, and stay plain text in
/// literal mode.
#[test]
fn fancy_regex_lookaround_backreferences_and_fallback_selection() {
    let re = regex_opts();
    assert!(matches!(
        compile_matcher(r"\d+ USD", re),
        Ok(SearchMatcher::Fast(_))
    ));
    assert!(matches!(
        compile_matcher(r"\d+ (?!USD)", re),
        Ok(SearchMatcher::Fancy(_))
    ));

    let literal = SearchOpts::default();
    assert!(hit_lines("price: 10 USD\n", "(?!USD)", literal).is_empty());
    assert_eq!(
        hit_lines("odd (?!USD) text\n", "(?!USD)", literal),
        [(1, String::from("odd (?!USD) text"))]
    );

    let cs = SearchOpts {
        case_sensitive: true,
        ..re
    };
    let ww = SearchOpts {
        whole_word: true,
        ..re
    };
    let check =
        |label: &str, text: &str, pat: &str, opts: SearchOpts, expected: &[(usize, &str)]| {
            assert_eq!(query_error(pat, opts), None, "{label}");
            let want: Vec<_> = expected.iter().map(|&(l, s)| (l, s.to_string())).collect();
            assert_eq!(hit_lines(text, pat, opts), want, "{label}");
        };
    check(
        "look-ahead",
        "price: 10 USD\nprice: 20 EUR\n",
        r"\d+ (?!USD)",
        re,
        &[(2, "price: 20 EUR")],
    );
    check(
        "look-behind",
        "to: ada@host\nno at here\n",
        r"(?<=@)\w+",
        re,
        &[(1, "to: ada@host")],
    );
    check(
        "backreference",
        "one two\nsaw the the cat\n",
        r"(\w+) \1",
        re,
        &[(2, "saw the the cat")],
    );
    check(
        "look-behind ci",
        "a@Host\nb@hostname\n",
        r"(?<=@)host",
        re,
        &[(1, "a@Host"), (2, "b@hostname")],
    );
    check(
        "look-behind cs",
        "a@Host\nb@hostname\n",
        r"(?<=@)host",
        cs,
        &[(2, "b@hostname")],
    );
    check(
        "look-behind ww",
        "a@Host\nb@hostname\n",
        r"(?<=@)host",
        ww,
        &[(1, "a@Host")],
    );
}

/// #1552: look-ahead and backreference patterns highlight, count matches,
/// honour punctuation whole-word boundaries, and expand replacements.
#[test]
fn fancy_regex_highlight_counting_and_replace() {
    let re = regex_opts();
    assert_eq!(
        split_for_highlight("10 USD 20 EUR 30 GBP", r"\d+ (?!USD)", re),
        [
            (String::from("10 USD "), false),
            (String::from("20 "), true),
            (String::from("EUR "), false),
            (String::from("30 "), true),
            (String::from("GBP"), false),
        ]
    );
    let mut hits = Vec::new();
    collect_matches_in_text(
        Path::new("a"),
        "10 USD 20 EUR 30 GBP\n",
        r"\d+ (?!USD)",
        re,
        &mut hits,
    );
    assert_eq!(hits[0].matches, 2);

    // Whole-word fancy match starting/ending with punctuation follows (?<!\w)/(?!\w).
    let word = SearchOpts {
        whole_word: true,
        ..re
    };
    let mut word_hits = Vec::new();
    collect_matches_in_text(Path::new("a"), "- \n", "-(?= )", word, &mut word_hits);
    assert_eq!(word_hits.len(), 1);
    assert_eq!(
        split_for_highlight("- ", "-(?= )", word),
        [(String::from("-"), true), (String::from(" "), false)]
    );
    assert_eq!(
        split_for_highlight("a- ", "-(?= )", word),
        [(String::from("a- "), false)]
    );

    assert_eq!(
        replace_in_text("saw the the cat\nok ok\none\n", r"\b(\w+) \1\b", "$1", re),
        Some((String::from("saw the cat\nok\none\n"), 2))
    );
    assert_eq!(
        replace_in_text("price: 10 USD 20 EUR\n", r"(\d+) (?!USD)", "${1}€ ", re),
        Some((String::from("price: 10 USD 20€ EUR\n"), 1))
    );
    assert_eq!(
        expand_replacement("the the", r"(\w+) \1", "[$1]", re),
        "[the]"
    );
}

/// #1251: `PathFilter` include/exclude globs across empty filters, bare globs,
/// comma-separated and brace globs, `./` anchoring, directory globs, invalid
/// globs, and exclude-beats-include precedence.
#[test]
fn path_filter_include_and_exclude_globs() {
    let empty = check_filter(
        "empty filter",
        "/proj",
        "",
        "",
        &["/proj/src/main.rs", "/proj/a/b/c.py"],
        &[],
    );
    assert!(empty.is_empty());

    let bare = check_filter(
        "bare include glob",
        "/proj",
        "*.rs",
        "",
        &["/proj/main.rs", "/proj/src/deep/mod.rs"],
        &["/proj/src/app.py"],
    );
    assert!(!bare.is_empty());

    check_filter(
        "comma-separated includes",
        "/proj",
        "*.rs, *.toml",
        "",
        &["/proj/main.rs", "/proj/Cargo.toml"],
        &["/proj/notes.md"],
    );
    check_filter(
        "include brace glob",
        "/proj",
        "*.{ts,tsx}",
        "",
        &["/proj/src/a.ts", "/proj/src/b.tsx"],
        &["/proj/other/d.js", "/proj/README.md"],
    );
    check_filter(
        "brace glob mixed with plain",
        "/proj",
        "*.md, src/**/*.{js,jsx}",
        "",
        &["/proj/README.md", "/proj/src/ui/app.jsx"],
        &["/proj/lib/app.jsx", "/proj/src/app.ts"],
    );
    check_filter(
        "directory glob relative to root",
        "/proj",
        "src/**",
        "",
        &["/proj/src/a/b.rs"],
        &["/proj/tests/c.rs"],
    );
    check_filter(
        "dot-slash anchors include to root",
        "/ws",
        "./main.rs,./src/**",
        "",
        &["/ws/main.rs", "/ws/src/deep/x.rs"],
        &["/ws/lib/main.rs", "/ws/vendor/src/x.rs"],
    );
    check_filter(
        "bare filename matches at any depth",
        "/ws",
        "main.rs",
        "",
        &["/ws/lib/main.rs"],
        &[],
    );
    check_filter(
        "invalid include allows nothing",
        "/proj",
        "*.{ts",
        "",
        &[],
        &["/proj/src/a.ts", "/proj/README.md"],
    );
    check_filter(
        "exclude drops matching files",
        "/proj",
        "",
        "*.lock",
        &["/proj/main.rs"],
        &["/proj/Cargo.lock"],
    );
    check_filter(
        "exclude brace glob",
        "/proj",
        "",
        "*.{md,js}, target/**",
        &["/proj/src/a.ts"],
        &["/proj/README.md", "/proj/other/d.js", "/proj/target/x.rs"],
    );
    check_filter(
        "invalid exclude hides nothing",
        "/proj",
        "",
        "*.{md",
        &["/proj/README.md", "/proj/src/a.ts"],
        &[],
    );
    check_filter(
        "exclude beats include",
        "/proj",
        "*.rs",
        "target/**",
        &["/proj/src/main.rs"],
        &["/proj/target/debug/build.rs"],
    );
}

/// #958 & #1345: folder globs on include and exclude sides cover their
/// descendants without matching sibling prefixes, file globs, or paths outside
/// the workspace.
#[test]
fn path_filter_folder_include_and_exclude_rules() {
    check_filter(
        "bare included folder",
        "/proj",
        "tests",
        "",
        &["/proj/tests/cli.rs", "/proj/crate/tests/deep/x.rs"],
        &["/proj/src/main.rs", "/proj/tests_old/x.rs"],
    );
    check_filter(
        "nested relative included folder",
        "/proj",
        "src/widgets",
        "",
        &["/proj/src/widgets/search.rs"],
        &["/proj/src/app/mod.rs"],
    );
    check_filter(
        "dot-slash anchored included folder",
        "/proj",
        "./src",
        "",
        &["/proj/src/app/mod.rs"],
        &["/proj/vendor/src/x.rs"],
    );
    check_filter(
        "file glob vs folder and outside-root path",
        "/proj",
        "*.rs, src",
        "",
        &["/proj/a/main.rs"],
        &["/proj/generated.rs/notes.txt", "/home/me/src/elsewhere.txt"],
    );
    check_filter(
        "excluded bare and starred folders",
        "/proj",
        "",
        "**/generated, target",
        &["/proj/generated_stub.py", "/proj/src/targets/x.rs"],
        &[
            "/proj/generated/api_pb2.py",
            "/proj/a/generated/deep/x.py",
            "/proj/target/debug/x.rs",
        ],
    );
    check_filter(
        "excluded relative and bare folders",
        "/proj",
        "",
        "src/widgets, dist",
        &["/proj/src/app/mod.rs"],
        &["/proj/src/widgets/search.rs", "/proj/dist/bundle.js"],
    );
}

/// #1479: `PathFilter::excluding` anchors leading `/` to the workspace root
/// while bare and `**/` globs continue to match at any depth.
#[test]
fn path_filter_excluding_anchors_leading_slash_and_keeps_bare_unanchored() {
    let root = Path::new("/r");
    let check = |glob: &str, excluded: &[&str], kept: &[&str]| {
        let f = PathFilter::excluding(&[String::from(glob)]);
        for p in excluded {
            assert!(f.excludes(root, Path::new(p)), "{glob}: should exclude {p}");
        }
        for p in kept {
            assert!(!f.excludes(root, Path::new(p)), "{glob}: should keep {p}");
        }
    };
    check(
        "/build",
        &["/r/build/out.js", "/r/build"],
        &["/r/scripts/build/release.py", "/r/rebuild/x"],
    );
    check("/*.log", &["/r/app.log"], &["/r/logs/app.log"]);
    check(
        "build",
        &["/r/build/out.js", "/r/scripts/build/release.py"],
        &[],
    );
    check(
        "**/build",
        &["/r/build/out.js", "/r/scripts/build/release.py"],
        &[],
    );
}

/// Workspace search finds matches across files, returns empty for blank/unmatched
/// queries, and skips binary/non-UTF8 files.
#[test]
fn search_workspace_matches_across_files_skips_binary_and_empty_query() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "alpha\nbeta\nbananas\n");
    write(&tmp.path().join("b.rs"), "fn beta() {}\nlet bananas = 1;\n");
    fs::write(tmp.path().join("blob.bin"), [0u8, 159, 146, 150]).unwrap();

    assert_eq!(hit_paths(tmp.path(), "bananas"), ["a.txt", "b.rs"]);
    assert!(search_workspace(tmp.path(), "", SearchOpts::default()).is_empty());
    assert!(search_workspace(tmp.path(), "   ", SearchOpts::default()).is_empty());
}

/// #1175: trailing spaces and space-only queries are searched verbatim.
#[test]
fn search_workspace_honours_trailing_and_space_only_queries() {
    let tmp = TempDir::new().unwrap();
    write(
        &tmp.path().join("app.py"),
        "def run(value):\n    returned = value\n    return value\n",
    );
    write(&tmp.path().join("calc.py"), "total = price  * qty\n");

    let hits = search_workspace(tmp.path(), "return ", SearchOpts::default());
    let lines: Vec<usize> = hits.iter().map(|h| h.line_no).collect();
    assert_eq!(lines, [3]);

    let mut files = hit_paths(tmp.path(), "  ");
    files.dedup();
    assert_eq!(files, ["app.py", "calc.py"]);
}

/// #1648: dotfiles and dot-directories that are not gitignored are searched,
/// while gitignored files and VCS internal stores stay out of the results.
#[test]
fn search_workspace_includes_dotfiles_and_skips_gitignored_and_vcs() {
    let tmp = dotfile_repo();
    for vcs in [".hg", ".svn"] {
        fs::create_dir_all(tmp.path().join(vcs)).unwrap();
        write(&tmp.path().join(vcs).join("store"), "SECRET_TOKEN\n");
    }
    let paths = hit_paths(tmp.path(), "SECRET_TOKEN");
    assert_eq!(paths, [".env", ".github/workflows/ci.yml", "src/app.js"]);
    for skipped in ["node_modules", "debug.log", ".git/", ".hg/", ".svn/"] {
        assert!(
            paths.iter().all(|p| !p.starts_with(skipped)),
            "{skipped} must not be searched: {paths:?}"
        );
    }
    assert!(hit_paths(tmp.path(), "core.bare").is_empty());
}

/// Regression: the workspace search engine surfaces every match with no
/// arbitrary truncation cap.
#[test]
fn search_workspace_returns_every_match_with_no_arbitrary_cap() {
    let tmp = TempDir::new().unwrap();
    for i in 0..5 {
        let many = "needle\n".repeat(100);
        write(&tmp.path().join(format!("f{i}.txt")), &many);
    }
    let hits = search_workspace(tmp.path(), "needle", SearchOpts::default());
    assert_eq!(
        hits.len(),
        500,
        "engine must surface every match - silent truncation is unacceptable"
    );
}

/// `search_workspace_streaming_filtered` applies both include and exclude globs.
#[test]
fn search_streaming_filtered_honours_include_and_exclude_globs() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("keep.rs"), "needle here\n");
    write(&tmp.path().join("other.rs"), "needle here\n");
    write(&tmp.path().join("drop.txt"), "needle here too\n");

    let run = |include: &str, exclude: &str| -> Vec<String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let filter = PathFilter::new(include, exclude);
        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let c2 = collected.clone();
        search_workspace_streaming_filtered(
            tmp.path(),
            "needle",
            SearchOpts::default(),
            &cancel,
            &HashSet::new(),
            &filter,
            move |batch| c2.lock().unwrap().extend(batch),
        );
        let mut names: Vec<String> = Arc::try_unwrap(collected)
            .unwrap()
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };

    assert_eq!(run("*.rs", ""), ["keep.rs", "other.rs"]);
    assert_eq!(run("", "other.rs, *.txt"), ["keep.rs"]);
}

/// The background search worker streams per-file `Hits` batches followed by
/// one `Done` sentinel and short-circuits empty queries with `Done`.
#[test]
fn search_worker_loop_streams_batches_and_handles_empty_query() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "needle\n");
    write(&tmp.path().join("b.txt"), "needle\nneedle\n");
    write(&tmp.path().join("c.txt"), "needle\n");
    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || search_worker_loop(root, q_rx, e_tx));

    q_tx.send(query_request(1, "needle")).unwrap();
    let mut total = 0usize;
    let mut hits_events = 0usize;
    let mut done_events = 0usize;
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        match e_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(SearchEvent::Hits(run, batch)) => {
                assert_eq!(run, 1);
                hits_events += 1;
                total += batch.len();
            }
            Ok(SearchEvent::Done(run)) => {
                assert_eq!(run, 1);
                done_events += 1;
                break;
            }
            Ok(SearchEvent::Cancelled(_) | SearchEvent::Crashed(_) | SearchEvent::Truncated(_))
            | Err(_) => break,
        }
    }
    assert_eq!(total, 4, "every match across all files must arrive");
    assert!(
        hits_events >= 3,
        "expected per-file batches, got {hits_events}"
    );
    assert_eq!(done_events, 1, "exactly one Done sentinel per request");

    q_tx.send(query_request(2, "")).unwrap();
    let (run, hits, done) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert_eq!(run, Some(2));
    assert!(hits.is_empty());
    assert!(done, "empty query still emits a Done sentinel");

    drop(q_tx);
    join.join().unwrap();
}

/// The search worker applies `SetDirtyBuffers` (searching unsaved text and
/// skipping stale disk copies), `SetRoot`, and `SetFilter` to subsequent scans.
#[test]
fn search_worker_loop_applies_dirty_buffers_set_root_and_set_filter() {
    let dir_a = TempDir::new().unwrap();
    let a_path = dir_a.path().join("a.txt");
    write(&a_path, "oldname\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&a_path, dir_a.path().join("alias.txt")).unwrap();
    let dir_b = TempDir::new().unwrap();
    write(&dir_b.path().join("keep.rs"), "the needle is here\n");
    write(&dir_b.path().join("skip.md"), "the needle is here\n");

    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let start_root = dir_a.path().to_path_buf();
    let join = std::thread::spawn(move || search_worker_loop(start_root, q_rx, e_tx));

    q_tx.send(SearchRequest::SetDirtyBuffers(vec![(
        a_path,
        "newname\n".into(),
    )]))
    .unwrap();
    q_tx.send(query_request(1, "newname")).unwrap();
    let (_, hits, done) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert!(done);
    assert_eq!(hits.len(), 1, "the unsaved buffer's new name must be found");
    assert_eq!(hits[0].line_text, "newname");

    q_tx.send(query_request(2, "oldname")).unwrap();
    let (_, stale, done2) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert!(done2);
    assert!(
        stale.is_empty(),
        "the stale on-disk copy of a dirty file must be skipped"
    );

    q_tx.send(SearchRequest::SetDirtyBuffers(Vec::new()))
        .unwrap();
    q_tx.send(SearchRequest::SetRoot(dir_b.path().to_path_buf()))
        .unwrap();
    q_tx.send(query_request(3, "needle")).unwrap();
    let (run3, root_hits, done3) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert_eq!(run3, Some(3));
    assert!(done3);
    assert_eq!(root_hits.len(), 2, "SetRoot must target the new directory");
    assert!(root_hits.iter().all(|h| h.path.starts_with(dir_b.path())));

    q_tx.send(SearchRequest::SetFilter("*.rs".into(), String::new()))
        .unwrap();
    q_tx.send(query_request(4, "needle")).unwrap();
    let (run4, filtered_hits, done4) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert_eq!(run4, Some(4));
    assert!(done4);
    assert_eq!(filtered_hits.len(), 1, "SetFilter must restrict to *.rs");
    assert!(filtered_hits[0].path.ends_with("keep.rs"));

    drop(q_tx);
    join.join().unwrap();
}

/// The search worker coalesces immediate bursts of keystrokes and resets its
/// trailing-edge debounce timer on each keystroke within the quiet window.
#[test]
fn search_worker_loop_coalesces_bursts_and_resets_debounce() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "alpha one beta\nzeta\n");
    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || search_worker_loop(root, q_rx, e_tx));

    // Immediate burst: o -> on -> one runs only run 3.
    q_tx.send(query_request(1, "o")).unwrap();
    q_tx.send(query_request(2, "on")).unwrap();
    q_tx.send(query_request(3, "one")).unwrap();
    let (run, hits, done) = collect_until_done(&e_rx, Duration::from_secs(2));
    assert_eq!(run, Some(3), "coalesce must drop intermediate prefixes");
    assert_eq!(hits.len(), 1);
    assert!(done);

    // Timed burst under SEARCH_DEBOUNCE (200 ms): resets timer so only run 6 fires.
    q_tx.send(query_request(4, "o")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    q_tx.send(query_request(5, "on")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    q_tx.send(query_request(6, "one")).unwrap();
    let mut dones: Vec<u64> = Vec::new();
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        if let Ok(SearchEvent::Done(r)) = e_rx.recv_timeout(Duration::from_millis(200)) {
            dones.push(r);
        }
    }
    drop(q_tx);
    join.join().unwrap();
    assert_eq!(
        dones,
        [6],
        "exactly one search should have fired - for the trailing query - not one per keystroke"
    );
}

/// #68 & #2608: a new query cancels an in-flight scan before it runs to
/// completion, ending the cut-short run with `Cancelled` before the new run's
/// `Done`.
#[test]
fn search_worker_loop_cancels_in_flight_scan_when_a_new_request_arrives() {
    let tmp = TempDir::new().unwrap();
    for i in 0..200 {
        let many = (0..20000)
            .map(|n| format!("ccc line {n}\n"))
            .collect::<String>();
        write(&tmp.path().join(format!("f{i}.txt")), &many);
    }
    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || search_worker_loop(root, q_rx, e_tx));
    q_tx.send(query_request(1, "c")).unwrap();

    // Stage on the first Hits batch so cancellation runs against an active scan.
    let mut c_hits = 0usize;
    let staging = Instant::now() + Duration::from_secs(30);
    while c_hits == 0 && Instant::now() < staging {
        if let Ok(SearchEvent::Hits(1, hits)) = e_rx.recv_timeout(Duration::from_millis(100)) {
            c_hits += hits.len();
        }
    }
    assert!(
        c_hits > 0,
        "staging: the \"c\" scan never started streaming"
    );
    q_tx.send(query_request(2, "zzznoneatall")).unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    let mut second_done = false;
    let mut first_end = None;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match e_rx.recv_timeout(remaining.max(Duration::from_millis(50))) {
            Ok(SearchEvent::Hits(1, hits)) => c_hits += hits.len(),
            Ok(end @ (SearchEvent::Done(1) | SearchEvent::Cancelled(1))) => first_end = Some(end),
            Ok(SearchEvent::Done(2)) => {
                second_done = true;
                break;
            }
            _ => {}
        }
    }
    drop(q_tx);
    join.join().unwrap();
    assert!(
        second_done,
        "worker must emit Done for the new query after cancelling the in-flight scan"
    );
    assert_eq!(
        first_end,
        Some(SearchEvent::Cancelled(1)),
        "the cut-short run ends Cancelled, before the new run's events"
    );
    assert!(
        c_hits < 4_000_000,
        "the in-flight scan must be cancelled, not run to completion; it streamed all {c_hits} matches"
    );
}

/// #2608: a run stopped by `Cancel` while it waits for the pause in typing
/// never scans, and says so, so the panel does not wait on it.
#[test]
fn search_worker_loop_cancels_a_run_still_waiting_for_the_pause() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "needle\n");
    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || search_worker_loop(root, q_rx, e_tx));
    q_tx.send(query_request(1, "needle")).unwrap();
    q_tx.send(SearchRequest::Cancel).unwrap();
    assert_eq!(
        e_rx.recv_timeout(Duration::from_secs(5)),
        Ok(SearchEvent::Cancelled(1))
    );
    assert!(
        e_rx.recv_timeout(super::worker::SEARCH_DEBOUNCE * 2)
            .is_err(),
        "a cancelled run sends nothing else"
    );
    drop(q_tx);
    join.join().unwrap();
}

/// A stand-in for the walker whose scan crashes.
fn crashing_scan(
    _: &Path,
    _: &str,
    _: SearchOpts,
    _: &Arc<AtomicBool>,
    _: &HashSet<PathBuf>,
    _: &PathFilter,
    _: super::worker::Emit,
) {
    panic!("the scan crashed (on purpose, in a test)")
}

/// Set by [`scan_crashing_when_stopped`] once it is scanning.
static STOPPABLE_SCAN_STARTED: AtomicBool = AtomicBool::new(false);

/// A stand-in for the walker that scans until it is stopped, then crashes.
fn scan_crashing_when_stopped(
    _: &Path,
    _: &str,
    _: SearchOpts,
    cancel: &Arc<AtomicBool>,
    _: &HashSet<PathBuf>,
    _: &PathFilter,
    _: super::worker::Emit,
) {
    STOPPABLE_SCAN_STARTED.store(true, Ordering::SeqCst);
    while !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the scan crashed as it stopped (on purpose, in a test)")
}

/// #2611: a scan that crashes on its own or as `Cancel` stops it reports
/// `Crashed(run)` once and leaves the worker alive for later runs.
#[test]
fn search_worker_loop_reports_crashed_scans() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "needle\n");

    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || {
        super::worker::search_worker_loop_with(root, q_rx, e_tx, crashing_scan)
    });
    q_tx.send(query_request(1, "needle")).unwrap();
    assert_eq!(
        e_rx.recv_timeout(Duration::from_secs(10)),
        Ok(SearchEvent::Crashed(1))
    );
    q_tx.send(query_request(2, "needle")).unwrap();
    assert_eq!(
        e_rx.recv_timeout(Duration::from_secs(10)),
        Ok(SearchEvent::Crashed(2))
    );
    drop(q_tx);
    join.join().unwrap();

    STOPPABLE_SCAN_STARTED.store(false, Ordering::SeqCst);
    let (q_tx, q_rx) = channel::<SearchRequest>();
    let (e_tx, e_rx) = channel::<SearchEvent>();
    let root = tmp.path().to_path_buf();
    let join = std::thread::spawn(move || {
        super::worker::search_worker_loop_with(root, q_rx, e_tx, scan_crashing_when_stopped)
    });
    q_tx.send(query_request(1, "needle")).unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(1), "the scan to start", || {
        STOPPABLE_SCAN_STARTED.load(Ordering::SeqCst)
    });
    q_tx.send(SearchRequest::Cancel).unwrap();
    assert_eq!(
        e_rx.recv_timeout(Duration::from_secs(10)),
        Ok(SearchEvent::Crashed(1))
    );
    assert!(
        e_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "said once"
    );
    drop(q_tx);
    join.join().unwrap();
}

/// Literal, case-sensitive, whole-word (including punctuation-edged tokens),
/// no-preserve-case (#1612), and invalid-regex `replace_in_text` + literal
/// `expand_replacement`.
#[test]
fn replace_in_text_literal_case_whole_word_and_invalid_regex() {
    let def = SearchOpts::default();
    let cs = SearchOpts {
        case_sensitive: true,
        ..def
    };
    let ww = SearchOpts {
        whole_word: true,
        ..def
    };

    for (label, text, find, with, opts, out, count) in [
        (
            "literal all",
            "foo bar foo baz foo",
            "foo",
            "X",
            def,
            "X bar X baz X",
            3,
        ),
        ("no match", "hello world", "zzz", "X", def, "hello world", 0),
        (
            "literal dollar",
            "price=AMT",
            "AMT",
            "$5",
            def,
            "price=$5",
            1,
        ),
        (
            "case-insensitive",
            "Foo foo FOO",
            "foo",
            "x",
            def,
            "x x x",
            3,
        ),
        (
            "no preserve_case",
            "UserService USER_TABLE",
            "user",
            "account",
            def,
            "accountService account_TABLE",
            2,
        ),
        (
            "case-sensitive",
            "Foo foo FOO",
            "foo",
            "x",
            cs,
            "Foo x FOO",
            1,
        ),
        (
            "whole-word",
            "cat category cat",
            "cat",
            "dog",
            ww,
            "dog category dog",
            2,
        ),
        (
            "whole-word punct",
            "echo $var here $variable",
            "$var",
            "$x",
            ww,
            "echo $x here $variable",
            1,
        ),
    ] {
        assert_eq!(
            replace_in_text(text, find, with, opts),
            Some((out.to_string(), count)),
            "{label}"
        );
    }

    assert!(replace_in_text("anything", "[unclosed", "x", regex_opts()).is_none());
    assert_eq!(
        expand_replacement("beta", "beta", "x$1y", def),
        "x$1y",
        "literal mode inserts the replacement verbatim"
    );
}

/// Regex replace honours per-line anchors, never crosses line breaks, handles
/// zero-width patterns and longer whole-word alternatives, preserves context
/// around captures, and expands capture references in preview.
#[test]
fn replace_in_text_regex_line_anchors_boundaries_and_captures() {
    let re = regex_opts();
    let re_ww = SearchOpts {
        whole_word: true,
        ..re
    };

    for (label, text, find, with, opts, out, count) in [
        ("start anchor ^", "foo\nfoo\n", "^foo", "x", re, "x\nx\n", 2),
        (
            "end anchor $ CRLF",
            "a foo\r\nb foo\r\n",
            "foo$",
            "x",
            re,
            "a x\r\nb x\r\n",
            2,
        ),
        ("group suffix", "foo", "(foo)", "$1_old", re, "foo_old", 1),
        (
            "never crosses LF",
            "let a = 1\nlet b = 2;\n",
            "a[^;]*",
            "Z",
            re,
            "let Z\nlet b = 2;\n",
            1,
        ),
        (
            "never crosses CRLF",
            "foo  \r\n  bar\n",
            r"foo\s+",
            "X",
            re,
            "X\r\n  bar\n",
            1,
        ),
        (
            "strip indent keeps blanks",
            "  a\n\n  b\n",
            r"^\s+",
            "",
            re,
            "a\n\nb\n",
            2,
        ),
        ("zero-width ^", "a\nb\n", "^", "// ", re, "// a\n// b\n", 2),
        (
            "zero-width $ CRLF",
            "a\r\nb\n",
            "$",
            ";",
            re,
            "a;\r\nb;\n",
            2,
        ),
        (
            "whole-word longer alt",
            "x foobar y",
            "foo|foobar",
            "Z",
            re_ww,
            "x Z y",
            1,
        ),
        (
            "capture swap",
            "a1 b2 c3",
            r"([a-z])(\d)",
            "$2$1",
            re,
            "1a 2b 3c",
            3,
        ),
        (
            "captures keep context",
            "foo.rs",
            r"\b(\.rs)",
            "${1}x",
            re,
            "foo.rsx",
            1,
        ),
    ] {
        assert_eq!(
            replace_in_text(text, find, with, opts),
            Some((out.to_string(), count)),
            "{label}"
        );
    }

    assert_eq!(
        expand_replacement("beta_42", r"beta_(\d+)", "id-$1", re),
        "id-42",
        "regex mode expands $1 against the matched slice"
    );
}

/// #1399 & #1636: unknown `$NAME` and out-of-range numbered references stay
/// literal (including `$10` splitting into `$1` + `0` when only 1 group
/// exists), while existing named/numbered references, `$&`, `$0`, and `$$`
/// expand in both replace and preview.
#[test]
fn replace_in_text_dollar_and_numbered_capture_references() {
    let re = regex_opts();
    let ten = "(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)";

    for (label, text, find, with, expected) in [
        (
            "unknown $NAME",
            "cp a /opt/app\n",
            r"/opt/(\S+)",
            "$PREFIX/$1",
            "cp a $PREFIX/app\n",
        ),
        ("unknown ${HOME}", "x", "x", "${HOME}/x", "${HOME}/x"),
        ("trailing $", "x", "x", "cost $", "cost $"),
        ("$_ and $@", "x", "x", "$_ and $@", "$_ and $@"),
        ("$& whole match", "abc", "b", "[$&]", "a[b]c"),
        (
            "numbered/$0/braced/$$",
            "ab",
            "(a)(b)",
            "$2$1 $0 ${1} $$",
            "ba ab a $",
        ),
        ("group suffix", "foo", "(foo)", "$1_old", "foo_old"),
        (
            "named group",
            "cat",
            r"(?P<HOME>\w+)",
            "${HOME}/$HOME",
            "cat/cat",
        ),
        (
            "missing $5",
            "apple",
            "(apple)",
            "$1 costs $5",
            "apple costs $5",
        ),
        ("missing $2 $9", "x", "x", "echo $2 $9", "echo $2 $9"),
        ("missing ${3}", "x", "x", "${3}", "${3}"),
        (
            "$10 with 1 group",
            "apple\nitem 7\n",
            "(apple)",
            "v$10 costs $5",
            "vapple0 costs $5\nitem 7\n",
        ),
        ("$10 with 10 groups", "abcdefghij", ten, "$10$1", "ja"),
        ("${10} with 10 groups", "abcdefghij", ten, "${10}", "j"),
        (
            "existing groups mix",
            "ab",
            "(a)(b)",
            "$1 ${1} $2 $0",
            "a a b ab",
        ),
        ("group + _x", "ab", "(a)(b)", "$2_x", "b_x"),
    ] {
        assert_eq!(
            replace_in_text(text, find, with, re).unwrap().0,
            expected,
            "{label}"
        );
    }

    assert_eq!(
        expand_replacement("/opt/app", r"/opt/(\S+)", "$PREFIX/$1", re),
        "$PREFIX/app"
    );
    assert_eq!(
        expand_replacement("apple", "(apple)", "v$10 costs $5", re),
        "vapple0 costs $5"
    );
}

/// #1019: Search Replace All and inline replace preview share VS Code's
/// `\u`/`\l`/`\U`/`\L` case modifiers, `$&`, and `\n`/`\t`/`\\` escapes in
/// regex mode while leaving literal mode verbatim.
#[test]
fn search_regex_replace_supports_case_modifiers_whole_match_and_escapes() {
    let re = regex_opts();
    let line = "user_name = get_user_name(user_id)\n";
    assert_eq!(
        replace_in_text(line, r"_(\w)", r"\u$1", re),
        Some((String::from("userName = getUserName(userId)\n"), 4))
    );
    assert_eq!(
        replace_in_text(line, r"(\w+)", r"\U$1", re),
        Some((String::from("USER_NAME = GET_USER_NAME(USER_ID)\n"), 3))
    );
    assert_eq!(
        replace_in_text(line, r"user_\w+", r"<$&>", re),
        Some((
            String::from("<user_name> = get_<user_name>(<user_id>)\n"),
            3
        ))
    );
    assert_eq!(
        replace_in_text("Foo_BAR\n", r"(\w+)_(\w+)", r"\L$1-\u\L$2", re),
        Some((String::from("foo-Bar\n"), 1))
    );
    assert_eq!(
        replace_in_text("a,b\n", ",", r"\n\t", re),
        Some((String::from("a\n\tb\n"), 1))
    );
    assert_eq!(expand_replacement("_name", r"_(\w)", r"\u$1", re), "Name");
    assert_eq!(
        expand_replacement("user_id", r"user_\w+", r"<\U$&>", re),
        "<USER_ID>"
    );
    // Negative: escaped `\\u` and non-capture `\U` stay literal; literal mode is verbatim.
    assert_eq!(
        replace_in_text("foo\n", "(foo)", r"\\u$1", re),
        Some((String::from("\\ufoo\n"), 1))
    );
    // `\E` terminates `\U`/`\L` runs without leaving literal `\E`; `\\E` emits literal `\E`.
    assert_eq!(
        replace_in_text("foo\n", "(foo)", r"\U$1\E|\L$1\E|\\E", re),
        Some((String::from("FOO|foo|\\E\n"), 1))
    );
    assert_eq!(
        replace_in_text("foo\n", "(foo)", r"C:\Users\\$1", re),
        Some((String::from("C:\\Users\\foo\n"), 1))
    );
    // Single backslash immediately before `$1` keeps `\` literal and still expands `$1`.
    assert_eq!(
        replace_in_text("foo\n", "(foo)", r"C:\$1", re),
        Some((String::from("C:\\foo\n"), 1))
    );
    assert_eq!(expand_replacement("foo", "(foo)", r"C:\$1", re), "C:\\foo");
    assert_eq!(
        replace_in_text("foo\n", "foo", r"\u$1$&", SearchOpts::default()),
        Some((String::from("\\u$1$&\n"), 1))
    );
}

/// #1612: Preserve Case renames across cases, shapes `-`/`_` parts and leaves
/// unreadable inputs intact, and applies after regex capture expansion and in
/// the inline preview.
#[test]
fn preserve_case_shapes_parts_regex_and_preview() {
    let file = "class UserService:\n    \"\"\"Load a user by id.\"\"\"\n\n    USER_TABLE = \"users\"\n\n    def get_user(self, user_id):\n        return self.db.find(USER_TABLE, user_id)\n";
    let pc = SearchOpts {
        preserve_case: true,
        ..SearchOpts::default()
    };
    let (out, n) = replace_in_text(file, "user", "account", pc).unwrap();
    assert_eq!(n, 8);
    assert_eq!(
        out,
        "class AccountService:\n    \"\"\"Load a account by id.\"\"\"\n\n    ACCOUNT_TABLE = \"accounts\"\n\n    def get_account(self, account_id):\n        return self.db.find(ACCOUNT_TABLE, account_id)\n"
    );

    for (matched, replacement, expected) in [
        ("User", "account", "Account"),
        ("USER", "account", "ACCOUNT"),
        ("user", "Account", "account"),
        ("User-name", "account-id", "Account-id"),
        ("USER_name", "account_id", "ACCOUNT_id"),
        ("Élan", "été", "Été"),
        ("User-Name", "account", "Account"),
        ("a-b_C", "x-y_z", "x-y_z"),
        ("", "Account", "Account"),
        ("1-2", "a-B", "A-B"),
        ("_x", "Ab", "ab"),
    ] {
        assert_eq!(
            preserve_case(matched, replacement),
            expected,
            "preserve_case({matched:?}, {replacement:?})"
        );
    }

    let re_pc = SearchOpts {
        use_regex: true,
        preserve_case: true,
        ..SearchOpts::default()
    };
    let (out, n) =
        replace_in_text("USER_TABLE user_id", r"user_(\w+)", "account_$1", re_pc).unwrap();
    assert_eq!((out.as_str(), n), ("ACCOUNT_TABLE account_id", 2));
    assert_eq!(expand_replacement("User", "user", "account", pc), "Account");
    assert_eq!(
        expand_replacement("User", "user", "account", SearchOpts::default()),
        "account"
    );
}

/// `replace_in_file` replaces matches on disk, skips rewriting on zero
/// matches, preserves Unix permissions and hard links, reports `None` on
/// non-UTF8 files, and leaves no stray temp files behind.
#[test]
fn replace_in_file_preserves_permissions_hard_links_and_skips_non_utf8() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();

    let script = dir.path().join("a.sh");
    fs::write(&script, "echo foo foo\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        replace_in_file(&script, "foo", "bar", SearchOpts::default()),
        Some(2)
    );
    assert_eq!(fs::read_to_string(&script).unwrap(), "echo bar bar\n");
    assert_eq!(
        fs::metadata(&script).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        replace_in_file(&script, "nope", "x", SearchOpts::default()),
        Some(0)
    );

    let linked = dir.path().join("a.txt");
    fs::write(&linked, "foo\n").unwrap();
    let link = dir.path().join("b.txt");
    fs::hard_link(&linked, &link).unwrap();
    assert_eq!(
        replace_in_file(&linked, "foo", "bar", SearchOpts::default()),
        Some(1)
    );
    assert_eq!(fs::read_to_string(&link).unwrap(), "bar\n");

    let latin = dir.path().join("l.txt");
    fs::write(&latin, b"foo \xe9\n").unwrap();
    assert_eq!(
        replace_in_file(&latin, "foo", "bar", SearchOpts::default()),
        None
    );
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        4,
        "no temp file left"
    );
}

/// Security: a symlink planted at the replacement temp-file path is never
/// written through.
#[test]
fn a_symlink_planted_at_the_temp_name_is_not_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    fs::write(&f, "foo\n").unwrap();
    let victim = dir.path().join("victim");
    fs::write(&victim, "keep").unwrap();
    let tmp = dir
        .path()
        .join(format!(".a.txt.croft-replace-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &tmp).unwrap();
    assert_eq!(
        replace_in_file(&f, "foo", "bar", SearchOpts::default()),
        Some(1)
    );
    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
    assert_eq!(fs::read_to_string(&f).unwrap(), "bar\n");
}

/// The pre-filter exists only to SKIP work, so it must never say `false` for a
/// line that really matches (across case folding, whole-word, regex, and
/// non-ASCII) while still rejecting lines that cannot match.
#[test]
fn the_scan_prefilter_never_hides_a_real_match() {
    let lines = [
        "ERROR disk full",
        "error disk full",
        "ErRoR",
        "no match here",
        "",
        "prefix_error_suffix",
        "\u{440}\u{443}\u{441}\u{441}\u{43a}\u{438}\u{439} error",
        "\u{130}stanbul error",
        "tab\terror",
    ];
    let needles = ["error", "ERROR", "err", "\u{440}\u{443}", "zzz", ""];
    let mut opt_sets = Vec::new();
    for case_sensitive in [true, false] {
        for whole_word in [true, false] {
            for use_regex in [true, false] {
                opt_sets.push(SearchOpts {
                    case_sensitive,
                    whole_word,
                    use_regex,
                    ..SearchOpts::default()
                });
            }
        }
    }
    for line in lines {
        for needle in needles {
            for opts in &opt_sets {
                let real = !crate::find::line_matches(line, *opts, needle).is_empty();
                if real {
                    assert!(
                        line_may_match(line, needle, *opts),
                        "pre-filter hid a real match: line={line:?} needle={needle:?} \
                             case_sensitive={} whole_word={} regex={}",
                        opts.case_sensitive,
                        opts.whole_word,
                        opts.use_regex
                    );
                }
            }
        }
    }

    // And it must actually skip lines that cannot match.
    let opts = SearchOpts::default();
    assert!(!line_may_match("nothing to see", "error", opts));
    assert!(!line_may_match(
        "short",
        "a longer needle than the line",
        opts
    ));
    let ci = SearchOpts {
        case_sensitive: false,
        ..SearchOpts::default()
    };
    assert!(line_may_match("ERROR here", "error", ci), "case folds");
    assert!(!line_may_match("ERROR here", "warning", ci));
}

#[test]
fn multiline_results_and_replacements_agree_for_context_and_zero_width_matches() {
    let re = regex_opts();
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("multiline.txt");
    for (query, input, replacement, expected, count) in [
        (
            r"^(\w+)\r?\n(b)$",
            "aa\r\nb\r\nx\nb\n",
            "$2/$1",
            "aa\r\nb\r\nb/x\n",
            1,
        ),
        (r"(?<=x\n)(a)(?=\nb)", "x\na\nb\nc", "$1!", "x\na!\nb\nc", 1),
        (r"(?=\né)", "é\né\né", "!", "é!\né!\né", 2),
        (r"(?s)a.*?b", "αa\nbβa\nb", "!", "α!β!", 2),
        (r"(?m)^a|b\nc", "ab\nc", "!", "!!", 2),
        (r"\\n", "a\\nb\nc", "!", "a!b\nc", 1),
        (r"a\s+b", "a\nb", "!", "a\nb", 0),
    ] {
        write(&file, input);
        let disk = search_workspace(tmp.path(), query, re);
        let mut buffer = Vec::new();
        collect_matches_in_text(&file, input, query, re, &mut buffer);
        assert_eq!(disk, buffer, "{query}");
        assert_eq!(
            disk.iter().map(|h| h.matches).sum::<usize>(),
            count,
            "{query}"
        );
        assert_eq!(
            replace_in_text(input, query, replacement, re),
            Some((expected.into(), count)),
            "{query}"
        );
    }
    write(&file, "a\nb\0");
    assert!(search_workspace(tmp.path(), r"a\nb", re).is_empty());
    assert!(replace_in_file(&file, r"a\nb", "x", re).is_none());
}

/// #1005: regex queries containing `\n` (and literal multi-line queries) switch
/// to multi-line search & replace across line breaks, while single-line queries
/// (and escaped `\\n`) stay single-line.
#[test]
fn multiline_regex_search_replace_and_highlight_cross_line_breaks() {
    let re = regex_opts();
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("shop")).unwrap();
    let stats = tmp.path().join("shop/stats.py");
    write(
        &stats,
        "def run():\n    total = 0\n    count = 0\n    total = 0\n    count = 1\n",
    );

    // 1. Workspace search finds both two-line matches at their exact start lines.
    let mut hits = search_workspace(tmp.path(), r"= 0\n\s+count", re);
    hits.sort_by_key(|h| h.line_no);
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0].line_no, 2);
    assert_eq!(hits[0].line_text, "total = 0\n    count");
    assert_eq!(hits[0].matches, 1);
    assert_eq!(hits[1].line_no, 4);
    assert_eq!(hits[1].line_text, "total = 0\n    count");
    assert_eq!(hits[1].matches, 1);

    // 2. Dirty-buffer text search (`collect_matches_in_text`) matches identically.
    let mut buf_hits = Vec::new();
    collect_matches_in_text(
        Path::new("a.rs"),
        "if ok()\n{\n    return;\n}\n",
        r"\)\n\s*\{",
        re,
        &mut buf_hits,
    );
    assert_eq!(buf_hits.len(), 1, "{buf_hits:?}");
    assert_eq!(buf_hits[0].line_no, 1);
    assert_eq!(buf_hits[0].line_text, "if ok()\n{");

    // 3. Fancy-regex fallback (look-around + `\n`) also works across lines.
    let mut fancy_hits = Vec::new();
    collect_matches_in_text(
        Path::new("b.py"),
        "if cond:\n    return 1\nif cond:\n    pass\n",
        r"if cond:\n(?=\s+return)",
        re,
        &mut fancy_hits,
    );
    assert_eq!(fancy_hits.len(), 1, "{fancy_hits:?}");
    assert_eq!(fancy_hits[0].line_no, 1);

    // 4. Multi-line Replace All replaces the exact matched spans (with captures & `\n`).
    let (replaced, count) = replace_in_text(
        "    total = 0\n    count = 0\n",
        r"= 0\n(\s+)count",
        r"= 1\n$1items",
        re,
    )
    .unwrap();
    assert_eq!(count, 1);
    assert_eq!(replaced, "    total = 1\n    items = 0\n");

    // The preview records the exact span even for a grouped pattern.
    let span = hits[0].multiline.as_ref().unwrap();
    assert_eq!(span.column, 10);
    assert_eq!(span.end_line, 3);
    assert_eq!(&hits[0].line_text[span.preview.clone()], "= 0\n    count");

    // 6. Negative: escaped `\\n` matches literal `\n` and does NOT enable multi-line.
    assert!(!is_multiline_query(r"\\n", re));
    assert!(is_multiline_query(r"= 0\n\s+count", re));
    assert!(is_multiline_query("a\nb", SearchOpts::default()));
}

#[cfg(unix)]
#[test]
fn search_workspace_follows_symlinked_files_and_folders_and_survives_cycles() {
    use std::os::unix::fs::symlink;
    let outer = TempDir::new().unwrap();
    let root = outer.path().join("ws");
    let shared = outer.path().join("shared_lib");
    let linked_target = outer.path().join("outside.txt");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&shared).unwrap();

    write(&shared.join("helpers.py"), "SHARED_MARKER = 1\n");
    write(&linked_target, "SHARED_MARKER_FILE = 2\n");

    symlink(&shared, root.join("shared")).unwrap();
    symlink(&linked_target, root.join("link.txt")).unwrap();
    symlink(outer.path().join("missing.txt"), root.join("broken.txt")).unwrap();
    symlink(&root, root.join("loop_dir")).unwrap();

    let hits = search_workspace(&root, "SHARED_MARKER", SearchOpts::default());
    let rels: Vec<String> = hits
        .iter()
        .map(|h| {
            h.path
                .strip_prefix(&root)
                .unwrap_or(&h.path)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert!(
        rels.iter().any(|r| r == "shared/helpers.py"),
        "search must descend into symlinked folders: {rels:?}"
    );
    assert!(
        rels.iter().any(|r| r == "link.txt"),
        "search must scan symlinked files: {rels:?}"
    );
}

/// Long repetitive case-insensitive ASCII needles use KMP in highlight
/// splitting and preserve original line casing in returned slices.
#[test]
fn split_for_highlight_long_repetitive_ascii_ci_preserves_original_case() {
    let needle = format!("{}b", "a".repeat(64));
    let mut line = "A".repeat(200);
    line.push('B');
    line.push_str("tail");
    let opts = SearchOpts {
        case_sensitive: false,
        ..SearchOpts::default()
    };
    let parts = split_for_highlight(&line, &needle, opts);
    assert_eq!(
        parts,
        vec![
            ("A".repeat(136), false),
            (format!("{}B", "A".repeat(64)), true),
            ("tail".to_string(), false),
        ]
    );
}

/// Zero-width fancy regex lookaheads over multibyte UTF-8 characters advance
/// by full codepoints so occurrence counts match replace counts.
#[test]
fn zero_width_fancy_regex_counts_unicode_positions() {
    let opts = SearchOpts {
        use_regex: true,
        ..SearchOpts::default()
    };
    let mut hits = Vec::new();
    collect_matches_in_text(Path::new("u.txt"), "éa\n", "(?=.)", opts, &mut hits);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matches, 2);
}

#[test]
fn multiline_braced_hex_escapes_boundary_newlines_and_hit_budget() {
    let rx = SearchOpts {
        use_regex: true,
        ..SearchOpts::default()
    };
    assert!(is_multiline_query(r"a\x{0A}b", rx));
    assert!(is_multiline_query(r"a\x{0d}b", rx));
    assert!(is_multiline_query(r"a\U0000000Ab", rx));
    assert!(is_multiline_query(r"a\U{a}b", rx));
    assert!(!is_multiline_query(r"a\\x{0A}b", rx));

    let mut hits = Vec::new();
    collect_matches_in_text(Path::new("m.txt"), "a\nb\n", r"a\x{0A}b", rx, &mut hits);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].multiline.is_some());
    assert_eq!(
        replace_in_text("a\nb\n", r"a\x{0A}b", "ab", rx),
        Some((String::from("ab\n"), 1))
    );

    // Deliberate boundary newlines stay intact across search and replace.
    let lit = SearchOpts::default();
    let mut boundary_hits = Vec::new();
    collect_matches_in_text(
        Path::new("b.txt"),
        "foo\nfoobar\n",
        "foo\n",
        lit,
        &mut boundary_hits,
    );
    assert_eq!(boundary_hits.len(), 1);
    assert_eq!(boundary_hits[0].line_no, 1);
    assert_eq!(
        replace_in_text("foo\nfoobar\n", "foo\n", "bar\n", lit),
        Some((String::from("bar\nfoobar\n"), 1))
    );

    // HitBudget caps broad dotall matches before allocating unbounded hits.
    let matcher = build_matcher("(?s).", rx).unwrap();
    let budget = HitBudget::new(5);
    let mut capped = Vec::new();
    collect_multiline(
        Path::new("big.txt"),
        &"x".repeat(50),
        &matcher,
        None,
        Some(&budget),
        &mut capped,
    );
    assert_eq!(capped.len(), 5);
    assert!(budget.is_truncated());

    // Flag-like text inside (?x) comments or [...] character classes (including
    // POSIX classes like [:alpha:] whose inner `]` must not close the outer class)
    // must not opt into whole-file matching, whereas an active (?s) outside them does.
    assert!(!is_multiline_query(r"(?x)foo # (?s) comment", rx));
    assert!(!is_multiline_query(r"(?x:foo # (?s))", rx));
    assert!(!is_multiline_query(r"[(?s)]", rx));
    assert!(!is_multiline_query(r"[^](?s)]", rx));
    assert!(!is_multiline_query(r"[[:alpha:](?s)]\s+word", rx));
    assert!(is_multiline_query(r"[[:alpha:](?x)]#(?s)a.*b", rx));
    assert!(is_multiline_query(r"(?x)(?s)foo # comment", rx));
    assert!(is_multiline_query(r"[\n]", rx));

    // A fallback regex backtracking error aborts replacement instead of
    // returning a partial rewrite, and marks multiline disk, dirty-buffer, and
    // worker scans incomplete (Truncated) rather than Done.
    let backtrack_text = format!("hit\nok\n{}!\n", "a".repeat(40));
    let backtrack_query = r"hit\nok|((a+)\2)+b";
    assert_eq!(
        replace_in_text(&backtrack_text, backtrack_query, "X", rx),
        None
    );

    let tmp = tempfile::tempdir().unwrap();
    let bad_file = tmp.path().join("backtrack.txt");
    std::fs::write(&bad_file, &backtrack_text).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let truncated = search_workspace_streaming_filtered(
        tmp.path(),
        backtrack_query,
        rx,
        &cancel,
        &HashSet::new(),
        &PathFilter::default(),
        |_| {},
    );
    assert!(
        truncated,
        "disk multiline scan must report truncation on matcher backtrack error"
    );

    // Dirty-buffer and worker path must emit SearchEvent::Truncated instead of Done.
    let (req_tx, req_rx) = std::sync::mpsc::channel();
    let (evt_tx, rx_events) = std::sync::mpsc::channel();
    let worker_root = tmp.path().to_path_buf();
    let handle = std::thread::spawn(move || search_worker_loop(worker_root, req_rx, evt_tx));
    req_tx
        .send(SearchRequest::SetDirtyBuffers(vec![(
            bad_file,
            backtrack_text,
        )]))
        .unwrap();
    req_tx
        .send(SearchRequest::Query {
            run: 1,
            query: backtrack_query.to_string(),
            opts: rx,
        })
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut terminal = None;
    while std::time::Instant::now() < deadline {
        match rx_events.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(SearchEvent::Truncated(1)) => {
                terminal = Some("truncated");
                break;
            }
            Ok(SearchEvent::Done(1)) => {
                terminal = Some("done");
                break;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    drop(req_tx);
    let _ = handle.join();
    assert_eq!(
        terminal,
        Some("truncated"),
        "worker must emit Truncated instead of Done when multiline matching errors"
    );
}

/// A search over the home folder leaves out the copies croft keeps of files
/// there (#3322); opened by itself the folder they are in is searched.
#[test]
fn a_search_leaves_out_crofts_own_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join(".cache/croft");
    let _cache = crate::paths::CacheDirForThisTestThread::set(&store);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("copy.txt"), "probe").unwrap();
    std::fs::write(tmp.path().join("mine.txt"), "probe").unwrap();
    let found = |root: &Path| -> Vec<PathBuf> {
        search_workspace(root, "probe", SearchOpts::default())
            .into_iter()
            .map(|hit| hit.path)
            .collect()
    };
    assert_eq!(found(tmp.path()), [tmp.path().join("mine.txt")]);
    assert_eq!(found(&store), [store.join("copy.txt")]);
}

/// #3305: files searched again get only the room the run's other hits leave
/// under its limit.
#[test]
fn files_searched_again_share_the_runs_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "a\nb\na\nb\na\nb\n").unwrap();
    let hits = |kept| {
        let search = super::FileSearch {
            roots: vec![tmp.path().to_path_buf()],
            query: String::from("a\nb"),
            opts: SearchOpts::default(),
            filter: PathFilter::default(),
            buffers: Vec::new(),
            files: [file.clone()].into(),
            kept,
        };
        let (hits, cut) = search.hits();
        (hits.len(), cut)
    };
    assert_eq!(hits(0), (3, false));
    assert_eq!(hits(MAX_MULTILINE_HITS - 2), (2, true));
    assert_eq!(hits(MAX_MULTILINE_HITS), (0, true));
}

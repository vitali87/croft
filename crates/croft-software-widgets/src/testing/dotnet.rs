//! .NET test runner parsing and filter argument builders (`dotnet test`, #2021).
//!
//! Covers xUnit, NUnit, and MSTest uniformly through VSTest's standard CLI
//! contract:
//! - Discovery: `dotnet test --list-tests --nologo` prints indented test names
//!   following `The following Tests are available:`.
//! - Execution: `dotnet test --nologo --logger "console;verbosity=normal"` streams
//!   `Passed <name> [<dur>]`, `Failed <name> [<dur>]`, and
//!   `Skipped <name> [<dur>]` lines as tests finish.
//! - Selection: `--filter FullyQualifiedName=<exact>` or
//!   `--filter FullyQualifiedName~<substring>`. NUnit and MSTest print a
//!   method's bare display name, and so does xUnit for a test given one; those
//!   are selected by [`display_name_filter`].
//!
//! Test names are normalised to `<Namespace.Class>::<Method>` so the Testing
//! panel's `::`-based suite grouping groups cases by test class while keeping
//! parameterised suffixes like `Adds(a: 1, b: 2)` intact inside the leaf.

use super::model::{TestCase, TestStatus};
use std::path::Path;

/// Convert a VSTest dotted fully-qualified test name into croft's `suite::leaf`
/// form by replacing the last `.` before any parameter list `(` with `::`.
/// Names with no `.` before `(` stay bare.
pub fn canonicalize_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let head_end = trimmed.find('(').unwrap_or(trimmed.len());
    match trimmed[..head_end].rfind('.') {
        Some(dot) => format!("{}::{}", &trimmed[..dot], &trimmed[dot + 1..]),
        None => trimmed.to_string(),
    }
}

/// Convert croft's `suite::leaf` back to VSTest's dotted fully-qualified name,
/// stripping any parameterised `(args)` suffix so VSTest's `FullyQualifiedName`
/// filter matches the method.
pub fn vstest_fqn(name: &str) -> String {
    let head = name.split_once('(').map_or(name, |(h, _)| h);
    head.replace("::", ".")
}

/// Escape VSTest `--filter` metacharacters (`\`, `(`, `)`, `&`, `|`, `=`, `!`, `~`).
pub fn escape_filter(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '(' | ')' | '&' | '|' | '=' | '!' | '~') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Arguments for `dotnet test` to list every test without running it.
pub fn discover_args() -> Vec<String> {
    vec![
        String::from("test"),
        String::from("--list-tests"),
        String::from("--nologo"),
    ]
}

/// Arguments for `dotnet test` to run every test in the workspace.
pub fn all_args() -> Vec<String> {
    vec![
        String::from("test"),
        String::from("--nologo"),
        String::from("--logger"),
        String::from("console;verbosity=normal"),
    ]
}

/// The test frameworks a workspace's projects name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frameworks {
    pub nunit: bool,
    /// xUnit or MSTest, or none that was recognised.
    pub other: bool,
}

/// The runs that select one listed test, in order: the next is for when the
/// one before did not report that test. xUnit and MSTest select it exactly.
/// NUnit's adapter re-parses the filter and rejects a value with a space, a
/// quote or a bracket in it, running nothing, so its test of such a name
/// needs a filter of its own.
pub fn one_runs(name: &str, frameworks: Frameworks) -> Vec<Vec<String>> {
    let mut filters = Vec::new();
    let words = nunit_words(name).filter(|_| frameworks.nunit);
    if frameworks.other || words.is_none() {
        filters.push(exact_filter(name));
    }
    filters.extend(words);
    let args = |filter| {
        let mut args = all_args();
        args.extend([String::from("--filter"), filter]);
        args
    };
    filters.into_iter().map(args).collect()
}

/// The frameworks named by the projects under `root` and by any
/// `Directory.Build` file at or above it.
pub fn frameworks(root: &Path) -> Frameworks {
    let mut nunit = false;
    let mut other = false;
    let mut read = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let text = text.to_ascii_lowercase();
        nunit |= text.contains("nunit");
        other |= text.contains("xunit") || text.contains("mstest");
    };
    for dir in root.ancestors().skip(1) {
        read(&dir.join("Directory.Build.props"));
        read(&dir.join("Directory.Build.targets"));
    }
    let entries = ignore::WalkBuilder::new(root).require_git(false).build();
    for entry in entries.flatten() {
        let extension = entry.path().extension().and_then(|e| e.to_str());
        if matches!(
            extension,
            Some("csproj" | "fsproj" | "vbproj" | "props" | "targets")
        ) {
            read(entry.path());
        }
    }
    Frameworks {
        nunit,
        other: other || !nunit,
    }
}

/// Whether `name` is `Class.Method`, with any namespace before it, rather
/// than a title someone wrote.
fn is_method_path(name: &str) -> bool {
    name.contains('.')
        && name.split('.').all(|part| {
            part.starts_with(|c: char| c.is_alphabetic() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '+' | '`'))
        })
}

/// The filter that takes in the test `name` and no other. A name shaped like
/// `Class.Method` selects that method, and VSTest runs all rows of a
/// parameterized one, even if a single row was picked in the tree. A title
/// someone wrote can have that shape too (`checkout.succeeds`), so every name
/// is also looked up as a display name. NUnit and MSTest call that property
/// `Name` and xUnit calls it `DisplayName`; each passes over the other.
fn exact_filter(name: &str) -> String {
    let shown = escape_property(&escape_filter(&name.replace("::", ".")));
    let by_title = format!("Name={shown}|DisplayName={shown}");
    let method = vstest_fqn(name);
    if is_method_path(&method) {
        format!("FullyQualifiedName={}|{by_title}", escape_filter(&method))
    } else {
        by_title
    }
}

/// The filter for a test whose name NUnit's adapter does not take in an
/// exact one: every test whose name has all the words in it. `None` when the
/// exact filter does.
fn nunit_words(name: &str) -> Option<String> {
    let shown = name.replace("::", ".");
    let words: Vec<String> = shown
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.')))
        .filter(|word| !word.is_empty())
        .map(|word| format!("Name~{word}"))
        .collect();
    let plain = words.first().is_some_and(|w| w["Name~".len()..] == shown);
    (!words.is_empty() && !plain).then(|| words.join("&"))
}

/// Escape the characters MSBuild takes out of a property's value: `dotnet
/// test` hands the filter to it as one, and a bare quote is lost on the way.
fn escape_property(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('"', "%22")
        .replace(';', "%3B")
}

/// Arguments for `dotnet test` to run a suite (`suite = true`) or a substring
/// pattern (`suite = false`, e.g. run-at-cursor on a method or class name).
pub fn filter_args(pattern: &str, suite: bool) -> Vec<String> {
    let raw = if suite {
        format!("{}.", vstest_fqn(pattern).trim_end_matches('.'))
    } else {
        vstest_fqn(pattern)
    };
    let escaped = escape_filter(&raw);
    let mut args = all_args();
    args.extend([
        String::from("--filter"),
        format!("FullyQualifiedName~{escaped}"),
    ]);
    args
}

/// Strip a trailing duration bracket such as `[12 ms]`, `[< 1 ms]`, or `[1 s]`
/// that `dotnet test --logger "console;verbosity=normal"` appends to result lines.
fn strip_duration(rest: &str) -> &str {
    let rest = rest.trim();
    if let Some(open) = rest.rfind(" [")
        && rest.ends_with(']')
    {
        return rest[..open].trim();
    }
    rest
}

/// Parse one line from `dotnet test --list-tests --nologo`.
///
/// VSTest prints `The following Tests are available:` followed by one indented
/// test name per line, ending when a non-indented section header or blank line
/// appears. `in_list` tracks whether the stream is currently inside that block
/// (solutions with multiple test projects emit one block per project).
pub fn parse_list_line(in_list: &mut bool, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.eq_ignore_ascii_case("The following Tests are available:") {
        *in_list = true;
        return None;
    }
    if !*in_list {
        return None;
    }
    if trimmed.is_empty() {
        return None;
    }
    if !line.starts_with([' ', '\t']) {
        *in_list = false;
        return None;
    }
    Some(canonicalize_name(trimmed))
}

/// Parse one test-outcome line from `dotnet test --nologo --logger "console;verbosity=normal"`.
///
/// Recognises `Passed <name> [<dur>]`, `Failed <name> [<dur>]`, and
/// `Skipped <name> [<dur>]` while ignoring summary lines like
/// `Passed!  - Failed:     0, Passed:     3, ...`.
pub fn parse_result_line(line: &str) -> Option<TestCase> {
    let trimmed = line.trim();
    let (status, rest) = if let Some(r) = trimmed.strip_prefix("Passed ") {
        (TestStatus::Passed, r)
    } else if let Some(r) = trimmed.strip_prefix("Failed ") {
        (TestStatus::Failed, r)
    } else {
        (TestStatus::Skipped, trimmed.strip_prefix("Skipped ")?)
    };
    let name = strip_duration(rest);
    // Reject VSTest summary banners or lines that carry no test identifier.
    if name.is_empty() || name.starts_with(['-', ':']) || name.starts_with("to ") {
        return None;
    }
    Some(TestCase {
        name: canonicalize_name(name),
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_and_round_trips_vstest_names() {
        assert_eq!(
            canonicalize_name("MyApp.Tests.CalcTests.Adds"),
            "MyApp.Tests.CalcTests::Adds"
        );
        assert_eq!(
            canonicalize_name("MyApp.Tests.CalcTests.Adds(a: 1.5, b: 2.5)"),
            "MyApp.Tests.CalcTests::Adds(a: 1.5, b: 2.5)"
        );
        assert_eq!(canonicalize_name("BareTest"), "BareTest");
        assert_eq!(
            vstest_fqn("MyApp.Tests.CalcTests::Adds(a: 1.5, b: 2.5)"),
            "MyApp.Tests.CalcTests.Adds"
        );
    }

    #[test]
    fn parses_list_tests_across_multiple_projects() {
        let output = "\
  Determining projects to restore...
  All projects are up-to-date for restore.
Test run for /repo/UnitTests/bin/Debug/net8.0/UnitTests.dll (.NETCoreApp,Version=v8.0)
The following Tests are available:
    MyApp.UnitTests.MathTests.Adds
    MyApp.UnitTests.MathTests.Divides(a: 4, b: 2)
Test run for /repo/IntTests/bin/Debug/net8.0/IntTests.dll (.NETCoreApp,Version=v8.0)
The following Tests are available:
    MyApp.IntTests.ApiTests.HealthCheck
";
        let mut in_list = false;
        let names: Vec<String> = output
            .lines()
            .filter_map(|l| parse_list_line(&mut in_list, l))
            .collect();
        assert_eq!(
            names,
            vec![
                "MyApp.UnitTests.MathTests::Adds",
                "MyApp.UnitTests.MathTests::Divides(a: 4, b: 2)",
                "MyApp.IntTests.ApiTests::HealthCheck",
            ]
        );
    }

    #[test]
    fn parses_normal_verbosity_result_lines_and_ignores_summaries() {
        let lines = [
            "  Passed MyApp.Tests.MathTests.Adds [12 ms]",
            "  Failed MyApp.Tests.MathTests.Subtracts [< 1 ms]",
            "  Skipped MyApp.Tests.MathTests.SlowTest",
            "  Passed MyApp.Tests.MathTests.TheoryCase(x: 1, y: 2) [4 ms]",
            "Passed!  - Failed:     0, Passed:     3, Skipped:     1, Total:     4",
            "Failed!  - Failed:     1, Passed:     2, Skipped:     0, Total:     3",
            "  Passed - summary noise",
            "  Failed to load prune package data from PrunePackageData folder, loading from targeting packs instead",
        ];
        let parsed: Vec<TestCase> = lines.iter().filter_map(|l| parse_result_line(l)).collect();
        assert_eq!(
            parsed,
            vec![
                TestCase {
                    name: "MyApp.Tests.MathTests::Adds".into(),
                    status: TestStatus::Passed,
                },
                TestCase {
                    name: "MyApp.Tests.MathTests::Subtracts".into(),
                    status: TestStatus::Failed,
                },
                TestCase {
                    name: "MyApp.Tests.MathTests::SlowTest".into(),
                    status: TestStatus::Skipped,
                },
                TestCase {
                    name: "MyApp.Tests.MathTests::TheoryCase(x: 1, y: 2)".into(),
                    status: TestStatus::Passed,
                },
            ]
        );
    }

    #[test]
    fn builds_escaped_vstest_filter_arguments() {
        let runs = |name: &str, nunit, other| -> Vec<String> {
            let runs = one_runs(name, Frameworks { nunit, other });
            runs.into_iter()
                .map(|mut args| {
                    let filter = args.pop().unwrap();
                    assert_eq!(
                        args,
                        [
                            "test",
                            "--nologo",
                            "--logger",
                            "console;verbosity=normal",
                            "--filter"
                        ]
                    );
                    filter
                })
                .collect()
        };
        for (nunit, other) in [(false, true), (true, false), (true, true)] {
            assert_eq!(
                runs("MyApp.Tests.CalcTests::Adds", nunit, other),
                ["FullyQualifiedName=MyApp.Tests.CalcTests.Adds\
                  |Name=MyApp.Tests.CalcTests.Adds\
                  |DisplayName=MyApp.Tests.CalcTests.Adds"]
            );
            // As listed by NUnit and MSTest, and by xUnit for a given title.
            assert_eq!(runs("Adds", nunit, other), ["Name=Adds|DisplayName=Adds"]);
            // A title that looks like a method's name.
            assert_eq!(
                runs(&canonicalize_name("checkout.succeeds"), nunit, other),
                ["FullyQualifiedName=checkout.succeeds\
                  |Name=checkout.succeeds|DisplayName=checkout.succeeds"]
            );
        }
        // Exact, so that `reads files twice` stays out of it, also beside
        // NUnit projects, whose own test of that name comes second.
        let exact = "Name=reads files|DisplayName=reads files";
        let words = "Name~reads&Name~files";
        assert_eq!(runs("reads files", false, true), [exact]);
        assert_eq!(runs("reads files", true, true), [exact, words]);
        assert_eq!(runs("reads files", true, false), [words]);
        assert_eq!(
            runs("Rows(1; \"5% b\")", false, true),
            [r"Name=Rows\(1%3B %225%25 b%22\)|DisplayName=Rows\(1%3B %225%25 b%22\)"]
        );
        assert_eq!(
            runs("Pairs(1,\"a b\")", true, false),
            ["Name~Pairs&Name~1&Name~a&Name~b"]
        );
        assert_eq!(
            runs(&canonicalize_name("reads v1.2 files"), true, false),
            ["Name~reads&Name~v1.2&Name~files"]
        );
        assert_eq!(
            filter_args("MyApp.Tests.CalcTests", true),
            vec![
                "test",
                "--nologo",
                "--logger",
                "console;verbosity=normal",
                "--filter",
                "FullyQualifiedName~MyApp.Tests.CalcTests.",
            ]
        );
        assert_eq!(
            filter_args("Adds", false),
            vec![
                "test",
                "--nologo",
                "--logger",
                "console;verbosity=normal",
                "--filter",
                "FullyQualifiedName~Adds",
            ]
        );
        assert_eq!(escape_filter("A&B|C=D!E~F(1)"), r"A\&B\|C\=D\!E\~F\(1\)");
    }

    #[test]
    fn finds_frameworks_in_nested_projects_and_shared_build_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        std::fs::create_dir_all(root.join("tests")).unwrap();
        let found = |nunit, other| {
            assert_eq!(frameworks(&root), Frameworks { nunit, other });
        };
        found(false, true);
        let project = root.join("tests/Tests.csproj");
        std::fs::write(&project, r#"<PackageReference Include="NUnit" />"#).unwrap();
        found(true, false);
        std::fs::write(&project, r#"<PackageReference Include="xunit" />"#).unwrap();
        found(false, true);
        let shared = tmp.path().join("Directory.Build.props");
        std::fs::write(
            shared,
            r#"<PackageReference Include="NUnit3TestAdapter" />"#,
        )
        .unwrap();
        found(true, true);
    }
}

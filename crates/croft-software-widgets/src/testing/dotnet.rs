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

/// Run a listed test. A name shaped like `Class.Method` selects that method,
/// and VSTest runs all rows of a parameterized one, even if a single row was
/// picked in the tree. A title someone wrote can have that shape too
/// (`checkout.succeeds`), so the name is also looked up as a display name.
/// `nunit` says whether a project here uses NUnit ([`uses_nunit`]).
pub fn one_args(name: &str, nunit: bool) -> Vec<String> {
    let method = vstest_fqn(name);
    let mut filter = display_name_filter(name, nunit);
    if is_method_path(&method) {
        filter = format!("FullyQualifiedName={}|{filter}", escape_filter(&method));
    }
    let mut args = all_args();
    args.extend([String::from("--filter"), filter]);
    args
}

/// Whether a project under `root`, or a `Directory.Build` file at or above
/// it, names NUnit.
pub fn uses_nunit(root: &Path) -> bool {
    let names_nunit = |path: &Path| {
        std::fs::read_to_string(path).is_ok_and(|text| text.to_ascii_lowercase().contains("nunit"))
    };
    root.ancestors().any(|dir| {
        ["Directory.Build.props", "Directory.Build.targets"]
            .iter()
            .any(|file| names_nunit(&dir.join(file)))
    }) || ignore::WalkBuilder::new(root)
        .require_git(false)
        .build()
        .flatten()
        .any(|entry| {
            let extension = entry.path().extension().and_then(|e| e.to_str());
            matches!(
                extension,
                Some("csproj" | "fsproj" | "vbproj" | "props" | "targets")
            ) && names_nunit(entry.path())
        })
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

/// The filter for a test by its display name. NUnit and MSTest call that
/// property `Name` and xUnit calls it `DisplayName`; each passes over the
/// other. NUnit's adapter re-parses the filter and rejects a value with a
/// space, a quote or a bracket in it, so where NUnit is in use a name that has
/// any is selected by the words in it: every test whose name has them all.
fn display_name_filter(name: &str, nunit: bool) -> String {
    let shown = name.replace("::", ".");
    let words: Vec<&str> = shown
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.')))
        .filter(|word| !word.is_empty())
        .collect();
    let on = |property: &str| match words[..] {
        [_, ..] if nunit && words != [shown.as_str()] => {
            let each: Vec<String> = words.iter().map(|w| format!("{property}~{w}")).collect();
            format!("({})", each.join("&"))
        }
        _ => format!("{property}={}", escape_property(&escape_filter(&shown))),
    };
    format!("{}|{}", on("Name"), on("DisplayName"))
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
        assert_eq!(
            one_args("MyApp.Tests.CalcTests::Adds", false),
            vec![
                "test",
                "--nologo",
                "--logger",
                "console;verbosity=normal",
                "--filter",
                "FullyQualifiedName=MyApp.Tests.CalcTests.Adds\
                 |Name=MyApp.Tests.CalcTests.Adds\
                 |DisplayName=MyApp.Tests.CalcTests.Adds",
            ]
        );
        // As listed by NUnit and MSTest, and by xUnit for a given title.
        let selects = |name: &str, nunit| one_args(name, nunit).pop().unwrap();
        for nunit in [false, true] {
            assert_eq!(selects("Adds", nunit), "Name=Adds|DisplayName=Adds");
            // A title that looks like a method's name.
            assert_eq!(
                selects(&canonicalize_name("checkout.succeeds"), nunit),
                "FullyQualifiedName=checkout.succeeds\
                 |Name=checkout.succeeds|DisplayName=checkout.succeeds"
            );
        }
        // Exact, so that `reads files twice` stays out of it.
        assert_eq!(
            selects("reads files", false),
            "Name=reads files|DisplayName=reads files"
        );
        assert_eq!(
            selects("Rows(1; \"5% b\")", false),
            r"Name=Rows\(1%3B %225%25 b%22\)|DisplayName=Rows\(1%3B %225%25 b%22\)"
        );
        // NUnit takes no such value.
        assert_eq!(
            selects("Pairs(1,\"a b\")", true),
            "(Name~Pairs&Name~1&Name~a&Name~b)\
             |(DisplayName~Pairs&DisplayName~1&DisplayName~a&DisplayName~b)"
        );
        assert_eq!(
            selects(&canonicalize_name("reads v1.2 files"), true),
            "(Name~reads&Name~v1.2&Name~files)\
             |(DisplayName~reads&DisplayName~v1.2&DisplayName~files)"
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
    fn finds_nunit_in_nested_projects_and_shared_build_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        std::fs::create_dir_all(root.join("tests")).unwrap();
        let project = root.join("tests/Tests.csproj");
        std::fs::write(&project, r#"<PackageReference Include="xunit" />"#).unwrap();
        assert!(!uses_nunit(&root));
        std::fs::write(&project, r#"<PackageReference Include="NUnit" />"#).unwrap();
        assert!(uses_nunit(&root));
        std::fs::remove_file(&project).unwrap();
        let shared = tmp.path().join("Directory.Build.props");
        std::fs::write(
            shared,
            r#"<PackageReference Include="NUnit3TestAdapter" />"#,
        )
        .unwrap();
        assert!(uses_nunit(&root));
    }
}

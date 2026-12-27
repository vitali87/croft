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

/// Run a listed test. One listed by its fully qualified name is a method,
/// and VSTest selects all rows of a parameterized method, even if a single
/// row was picked in the tree. Any other name is a display name.
pub fn one_args(name: &str) -> Vec<String> {
    let method = vstest_fqn(name);
    let filter = if is_method_path(&method) {
        format!("FullyQualifiedName={}", escape_filter(&method))
    } else {
        display_name_filter(name)
    };
    let mut args = all_args();
    args.extend([String::from("--filter"), filter]);
    args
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

/// The filter for a test known by its display name only. NUnit and MSTest
/// call that property `Name` and xUnit calls it `DisplayName`; each passes
/// over the other. NUnit's adapter re-parses the filter and rejects a value
/// with a space, a quote or a bracket in it, so a name that has any is
/// selected by the words in it: every test whose name has them all.
fn display_name_filter(name: &str) -> String {
    let shown = name.replace("::", ".");
    let words: Vec<&str> = shown
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.')))
        .filter(|word| !word.is_empty())
        .collect();
    let on = |property: &str| match words[..] {
        [] => format!("{property}={}", escape_filter(&shown)),
        [word] if word == shown => format!("{property}={word}"),
        _ => {
            let each: Vec<String> = words.iter().map(|w| format!("{property}~{w}")).collect();
            format!("({})", each.join("&"))
        }
    };
    format!("{}|{}", on("Name"), on("DisplayName"))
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
            one_args("MyApp.Tests.CalcTests::Adds(a: 1, b: 2)"),
            vec![
                "test",
                "--nologo",
                "--logger",
                "console;verbosity=normal",
                "--filter",
                "FullyQualifiedName=MyApp.Tests.CalcTests.Adds",
            ]
        );
        // As listed by NUnit and MSTest, and by xUnit for a given title.
        let selects = |name| one_args(name).pop().unwrap();
        assert_eq!(selects("Adds"), "Name=Adds|DisplayName=Adds");
        assert_eq!(
            selects("Pairs(1,\"a b\")"),
            "(Name~Pairs&Name~1&Name~a&Name~b)\
             |(DisplayName~Pairs&DisplayName~1&DisplayName~a&DisplayName~b)"
        );
        assert_eq!(
            selects(&canonicalize_name("reads v1.2 files")),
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
}

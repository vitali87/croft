//! Stream Node's built-in test reporter, Mocha's JSON and npm's exit
//! status through the same worker and failure channel as Jest and Vitest.

use super::*;
use crate::testing::nodetest::{package_test_script, script_invokes_node_test};
use base64::Engine;

const REPORTER: &str = include_str!("../../../assets/extensions/test-node/reporter.mjs");
const PREFIX: &str = "croft:node ";

/// A title supplied at the caret is a substring. The full name of a row
/// includes its enclosing suites, and the first segment is a filename.
fn scope(name: Option<&str>, exact: bool, suite: bool) -> (Option<&str>, Option<String>) {
    let Some(id) = name else { return (None, None) };
    if !is_js_file(id) {
        return (None, Some(regex_escape(id)));
    }
    let (file, leaf) = js_id_parts(id);
    let pattern = if exact {
        exact_title_anchor(id)
    } else if suite {
        suite_title_anchor(id)
    } else {
        leaf.map(regex_escape)
    };
    (Some(file), pattern)
}

/// Keep node and npm themselves on the host's PATH. Only the Mocha
/// binary comes from the project's node_modules/.bin.
fn tool(root: &Path, name: &str) -> Command {
    let mut cmd = Command::new(name);
    crate::node::put(&mut cmd, crate::node::dir().as_deref());
    cmd.current_dir(root)
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// A project may compile its TS tests to dist/test/*.js. Give those
/// results the same identity as the original declarations when possible.
fn source_name(root: &Path, path: &str) -> Option<String> {
    let path = Path::new(path);
    let rel = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    if rel.components().any(|s| {
        !matches!(
            s,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return None;
    }
    if let Ok(original) = rel.strip_prefix("dist") {
        let ts = original.with_extension(match original.extension()?.to_str()? {
            "mjs" => "mts",
            "cjs" => "cts",
            _ => "ts",
        });
        if root.join(&ts).is_file() {
            return Some(ts.to_string_lossy().replace('\\', "/"));
        }
    }
    Some(rel.to_string_lossy().replace('\\', "/"))
}

fn node_case(root: &Path, line: &str) -> Option<(TestCase, Option<String>)> {
    let entry: serde_json::Value = serde_json::from_str(line.strip_prefix(PREFIX)?).ok()?;
    let title = entry["name"].as_str()?;
    let name = match entry["file"].as_str().and_then(|f| source_name(root, f)) {
        Some(file) => format!("{file}::{title}"),
        None => title.to_owned(),
    };
    let status = match entry["status"].as_str()? {
        "pass" => TestStatus::Passed,
        "fail" => TestStatus::Failed,
        "skip" => TestStatus::Skipped,
        _ => return None,
    };
    Some((
        TestCase { name, status },
        entry["message"].as_str().map(str::to_owned),
    ))
}

/// An unadorned Node script with positional globs can be narrowed
/// to one file. Keep loaders, environment setup, lifecycle hooks and
/// compound scripts in npm, where Node still applies the title filter.
fn selected_file(root: &Path, script: &str, file: &str) -> Option<PathBuf> {
    let mut words = script.split_whitespace();
    if words.next()? != "node"
        || words.next()? != "--test"
        || words.any(|word| word.starts_with('-') || word.contains(['&', '|', ';', '>', '<']))
    {
        return None;
    }
    let package = std::fs::read_to_string(root.join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&package).ok()?;
    if !pkg["scripts"]["pretest"].is_null() || !pkg["scripts"]["posttest"].is_null() {
        return None;
    }
    let file = Path::new(file);
    if !file
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let selected = if script.contains("dist/") {
        let ext = match file.extension()?.to_str()? {
            "ts" => "js",
            "cts" => "cjs",
            "mts" => "mjs",
            _ => return None,
        };
        Path::new("dist").join(file).with_extension(ext)
    } else {
        file.to_owned()
    };
    root.join(&selected).is_file().then_some(selected)
}

pub(super) fn run_node_test(
    tx: &EpochTx,
    root: &Path,
    name: Option<&str>,
    exact: bool,
    suite: bool,
) -> Option<bool> {
    let (file, pattern) = scope(name, exact, suite);
    let script = package_test_script(root).filter(|s| script_invokes_node_test(s));
    let selected = script
        .as_deref()
        .zip(file)
        .and_then(|(s, f)| selected_file(root, s, f));
    let npm = script.is_some() && selected.is_none();
    let reporter = base64::engine::general_purpose::STANDARD.encode(REPORTER);
    let flag = format!("--test-reporter=data:text/javascript;base64,{reporter}");
    let cmd = if npm {
        // npm appends arguments *after* the script's globs. Node interprets
        // such options as filenames. NODE_OPTIONS is parsed before the
        // positional arguments, with no shell interpolation of a title.
        let mut cmd = tool(root, "npm");
        let mut opts = std::env::var("NODE_OPTIONS").unwrap_or_default();
        opts.push(' ');
        opts.push_str(&flag);
        if let Some(pattern) = pattern {
            opts.push_str(" --test-name-pattern=");
            opts.push_str(&serde_json::to_string(&pattern).ok()?);
        }
        cmd.arg("test").env("NODE_OPTIONS", opts);
        cmd
    } else {
        let mut cmd = tool(root, "node");
        cmd.arg("--test").arg(flag);
        if let Some(pattern) = pattern {
            cmd.arg(format!("--test-name-pattern={pattern}"));
        }
        if let Some(file) = selected.as_deref().or_else(|| file.map(Path::new)) {
            cmd.arg(Path::new(".").join(file));
        }
        cmd
    };
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let mut reported = false;
    let ok = run_streaming_shown(
        tx,
        cmd,
        |line| (!line.starts_with(PREFIX)).then(|| line.to_owned()),
        |line| {
            if let Some((case, message)) = node_case(&root, line) {
                if let Some(text) = &message {
                    output::push(output::CHANNEL_TESTS, OutputLevel::Info, text);
                }
                report_js_case(tx, &root, case, message.as_deref());
                reported = true;
            }
            Vec::new()
        },
    );
    if npm && !reported && name.is_none() {
        report_exit(tx, ok);
    }
    ok
}

/// Read the terminal JSON report even when a test logged text before it.
fn mocha_cases(root: &Path, text: &str) -> Vec<(TestCase, Option<String>)> {
    let Some(doc) = text
        .match_indices('{')
        .rev()
        .filter(|(i, _)| *i == 0 || text.as_bytes()[i - 1] == b'\n')
        .find_map(|(i, _)| serde_json::from_str::<serde_json::Value>(&text[i..]).ok())
    else {
        return Vec::new();
    };
    let mut cases = Vec::new();
    for (key, status) in [
        ("passes", TestStatus::Passed),
        ("failures", TestStatus::Failed),
        ("pending", TestStatus::Skipped),
    ] {
        for test in doc[key].as_array().into_iter().flatten() {
            let Some(title) = test["title"].as_str() else {
                continue;
            };
            let mut name = String::new();
            if let Some(file) = test["file"].as_str().and_then(|f| source_name(root, f)) {
                name.push_str(&file);
                name.push_str("::");
            }
            if let Some(suite) = test["fullTitle"]
                .as_str()
                .and_then(|s| s.strip_suffix(title))
                .map(str::trim_end)
                .filter(|s| !s.is_empty())
            {
                name.push_str(suite);
                name.push_str("::");
            }
            name.push_str(title);
            let err = &test["err"];
            let detail = err["stack"]
                .as_str()
                .or_else(|| err["message"].as_str())
                .map(str::to_owned);
            cases.push((TestCase { name, status }, detail));
        }
    }
    cases
}

pub(super) fn run_mocha(
    tx: &EpochTx,
    root: &Path,
    name: Option<&str>,
    exact: bool,
    suite: bool,
) -> Option<bool> {
    let (file, pattern) = scope(name, exact, suite);
    let mut cmd = js_cmd(root, "mocha", &["--reporter", "json"]);
    if let Some(pattern) = pattern {
        cmd.arg("--grep").arg(pattern);
    }
    if let Some(file) = file {
        cmd.arg(format!("./{file}"));
    }
    let mut report = String::new();
    let ok = run_streaming_shown(
        tx,
        cmd,
        |_| None,
        |line| {
            report.push_str(line);
            report.push('\n');
            Vec::new()
        },
    );
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let cases = mocha_cases(&root, &report);
    if cases.is_empty() && !report.trim().is_empty() {
        output::push(output::CHANNEL_TESTS, OutputLevel::Info, &report);
    }
    for (case, message) in cases {
        if let Some(text) = &message {
            output::push(output::CHANNEL_TESTS, OutputLevel::Info, text);
        }
        report_js_case(tx, &root, case, message.as_deref());
    }
    ok
}

fn report_exit(tx: &EpochTx, ok: Option<bool>) {
    if let Some(passed) = ok {
        tx.send(TestResponse::Case(TestCase {
            name: String::from("npm test"),
            status: if passed {
                TestStatus::Passed
            } else {
                TestStatus::Failed
            },
        }));
    }
}

/// Custom test scripts have no common result format. Keep their output
/// in Test Runner and report one stable case with the script's exit code.
pub(super) fn run_npm_test(tx: &EpochTx, root: &Path) -> Option<bool> {
    let mut cmd = tool(root, "npm");
    cmd.arg("test");
    let ok = run_streaming(tx, cmd, |_| Vec::new());
    report_exit(tx, ok);
    ok
}

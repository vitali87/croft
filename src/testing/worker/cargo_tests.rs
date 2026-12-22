//! Attribute each libtest result to the Cargo package and executable
//! that printed it. Cargo writes the target banners on stderr and the
//! results on stdout, so the two streams must stay in order (#1364).

use super::*;
use crate::testing::failure_site::FailureLog;
use std::collections::HashMap;

/// A selection made from a discovered row. Its display prefix is never
/// part of the filter libtest sees.
pub struct Selection<'a> {
    pub target: &'a str,
    pub filter: &'a str,
    pub flags: Vec<&'a str>,
}

pub fn selection(name: &str) -> Option<Selection<'_>> {
    let (target, filter) = name.split_once("::").unwrap_or((name, ""));
    let mut segments = target.split('/');
    let package = segments.next()?;
    let valid = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    };
    if !valid(package) {
        return None;
    }
    let mut flags = vec!["-p", package];
    match (segments.next()?, segments.next(), segments.next()) {
        ("lib", None, None) => flags.push("--lib"),
        ("bin", Some(t), None) if valid(t) => flags.extend(["--bin", t]),
        ("tests", Some(t), None) if valid(t) => flags.extend(["--test", t]),
        ("examples", Some(t), None) if valid(t) => flags.extend(["--example", t]),
        _ => return None,
    }
    Some(Selection {
        target,
        filter,
        flags,
    })
}

/// The executable filename includes Cargo's hash. Two targets called api
/// in different packages therefore have distinct keys even with a common
/// target directory. The package id retains hyphens that rustc replaces.
#[derive(Debug, Clone)]
struct Harness {
    target: String,
    source: PathBuf,
}

fn artifact(event: &serde_json::Value) -> Option<(String, Harness)> {
    if event["reason"] != "compiler-artifact" || event["profile"]["test"] != true {
        return None;
    }
    let exe = Path::new(event["executable"].as_str()?)
        .file_name()?
        .to_str()?;
    let id = event["package_id"].as_str()?;
    let package = match id.rsplit_once('#') {
        Some((_, fragment)) => match fragment.split_once('@') {
            Some((name, _)) => name,
            // A path package named after its own directory has only the
            // version in its fragment. Use the unescaped manifest path.
            None => Path::new(event["manifest_path"].as_str()?)
                .parent()?
                .file_name()?
                .to_str()?,
        },
        None => id.split_whitespace().next()?,
    };
    let target = &event["target"];
    let name = target["name"].as_str()?;
    let source = PathBuf::from(target["src_path"].as_str()?);
    let kind = match target["kind"][0].as_str()? {
        "test" => format!("tests/{name}"),
        "bin" => format!("bin/{name}"),
        "example" => format!("examples/{name}"),
        "lib" | "proc-macro" | "cdylib" | "rlib" | "dylib" | "staticlib" => String::from("lib"),
        _ => return None,
    };
    let target = format!("{package}/{kind}");
    selection(&target)?;
    Some((exe.to_owned(), Harness { target, source }))
}

#[derive(Default)]
struct Targets {
    built: bool,
    harnesses: HashMap<String, Harness>,
}

impl Targets {
    /// Read machine output only during the build. Tests can print
    /// arbitrary JSON and must not redefine a target.
    fn build_event(&mut self, line: &str) -> bool {
        if self.built || !line.starts_with('{') {
            return false;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        match event["reason"].as_str() {
            Some("compiler-artifact") => {
                if let Some((exe, harness)) = artifact(&event) {
                    self.harnesses.insert(exe, harness);
                }
            }
            Some("build-finished") => self.built = true,
            Some("build-script-executed") => {}
            _ => return false,
        }
        true
    }

    fn banner(&self, line: &str) -> Option<&Harness> {
        let running = line.trim().strip_prefix("Running ")?.strip_suffix(')')?;
        let (_, exe) = running.split_once(" (")?;
        self.harnesses.get(Path::new(exe).file_name()?.to_str()?)
    }
}

fn qualified(target: Option<&str>, name: String) -> String {
    match target {
        Some(prefix) => format!("{prefix}::{name}"),
        None => name,
    }
}

/// Insert `--message-format=json-render-diagnostics` after Cargo's test
/// subcommand (`cargo test` or `cargo llvm-cov test`, since `cargo llvm-cov`
/// only passes through unknown Cargo flags under its `test` subcommand).
pub(super) fn cargo_json_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut out = args.to_vec();
    let pos = if out.first() == Some(&"llvm-cov") && out.get(1) == Some(&"test") {
        2
    } else {
        1
    };
    out.insert(pos, "--message-format=json-render-diagnostics");
    out
}

/// Parse an ordered combined Cargo stdout/stderr line stream into target
/// bindings, qualified test cases, and failure details (#1364).
pub(super) fn stream_cargo_lines(
    root: &Path,
    tx: &EpochTx,
    lines: impl Iterator<Item = String>,
    list: bool,
    selected: Option<&str>,
) {
    let workspace = declares_workspace(root);
    let mut targets = Targets::default();
    let mut current = selected.map(str::to_owned);
    let mut failures = FailureLog::default();
    let send_failure = |target: Option<&str>, (name, detail)| {
        tx.send(TestResponse::Failure(qualified(target, name), detail));
    };
    for line in lines {
        if targets.build_event(&line) {
            continue;
        }
        output::push(output::CHANNEL_TESTS, OutputLevel::Info, &line);
        if let Some(progress) = cargo_progress(&line) {
            tx.send(TestResponse::Progress(progress));
        }
        let doc = line.trim_start().starts_with("Doc-tests ");
        let banner = targets.banner(&line);
        if doc || banner.is_some() {
            if let Some(failure) = failures.finish(root) {
                send_failure(current.as_deref(), failure);
            }
            failures = FailureLog::default();
            // A sole harness needs no qualification. Rustdoc's ids
            // already include the file and line, and have their own
            // exact-rerun logic.
            current = None;
            if let Some(harness) = banner
                && (workspace || selected.is_some() || targets.harnesses.len() > 1)
            {
                current = Some(harness.target.clone());
                tx.send(TestResponse::CargoTarget(
                    harness.target.clone(),
                    harness.source.clone(),
                ));
            }
            continue;
        }
        if let Some(failure) = failures.line(root, &line) {
            send_failure(current.as_deref(), failure);
        }
        let case = if list {
            parse_list_line(&line).map(|name| TestCase {
                name,
                status: TestStatus::NotRun,
            })
        } else {
            parse_test_line(&line)
        };
        if let Some(mut case) = case {
            if case.status == TestStatus::Failed {
                failures.failed(&case.name, false);
            }
            case.name = qualified(current.as_deref(), case.name);
            tx.send(TestResponse::Case(case));
        }
    }
    if let Some(failure) = failures.finish(root) {
        send_failure(current.as_deref(), failure);
    }
}

/// Get Cargo's artifact records in the same invocation as the list or
/// run. No extra build, manifest walk, or second test process is needed.
pub(super) fn run_cargo(
    root: &Path,
    tx: &EpochTx,
    args: &[&str],
    list: bool,
    selected: Option<&str>,
) -> Option<bool> {
    let args = cargo_json_args(args);
    let mut cmd = cargo_cmd(root, &args);
    let started = (|| -> std::io::Result<_> {
        let (read, write) = std::io::pipe()?;
        cmd.stdout(write.try_clone()?).stderr(write);
        Ok((read, tx.control.spawn(tx.request, &mut cmd).transpose()?))
    })();
    drop(cmd); // Close both parent writers before reading through EOF.
    let (reader, mut child) = match started {
        Ok((reader, Some(child))) => (reader, child),
        Ok((_, None)) => return Some(false),
        Err(e) => {
            output::push(
                output::CHANNEL_TESTS,
                OutputLevel::Error,
                &format!("failed to start cargo: {e}"),
            );
            return None;
        }
    };
    stream_cargo_lines(
        root,
        tx,
        BufReader::new(reader).lines().map_while(Result::ok),
        list,
        selected,
    );
    let status = child.wait();
    tx.control.finished();
    Some(status.is_ok_and(|s| s.success()))
}

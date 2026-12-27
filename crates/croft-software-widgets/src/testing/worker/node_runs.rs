//! Stream Node's built-in test reporter, Mocha's JSON and npm's exit
//! status through the same worker and failure channel as Jest and Vitest.

use super::*;
use crate::testing::nodetest::{resolve_mocha_script, resolve_node_test_script};
use base64::Engine;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

const REPORTER: &str = include_str!("../../../assets/extensions/test-node/reporter.mjs");

fn unique_node_prefix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("croft:node:{}-{seq}: ", std::process::id())
}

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
    node_env_cmd(root, name, crate::node::dir().as_deref())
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

fn node_case(root: &Path, line: &str, prefix: &str) -> Option<(TestCase, Option<String>)> {
    let entry: serde_json::Value = serde_json::from_str(line.strip_prefix(prefix)?).ok()?;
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

/// Split a single shell command (with single/double quotes and backslash
/// escapes), rejecting compound operators, redirects, and command substitution.
fn split_simple_shell(script: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            ch @ ('"' | '\\' | '$' | '`') => cur.push(ch),
                            other => {
                                cur.push('\\');
                                cur.push(other);
                            }
                        },
                        '$' | '`' => return None,
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next()?);
            }
            '&' | '|' | ';' | '>' | '<' | '`' | '$' | '(' | ')' => return None,
            ch => {
                in_word = true;
                cur.push(ch);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    (!out.is_empty()).then_some(out)
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn split_leading_envs(tokens: &[String]) -> (Vec<(String, String)>, &[String]) {
    let mut envs = Vec::new();
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx) {
        if let Some((k, v)) = tok.split_once('=')
            && is_env_name(k)
        {
            envs.push((k.to_owned(), v.to_owned()));
            idx += 1;
            continue;
        }
        break;
    }
    (envs, &tokens[idx..])
}

fn node_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-r" | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "--env-file"
            | "--env-file-if-exists"
            | "-C"
            | "--conditions"
            | "--test-timeout"
            | "--test-concurrency"
            | "--test-shard"
            | "--test-global-setup"
            | "--test-rerun-failures"
            | "--test-reporter"
            | "--test-reporter-destination"
            | "--test-name-pattern"
            | "--test-skip-pattern"
            | "--max-old-space-size"
            | "--diagnostic-dir"
            | "--input-type"
    )
}

struct ScopedNodePlan {
    envs: Vec<(String, String)>,
    flags: Vec<String>,
    target: PathBuf,
}

fn resolve_target_file(file: &str, uses_dist: bool) -> Option<PathBuf> {
    let file = Path::new(file);
    if !file
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    if uses_dist {
        let ext = match file.extension()?.to_str()? {
            "ts" => "js",
            "cts" => "cjs",
            "mts" => "mjs",
            _ => return None,
        };
        Some(Path::new("dist").join(file).with_extension(ext))
    } else {
        Some(file.to_owned())
    }
}

/// Extract environment assignments and Node options from a single-command
/// `node ... --test ...` script so file-scoped reruns keep env setup,
/// loaders, and lifecycle hooks while restricting execution to `file`.
fn parse_scoped_node_plan(script: &str, file: &str) -> Option<ScopedNodePlan> {
    let tokens = split_simple_shell(script)?;
    let (envs, rest) = split_leading_envs(&tokens);
    let bin = Path::new(rest.first()?)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rest.first()?);
    if bin != "node" {
        return None;
    }
    let mut saw_test = false;
    let mut flags = Vec::new();
    let mut uses_dist = false;
    let mut i = 1;
    while i < rest.len() {
        let tok = &rest[i];
        if tok == "--" {
            for pos in &rest[i + 1..] {
                if pos.starts_with("dist/") || pos.starts_with("./dist/") {
                    uses_dist = true;
                }
            }
            break;
        }
        if tok == "--test" {
            saw_test = true;
            i += 1;
            continue;
        }
        if tok.starts_with("--test-reporter=")
            || tok.starts_with("--test-reporter-destination=")
            || tok.starts_with("--test-name-pattern=")
        {
            i += 1;
            continue;
        }
        if matches!(
            tok.as_str(),
            "--test-reporter" | "--test-reporter-destination" | "--test-name-pattern"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            flags.push(tok.clone());
            if !tok.contains('=')
                && node_flag_takes_value(tok)
                && let Some(val) = rest.get(i + 1)
            {
                flags.push(val.clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if tok.starts_with("dist/") || tok.starts_with("./dist/") {
            uses_dist = true;
        }
        i += 1;
    }
    if !saw_test {
        return None;
    }
    let target = resolve_target_file(file, uses_dist)?;
    Some(ScopedNodePlan {
        envs,
        flags,
        target,
    })
}

fn run_npm_hooks(tx: &EpochTx, root: &Path, hooks: &[String]) -> Option<bool> {
    for hook in hooks {
        let mut cmd = tool(root, "npm");
        cmd.arg("run").arg(hook);
        match run_streaming(tx, cmd, |_| Vec::new()) {
            Some(true) => {}
            other => return other,
        }
    }
    Some(true)
}

pub(super) fn run_node_test(
    tx: &EpochTx,
    root: &Path,
    name: Option<&str>,
    exact: bool,
    suite: bool,
) -> Option<bool> {
    let (file, pattern) = scope(name, exact, suite);
    let resolved = resolve_node_test_script(root);
    let reporter = base64::engine::general_purpose::STANDARD.encode(REPORTER);
    let flag = format!("--test-reporter=data:text/javascript;base64,{reporter}");
    let prefix = unique_node_prefix();

    let (cmd, npm, post_hooks): (Command, bool, Vec<String>) = match (&resolved, file) {
        (Some(res), Some(file)) => {
            let Some(plan) = parse_scoped_node_plan(&res.leaf_script, file) else {
                output::push(
                    output::CHANNEL_TESTS,
                    OutputLevel::Info,
                    &format!(
                        "Cannot scope custom npm test script to {file} without running other test files."
                    ),
                );
                return Some(false);
            };
            if res.pre_hooks.is_empty() && !root.join(&plan.target).is_file() {
                output::push(
                    output::CHANNEL_TESTS,
                    OutputLevel::Info,
                    &format!("Test file {} does not exist.", plan.target.display()),
                );
                return Some(false);
            }
            if !res.pre_hooks.is_empty() {
                match run_npm_hooks(tx, root, &res.pre_hooks) {
                    Some(true) => {}
                    other => return other,
                }
                if !root.join(&plan.target).is_file() {
                    output::push(
                        output::CHANNEL_TESTS,
                        OutputLevel::Info,
                        &format!(
                            "Compiled test file {} was not found after pretest.",
                            plan.target.display()
                        ),
                    );
                    return Some(false);
                }
            }
            let mut cmd = tool(root, "node");
            for (k, v) in &plan.envs {
                cmd.env(k, v);
            }
            cmd.env("CROFT_NODE_TEST_PREFIX", &prefix);
            cmd.arg("--test").args(&plan.flags).arg(&flag);
            if let Some(pattern) = pattern {
                cmd.arg(format!("--test-name-pattern={pattern}"));
            }
            cmd.arg(Path::new(".").join(&plan.target));
            (cmd, false, res.post_hooks.clone())
        }
        (Some(_), None) => {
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
            cmd.arg("test")
                .env("NODE_OPTIONS", opts)
                .env("CROFT_NODE_TEST_PREFIX", &prefix);
            (cmd, true, Vec::new())
        }
        (None, file) => {
            let mut cmd = tool(root, "node");
            cmd.env("CROFT_NODE_TEST_PREFIX", &prefix);
            cmd.arg("--test").arg(&flag);
            if let Some(pattern) = pattern {
                cmd.arg(format!("--test-name-pattern={pattern}"));
            }
            if let Some(file) = file {
                cmd.arg(Path::new(".").join(file));
            }
            (cmd, false, Vec::new())
        }
    };

    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let mut reported = false;
    let mut ok = run_streaming_shown(
        tx,
        cmd,
        |line| (!line.starts_with(&prefix)).then(|| line.to_owned()),
        |line| {
            if let Some((case, message)) = node_case(&root_canon, line, &prefix) {
                if let Some(text) = &message {
                    output::push(output::CHANNEL_TESTS, OutputLevel::Info, text);
                }
                report_js_case(tx, &root_canon, case, message.as_deref());
                reported = true;
            }
            Vec::new()
        },
    );
    if ok == Some(true) && !post_hooks.is_empty() {
        match run_npm_hooks(tx, root, &post_hooks) {
            Some(true) => {}
            other => ok = other,
        }
    }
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

fn mocha_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-r" | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "-t"
            | "--timeout"
            | "--timeouts"
            | "-s"
            | "--slow"
            | "-u"
            | "--ui"
            | "--config"
            | "--package"
            | "--extension"
            | "--file"
            | "--exclude"
            | "--ignore"
            | "--retries"
            | "-j"
            | "--jobs"
            | "--spec"
            | "--node-option"
            | "-n"
            | "--global"
            | "--globals"
            | "-R"
            | "--reporter"
            | "-O"
            | "--reporter-option"
            | "--reporter-options"
            | "-g"
            | "--grep"
            | "-f"
            | "--fgrep"
    )
}

struct MochaScriptPlan {
    envs: Vec<(String, String)>,
    args: Vec<String>,
    explicit_config: Option<String>,
    no_config: bool,
    no_package: bool,
}

fn parse_mocha_script_plan(script: &str, include_specs: bool) -> Option<MochaScriptPlan> {
    let tokens = split_simple_shell(script)?;
    let (envs, rest) = split_leading_envs(&tokens);
    let mut idx = 0;
    let first_bin = Path::new(rest.get(idx)?)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rest.get(idx)?);
    if matches!(first_bin, "npx" | "pnpm" | "yarn") {
        idx += 1;
        while rest.get(idx).is_some_and(|t| t.starts_with('-')) {
            idx += 1;
        }
        if rest.get(idx).map(String::as_str) == Some("exec") {
            idx += 1;
        }
    }
    let bin = Path::new(rest.get(idx)?)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rest.get(idx)?);
    if bin != "mocha" {
        return None;
    }
    let mut args = Vec::new();
    let mut explicit_config = None;
    let mut no_config = false;
    let mut no_package = false;
    let mut i = idx + 1;
    while i < rest.len() {
        let tok = &rest[i];
        if tok == "--" {
            if include_specs {
                args.extend(rest[i..].iter().cloned());
            }
            break;
        }
        if matches!(
            tok.as_str(),
            "-R" | "--reporter" | "-O" | "--reporter-option" | "--reporter-options"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with("--reporter=")
            || tok.starts_with("--reporter-option=")
            || tok.starts_with("--reporter-options=")
        {
            i += 1;
            continue;
        }
        if !include_specs && matches!(tok.as_str(), "-g" | "--grep" | "-f" | "--fgrep" | "--spec") {
            i += 2;
            continue;
        }
        if !include_specs
            && (tok.starts_with("--grep=")
                || tok.starts_with("--fgrep=")
                || tok.starts_with("--spec="))
        {
            i += 1;
            continue;
        }
        if tok == "--no-config" {
            no_config = true;
            args.push(tok.clone());
            i += 1;
            continue;
        }
        if tok == "--no-package" {
            no_package = true;
            args.push(tok.clone());
            i += 1;
            continue;
        }
        if tok == "--config"
            && let Some(val) = rest.get(i + 1)
        {
            explicit_config = Some(val.clone());
            if include_specs {
                args.push(tok.clone());
                args.push(val.clone());
            }
            i += 2;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--config=") {
            explicit_config = Some(val.to_owned());
            if include_specs {
                args.push(tok.clone());
            }
            i += 1;
            continue;
        }
        if tok.starts_with('-') {
            args.push(tok.clone());
            if !tok.contains('=')
                && mocha_flag_takes_value(tok)
                && let Some(val) = rest.get(i + 1)
            {
                args.push(val.clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if include_specs {
            args.push(tok.clone());
        }
        i += 1;
    }
    Some(MochaScriptPlan {
        envs,
        args,
        explicit_config,
        no_config,
        no_package,
    })
}

fn read_json_object(path: &Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    let stripped = crate::jsonc::strip_jsonc(&text);
    serde_json::from_str::<serde_json::Value>(&stripped)
        .ok()?
        .as_object()
        .cloned()
}

fn strip_yaml_spec_key(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut saw_spec = false;
    let mut skipping_block = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if skipping_block {
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || indent > 0
                || trimmed.starts_with('-')
            {
                continue;
            }
            skipping_block = false;
        }
        if indent == 0 && (trimmed == "spec:" || trimmed.starts_with("spec:")) {
            saw_spec = true;
            let rest = trimmed["spec:".len()..].trim();
            if rest.is_empty() || rest.starts_with('#') {
                skipping_block = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    saw_spec.then_some(out)
}

struct TempConfigFile(PathBuf);

impl TempConfigFile {
    fn create(ext: &str, bytes: &[u8]) -> Option<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..8 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("croft-mocharc-{pid}-{seq}.{ext}"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(mut file) => {
                    if file.write_all(bytes).is_ok() {
                        return Some(Self(path));
                    }
                    let _ = std::fs::remove_file(&path);
                    return None;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Mocha concatenates configured `spec` globs with positional CLI files. For a
/// file-scoped rerun, clone the active JSON/JSONC/YAML/`package.json` Mocha
/// config with `spec` removed so setup options (like `require`) remain active
/// while only the requested file executes.
fn mocha_config_without_spec(
    root: &Path,
    explicit_config: Option<&str>,
    no_config: bool,
    no_package: bool,
) -> Option<(TempConfigFile, bool)> {
    let pkg_mocha = (!no_package)
        .then(|| read_json_object(&root.join("package.json")))
        .flatten()
        .and_then(|mut pkg| pkg.remove("mocha"))
        .and_then(|v| v.as_object().cloned());
    let pkg_has_spec = pkg_mocha.as_ref().is_some_and(|m| m.contains_key("spec"));

    let rc_path = if let Some(cfg) = explicit_config {
        let p = Path::new(cfg);
        Some(if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        })
    } else if !no_config {
        [
            ".mocharc.json",
            ".mocharc.jsonc",
            ".mocharc.yml",
            ".mocharc.yaml",
        ]
        .into_iter()
        .map(|n| root.join(n))
        .find(|p| p.is_file())
    } else {
        None
    };

    if let Some(path) = rc_path {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if matches!(ext, "yml" | "yaml") {
            let text = std::fs::read_to_string(&path).ok()?;
            if let Some(stripped) = strip_yaml_spec_key(&text) {
                let tmp = TempConfigFile::create("yml", stripped.as_bytes())?;
                return Some((tmp, pkg_has_spec));
            }
            if !pkg_has_spec {
                return None;
            }
        } else if let Some(mut cfg) = read_json_object(&path) {
            let rc_has_spec = cfg.remove("spec").is_some();
            if rc_has_spec || pkg_has_spec {
                let mut merged = serde_json::Map::new();
                if let Some(mut pkg_obj) = pkg_mocha {
                    pkg_obj.remove("spec");
                    merged.extend(pkg_obj);
                }
                merged.extend(cfg);
                let body = serde_json::to_vec(&merged).ok()?;
                let tmp = TempConfigFile::create("json", &body)?;
                return Some((tmp, pkg_has_spec));
            }
            return None;
        }
    }

    if pkg_has_spec && let Some(mut pkg_obj) = pkg_mocha {
        pkg_obj.remove("spec");
        let body = serde_json::to_vec(&pkg_obj).ok()?;
        let tmp = TempConfigFile::create("json", &body)?;
        return Some((tmp, true));
    }

    None
}

pub(super) fn run_mocha(
    tx: &EpochTx,
    root: &Path,
    name: Option<&str>,
    exact: bool,
    suite: bool,
) -> Option<bool> {
    let (file, pattern) = scope(name, exact, suite);
    let resolved = resolve_mocha_script(root);
    let plan = resolved
        .as_ref()
        .and_then(|res| parse_mocha_script_plan(&res.leaf_script, file.is_none()));
    if let Some(res) = &resolved
        && !res.pre_hooks.is_empty()
    {
        match run_npm_hooks(tx, root, &res.pre_hooks) {
            Some(true) => {}
            other => return other,
        }
    }
    let mut cmd = js_cmd(root, "mocha", &["--reporter", "json"]);
    let mut temp_config = None;
    let mut explicit_config = None;
    let mut no_config = false;
    let mut no_package = false;
    if let Some(plan) = plan {
        for (k, v) in plan.envs {
            cmd.env(k, v);
        }
        cmd.args(plan.args);
        explicit_config = plan.explicit_config;
        no_config = plan.no_config;
        no_package = plan.no_package;
    }
    if let Some(file) = file {
        if let Some((tmp, strip_pkg)) =
            mocha_config_without_spec(root, explicit_config.as_deref(), no_config, no_package)
        {
            cmd.arg("--config").arg(tmp.path());
            if strip_pkg && !no_package {
                cmd.arg("--no-package");
            }
            temp_config = Some(tmp);
        } else if let Some(cfg) = explicit_config {
            cmd.arg("--config").arg(cfg);
        }
        if let Some(pattern) = pattern {
            cmd.arg("--grep").arg(pattern);
        }
        cmd.arg(format!("./{file}"));
    } else if let Some(pattern) = pattern {
        cmd.arg("--grep").arg(pattern);
    }
    let mut report = String::new();
    let mut ok = run_streaming_shown(
        tx,
        cmd,
        |_| None,
        |line| {
            report.push_str(line);
            report.push('\n');
            Vec::new()
        },
    );
    drop(temp_config);
    if ok == Some(true)
        && let Some(res) = &resolved
        && !res.post_hooks.is_empty()
    {
        match run_npm_hooks(tx, root, &res.post_hooks) {
            Some(true) => {}
            other => ok = other,
        }
    }
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let cases = mocha_cases(&root_canon, &report);
    if cases.is_empty() && !report.trim().is_empty() {
        output::push(output::CHANNEL_TESTS, OutputLevel::Info, &report);
    }
    for (case, message) in cases {
        if let Some(text) = &message {
            output::push(output::CHANNEL_TESTS, OutputLevel::Info, text);
        }
        report_js_case(tx, &root_canon, case, message.as_deref());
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

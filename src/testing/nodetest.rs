//! Detect Node projects and list static test declarations without loading
//! JavaScript. Generated tests are supplied by the reporter on a real run.

use super::parse::is_js_test_file;
use crate::highlight::{LangKind, language_for};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Read `package.json`'s `scripts.test` when it is present, non-empty, and not
/// npm's default `"Error: no test specified"` placeholder (#999).
pub fn package_test_script(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&text).ok()?;
    let script = pkg.get("scripts")?.get("test")?.as_str()?.trim();
    if script.is_empty() || script.contains("Error: no test specified") {
        return None;
    }
    Some(script.to_string())
}

/// Whether `script` invokes Node's built-in test runner (`node ... --test`).
pub fn script_invokes_node_test(script: &str) -> bool {
    // Split chained shell commands (`&&`, `;`, `||`) and check if any segment
    // starts with `node` (optionally after env assignments like `NODE_ENV=test`)
    // and passes `--test`.
    for segment in script.split([';', '&', '|']) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let cmd_idx = tokens
            .iter()
            .position(|t| !t.contains('=') || t.starts_with('-'));
        let Some(idx) = cmd_idx else {
            continue;
        };
        let bin = Path::new(tokens[idx])
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(tokens[idx]);
        if bin == "node" && tokens[idx + 1..].contains(&"--test") {
            return true;
        }
    }
    false
}

/// A resolved `package.json` `scripts.test` entry point after following any
/// delegated `npm run <target>` chains, together with the `pre*` / `post*`
/// lifecycle hook names along the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackageScript {
    pub leaf_script: String,
    pub pre_hooks: Vec<String>,
    pub post_hooks: Vec<String>,
}

/// Whether `script` invokes Mocha (`mocha ...` or `npx mocha ...`).
pub fn script_invokes_mocha(script: &str) -> bool {
    for segment in script.split([';', '&', '|']) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let mut idx = match tokens
            .iter()
            .position(|t| !t.contains('=') || t.starts_with('-'))
        {
            Some(i) => i,
            None => continue,
        };
        let bin = Path::new(tokens[idx])
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(tokens[idx]);
        if matches!(bin, "npx" | "pnpm" | "yarn") {
            idx += 1;
            while tokens.get(idx).is_some_and(|t| t.starts_with('-')) {
                idx += 1;
            }
            if tokens.get(idx) == Some(&"exec") {
                idx += 1;
            }
        }
        if let Some(&tok) = tokens.get(idx) {
            let tool = Path::new(tok)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(tok);
            if tool == "mocha" {
                return true;
            }
        }
    }
    false
}

/// Follow a single-command `npm run <target>` / `npm run-script <target>`
/// delegation and return the target script name.
fn delegated_npm_script(script: &str) -> Option<&str> {
    if script.contains([';', '&', '|', '>', '<']) {
        return None;
    }
    let tokens: Vec<&str> = script.split_whitespace().collect();
    let idx = tokens
        .iter()
        .position(|t| !t.contains('=') || t.starts_with('-'))?;
    let bin = Path::new(tokens[idx])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tokens[idx]);
    if bin != "npm" {
        return None;
    }
    let sub = *tokens.get(idx + 1)?;
    if matches!(sub, "run" | "run-script") {
        let mut i = idx + 2;
        while tokens.get(i).is_some_and(|t| t.starts_with('-')) {
            i += 1;
        }
        let target = *tokens.get(i)?;
        if tokens.get(i + 1).is_none() {
            return Some(target);
        }
    }
    None
}

fn resolve_test_script_matching(
    root: &Path,
    predicate: fn(&str) -> bool,
) -> Option<ResolvedPackageScript> {
    let text = std::fs::read_to_string(root.join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&text).ok()?;
    let scripts = pkg.get("scripts")?.as_object()?;
    let mut current_name = "test";
    let mut visited = std::collections::HashSet::new();
    let mut pre_hooks = Vec::new();
    let mut post_hooks = Vec::new();
    loop {
        if !visited.insert(current_name.to_owned()) {
            return None;
        }
        let script = scripts.get(current_name)?.as_str()?.trim();
        if script.is_empty() || script.contains("Error: no test specified") {
            return None;
        }
        let pre = format!("pre{current_name}");
        if scripts
            .get(&pre)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        {
            pre_hooks.push(pre);
        }
        let post = format!("post{current_name}");
        if scripts
            .get(&post)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        {
            post_hooks.push(post);
        }
        if predicate(script) {
            post_hooks.reverse();
            return Some(ResolvedPackageScript {
                leaf_script: script.to_owned(),
                pre_hooks,
                post_hooks,
            });
        }
        current_name = delegated_npm_script(script)?;
    }
}

/// Resolve `package.json`'s `scripts.test` (following delegated `npm run`
/// targets) when it reaches `node --test`.
pub fn resolve_node_test_script(root: &Path) -> Option<ResolvedPackageScript> {
    resolve_test_script_matching(root, script_invokes_node_test)
}

/// Resolve `package.json`'s `scripts.test` (following delegated `npm run`
/// targets) when it invokes `mocha`.
pub fn resolve_mocha_script(root: &Path) -> Option<ResolvedPackageScript> {
    resolve_test_script_matching(root, script_invokes_mocha)
}

/// Whether `root` uses Node's built-in `node --test` runner (#999):
/// - `package.json` declares a script invoking `node --test`, OR
/// - a workspace test file imports `node:test`.
pub fn is_node_test_project(root: &Path) -> bool {
    if let Ok(text) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(scripts) = pkg.get("scripts").and_then(|s| s.as_object())
        && scripts
            .values()
            .filter_map(|v| v.as_str())
            .any(script_invokes_node_test)
    {
        return true;
    }
    // Detection also runs when the focused workspace package changes.
    // Bound both directory enumeration and bytes read, including on a
    // project with no matching files. Never enter a nested package.
    test_files(root, 512)
        .into_iter()
        .take(32)
        .any(|p| source(&p, 8192).is_some_and(|s| imports_module(&s, "node:test")))
}

fn source(path: &Path, limit: u64) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(limit)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn imports_module(src: &str, module: &str) -> bool {
    let double = format!("\"{module}\"");
    let single = format!("'{module}'");
    src.contains(&double) || src.contains(&single)
}

fn package_declares_dep(root: &Path, dep: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return false;
    };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ]
    .into_iter()
    .any(|section| pkg.get(section).and_then(|m| m.get(dep)).is_some())
}

fn has_mocha_project(root: &Path) -> bool {
    package_declares_dep(root, "mocha")
        || [
            ".mocharc.json",
            ".mocharc.jsonc",
            ".mocharc.yml",
            ".mocharc.yaml",
            ".mocharc.js",
            ".mocharc.cjs",
            ".mocharc.mjs",
        ]
        .into_iter()
        .any(|name| root.join(name).is_file())
}

/// Node's defaults include test/*.js, even without a .test suffix.
fn test_files(root: &Path, mut budget: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = std::collections::VecDeque::from([root.to_owned()]);
    while let Some(dir) = dirs.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                return files;
            }
            budget -= 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                if !matches!(
                    name,
                    "node_modules"
                        | "target"
                        | "dist"
                        | "out"
                        | "build"
                        | "coverage"
                        | "vendor"
                        | "venv"
                ) && !path.join("package.json").is_file()
                {
                    if matches!(name, "test" | "tests" | "__tests__" | "src") {
                        dirs.push_front(path);
                    } else {
                        dirs.push_back(path);
                    }
                }
                continue;
            }
            if !kind.is_file() || !is_js_test_file(name) {
                continue;
            }
            let stem = name.rsplit_once('.').map_or(name, |s| s.0);
            let in_tests = dir.strip_prefix(root).is_ok_and(|rel| {
                rel.components()
                    .any(|c| matches!(c.as_os_str().to_str(), Some("test" | "tests" | "__tests__")))
            });
            if in_tests
                || stem == "test"
                || stem.starts_with("test-")
                || [".test", ".spec", "_test", "-test"]
                    .iter()
                    .any(|s| stem.ends_with(s))
            {
                files.push(path);
            }
        }
    }
    files
}

/// Mocha gives a single space-separated parent title. Node reports each
/// suite separately. Both IDs begin with the project-relative filename.
#[cfg(test)]
pub fn discover_js_tests(root: &Path, mocha: bool) -> Vec<String> {
    discover_js_tests_excluding(root, mocha, &std::collections::HashSet::new())
}

/// Discover static JS tests, skipping files already claimed by another JS
/// runner (such as Vitest or Jest) or importing another framework's test API.
pub fn discover_js_tests_excluding(
    root: &Path,
    mocha: bool,
    claimed_files: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut cases = Vec::new();
    let mut parser = tree_sitter::Parser::new();
    let shared_with_mocha = !mocha && has_mocha_project(root);
    for file in test_files(root, 16_384).into_iter().take(512) {
        let Ok(relative) = file.strip_prefix(root) else {
            continue;
        };
        let rel = relative.to_string_lossy().replace('\\', "/");
        if claimed_files.contains(&rel) {
            continue;
        }
        let Some(src) = source(&file, 512 * 1024) else {
            continue;
        };
        // Never steal files that explicitly import another JS test runner.
        if imports_module(&src, "vitest") || imports_module(&src, "@jest/globals") {
            continue;
        }
        let uses_node_test = imports_module(&src, "node:test");
        if mocha && uses_node_test {
            continue;
        }
        if shared_with_mocha && !uses_node_test {
            continue;
        }
        let lang = match file.extension().and_then(|s| s.to_str()) {
            Some("ts" | "mts" | "cts") => LangKind::TypeScript,
            Some("tsx") => LangKind::Tsx,
            _ => LangKind::JavaScript,
        };
        let Some(language) = language_for(lang) else {
            continue;
        };
        if parser.set_language(&language).is_err() {
            continue;
        }
        let Some(tree) = parser.parse(&src, None) else {
            continue;
        };
        let mut stack = vec![(tree.root_node(), Vec::<String>::new())];
        while let Some((node, mut parents)) = stack.pop() {
            if node.kind() == "call_expression"
                && let Some(callee) = node.child_by_field_name("function")
                && let Some(args) = node.child_by_field_name("arguments")
                && let Some(first) = args.named_child(0)
                && matches!(first.kind(), "string" | "template_string")
            {
                let raw = &src[first.byte_range()];
                let callee = &src[callee.byte_range()];
                let name = callee.split('.').next().unwrap_or_default();
                if raw.len() >= 2 && !(raw.starts_with('`') && raw.contains("${")) {
                    let Some(inner) = raw.get(1..raw.len() - 1) else {
                        continue;
                    };
                    let title = super::locate::decode_js_string(inner);
                    match name {
                        "describe" | "suite" | "context" | "xdescribe" => {
                            parents.push(title.into_owned())
                        }
                        "test" | "it" | "specify" | "xit" => {
                            let mut id = rel.clone();
                            if !parents.is_empty() {
                                id.push_str("::");
                                id.push_str(&parents.join(if mocha { " " } else { "::" }));
                            }
                            cases.push(format!("{id}::{title}"));
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push((child, parents.clone()));
            }
        }
    }
    cases
}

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
    test_files(root, 512).into_iter().take(32).any(|p| {
        source(&p, 8192).is_some_and(|s| s.contains("\"node:test\"") || s.contains("'node:test'"))
    })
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
pub fn discover_js_tests(root: &Path, mocha: bool) -> Vec<String> {
    let mut cases = Vec::new();
    let mut parser = tree_sitter::Parser::new();
    for file in test_files(root, 16_384).into_iter().take(512) {
        let Some(src) = source(&file, 512 * 1024) else {
            continue;
        };
        let lang = match file.extension().and_then(|s| s.to_str()) {
            Some("ts" | "mts" | "cts") => LangKind::TypeScript,
            Some("tsx") => LangKind::Tsx,
            _ => LangKind::JavaScript,
        };
        if parser.set_language(&language_for(lang)).is_err() {
            continue;
        }
        let Some(tree) = parser.parse(&src, None) else {
            continue;
        };
        let Ok(relative) = file.strip_prefix(root) else {
            continue;
        };
        let rel = relative.to_string_lossy().replace('\\', "/");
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

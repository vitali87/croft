//! The workspace's dependencies, read without drawing anything: which
//! ecosystems the root's manifests name ([`detect_ecosystems`]), and the
//! packages each one depends on ([`fetch_dependencies`]): `cargo metadata`
//! for Rust, and a direct read of `package.json`, `go.mod`, `pyproject.toml`
//! or `requirements.txt` for the rest. The Explorer's DEPENDENCIES section
//! (`widgets/dependencies.rs`) draws them; the update check, the update
//! watcher and the test runner use `cargo_binary` to find cargo.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

/// A package ecosystem croft can list dependencies for, identified by the
/// manifest file it leaves in a project root. The discriminant order is the
/// order dependencies group under a polyglot root's combined list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ecosystem {
    Rust,
    Python,
    Node,
    Go,
}

impl Ecosystem {
    /// Title-cased name used in the ⋯ menu toggle, e.g. "Rust Dependencies".
    pub fn title(self) -> &'static str {
        match self {
            Ecosystem::Rust => "Rust",
            Ecosystem::Python => "Python",
            Ecosystem::Node => "Node",
            Ecosystem::Go => "Go",
        }
    }

    /// Upper-cased name used in the section header, e.g. "RUST DEPENDENCIES".
    pub fn upper(self) -> &'static str {
        match self {
            Ecosystem::Rust => "RUST",
            Ecosystem::Python => "PYTHON",
            Ecosystem::Node => "NODE",
            Ecosystem::Go => "GO",
        }
    }
}

/// One resolved dependency, tagged with the ecosystem it came from so a
/// polyglot root's list groups by language before name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub name: String,
    pub version: String,
    pub ecosystem: Ecosystem,
}

/// Detect which package ecosystems a workspace root belongs to, by the manifest
/// files present at its top level. Cheap (a handful of `exists` checks, no
/// subprocess), so it is safe to call on every re-root; the result drives both
/// the section's visibility and its header label. Order follows [`Ecosystem`]'s
/// discriminant order, de-duplicated (Python is listed once even with both a
/// `pyproject.toml` and a `requirements.txt`).
pub fn detect_ecosystems(root: &Path) -> Vec<Ecosystem> {
    let mut found = Vec::new();
    if root.join("Cargo.toml").is_file() {
        found.push(Ecosystem::Rust);
    }
    if root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file() {
        found.push(Ecosystem::Python);
    }
    if root.join("package.json").is_file() {
        found.push(Ecosystem::Node);
    }
    if root.join("go.mod").is_file() {
        found.push(Ecosystem::Go);
    }
    found
}

/// The manifests and lockfiles at the workspace root whose save or on-disk
/// change refreshes the Explorer's Dependencies view (#1074). A `Cargo.toml`
/// below the root counts too (a workspace member), see
/// [`is_manifest_or_lockfile`].
pub const ROOT_MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "pyproject.toml",
    "requirements.txt",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "go.mod",
    "go.sum",
];

/// [`ROOT_MANIFESTS`] as paths under `root`, present or not: the filesystem
/// poll stamps them so a manifest written where no watch reaches still
/// refreshes the Dependencies view (#1074).
pub fn root_manifest_paths(root: &Path) -> Vec<PathBuf> {
    ROOT_MANIFESTS.iter().map(|name| root.join(name)).collect()
}

/// Whether `path` is a dependency manifest or lockfile under `root` whose save
/// or on-disk change should refresh the Explorer's Dependencies view (#1074).
pub fn is_manifest_or_lockfile(root: &Path, path: &Path) -> bool {
    let rel_buf;
    let rel = match path.strip_prefix(root) {
        Ok(r) => r,
        Err(_) => {
            let Ok(c_root) = root.canonicalize() else {
                return false;
            };
            let c_path = path.canonicalize().ok().or_else(|| {
                let parent = path.parent()?.canonicalize().ok()?;
                Some(parent.join(path.file_name()?))
            });
            let Some(c_path) = c_path else {
                return false;
            };
            let Ok(stripped) = c_path.strip_prefix(&c_root) else {
                return false;
            };
            rel_buf = stripped.to_path_buf();
            rel_buf.as_path()
        }
    };
    let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let at_root = rel.parent().is_none_or(|p| p.as_os_str().is_empty());
    if name == "Cargo.toml" {
        // Workspace member Cargo.toml files also affect `cargo metadata`.
        return true;
    }
    at_root && ROOT_MANIFESTS.contains(&name)
}

/// Resolve the workspace's dependency set off the render thread, across every
/// detected ecosystem. Each ecosystem contributes a sorted, de-duplicated block
/// and the blocks concatenate in [`Ecosystem`] order. An empty vec means the
/// manifests parsed to nothing (or the relevant toolchain was unavailable) — the
/// panel renders that as an empty state, never an error.
pub fn fetch_dependencies(root: &Path) -> Vec<Dependency> {
    let mut deps = Vec::new();
    for eco in detect_ecosystems(root) {
        let mut block = match eco {
            Ecosystem::Rust => fetch_rust(root),
            Ecosystem::Python => fetch_python(root),
            Ecosystem::Node => fetch_node(root),
            Ecosystem::Go => fetch_go(root),
        };
        block.sort_by(|a: &Dependency, b: &Dependency| {
            a.name.cmp(&b.name).then(a.version.cmp(&b.version))
        });
        block.dedup();
        deps.append(&mut block);
    }
    deps
}

// --- Rust: `cargo metadata` (resolved, transitive) --------------------------

/// Minimal `cargo metadata` shape — only the fields the dependency list needs.
#[derive(Deserialize)]
struct CargoMetadata {
    packages: Vec<MetaPackage>,
    workspace_members: Vec<String>,
}

#[derive(Deserialize)]
struct MetaPackage {
    id: String,
    name: String,
    version: String,
}

/// Absolute path to the `cargo` binary. Prefers one on `PATH`, then the usual
/// rustup / Homebrew locations. A GUI-launched croft inherits the stripped
/// launchd `PATH` that omits `~/.cargo/bin`, so a bare `Command::new("cargo")`
/// silently fails to spawn there (the "No dependencies" bug) even though `git`
/// — which lives in `/usr/bin` — is found. Resolving by absolute path, like
/// croft already does for language servers, makes it launch-agnostic.
pub fn cargo_binary() -> PathBuf {
    let path_dirs = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let cargo_home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo").join("bin"));
    let dirs = path_dirs
        .into_iter()
        .chain(cargo_home)
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    // Last resort: let the OS resolve it and fail honestly into the empty state.
    crate::proc::find::first_in("cargo", dirs).unwrap_or_else(|| PathBuf::from("cargo"))
}

fn fetch_rust(root: &Path) -> Vec<Dependency> {
    let Some(path_str) = root.to_str() else {
        return Vec::new();
    };
    let cargo = cargo_binary();
    let mut cmd = Command::new(&cargo);
    cmd.args(["metadata", "--format-version", "1"])
        .current_dir(path_str);
    // Prepend cargo's own dir to the child PATH so the rustup shim can find its
    // sibling `rustc` even when croft launched with a stripped PATH.
    if let Some(dir) = cargo.parent() {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![dir.to_path_buf()];
        dirs.extend(std::env::split_paths(&existing));
        if let Ok(joined) = std::env::join_paths(dirs) {
            cmd.env("PATH", joined);
        }
    }
    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_cargo_metadata(&output.stdout)
}

/// Parse `cargo metadata --format-version 1` JSON into the list of non-workspace
/// dependency crates.
pub fn parse_cargo_metadata(json: &[u8]) -> Vec<Dependency> {
    let Ok(meta) = serde_json::from_slice::<CargoMetadata>(json) else {
        return Vec::new();
    };
    let members: std::collections::HashSet<&str> =
        meta.workspace_members.iter().map(String::as_str).collect();
    meta.packages
        .iter()
        .filter(|p| !members.contains(p.id.as_str()))
        .map(|p| Dependency {
            name: p.name.clone(),
            version: p.version.clone(),
            ecosystem: Ecosystem::Rust,
        })
        .collect()
}

// --- Node: package.json `dependencies` + `devDependencies` ------------------

fn fetch_node(root: &Path) -> Vec<Dependency> {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return Vec::new();
    };
    parse_package_json(&text)
}

/// Parse `package.json`'s `dependencies` and `devDependencies` maps into the
/// direct dependency list (the version is the manifest's range spec, e.g.
/// `^1.2.3`, shown verbatim).
pub fn parse_package_json(text: &str) -> Vec<Dependency> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    for key in ["dependencies", "devDependencies"] {
        let Some(map) = value.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, spec) in map {
            deps.push(Dependency {
                name: name.clone(),
                version: spec.as_str().unwrap_or_default().to_string(),
                ecosystem: Ecosystem::Node,
            });
        }
    }
    deps
}

// --- Go: go.mod `require` directives ----------------------------------------

fn fetch_go(root: &Path) -> Vec<Dependency> {
    let Ok(text) = std::fs::read_to_string(root.join("go.mod")) else {
        return Vec::new();
    };
    parse_go_mod(&text)
}

/// Parse `go.mod`'s `require` directives — both the single-line form
/// (`require module/path v1.2.3`) and the block form (`require ( … )`) — into
/// the module dependency list, dropping any trailing `// indirect` marker.
pub fn parse_go_mod(text: &str) -> Vec<Dependency> {
    let mut deps = Vec::new();
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.trim();
        if in_block {
            if line == ")" {
                in_block = false;
            } else if let Some(dep) = parse_go_require_entry(line) {
                deps.push(dep);
            }
            continue;
        }
        if line == "require (" {
            in_block = true;
        } else if let Some(rest) = line.strip_prefix("require ")
            && let Some(dep) = parse_go_require_entry(rest.trim())
        {
            deps.push(dep);
        }
    }
    deps
}

/// One `module/path v1.2.3` entry from a go.mod require directive; the trailing
/// `// indirect` comment (if any) is dropped.
fn parse_go_require_entry(line: &str) -> Option<Dependency> {
    if line.is_empty() || line.starts_with("//") {
        return None;
    }
    let mut parts = line.split_whitespace();
    let name = parts.next()?.to_string();
    let version = parts.next().unwrap_or_default().to_string();
    Some(Dependency {
        name,
        version,
        ecosystem: Ecosystem::Go,
    })
}

// --- Python: pyproject.toml (PEP 621 / PEP 735 / poetry) & requirements.txt -

fn normalize_pep503(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_dash = false;
        }
    }
    out
}

fn push_python_dep(
    deps: &mut Vec<Dependency>,
    seen: &mut std::collections::HashMap<String, usize>,
    dep: Dependency,
) {
    if dep.name.is_empty() {
        return;
    }
    // One row per package AND environment marker: `numpy==1.26.4;
    // python_version < '3.13'` and `numpy==2.1.0; python_version >= '3.13'`
    // are two requirements, not one written twice.
    let key = format!(
        "{};{}",
        normalize_pep503(&dep.name),
        pep508_marker(&dep.version)
    );
    if let Some(&idx) = seen.get(&key) {
        let cur = &mut deps[idx];
        let new_exact = dep.version.starts_with("==");
        let cur_exact = cur.version.starts_with("==");
        if (cur.version.is_empty() && !dep.version.is_empty()) || (new_exact && !cur_exact) {
            cur.version = dep.version;
        }
    } else {
        seen.insert(key, deps.len());
        deps.push(dep);
    }
}

/// The environment marker after a requirement's `;`, with its spaces
/// dropped and its quotes made single, so one marker spelled two ways
/// (`python_version < "3.13"`, `python_version<'3.13'`) compares equal.
/// Empty when there is none.
fn pep508_marker(version: &str) -> String {
    version
        .split_once(';')
        .map(|(_, marker)| {
            marker
                .split_whitespace()
                .collect::<String>()
                .replace('"', "'")
        })
        .unwrap_or_default()
}

fn fetch_python(root: &Path) -> Vec<Dependency> {
    let mut deps = Vec::new();
    let mut seen = std::collections::HashMap::new();
    if let Ok(text) = std::fs::read_to_string(root.join("pyproject.toml")) {
        for dep in parse_pyproject(&text) {
            push_python_dep(&mut deps, &mut seen, dep);
        }
    }
    let req_path = root.join("requirements.txt");
    if req_path.is_file() {
        let mut visited = std::collections::HashSet::new();
        let mut req_deps = Vec::new();
        collect_requirements_file(root, &req_path, 0, &mut visited, &mut req_deps);
        for dep in req_deps {
            push_python_dep(&mut deps, &mut seen, dep);
        }
    }
    deps
}

/// Read `path` and recursively follow `-r` / `--requirement` includes within
/// `root` (bounded depth and cycle-protected) (#974).
fn collect_requirements_file(
    root: &Path,
    path: &Path,
    depth: usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    out: &mut Vec<Dependency>,
) {
    const MAX_REQ_INCLUDE_DEPTH: usize = 8;
    if depth > MAX_REQ_INCLUDE_DEPTH {
        return;
    }
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if !canon.starts_with(&canon_root) || !visited.insert(canon) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let parent = path.parent().unwrap_or(root);
    for raw in text.lines() {
        let line = strip_req_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inc) = parse_req_include(line) {
            collect_requirements_file(root, &parent.join(inc), depth + 1, visited, out);
            continue;
        }
        if line.starts_with('-') {
            continue;
        }
        out.push(parse_pep508(line));
    }
}

fn strip_req_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    // pip treats `#` preceded by whitespace as an inline comment.
    let bytes = line.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && bytes[i - 1].is_ascii_whitespace() {
            return &line[..i];
        }
    }
    line
}

/// The file a `-r` / `--requirement` line includes, read as pip reads it:
/// the short form takes the file after a space or attached (`-r base.txt`,
/// `-rbase.txt`), the long form after a space or `=`
/// (`--requirement=base.txt`; `--requirementbase.txt` is no include).
fn parse_req_include(line: &str) -> Option<&str> {
    let target = if let Some(rest) = line.strip_prefix("--requirement") {
        if let Some(after_eq) = rest.strip_prefix('=') {
            after_eq
        } else if rest.starts_with(char::is_whitespace) {
            rest
        } else {
            return None;
        }
    } else {
        let rest = line.strip_prefix("-r")?;
        rest.strip_prefix('=').unwrap_or(rest)
    };
    let target = target.trim();
    (!target.is_empty()).then_some(target)
}

/// Parse `pyproject.toml` for direct, optional, and dev/group dependencies
/// (#974): handles PEP 621 (`[project].dependencies`,
/// `[project.optional-dependencies]`), PEP 735 (`[dependency-groups]`), and
/// Poetry (`[tool.poetry.dependencies]`, `[tool.poetry.dev-dependencies]`,
/// `[tool.poetry.group.*.dependencies]`).
pub fn parse_pyproject(text: &str) -> Vec<Dependency> {
    let Ok(table) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    let mut seen = std::collections::HashMap::new();

    if let Some(project) = table.get("project").and_then(|p| p.as_table()) {
        if let Some(list) = project.get("dependencies").and_then(|d| d.as_array()) {
            for item in list {
                if let Some(spec) = item.as_str() {
                    push_python_dep(&mut deps, &mut seen, parse_pep508(spec));
                }
            }
        }
        if let Some(extras) = project
            .get("optional-dependencies")
            .and_then(|d| d.as_table())
        {
            for list in extras.values().filter_map(|v| v.as_array()) {
                for item in list {
                    if let Some(spec) = item.as_str() {
                        push_python_dep(&mut deps, &mut seen, parse_pep508(spec));
                    }
                }
            }
        }
    }

    // PEP 735 `[dependency-groups]`: each group is an array of PEP 508 strings
    // or `{ include-group = "..." }` tables (whose target group is also walked).
    if let Some(groups) = table.get("dependency-groups").and_then(|g| g.as_table()) {
        for list in groups.values().filter_map(|v| v.as_array()) {
            for item in list {
                if let Some(spec) = item.as_str() {
                    push_python_dep(&mut deps, &mut seen, parse_pep508(spec));
                }
            }
        }
    }

    if let Some(poetry) = table
        .get("tool")
        .and_then(|t| t.get("poetry"))
        .and_then(|p| p.as_table())
    {
        for key in ["dependencies", "dev-dependencies"] {
            if let Some(map) = poetry.get(key).and_then(|d| d.as_table()) {
                collect_poetry_table(map, &mut deps, &mut seen);
            }
        }
        if let Some(groups) = poetry.get("group").and_then(|g| g.as_table()) {
            for group in groups.values().filter_map(|g| g.as_table()) {
                if let Some(map) = group.get("dependencies").and_then(|d| d.as_table()) {
                    collect_poetry_table(map, &mut deps, &mut seen);
                }
            }
        }
    }

    deps
}

fn collect_poetry_table(
    map: &toml::map::Map<String, toml::Value>,
    deps: &mut Vec<Dependency>,
    seen: &mut std::collections::HashMap<String, usize>,
) {
    for (name, spec) in map {
        if name == "python" {
            continue;
        }
        push_python_dep(
            deps,
            seen,
            Dependency {
                name: name.clone(),
                version: poetry_version_spec(spec),
                ecosystem: Ecosystem::Python,
            },
        );
    }
}

/// A poetry dependency value is either a bare version string (`"^2.0"`) or an
/// inline table carrying a `version` key alongside extras/markers.
fn poetry_version_spec(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        toml::Value::Table(t) => t
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// Parse a `requirements.txt`, one requirement per line, skipping blanks,
/// comments, and option lines (`-r other.txt`, `--hash …`).
#[cfg(any(test, feature = "test-hooks"))]
pub fn parse_requirements_txt(text: &str) -> Vec<Dependency> {
    text.lines()
        .map(strip_req_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('-'))
        .map(parse_pep508)
        .collect()
}

/// Split a PEP 508 requirement string (`requests>=2.0,<3 ; python_version>"3"`)
/// into its package name and the remaining version/marker spec. The name runs
/// up to the first version operator, bracket (extras), or marker separator.
fn parse_pep508(spec: &str) -> Dependency {
    let spec = spec.trim();
    let end = spec
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        .unwrap_or(spec.len());
    let name = spec[..end].to_string();
    let version = spec[end..].trim().to_string();
    Dependency {
        name,
        version,
        ecosystem: Ecosystem::Python,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO_SAMPLE: &str = r#"{
        "packages": [
            {"id": "ws 0.1.0 (path+file:///repo)", "name": "ws", "version": "0.1.0"},
            {"id": "serde 1.0.0 (registry+x)", "name": "serde", "version": "1.0.0"},
            {"id": "anyhow 1.0.5 (registry+x)", "name": "anyhow", "version": "1.0.5"}
        ],
        "workspace_members": ["ws 0.1.0 (path+file:///repo)"]
    }"#;

    #[test]
    fn cargo_metadata_excludes_workspace_members() {
        let deps = parse_cargo_metadata(CARGO_SAMPLE.as_bytes());
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"serde") && names.contains(&"anyhow"));
        assert!(
            !names.contains(&"ws"),
            "the workspace member is never listed"
        );
        assert!(deps.iter().all(|d| d.ecosystem == Ecosystem::Rust));
    }

    #[test]
    fn cargo_metadata_garbage_yields_empty() {
        assert!(parse_cargo_metadata(b"not json").is_empty());
    }

    #[test]
    fn package_json_reads_both_dependency_maps() {
        let json = r#"{
            "dependencies": {"react": "^18.0.0"},
            "devDependencies": {"typescript": "5.4.0"}
        }"#;
        let deps = parse_package_json(json);
        let react = deps.iter().find(|d| d.name == "react").expect("react");
        assert_eq!(react.version, "^18.0.0");
        assert_eq!(react.ecosystem, Ecosystem::Node);
        assert!(
            deps.iter()
                .any(|d| d.name == "typescript" && d.version == "5.4.0")
        );
    }

    #[test]
    fn go_mod_reads_block_and_strips_indirect() {
        let go = "module example.com/x\n\ngo 1.22\n\nrequire (\n\tgithub.com/pkg/errors v0.9.1\n\tgolang.org/x/sys v0.1.0 // indirect\n)\n";
        let deps = parse_go_mod(go);
        let errs = deps
            .iter()
            .find(|d| d.name == "github.com/pkg/errors")
            .expect("errors");
        assert_eq!(errs.version, "v0.9.1");
        assert_eq!(errs.ecosystem, Ecosystem::Go);
        let sys = deps
            .iter()
            .find(|d| d.name == "golang.org/x/sys")
            .expect("sys");
        assert_eq!(sys.version, "v0.1.0", "the // indirect comment is dropped");
    }

    #[test]
    fn go_mod_reads_single_line_require() {
        let deps = parse_go_mod("require github.com/spf13/cobra v1.8.0\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "github.com/spf13/cobra");
        assert_eq!(deps[0].version, "v1.8.0");
    }

    #[test]
    fn pyproject_pep621_dependencies() {
        let py =
            "[project]\nname = \"x\"\ndependencies = [\n  \"requests>=2.0\",\n  \"loguru\",\n]\n";
        let deps = parse_pyproject(py);
        let req = deps
            .iter()
            .find(|d| d.name == "requests")
            .expect("requests");
        assert_eq!(req.version, ">=2.0");
        assert_eq!(req.ecosystem, Ecosystem::Python);
        let loguru = deps.iter().find(|d| d.name == "loguru").expect("loguru");
        assert_eq!(loguru.version, "", "a bare requirement has no version spec");
    }

    #[test]
    fn pyproject_poetry_table_skips_python() {
        let py = "[tool.poetry.dependencies]\npython = \"^3.11\"\nrequests = \"^2.0\"\nrich = { version = \"^13.0\", optional = true }\n";
        let deps = parse_pyproject(py);
        assert!(
            !deps.iter().any(|d| d.name == "python"),
            "the python pin is not a dependency"
        );
        assert!(
            deps.iter()
                .any(|d| d.name == "requests" && d.version == "^2.0")
        );
        let rich = deps.iter().find(|d| d.name == "rich").expect("rich");
        assert_eq!(rich.version, "^13.0", "inline-table version is unwrapped");
    }

    #[test]
    fn requirements_txt_skips_comments_and_options() {
        let txt = "# top\nrequests==2.31.0\n\n-r other.txt\nloguru\n--hash=sha256:abc\n";
        let deps = parse_requirements_txt(txt);
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["requests", "loguru"]);
        assert_eq!(deps[0].version, "==2.31.0");
    }

    #[test]
    fn detect_ecosystems_lists_each_manifest_once() {
        let dir = std::env::temp_dir().join(format!("croft-deps-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        std::fs::write(dir.join("pyproject.toml"), "[project]\n").expect("py");
        std::fs::write(dir.join("requirements.txt"), "loguru\n").expect("reqs");
        let ecos = detect_ecosystems(&dir);
        assert_eq!(
            ecos,
            vec![Ecosystem::Rust, Ecosystem::Python],
            "Python listed once despite two manifests"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_ecosystems_empty_for_plain_folder() {
        let dir = std::env::temp_dir().join(format!("croft-deps-plain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(detect_ecosystems(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #974: Python dependencies include PEP 621 optional extras, PEP 735
    /// `[dependency-groups]`, Poetry dev/group tables, and `requirements.txt`
    /// (with `-r` includes) even when `pyproject.toml` also lists dependencies.
    #[test]
    fn python_deps_include_groups_optional_poetry_and_requirements_includes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("pyproject.toml"),
            r#"
[project]
name = "shop"
version = "0.1.0"
dependencies = ["requests[socks]>=2.31,<3", "pydantic ~= 2.7", "Django>=5.0"]

[project.optional-dependencies]
docs = ["mkdocs>=1.6", "mkdocs-material"]

[dependency-groups]
dev = ["pytest>=8", "ruff==0.6.9", {include-group = "lint"}]
lint = ["mypy"]

[tool.poetry.group.qa.dependencies]
python = "^3.11"
hypothesis = "^6.100"
"#,
        )
        .unwrap();
        std::fs::write(
            root.join("requirements-base.txt"),
            "attrs>=23.1  # dataclasses\n-r requirements.txt\n",
        )
        .unwrap();
        std::fs::write(
            root.join("requirements.txt"),
            "-r requirements-base.txt\nrequests==2.32.3\nflask>=3.0 ; sys_platform != \"win32\"\n",
        )
        .unwrap();

        let deps = fetch_python(root);
        let by_name: std::collections::HashMap<String, String> = deps
            .iter()
            .map(|d| (normalize_pep503(&d.name), d.version.clone()))
            .collect();
        for expected in [
            "requests",
            "pydantic",
            "django",
            "mkdocs",
            "mkdocs-material",
            "pytest",
            "ruff",
            "mypy",
            "hypothesis",
            "attrs",
            "flask",
        ] {
            assert!(
                by_name.contains_key(expected),
                "missing {expected} in {by_name:?}"
            );
        }
        assert!(
            !by_name.contains_key("python"),
            "python interpreter pin must stay excluded"
        );
        assert_eq!(
            by_name.get("requests").map(String::as_str),
            Some("==2.32.3"),
            "exact pin in requirements.txt should upgrade range from pyproject.toml"
        );
        assert_eq!(
            by_name.get("attrs").map(String::as_str),
            Some(">=23.1"),
            "inline comment in requirements-base.txt must be stripped"
        );
    }

    /// #974: requirements that differ only by environment marker stay
    /// separate rows (the same marker spelled two ways still merges), and a
    /// `-rbase.txt` include with its file attached is followed as pip does.
    #[test]
    fn python_deps_keep_marker_variants_and_follow_attached_includes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("pyproject.toml"),
            r#"
[project]
name = "shop"
version = "0.1.0"
dependencies = [
    "numpy==1.26.4; python_version < '3.13'",
    "numpy==2.1.0; python_version >= '3.13'",
    "pandas>=2; python_version < \"3.13\"",
]
"#,
        )
        .unwrap();
        std::fs::write(root.join("base.txt"), "attrs>=23.1\n").unwrap();
        std::fs::write(
            root.join("requirements.txt"),
            "-rbase.txt\npandas==2.2.2 ; python_version<'3.13'\n",
        )
        .unwrap();

        let deps = fetch_python(root);
        let versions = |name: &str| -> Vec<&str> {
            deps.iter()
                .filter(|d| d.name == name)
                .map(|d| d.version.as_str())
                .collect()
        };
        assert_eq!(
            versions("numpy"),
            [
                "==1.26.4; python_version < '3.13'",
                "==2.1.0; python_version >= '3.13'"
            ]
        );
        assert_eq!(
            versions("pandas"),
            ["==2.2.2 ; python_version<'3.13'"],
            "one marker spelled two ways is one requirement, pinned"
        );
        assert_eq!(versions("attrs"), [">=23.1"], "the attached include");
    }

    #[test]
    fn requirement_includes_take_the_file_as_pip_does() {
        assert_eq!(parse_req_include("-rbase.txt"), Some("base.txt"));
        assert_eq!(parse_req_include("-r base.txt"), Some("base.txt"));
        assert_eq!(parse_req_include("-r\tbase.txt"), Some("base.txt"));
        assert_eq!(parse_req_include("-r=base.txt"), Some("base.txt"));
        assert_eq!(
            parse_req_include("--requirement base.txt"),
            Some("base.txt")
        );
        assert_eq!(
            parse_req_include("--requirement=base.txt"),
            Some("base.txt")
        );
        assert_eq!(parse_req_include("--requirementbase.txt"), None);
        assert_eq!(parse_req_include("-r"), None);
        assert_eq!(parse_req_include("-r  "), None);
        assert_eq!(parse_req_include("-c constraints.txt"), None);
        assert_eq!(parse_req_include("--pre"), None);
    }
}

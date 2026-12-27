//! User-defined problem matchers (#252): regexes that turn command output
//! into PROBLEMS entries, extending the built-in table in
//! `build_matchers.rs` to tools it does not know, plus VS Code
//! `problemMatcher` mapping for tasks.json tasks and background/watch
//! matchers (`begins`/`ends` patterns) that repopulate PROBLEMS on every
//! recompile cycle of a long-running watcher without waiting for the
//! process to exit.
//!
//! Three sources feed one internal representation ([`CompiledMatcher`]):
//! - `matchers.json` next to `triggers.json` (`~/.config/croft/`, plus a
//!   workspace `.croft/matchers.json`) — croft-native schema with NAMED
//!   capture groups: `(?P<file>…)`, `(?P<line>…)`, `(?P<col>…)`,
//!   `(?P<severity>…)`, `(?P<message>…)`, `(?P<code>…)`.
//!   `columnUnit` selects `char` (default), `byte`, `display` or `utf16`.
//! - tasks.json `problemMatcher` — VS Code's schema: `$well-known` names
//!   map onto the built-in table; inline pattern objects (numeric group
//!   indices) translate into the same representation.
//! - the well-known table itself (`$tsc`, `$tsc-watch`, `$rustc`,
//!   `$eslint-stylish`, `$gcc`).
//!
//! Batch scanning happens at the `FinishedCommand` boundary like the
//! built-ins. Watch matchers run on the live stream: the trigger engine's
//! per-line scanner (`triggers::TriggerScanner`) already completes
//! escape-stripped primary-screen lines, so [`WatchEngine`] consumes those
//! lines rather than adding a second byte scanner — `begins` opens a
//! collection window, `ends` publishes the window's diagnostics as the
//! pane's new batch (replacing the previous one, so fixed errors clear).
//!
//! A matcher whose regex fails to compile is dropped with a warning
//! surfaced once at load; the stream path only ever sees compiled regexes.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use regex::Regex;

use crate::build_matchers::{BuildDiag, ColumnUnit};
use crate::lsp::manager::DiagnosticSeverity;

/// Hard cap on a watch window's collected lines: a watcher that never
/// prints its `ends` pattern must not grow memory without bound, and no
/// real compile cycle's diagnostics need more.
pub const WATCH_WINDOW_CAP: usize = 5000;

/// Where a diagnostic field comes from in a pattern's captures.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GroupRef {
    /// A named group (matchers.json style); absent groups resolve to None.
    Name(&'static str),
    /// A numeric group index (VS Code pattern style); 0 = whole match.
    Index(usize),
    /// The field is not captured by this pattern.
    None,
}

impl GroupRef {
    fn get<'t>(&self, caps: &regex::Captures<'t>) -> Option<&'t str> {
        match self {
            GroupRef::Name(n) => caps.name(n).map(|m| m.as_str()),
            GroupRef::Index(i) => caps.get(*i).map(|m| m.as_str()),
            GroupRef::None => None,
        }
    }
}

/// One compiled line pattern of a matcher's (possibly multi-line) sequence.
#[derive(Clone, Debug)]
struct CompiledPattern {
    regex: Regex,
    file: GroupRef,
    line: GroupRef,
    col: GroupRef,
    severity: GroupRef,
    message: GroupRef,
    code: GroupRef,
    /// VS Code `"loop": true` on the LAST pattern: it re-applies to each
    /// following line, emitting one diagnostic per match (eslint-style
    /// indented rows under a file header).
    loops: bool,
}

/// Watch-task window delimiters (VS Code `background.beginsPattern` /
/// `endsPattern`).
#[derive(Clone, Debug)]
pub struct Background {
    begins: Regex,
    ends: Regex,
    /// VS Code `activeOnStart`: the task starts already inside its first
    /// window, which may then close on `ends` with no `begins` ever seen
    /// (#1541). Only a task-assigned matcher opens a window this way.
    active_on_start: bool,
}

/// How a tasks.json `problemMatcher`'s `fileLocation` resolves captured file
/// paths (#1065), following VS Code's schema.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum FileLocation {
    /// Unspecified: leave captured paths untouched for the caller to resolve
    /// against the pane's cwd / workspace root.
    #[default]
    Default,
    /// `"absolute"` or `["absolute"]`.
    Absolute,
    /// `"relative"` or `["relative", "<dir>"]`.
    Relative(PathBuf),
    /// `"autoDetect"` or `["autoDetect", "<dir>"]`: try `base`, else
    /// `workspace` when the file exists there.
    AutoDetect { base: PathBuf, workspace: PathBuf },
    /// `["search", { "include": [...], "exclude": [...] }]`.
    Search {
        include: Vec<PathBuf>,
        exclude: Vec<PathBuf>,
    },
}

/// Drop `.` segments so resolved paths match editor keys in
/// `build_diagnostics` (e.g. `src/./pkg/mod.py` -> `src/pkg/mod.py`),
/// without reading the disk. `..` stays: whether `link/..` is the folder
/// holding `link` depends on whether `link` is a symlink, which only the
/// disk can say ([`resolve_on_disk`], on the worker). Only `/..`, which is
/// `/` whatever the links, goes.
fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::RootDir)) => {}
            other => out.push(other),
        }
    }
    out
}

/// `path` with each `..` worked out on the disk (#1065), as the OS reads
/// it: after a real folder it drops that folder, after a symlink it steps
/// out of the link's target, so `/ws/link/../main.c` with `link ->
/// /other/sub` is `/other/main.c`, not `/ws/main.c`. A `..` the disk cannot
/// answer for (after a missing entry, or in a relative path) stays as
/// written. Reads the disk only for such a `..` ([`steps_up`]), so a path
/// holding one resolves on the problem-paths worker; any other path comes
/// back as [`clean_path`] gives it, with no disk read.
fn resolve_on_disk(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut comps = path.components();
    while let Some(comp) = comps.next() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir
                if out.is_absolute()
                    && matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                let left = match std::fs::symlink_metadata(&out) {
                    Ok(meta) if meta.is_dir() => Some(out.clone()),
                    Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(&out)
                        .ok()
                        .filter(|target| target.is_dir()),
                    _ => None,
                };
                let Some(mut left) = left else {
                    out.push(comp);
                    out.extend(comps.by_ref());
                    break;
                };
                left.pop();
                out = left;
            }
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::RootDir)) => {}
            other => out.push(other),
        }
    }
    out
}

/// Whether [`resolve_on_disk`] reads the disk for `path`: it holds a `..`
/// that [`clean_path`] keeps, in an absolute path (#1065).
fn steps_up(path: &Path) -> bool {
    path.is_absolute()
        && clean_path(path)
            .components()
            .any(|c| c == Component::ParentDir)
}

/// A `fileLocation` directory with its variables expanded. `cwd` is the
/// task's working directory, `None` when only its shell can work it out
/// (`"cwd": "${HOME}/proj"`): a directory naming `${cwd}` is then unknown
/// too, and gives `None`, said once in OUTPUT · Matchers.
fn expand_location_dir(raw: &str, workspace: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    let ws = workspace.to_string_lossy();
    let mut expanded = raw
        .replace("${workspaceFolder}", &ws)
        .replace("${workspaceRoot}", &ws);
    if expanded.contains("${cwd}") {
        let Some(cwd) = cwd else {
            crate::output::push(
                "Matchers",
                crate::output::OutputLevel::Warn,
                &format!(
                    "tasks.json: fileLocation folder \"{raw}\" uses ${{cwd}}, which croft cannot work out for this task (its options.cwd is left to the shell); problem paths stay as the task printed them"
                ),
            );
            return None;
        };
        expanded = expanded.replace("${cwd}", &cwd.to_string_lossy());
    }
    let p = PathBuf::from(&expanded);
    Some(if p.is_absolute() || workspace.as_os_str().is_empty() {
        clean_path(&p)
    } else {
        clean_path(&workspace.join(p))
    })
}

/// A search's `include` or `exclude` folders: empty when none is given,
/// `None` when the list names a folder croft cannot work out. Leaving
/// that one out would search where the task did not ask (an `include`
/// list left empty falls back to the whole workspace) or where it ruled
/// out.
fn parse_dir_list(
    v: Option<&serde_json::Value>,
    workspace: &Path,
    cwd: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    match v {
        Some(serde_json::Value::String(s)) => Some(vec![expand_location_dir(s, workspace, cwd)?]),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str())
            .map(|s| expand_location_dir(s, workspace, cwd))
            .collect(),
        _ => Some(Vec::new()),
    }
}

/// `None` for a shape croft does not know, and for a base directory it
/// cannot work out, so captured paths keep resolving against the pane.
fn parse_file_location(
    v: &serde_json::Value,
    workspace: &Path,
    cwd: Option<&Path>,
) -> Option<FileLocation> {
    match v {
        serde_json::Value::String(s) => match s.as_str() {
            "absolute" => Some(FileLocation::Absolute),
            "relative" => Some(FileLocation::Relative(workspace.to_path_buf())),
            "autoDetect" => Some(FileLocation::AutoDetect {
                base: workspace.to_path_buf(),
                workspace: workspace.to_path_buf(),
            }),
            "search" => {
                let include = if workspace.as_os_str().is_empty() {
                    Vec::new()
                } else {
                    vec![workspace.to_path_buf()]
                };
                Some(FileLocation::Search {
                    include,
                    exclude: Vec::new(),
                })
            }
            _ => None,
        },
        serde_json::Value::Array(items) => {
            let mode = items.first()?.as_str()?;
            match mode {
                "absolute" => Some(FileLocation::Absolute),
                "relative" => {
                    let base = match items.get(1).and_then(|v| v.as_str()) {
                        Some(dir) => expand_location_dir(dir, workspace, cwd)?,
                        None => workspace.to_path_buf(),
                    };
                    Some(FileLocation::Relative(base))
                }
                "autoDetect" => {
                    let base = match items.get(1).and_then(|v| v.as_str()) {
                        Some(dir) => expand_location_dir(dir, workspace, cwd)?,
                        None => workspace.to_path_buf(),
                    };
                    Some(FileLocation::AutoDetect {
                        base,
                        workspace: workspace.to_path_buf(),
                    })
                }
                "search" => {
                    // A folder croft cannot work out leaves the whole
                    // location out, so paths stay as the task printed them
                    // rather than matching a file outside the asked scope.
                    let obj = items.get(1).and_then(|v| v.as_object());
                    let mut include =
                        parse_dir_list(obj.and_then(|o| o.get("include")), workspace, cwd)?;
                    if include.is_empty() && !workspace.as_os_str().is_empty() {
                        include.push(workspace.to_path_buf());
                    }
                    let exclude =
                        parse_dir_list(obj.and_then(|o| o.get("exclude")), workspace, cwd)?;
                    Some(FileLocation::Search { include, exclude })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_excluded_path(path: &Path, exclude: &[PathBuf]) -> bool {
    exclude.iter().any(|ex| path.starts_with(ex))
}

/// Strip `count` trailing path components, returning the ancestor directory.
fn strip_tail_components(path: &Path, count: usize) -> Option<PathBuf> {
    let mut out = path.to_path_buf();
    for _ in 0..count {
        if !out.pop() {
            return None;
        }
    }
    Some(out)
}

#[cfg(unix)]
type DirId = (u64, u64);
#[cfg(not(unix))]
type DirId = PathBuf;

#[cfg(unix)]
fn dir_identity(path: &Path) -> Option<DirId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    meta.is_dir().then_some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(path: &Path) -> Option<DirId> {
    let canon = path.canonicalize().ok()?;
    canon.is_dir().then_some(canon)
}

/// The directories a search walked through to reach one, from its include
/// root down (#1065). A link back to one of them is a cycle and ends that
/// branch; a second path to a directory elsewhere (`alias -> real`) is
/// walked too, since a diagnostic can name either.
struct Ancestry {
    id: DirId,
    parent: Option<std::rc::Rc<Ancestry>>,
}

fn ancestry_holds(mut chain: Option<&std::rc::Rc<Ancestry>>, id: &DirId) -> bool {
    while let Some(node) = chain {
        if node.id == *id {
            return true;
        }
        chain = node.parent.as_ref();
    }
    false
}

/// `chain` extended by `dir`, or `None` when `dir` is already on it. A
/// directory whose identity cannot be read keeps `chain` as it is.
fn descend(
    chain: &Option<std::rc::Rc<Ancestry>>,
    dir: &Path,
) -> Option<Option<std::rc::Rc<Ancestry>>> {
    match dir_identity(dir) {
        Some(id) if ancestry_holds(chain.as_ref(), &id) => None,
        Some(id) => Some(Some(std::rc::Rc::new(Ancestry {
            id,
            parent: chain.clone(),
        }))),
        None => Some(chain.clone()),
    }
}

/// Split a normalized relative path into `(leading_parent_dirs, tail, tail_component_count)`.
fn split_parent_prefix(norm: &Path) -> (usize, PathBuf, usize) {
    let mut up = 0usize;
    let mut tail = PathBuf::new();
    let mut tail_len = 0usize;
    let mut in_prefix = true;
    for comp in norm.components() {
        if in_prefix && matches!(comp, Component::ParentDir) {
            up += 1;
        } else {
            in_prefix = false;
            tail.push(comp);
            tail_len += 1;
        }
    }
    (up, tail, tail_len)
}

/// Single-pass inverted-index BFS for `FileLocation::Search` (#1065).
///
/// Instead of probing `dir.join(raw).is_file()` for every `(dir, diagnostic)`
/// pair (which is O(dirs * distinct_diagnostics) syscalls), we index unresolved
/// diagnostics by their basename once and inspect entries yielded by a single
/// BFS walk. Directory symlinks are followed with inode cycle detection;
/// nested parent-relative paths (`../src/main.c`) match via tracked ancestor
/// depths with zero per-diagnostic probes; and high-volume build/vendor
/// folders (`target`, `node_modules`) are deferred behind normal source
/// directories rather than pruned, so source directories named `target` still
/// resolve when needed.
fn resolve_search_batch(include: &[PathBuf], exclude: &[PathBuf], diags: &mut [BuildDiag]) {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::ffi::OsString;

    const MAX_DIRS: usize = 20_000;
    const MAX_DIRECT_PROBES: usize = 500;
    const TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

    struct SearchTarget {
        norm: PathBuf,
        up_count: usize,
        tail: PathBuf,
        tail_len: usize,
        /// Whether the walk can find it: a `..` past the leading ones
        /// (`link/../main.c`) can step out of a symlink's target, which no
        /// walked path spells, so only a probe through the OS finds it.
        walk: bool,
    }

    let started = std::time::Instant::now();
    let exclude: Vec<PathBuf> = exclude.iter().map(|d| resolve_on_disk(d)).collect();
    let exclude = exclude.as_slice();
    let roots: Vec<PathBuf> = include
        .iter()
        .map(|d| resolve_on_disk(d))
        .filter(|d| !is_excluded_path(d, exclude))
        .collect();
    if roots.is_empty() {
        return;
    }

    // Deduplicate relative diagnostic paths so repeated files resolve once.
    let mut raw_to_idx: HashMap<String, usize> = HashMap::new();
    let mut targets: Vec<SearchTarget> = Vec::new();
    let mut by_basename: HashMap<OsString, Vec<usize>> = HashMap::new();
    let mut parent_rel_indices: Vec<usize> = Vec::new();
    let mut needed_up_depths: Vec<usize> = Vec::new();

    for d in diags.iter() {
        if raw_to_idx.contains_key(&d.file) {
            continue;
        }
        let p = Path::new(&d.file);
        if p.is_absolute() {
            continue;
        }
        let norm = clean_path(p);
        let (up_count, tail, tail_len) = split_parent_prefix(&norm);
        let walk = !tail.components().any(|c| c == Component::ParentDir);
        let idx = targets.len();
        raw_to_idx.insert(d.file.clone(), idx);
        if up_count > 0 || !walk {
            parent_rel_indices.push(idx);
        }
        if up_count > 0 && walk && !needed_up_depths.contains(&up_count) {
            needed_up_depths.push(up_count);
        }
        if walk && let Some(name) = tail.file_name() {
            by_basename
                .entry(name.to_os_string())
                .or_default()
                .push(idx);
        }
        targets.push(SearchTarget {
            norm,
            up_count,
            tail,
            tail_len,
            walk,
        });
    }

    let mut resolved: Vec<Option<String>> = vec![None; targets.len()];

    // Check direct `root.join(norm)` for parent-relative targets that step
    // outside an include root (e.g. `../sibling/file.c`), and for those only
    // the OS can follow (`link/../main.c`). The OS finds the file; its `..`
    // are then worked out on the disk, never dropped by spelling alone.
    let mut probes = 0usize;
    'parent_loop: for &idx in &parent_rel_indices {
        for root in &roots {
            if probes >= MAX_DIRECT_PROBES || started.elapsed() >= TIME_BUDGET {
                break 'parent_loop;
            }
            probes += 1;
            let cand = root.join(&targets[idx].norm);
            if !cand.is_file() {
                continue;
            }
            let cand = resolve_on_disk(&cand);
            if !is_excluded_path(&cand, exclude) {
                resolved[idx] = Some(cand.to_string_lossy().into_owned());
                break;
            }
        }
    }

    // Single BFS walk across `roots`, matching both plain relative paths and
    // nested parent-relative paths via the inverted basename table.
    let mut remaining: usize = targets
        .iter()
        .enumerate()
        .filter(|(idx, t)| resolved[*idx].is_none() && t.walk && t.tail.file_name().is_some())
        .count();
    if remaining > 0 {
        type Walk = (usize, PathBuf, Option<std::rc::Rc<Ancestry>>);
        let mut queue: VecDeque<Walk> = VecDeque::new();
        let mut deferred_queue: VecDeque<Walk> = VecDeque::new();
        // Each directory carries the identities of those above it, so a
        // symlink cycle ends where it loops while every lexical path to a
        // directory (an alias beside its target, overlapping includes such
        // as `["/ws", "/ws/pkg"]`) is still walked.
        for (i, r) in roots.iter().enumerate() {
            if let Some(chain) = descend(&None, r) {
                queue.push_back((i, r.clone(), chain));
            }
        }

        // For nested `../...` targets: `(root_idx, up_count)` -> ancestor
        // directories reachable by stepping `up_count` levels up from any
        // visited directory under `roots[root_idx]`.
        let mut visited_ancestors: HashMap<(usize, usize), HashSet<PathBuf>> = HashMap::new();
        // Candidate file hits for `../...` targets encountered before a child
        // directory at depth `up_count` under their base was visited.
        let mut pending_parent_hits: Vec<(usize, usize, PathBuf, PathBuf)> = Vec::new();

        let mut visited = 0usize;
        while let Some((root_idx, dir, chain)) =
            queue.pop_front().or_else(|| deferred_queue.pop_front())
        {
            if remaining == 0 || visited >= MAX_DIRS || started.elapsed() >= TIME_BUDGET {
                break;
            }
            visited += 1;
            if is_excluded_path(&dir, exclude) {
                continue;
            }
            for &k in &needed_up_depths {
                if let Some(anc) = strip_tail_components(&dir, k) {
                    visited_ancestors
                        .entry((root_idx, k))
                        .or_default()
                        .insert(anc);
                }
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut subdirs: Vec<(bool, PathBuf, Option<std::rc::Rc<Ancestry>>)> = Vec::new();
            let mut matched_files: Vec<(OsString, PathBuf)> = Vec::new();
            for entry in entries.filter_map(Result::ok) {
                let name = entry.file_name();
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_dir() {
                    if name.to_str() == Some(".git") {
                        continue;
                    }
                    let sub = entry.path();
                    if !is_excluded_path(&sub, exclude)
                        && let Some(sub_chain) = descend(&chain, &sub)
                    {
                        let defer = matches!(name.to_str(), Some("node_modules" | "target"));
                        subdirs.push((defer, sub, sub_chain));
                    }
                } else if ft.is_symlink() {
                    let path = entry.path();
                    if is_excluded_path(&path, exclude) {
                        continue;
                    }
                    if let Some(id) = dir_identity(&path) {
                        if name.to_str() != Some(".git") && !ancestry_holds(chain.as_ref(), &id) {
                            let defer = matches!(name.to_str(), Some("node_modules" | "target"));
                            let sub_chain = Some(std::rc::Rc::new(Ancestry {
                                id,
                                parent: chain.clone(),
                            }));
                            subdirs.push((defer, path, sub_chain));
                        }
                    } else if by_basename.contains_key(&name) && path.is_file() {
                        matched_files.push((name, path));
                    }
                } else if ft.is_file() && by_basename.contains_key(&name) {
                    let path = entry.path();
                    if !is_excluded_path(&path, exclude) {
                        matched_files.push((name, path));
                    }
                }
            }
            matched_files.sort_by(|a, b| a.1.cmp(&b.1));
            for (name, path) in matched_files {
                let Ok(rel) = path.strip_prefix(&roots[root_idx]) else {
                    continue;
                };
                if let Some(indices) = by_basename.get(&name) {
                    for &idx in indices {
                        if resolved[idx].is_some() {
                            continue;
                        }
                        let target = &targets[idx];
                        if target.up_count == 0 {
                            if rel.ends_with(&target.tail) {
                                resolved[idx] =
                                    Some(clean_path(&path).to_string_lossy().into_owned());
                                remaining -= 1;
                            }
                        } else if path.ends_with(&target.tail)
                            && let Some(base) = strip_tail_components(&path, target.tail_len)
                        {
                            if visited_ancestors
                                .get(&(root_idx, target.up_count))
                                .is_some_and(|set| set.contains(&base))
                            {
                                resolved[idx] =
                                    Some(clean_path(&path).to_string_lossy().into_owned());
                                remaining -= 1;
                            } else {
                                pending_parent_hits.push((root_idx, idx, base, path.clone()));
                            }
                        }
                    }
                }
                if remaining == 0 {
                    break;
                }
            }
            if remaining == 0 {
                break;
            }
            subdirs.sort_by(|a, b| a.1.cmp(&b.1));
            for (defer, sub, sub_chain) in subdirs {
                if defer {
                    deferred_queue.push_back((root_idx, sub, sub_chain));
                } else {
                    queue.push_back((root_idx, sub, sub_chain));
                }
            }
        }

        // Resolve any parent-relative file hit whose sibling/child directory
        // was visited later in the BFS walk.
        for (root_idx, idx, base, path) in pending_parent_hits {
            if resolved[idx].is_some() {
                continue;
            }
            let up_count = targets[idx].up_count;
            if visited_ancestors
                .get(&(root_idx, up_count))
                .is_some_and(|set| set.contains(&base))
            {
                resolved[idx] = Some(clean_path(&path).to_string_lossy().into_owned());
            }
        }
    }

    for d in diags.iter_mut() {
        if let Some(&idx) = raw_to_idx.get(&d.file)
            && let Some(hit) = resolved[idx].as_ref()
        {
            d.file = hit.clone();
        }
    }
}

impl FileLocation {
    /// Whether resolving `diags`' paths against this location reads the
    /// disk: a `search` walks its folders, and an `autoDetect` whose base is
    /// not the workspace checks where each file is. A plain join reads it
    /// only for a path that steps up with `..` (`../main.c`), worked out on
    /// the disk so it names the file as an open editor does (#1065).
    fn reads_disk(&self, diags: &[BuildDiag]) -> bool {
        match self {
            FileLocation::Search { .. } => true,
            FileLocation::AutoDetect { .. } if self.probes() => true,
            FileLocation::AutoDetect { base, .. } | FileLocation::Relative(base) => {
                !base.as_os_str().is_empty()
                    && diags.iter().any(|d| {
                        let p = Path::new(&d.file);
                        !p.is_absolute() && steps_up(&base.join(p))
                    })
            }
            FileLocation::Default | FileLocation::Absolute => false,
        }
    }

    /// Whether this is an `autoDetect` whose base is not the workspace, so
    /// it checks which of the two holds each file.
    fn probes(&self) -> bool {
        match self {
            FileLocation::AutoDetect { base, workspace } => {
                !base.as_os_str().is_empty()
                    && !workspace.as_os_str().is_empty()
                    && clean_path(base) != clean_path(workspace)
            }
            _ => false,
        }
    }

    /// Resolve every diagnostic's file path in `diags`, memoizing repeated
    /// filenames (#1065). May read the disk (see [`Self::reads_disk`]), so
    /// the UI loop and a pane's reader never call it for such a location:
    /// [`ScannedBatch`] carries the work to a worker.
    fn resolve_batch(&self, diags: &mut [BuildDiag]) {
        if *self == FileLocation::Default || diags.is_empty() {
            return;
        }
        if let FileLocation::Search { include, exclude } = self {
            resolve_search_batch(include, exclude, diags);
            return;
        }
        let mut cache: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for d in diags.iter_mut() {
            if let Some(cached) = cache.get(&d.file) {
                d.file = cached.clone();
                continue;
            }
            let raw = d.file.clone();
            let resolved = self.resolve_non_search(&raw);
            cache.insert(raw, resolved.clone());
            d.file = resolved;
        }
    }

    fn resolve_non_search(&self, raw: &str) -> String {
        let p = Path::new(raw);
        match self {
            FileLocation::Default | FileLocation::Absolute | FileLocation::Search { .. } => {
                raw.to_string()
            }
            FileLocation::Relative(base) => {
                if p.is_absolute() || base.as_os_str().is_empty() {
                    raw.to_string()
                } else {
                    // A join. A `..` in it is worked out on the disk, on the
                    // worker ([`Self::reads_disk`]): `src/../main.c` is
                    // `main.c`, as an open editor names it, and
                    // `link/../main.c` steps out of the link's target.
                    resolve_on_disk(&base.join(p))
                        .to_string_lossy()
                        .into_owned()
                }
            }
            FileLocation::AutoDetect { base, workspace } => {
                if p.is_absolute() {
                    return raw.to_string();
                }
                if base.as_os_str().is_empty() {
                    return raw.to_string();
                }
                let cand = clean_path(&base.join(p));
                // When `base` and `workspace` are the same directory (or no
                // separate workspace root is configured), `cand` is always the
                // unique answer — no probe, and only a `..` reads the disk,
                // as for `relative`.
                if !self.probes() {
                    return resolve_on_disk(&cand).to_string_lossy().into_owned();
                }
                // Every file is checked, however many the batch names: this
                // runs off the UI loop and the pane's reader, so the base
                // stays preferred for the last diagnostic as for the first.
                // The OS follows any `..` to the file it checks, and the
                // path kept is that file's.
                if cand.is_file() {
                    return resolve_on_disk(&cand).to_string_lossy().into_owned();
                }
                let ws_cand = clean_path(&workspace.join(p));
                if ws_cand.is_file() {
                    return resolve_on_disk(&ws_cand).to_string_lossy().into_owned();
                }
                resolve_on_disk(&cand).to_string_lossy().into_owned()
            }
        }
    }
}

/// One scan's diagnostics, each run of them with the `fileLocation` its
/// paths still resolve against (#1065). A matcher list (`["$tsc", {...}]`)
/// gives one run per matcher, in order. Resolving a `search`, a probing
/// `autoDetect`, or a join that steps up with `..` reads the disk, which
/// neither the UI loop nor a pane's reader may wait on: they hand a batch
/// that [`Self::reads_disk`] to a worker, which calls [`Self::resolve`].
#[derive(Clone, Debug, Default)]
pub struct ScannedBatch {
    runs: Vec<(FileLocation, Vec<BuildDiag>)>,
}

impl ScannedBatch {
    /// Diagnostics whose paths need no resolving.
    pub fn resolved(diags: Vec<BuildDiag>) -> Self {
        Self {
            runs: vec![(FileLocation::Default, diags)],
        }
    }

    /// The diagnostics as captured, paths not yet resolved.
    pub fn diags(&self) -> impl Iterator<Item = &BuildDiag> {
        self.runs.iter().flat_map(|(_, diags)| diags)
    }

    pub fn len(&self) -> usize {
        self.runs.iter().map(|(_, diags)| diags.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Identify generic compiler rows while a finished task's command
    /// line is still available. File resolution preserves the units.
    pub fn identify_columns(&mut self, command: &str, preference: Option<ColumnUnit>) {
        crate::build_matchers::identify_columns(
            self.runs.iter_mut().flat_map(|(_, rows)| rows),
            command,
            preference,
        );
    }

    /// Whether [`Self::resolve`] reads the disk.
    pub fn reads_disk(&self) -> bool {
        self.runs
            .iter()
            .any(|(loc, diags)| !diags.is_empty() && loc.reads_disk(diags))
    }

    /// The diagnostics with their paths resolved, in scan order.
    pub fn resolve(self) -> Vec<BuildDiag> {
        let mut out = Vec::with_capacity(self.len());
        for (loc, mut diags) in self.runs {
            loc.resolve_batch(&mut diags);
            out.extend(diags);
        }
        out
    }
}

/// One matcher, from any source, compiled and ready to scan.
#[derive(Clone, Debug)]
pub struct CompiledMatcher {
    pub name: String,
    /// The unit used by a custom pattern's column capture.
    column_unit: ColumnUnit,
    /// Empty ⇒ delegate batch scanning to the built-in table
    /// (`build_matchers::scan`), optionally narrowed by `builtin_filter`.
    patterns: Vec<CompiledPattern>,
    /// For well-known `$names`: keep only built-in diags with this source
    /// tag (`$gcc` ⇒ "build"), so the task reports what VS Code would.
    builtin_filter: Option<&'static str>,
    /// Extra severity words beyond error/warning/info ("E" ⇒ error, …).
    severity_map: BTreeMap<String, DiagnosticSeverity>,
    /// Glob over the finished command line (batch scans only): the matcher
    /// fires only for commands it claims. No glob ⇒ every command.
    applies_to: Option<String>,
    /// How captured file paths are resolved (`tasks.json` `fileLocation`, #1065).
    file_location: FileLocation,
    pub background: Option<Background>,
    /// The rest of a tasks.json matcher list (`["$tsc", "$eslint-stylish"]`):
    /// batch scans run each and concatenate, as VS Code does (#1240).
    also: Vec<CompiledMatcher>,
}

/// Severity words every matcher understands; `severity_map` extends them.
fn severity_word(word: &str, map: &BTreeMap<String, DiagnosticSeverity>) -> DiagnosticSeverity {
    if let Some(s) = map.get(word).or_else(|| map.get(&word.to_lowercase())) {
        return *s;
    }
    match word.to_lowercase().as_str() {
        "error" | "fatal error" | "fatal" | "err" | "e" => DiagnosticSeverity::Error,
        "warning" | "warn" | "w" => DiagnosticSeverity::Warning,
        "hint" => DiagnosticSeverity::Hint,
        _ => DiagnosticSeverity::Information,
    }
}

fn parse_severity_name(s: &str) -> Option<DiagnosticSeverity> {
    match s.to_lowercase().as_str() {
        "error" => Some(DiagnosticSeverity::Error),
        "warning" => Some(DiagnosticSeverity::Warning),
        "info" | "information" => Some(DiagnosticSeverity::Information),
        "hint" => Some(DiagnosticSeverity::Hint),
        _ => None,
    }
}

/// Minimal glob: `*` matches any run (including empty), `?` one char,
/// everything else literal. Matched against the trimmed command line.
fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| inner(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && inner(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && inner(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.trim().chars().collect();
    inner(&p, &t)
}

/// 1-based tool coordinate → the 0-based one PROBLEMS uses.
fn zero(n: Option<&str>) -> u32 {
    n.and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .saturating_sub(1)
}

impl CompiledMatcher {
    /// Whether this matcher claims `command` (batch scans; watch windows
    /// are gated by `begins` instead).
    pub fn applies_to_command(&self, command: &str) -> bool {
        self.applies_to
            .as_deref()
            .is_none_or(|g| glob_match(g, command))
    }

    /// Whether an `applies_to` glob limits the commands it scans (#948); a
    /// glob that claims every command (`*`) does not.
    pub fn scoped(&self) -> bool {
        !self.applies_to_command("\0")
    }

    /// Whether [`MatcherSet::scan_batch`] runs this matcher's own patterns
    /// over `command`'s output (#948).
    pub fn scans(&self, command: &str) -> bool {
        !self.patterns.is_empty() && self.applies_to_command(command)
    }

    /// Scan a whole output block (a finished command, or a watch window).
    /// Resolves the paths in place, so it may read the disk: the UI loop and
    /// a pane's reader use [`Self::scan`].
    pub fn scan_batch(&self, output: &str) -> Vec<BuildDiag> {
        self.scan(output).resolve()
    }

    /// Scan a whole output block, leaving the `fileLocation` paths to
    /// resolve (#1065).
    pub fn scan(&self, output: &str) -> ScannedBatch {
        let mut batch = ScannedBatch {
            runs: vec![(self.file_location.clone(), self.scan_batch_own(output))],
        };
        for m in &self.also {
            batch.runs.extend(m.scan(output).runs);
        }
        batch
    }

    /// [`Self::scan`] for this matcher alone, without the rest of its list.
    fn scan_batch_own(&self, output: &str) -> Vec<BuildDiag> {
        if self.patterns.is_empty() {
            let mut diags = crate::build_matchers::scan(output);
            if let Some(tag) = self.builtin_filter {
                diags.retain(|d| d.source == tag);
            }
            diags
        } else {
            let lines: Vec<&str> = output.lines().collect();
            let mut diags = Vec::new();
            let mut i = 0;
            while i < lines.len() {
                match self.try_sequence_at(&lines, i, &mut diags) {
                    Some(consumed) => i += consumed.max(1),
                    None => i += 1,
                }
            }
            diags
        }
    }

    /// Try the full pattern sequence anchored at `lines[start]`. On success
    /// pushes the diagnostics and returns how many lines were consumed.
    fn try_sequence_at(
        &self,
        lines: &[&str],
        start: usize,
        out: &mut Vec<BuildDiag>,
    ) -> Option<usize> {
        // Fields accumulate across the sequence (file from the header line,
        // line/col/message from later ones), VS Code's multi-line model.
        #[derive(Default, Clone)]
        struct Acc {
            file: Option<String>,
            line: Option<String>,
            col: Option<String>,
            severity: Option<String>,
            message: Option<String>,
            code: Option<String>,
        }
        fn absorb(acc: &mut Acc, p: &CompiledPattern, caps: &regex::Captures) {
            let take = |g: &GroupRef| g.get(caps).map(str::to_string);
            if let Some(v) = take(&p.file) {
                acc.file = Some(v);
            }
            if let Some(v) = take(&p.line) {
                acc.line = Some(v);
            }
            if let Some(v) = take(&p.col) {
                acc.col = Some(v);
            }
            if let Some(v) = take(&p.severity) {
                acc.severity = Some(v);
            }
            if let Some(v) = take(&p.message) {
                acc.message = Some(v);
            }
            if let Some(v) = take(&p.code) {
                acc.code = Some(v);
            }
        }
        let emit = |acc: &Acc, fallback_line: &str, out: &mut Vec<BuildDiag>| -> bool {
            let Some(file) = acc.file.clone() else {
                return false;
            };
            let severity = acc
                .severity
                .as_deref()
                .map(|w| severity_word(w, &self.severity_map))
                .unwrap_or(DiagnosticSeverity::Error);
            let mut message = acc
                .message
                .clone()
                .unwrap_or_else(|| fallback_line.trim().to_string());
            if let Some(code) = &acc.code {
                message = format!("{code}: {message}");
            }
            out.push(BuildDiag {
                file,
                line: zero(acc.line.as_deref()),
                col: zero(acc.col.as_deref()),
                column_unit: Some(self.column_unit),
                severity,
                message,
                source: self.name.clone(),
                needs_file: false,
            });
            true
        };

        let mut acc = Acc::default();
        let mut idx = start;
        for (pi, p) in self.patterns.iter().enumerate() {
            let last = pi == self.patterns.len() - 1;
            if last && p.loops && self.patterns.len() > 1 {
                // The looping tail: one diagnostic per consecutive match.
                let mut any = false;
                while idx < lines.len()
                    && let Some(caps) = p.regex.captures(lines[idx])
                {
                    let mut row = acc.clone();
                    absorb(&mut row, p, &caps);
                    any |= emit(&row, lines[idx], out);
                    idx += 1;
                }
                if !any {
                    return None;
                }
                return Some(idx - start);
            }
            let caps = p.regex.captures(lines.get(idx)?)?;
            absorb(&mut acc, p, &caps);
            idx += 1;
        }
        if emit(&acc, lines[idx - 1], out) {
            Some(idx - start)
        } else {
            None
        }
    }
}

/// Every loaded matcher plus the load warnings to surface once.
#[derive(Clone, Debug, Default)]
pub struct MatcherSet {
    pub matchers: Vec<Arc<CompiledMatcher>>,
    pub warnings: Vec<String>,
}

/// The background-capable subset, shared with every pane's reader thread
/// (swapped whole on reload, like `TriggerSet`).
#[derive(Clone, Debug, Default)]
pub struct WatchSet {
    pub matchers: Vec<Arc<CompiledMatcher>>,
}

pub fn matchers_path() -> PathBuf {
    crate::paths::config_dir().join("matchers.json")
}

pub fn workspace_matchers_path(root: &Path) -> PathBuf {
    root.join(".croft").join("matchers.json")
}

/// The starter file written on first "Open Problem Matchers (JSON)".
pub const TEMPLATE: &str = r##"// croft problem matchers: regexes that turn command output into PROBLEMS
// entries, extending the built-in set (rustc, tsc, gcc, python, eslint).
// Each entry:
//   "name"      tag shown in the PROBLEMS panel
//   "pattern"   regex with NAMED groups: (?P<file>…) (?P<line>…) (?P<col>…)
//               (?P<severity>…) (?P<message>…) (?P<code>…)  — file is
//               required, the rest optional
//   "patterns"  instead of "pattern": an array matched against consecutive
//               lines (file header line, then rows); add "loop": true on
//               the last one to emit a diagnostic per repeated row
//   "applies_to"   command-line glob, e.g. "mylint*" — only matching
//                  commands are scanned (omit to scan every command)
//   "severity_map" extra severity words: { "E": "error", "W": "warning" }
//   "background"   watch tasks: { "begins": "…", "ends": "…" } — output
//                  between the two is collected and (re)published to
//                  PROBLEMS on every cycle, replacing the previous batch
//   "enabled": false keeps an entry without running it
[
  // {
  //   "name": "mylint",
  //   "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<severity>\\w+) (?P<message>.+)$",
  //   "applies_to": "mylint*"
  // }
]
"##;

/// One raw matchers.json row before compilation.
#[derive(serde::Deserialize)]
struct MatcherRow {
    name: String,
    #[serde(default, rename = "columnUnit", alias = "column_unit")]
    column_unit: Option<String>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    patterns: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    severity_map: BTreeMap<String, String>,
    #[serde(default)]
    applies_to: Option<String>,
    #[serde(default)]
    background: Option<BackgroundRow>,
    #[serde(default = "enabled_default")]
    enabled: bool,
}

#[derive(serde::Deserialize)]
struct BackgroundRow {
    begins: String,
    ends: String,
}

fn enabled_default() -> bool {
    true
}

/// Compile a matchers.json regex whose named groups name the fields.
fn compile_named_pattern(src: &str, loops: bool) -> Result<CompiledPattern, String> {
    let regex = Regex::new(src).map_err(|e| format!("bad regex `{src}`: {e}"))?;
    let has = |n: &str| regex.capture_names().flatten().any(|g| g == n);
    let named = |n: &'static str| {
        if has(n) {
            GroupRef::Name(n)
        } else {
            GroupRef::None
        }
    };
    Ok(CompiledPattern {
        file: named("file"),
        line: named("line"),
        col: named("col"),
        severity: named("severity"),
        message: named("message"),
        code: named("code"),
        loops,
        regex,
    })
}

impl MatcherSet {
    /// Load and merge the user and workspace matcher files. Missing files
    /// contribute nothing; a bad row drops with a warning, never blocks
    /// startup. Workspace matchers are regexes applied to output — they
    /// never execute anything — so repo-provided ones are safe to honour.
    pub fn load(user: &Path, workspace: Option<&Path>) -> Self {
        let mut set = Self::default();
        for path in std::iter::once(user).chain(workspace) {
            let Ok(json) = std::fs::read_to_string(path) else {
                continue;
            };
            set.extend_from_json(&json, &path.display().to_string());
        }
        set
    }

    /// Test seam: one in-memory document, no filesystem.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn from_json(json: &str) -> Self {
        let mut set = Self::default();
        set.extend_from_json(json, "matchers.json");
        set
    }

    fn extend_from_json(&mut self, json: &str, origin: &str) {
        let stripped = crate::jsonc::strip_jsonc(json);
        let rows: Vec<serde_json::Value> = match serde_json::from_str(&stripped) {
            Ok(rows) => rows,
            Err(e) => {
                self.warnings
                    .push(format!("{origin}: not a JSON array: {e}"));
                return;
            }
        };
        for row in rows {
            let row: MatcherRow = match serde_json::from_value(row) {
                Ok(r) => r,
                Err(e) => {
                    self.warnings
                        .push(format!("{origin}: skipped an entry: {e}"));
                    continue;
                }
            };
            if !row.enabled {
                continue;
            }
            match compile_row(row) {
                Ok(m) => self.matchers.push(Arc::new(m)),
                Err(e) => self.warnings.push(format!("{origin}: {e}")),
            }
        }
    }

    /// The background-capable subset for the pane reader threads.
    pub fn watch_set(&self) -> WatchSet {
        WatchSet {
            matchers: self
                .matchers
                .iter()
                .filter(|m| m.background.is_some())
                .cloned()
                .collect(),
        }
    }

    /// Batch-scan a finished command's output: user matchers that claim the
    /// command first, then the built-in table, dropping built-in rows that
    /// duplicate a custom row's location (a custom matcher for a gcc-shaped
    /// format must not double-report).
    pub fn scan_batch(&self, output: &str, command: &str) -> Vec<BuildDiag> {
        let mut out = Vec::new();
        for m in &self.matchers {
            if !m.scans(command) {
                continue;
            }
            out.extend(m.scan_batch(output));
        }
        let custom: std::collections::BTreeSet<(String, u32, u32)> = out
            .iter()
            .map(|d| (d.file.clone(), d.line, d.col))
            .collect();
        out.extend(
            crate::build_matchers::scan(output)
                .into_iter()
                .filter(|d| !custom.contains(&(d.file.clone(), d.line, d.col))),
        );
        out
    }
}

fn compile_row(row: MatcherRow) -> Result<CompiledMatcher, String> {
    let name = row.name;
    let mut patterns = Vec::new();
    if let Some(p) = &row.pattern {
        patterns.push(compile_named_pattern(p, false).map_err(|e| format!("{name}: {e}"))?);
    } else if let Some(seq) = &row.patterns {
        let n = seq.len();
        for (i, v) in seq.iter().enumerate() {
            let (src, loops) = match v {
                serde_json::Value::String(s) => (s.as_str(), false),
                serde_json::Value::Object(o) => (
                    o.get("regex")
                        .and_then(|r| r.as_str())
                        .ok_or_else(|| format!("{name}: patterns[{i}] has no \"regex\""))?,
                    o.get("loop").and_then(|l| l.as_bool()).unwrap_or(false),
                ),
                _ => return Err(format!("{name}: patterns[{i}] must be a string or object")),
            };
            if loops && i + 1 != n {
                return Err(format!("{name}: only the last pattern may set \"loop\""));
            }
            patterns.push(compile_named_pattern(src, loops).map_err(|e| format!("{name}: {e}"))?);
        }
    }
    let background = row
        .background
        .map(|b| -> Result<Background, String> {
            Ok(Background {
                begins: Regex::new(&b.begins)
                    .map_err(|e| format!("{name}: bad begins regex: {e}"))?,
                ends: Regex::new(&b.ends).map_err(|e| format!("{name}: bad ends regex: {e}"))?,
                active_on_start: false,
            })
        })
        .transpose()?;
    if patterns.is_empty() && background.is_none() {
        return Err(format!(
            "{name}: needs a \"pattern\", \"patterns\" or \"background\""
        ));
    }
    let severity_map = row
        .severity_map
        .into_iter()
        .filter_map(|(k, v)| parse_severity_name(&v).map(|s| (k, s)))
        .collect();
    let column_unit = match row.column_unit.as_deref() {
        None => ColumnUnit::Char,
        Some(unit) => ColumnUnit::from_pref(unit).ok_or_else(|| {
            format!("{name}: invalid columnUnit {unit:?}, expected char, byte, display or utf16")
        })?,
    };
    Ok(CompiledMatcher {
        name,
        column_unit,
        patterns,
        builtin_filter: None,
        severity_map,
        applies_to: row.applies_to,
        file_location: FileLocation::Default,
        background,
        also: Vec::new(),
    })
}

/// The VS Code well-known matcher names croft maps onto its built-in
/// table. `$tsc-watch` additionally carries tsc's watch-cycle delimiters.
pub fn well_known(name: &str) -> Option<CompiledMatcher> {
    let (tag, filter): (&str, &'static str) = match name {
        "$tsc" => ("tsc", "tsc"),
        "$rustc" => ("rustc", "rustc"),
        "$eslint-stylish" => ("eslint", "eslint"),
        "$gcc" => ("gcc", "build"),
        "$go" => ("go", "go"),
        "$eslint-compact" => ("eslint-compact", "eslint-compact"),
        "$msCompile" => ("msCompile", "msCompile"),
        "$tsc-watch" => {
            return Some(CompiledMatcher {
                name: String::from("tsc-watch"),
                patterns: Vec::new(),
                builtin_filter: Some("tsc"),
                column_unit: ColumnUnit::Char,
        severity_map: BTreeMap::new(),
                applies_to: None,
                file_location: FileLocation::Default,
                background: Some(Background {
                    begins: Regex::new(
                        r"Starting compilation in watch mode|File change detected\. Starting incremental compilation",
                    )
                    .unwrap(),
                    ends: Regex::new(r"Watching for file changes\.").unwrap(),
                    active_on_start: false,
                }),
                also: Vec::new(),
            });
        }
        _ => return None,
    };
    Some(CompiledMatcher {
        name: tag.to_string(),
        patterns: Vec::new(),
        builtin_filter: Some(filter),
        column_unit: ColumnUnit::Char,
        severity_map: BTreeMap::new(),
        applies_to: None,
        file_location: FileLocation::Default,
        background: None,
        also: Vec::new(),
    })
}

/// Translate a tasks.json `problemMatcher` value (string, object, or
/// array — every usable entry runs) into a matcher. `None` means "no
/// usable matcher": unknown `$names` and untranslatable shapes degrade to
/// the built-in first-match-wins scan rather than erroring.
pub fn from_tasks_json(value: &serde_json::Value) -> Option<CompiledMatcher> {
    from_tasks_json_in(value, Path::new(""))
}

/// Like [`from_tasks_json`], resolving `fileLocation` variables such as
/// `${workspaceFolder}` against `workspace` (#1065).
pub fn from_tasks_json_in(value: &serde_json::Value, workspace: &Path) -> Option<CompiledMatcher> {
    from_tasks_json_with_cwd(value, workspace, Some(workspace))
}

/// Like [`from_tasks_json_in`], also expanding `${cwd}` in `fileLocation`
/// against the task's actual working directory `cwd` (#1065). With no `cwd`
/// (one only the task's shell can work out), a `fileLocation` that names
/// `${cwd}` is left out, and its paths resolve against the pane as without
/// one.
pub fn from_tasks_json_with_cwd(
    value: &serde_json::Value,
    workspace: &Path,
    cwd: Option<&Path>,
) -> Option<CompiledMatcher> {
    match value {
        serde_json::Value::String(s) => {
            let known = well_known(s);
            // Said, not dropped: the task otherwise runs with the generic
            // table and nothing tells the user their matcher was ignored.
            if known.is_none() {
                crate::output::push(
                    "Matchers",
                    crate::output::OutputLevel::Warn,
                    &format!(
                        "tasks.json: problemMatcher \"{s}\" is not one croft knows; the built-in matchers run instead"
                    ),
                );
            }
            known
        }
        serde_json::Value::Array(items) => {
            let mut all: Vec<CompiledMatcher> = items
                .iter()
                .filter_map(|item| from_tasks_json_with_cwd(item, workspace, cwd))
                .collect();
            // A background entry anywhere makes it a watch task (VS Code), and
            // the pane's watch engine reads the head's `background`.
            let head = all.iter().position(|m| m.background.is_some()).unwrap_or(0);
            if all.is_empty() {
                return None;
            }
            let mut head = all.remove(head);
            head.also.extend(all);
            Some(head)
        }
        serde_json::Value::Object(o) => from_vscode_object(o, workspace, cwd),
        _ => None,
    }
}

/// An inline VS Code problemMatcher object: `pattern` uses NUMERIC group
/// indices (`"file": 1`), `fileLocation` resolves captured paths (#1065),
/// `background.beginsPattern`/`endsPattern` gate watch mode. `base`
/// (`"$tsc"`-style) supplies what the object omits.
fn from_vscode_object(
    o: &serde_json::Map<String, serde_json::Value>,
    workspace: &Path,
    cwd: Option<&Path>,
) -> Option<CompiledMatcher> {
    let base = o.get("base").and_then(|b| b.as_str()).and_then(well_known);
    let file_location = o
        .get("fileLocation")
        .and_then(|v| parse_file_location(v, workspace, cwd));
    let idx = |v: Option<&serde_json::Value>, default: usize| -> GroupRef {
        match v.and_then(|v| v.as_u64()) {
            Some(i) => GroupRef::Index(i as usize),
            None if default != usize::MAX => GroupRef::Index(default),
            None => GroupRef::None,
        }
    };
    let compile_one = |p: &serde_json::Map<String, serde_json::Value>| -> Option<CompiledPattern> {
        let src = p.get("regexp")?.as_str()?;
        Some(CompiledPattern {
            regex: Regex::new(src).ok()?,
            file: idx(p.get("file"), 1),
            line: idx(p.get("line"), 2),
            col: idx(p.get("column"), 3),
            severity: idx(p.get("severity"), usize::MAX),
            message: idx(p.get("message"), usize::MAX),
            code: idx(p.get("code"), usize::MAX),
            loops: p.get("loop").and_then(|l| l.as_bool()).unwrap_or(false),
        })
    };
    let patterns: Vec<CompiledPattern> = match o.get("pattern") {
        Some(serde_json::Value::Object(p)) => compile_one(p).into_iter().collect(),
        Some(serde_json::Value::Array(seq)) => {
            let compiled: Vec<_> = seq
                .iter()
                .filter_map(|v| v.as_object())
                .filter_map(compile_one)
                .collect();
            // A partially-compiled sequence would mis-consume lines.
            if compiled.len() != seq.len() {
                return base.map(|mut b| {
                    if let Some(loc) = file_location {
                        b.file_location = loc;
                    }
                    b
                });
            }
            compiled
        }
        Some(serde_json::Value::String(s)) => {
            return well_known(s).or(base).map(|mut m| {
                if let Some(loc) = file_location {
                    m.file_location = loc;
                }
                m
            });
        }
        _ => Vec::new(),
    };
    let pattern_str = |v: Option<&serde_json::Value>| -> Option<Regex> {
        let v = v?;
        let src = v.as_str().or_else(|| v.get("regexp")?.as_str())?;
        Regex::new(src).ok()
    };
    let background = o.get("background").and_then(|b| {
        Some(Background {
            begins: pattern_str(b.get("beginsPattern"))?,
            ends: pattern_str(b.get("endsPattern"))?,
            active_on_start: b
                .get("activeOnStart")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        })
    });
    if patterns.is_empty() && background.is_none() && file_location.is_none() {
        return base;
    }
    let owner = o
        .get("owner")
        .and_then(|s| s.as_str())
        .unwrap_or("task")
        .to_string();
    let base = base.unwrap_or(CompiledMatcher {
        name: owner.clone(),
        patterns: Vec::new(),
        builtin_filter: None,
        column_unit: ColumnUnit::Char,
        severity_map: BTreeMap::new(),
        applies_to: None,
        file_location: FileLocation::Default,
        background: None,
        also: Vec::new(),
    });
    Some(CompiledMatcher {
        name: if o.contains_key("owner") {
            owner
        } else {
            base.name
        },
        patterns: if patterns.is_empty() {
            base.patterns
        } else {
            patterns
        },
        builtin_filter: base.builtin_filter,
        column_unit: base.column_unit,
        severity_map: base.severity_map,
        applies_to: None,
        file_location: file_location.unwrap_or(base.file_location),
        background: background.or(base.background),
        also: Vec::new(),
    })
}

/// Per-pane streaming state machine for watch matchers. Fed the completed
/// escape-stripped primary-screen lines the trigger scanner already
/// produces; returns a published batch when a window closes.
#[derive(Default)]
pub struct WatchEngine {
    active: Option<(Arc<CompiledMatcher>, Vec<String>)>,
    /// A task matcher was just assigned and its command's output has not
    /// started yet (#1541); see [`Self::assign`].
    start: Option<TaskStart>,
}

/// How long a newly assigned task matcher waits for the shell's OSC 133
/// marks before it takes the pane's lines as they come. A pane whose shell
/// has no integration never sends one; one that has sends its prompt mark
/// well inside this.
pub const TASK_START_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The window between a task matcher's assignment and its command's first
/// output. The task is typed into a shell, so what the pane prints first is
/// the shell's echo of the command line (the tty's, and again the line
/// editor's once the prompt is up), not the task's output; a command line
/// that names the matcher's `begins` or `ends` text would open or close a
/// window on that echo and publish a cycle that never ran.
struct TaskStart {
    /// When the assignment was seen, for [`TASK_START_GRACE`].
    since: std::time::Instant,
    /// Lines seen since, replayed if no mark comes within the grace.
    held: Vec<String>,
    /// A mark arrived, so the shell has integration and the command's own
    /// `133;C` is coming: no grace, wait for it.
    marked: bool,
    /// The grace ran out with no mark: lines are fed as they come, but a
    /// late `133;C` still restarts the engine at the real output.
    live: bool,
}

impl WatchEngine {
    /// Feed one completed line. `pane_matcher` (the task's own matcher, if
    /// any) outranks the global set when both could open a window.
    pub fn feed(
        &mut self,
        line: &str,
        set: &WatchSet,
        pane_matcher: Option<&Arc<CompiledMatcher>>,
    ) -> Option<ScannedBatch> {
        if let Some(start) = &mut self.start
            && !start.live
        {
            if start.held.len() < WATCH_WINDOW_CAP {
                start.held.push(line.to_string());
            }
            return None;
        }
        if let Some((matcher, window)) = &mut self.active {
            let bg = matcher
                .background
                .as_ref()
                .expect("active window implies background");
            if bg.ends.is_match(line) {
                let output = window.join("\n");
                // Paths resolve where the batch is installed, never on the
                // pane's reader (#1065).
                let batch = matcher.scan(&output);
                self.active = None;
                return Some(batch);
            }
            if window.len() < WATCH_WINDOW_CAP {
                window.push(line.to_string());
            }
            // A new begins inside the window restarts the cycle (a watcher
            // interrupted mid-compile starts over; stale lines must not
            // leak into the fresh window).
            if bg.begins.is_match(line) {
                window.clear();
            }
            return None;
        }
        // An explicit task matcher is EXCLUSIVE for its pane (VS Code's
        // model, same rule as the FinishedCommand scan): global watch
        // matchers never open windows on task-owned output, or an
        // unrelated global `begins` could claim the cycle and its publish
        // would suppress the task matcher's own results.
        let global = if pane_matcher.is_some() {
            &[][..]
        } else {
            &set.matchers[..]
        };
        for m in pane_matcher.into_iter().chain(global) {
            if let Some(bg) = &m.background
                && bg.begins.is_match(line)
            {
                self.active = Some((m.clone(), Vec::new()));
                return None;
            }
        }
        None
    }

    /// Drop any half-open watch window. Called when matcher ownership
    /// changes under the engine (config reload, task (re)assignment) so
    /// the next `ends` can't scan stale lines with the old matcher.
    pub fn reset(&mut self) {
        self.active = None;
    }

    /// A new task matcher took over the pane at `now`: drop any half-open
    /// window, as [`Self::reset`] does, and hold the pane's lines until the
    /// task's command starts (#1541): the shell's `133;C` mark
    /// ([`Self::mark`]), or [`TASK_START_GRACE`] with no mark at all
    /// ([`Self::expire`]). The first window then opens at once when the
    /// matcher is `activeOnStart`, since its task may print only `ends` for
    /// its initial build. Clearing the matcher (`None`) feeds lines at once.
    pub fn assign(&mut self, pane_matcher: Option<&Arc<CompiledMatcher>>, now: std::time::Instant) {
        self.active = None;
        self.start = pane_matcher.map(|_| TaskStart {
            since: now,
            held: Vec::new(),
            marked: false,
            live: false,
        });
    }

    /// An OSC 133 mark, in stream order with the lines fed around it. A
    /// prompt mark means the lines held so far came before the prompt that
    /// reads the task's command; `133;C` (`command_start`) means its output
    /// starts here, so the engine starts fresh on it.
    pub fn mark(&mut self, command_start: bool, pane_matcher: Option<&Arc<CompiledMatcher>>) {
        let Some(start) = &mut self.start else {
            return;
        };
        if command_start {
            self.start = None;
            self.open_first_window(pane_matcher);
            return;
        }
        // A late prompt after the grace ran out: the shell has integration
        // after all, so what it printed so far was not the task's output.
        if start.live {
            self.active = None;
        }
        start.held.clear();
        start.marked = true;
        start.live = false;
    }

    /// When the reader must call [`Self::expire`] if no output comes first:
    /// the end of the grace, while it is still running.
    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.start
            .as_ref()
            .filter(|s| !s.marked && !s.live)
            .map(|s| s.since + TASK_START_GRACE)
    }

    /// The grace ran out at `now` with no mark: the pane's shell has no
    /// integration, so the held lines are taken as the task's output after
    /// all and fed through. Returns the batches they publish.
    pub fn expire(
        &mut self,
        now: std::time::Instant,
        set: &WatchSet,
        pane_matcher: Option<&Arc<CompiledMatcher>>,
    ) -> Vec<ScannedBatch> {
        if self.deadline().is_none_or(|d| now < d) {
            return Vec::new();
        }
        let Some(start) = &mut self.start else {
            return Vec::new();
        };
        start.live = true;
        let held = std::mem::take(&mut start.held);
        self.open_first_window(pane_matcher);
        held.iter()
            .filter_map(|line| self.feed(line, set, pane_matcher))
            .collect()
    }

    /// The task's output starts: an `activeOnStart` matcher is inside its
    /// first window already.
    fn open_first_window(&mut self, pane_matcher: Option<&Arc<CompiledMatcher>>) {
        self.active = pane_matcher
            .filter(|m| m.background.as_ref().is_some_and(|b| b.active_on_start))
            .map(|m| (m.clone(), Vec::new()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// gcc diagnostics, then eslint's default "stylish" report (#1240).
    const GCC_THEN_ESLINT: &str = "bad.c:2:11: error: initialization of 'int' from 'char *'\nbad.c:3:10: error: 'y' undeclared\n\nweb/app.js\n  1:5  error  a is assigned a value but never used  no-unused-vars\n  2:5  error  b is assigned a value but never used  no-unused-vars\n\n\u{2716} 2 problems (2 errors, 0 warnings)\n";

    /// A task matcher in the shape of the #1541 tests: `t`'s errors,
    /// between `BUILD START` and `BUILD END`.
    fn start_end_task(active_on_start: bool) -> Arc<CompiledMatcher> {
        let json = serde_json::json!({
            "owner": "t",
            "pattern": { "regexp": "^(\\S+):(\\d+):(\\d+): (.+)$", "message": 4 },
            "background": {
                "activeOnStart": active_on_start,
                "beginsPattern": "^BUILD START$",
                "endsPattern": "^BUILD END$"
            }
        });
        Arc::new(from_tasks_json(&json).unwrap())
    }

    #[test]
    fn custom_column_units_are_explicit_and_do_not_depend_on_the_matcher_name() {
        let set = MatcherSet::from_json(
            r#"[
            {"name":"build","pattern":"(?P<file>a):(?P<line>1):(?P<col>2)"},
            {"name":"js","columnUnit":"utf16","pattern":"(?P<file>b):(?P<line>1):(?P<col>3)"},
            {"name":"bad","columnUnit":"bogus","pattern":"(?P<file>c):(?P<line>1)"}
        ]"#,
        );
        assert_eq!(set.warnings.len(), 1, "{:?}", set.warnings);
        assert!(set.warnings[0].contains("columnUnit"));
        let rows = set.scan_batch("a:1:2\nb:1:3", "clang");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].column_unit, Some(ColumnUnit::Char));
        assert_eq!(rows[1].column_unit, Some(ColumnUnit::Utf16));
    }

    /// #252: `matchers.json` loads named-group single-line and multi-line looping
    /// matchers, gates commands by glob, warns on bad rows, and deduplicates
    /// overlapping built-in diagnostics while keeping unrelated built-ins.
    #[test]
    fn matchers_json_loading_scanning_and_dedup() {
        // Single-line named-group matcher with severity_map and applies_to glob.
        let set = MatcherSet::from_json(
            r##"[
  { "name": "mylint",
    "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<severity>\\w+) (?P<message>.+)$",
    "severity_map": { "E": "error", "W": "warning" },
    "applies_to": "mylint*" }
]"##,
        );
        assert!(set.warnings.is_empty(), "{:?}", set.warnings);
        let out = set.scan_batch(
            "src/a.py:12:5 E undefined name 'x'\nok line\n",
            "mylint src/",
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].file, "src/a.py");
        assert_eq!((out[0].line, out[0].col), (11, 4), "0-based conversion");
        assert_eq!(out[0].severity, DiagnosticSeverity::Error);
        assert_eq!(out[0].message, "undefined name 'x'");
        assert_eq!(out[0].source, "mylint");
        assert!(
            set.scan_batch("src/a.py:12:5 E undefined name 'x'\n", "cargo build")
                .is_empty()
        );

        for (pat, text, expected) in [
            ("mylint*", "mylint src/", true),
            ("*test*", "cargo test --all", true),
            ("l?nt", "lint", true),
            ("mylint*", "cargo build", false),
            ("*", "anything at all", true),
        ] {
            assert_eq!(glob_match(pat, text), expected, "{pat:?} vs {text:?}");
        }

        // Multi-line header + looping tail.
        let multi = MatcherSet::from_json(
            r##"[
  { "name": "homelint",
    "patterns": [
      "^== (?P<file>\\S+) ==$",
      { "regex": "^\\s+(?P<line>\\d+):(?P<col>\\d+)\\s+(?P<severity>\\w+)\\s+(?P<message>.+)$", "loop": true }
    ] }
]"##,
        );
        assert!(multi.warnings.is_empty(), "{:?}", multi.warnings);
        let out = multi.scan_batch(
            "== src/main.c ==\n  3:1  warning  short name\n  9:2  error  bad cast\nnoise\n== src/util.c ==\n  1:1  error  oops\n",
            "homelint",
        );
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(out[0].file, "src/main.c");
        assert_eq!(out[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(out[1].message, "bad cast");
        assert_eq!(out[2].file, "src/util.c");
        assert_eq!((out[2].line, out[2].col), (0, 0));

        // Bad/empty rows warn and are dropped; disabled rows are skipped.
        let mixed = MatcherSet::from_json(
            r##"[
  { "name": "broken", "pattern": "((unclosed" },
  { "name": "empty" },
  { "name": "off", "pattern": "(?P<file>.+)", "enabled": false },
  { "name": "good", "pattern": "^(?P<file>\\S+): (?P<message>.+)$" }
]"##,
        );
        assert_eq!(mixed.matchers.len(), 1, "{:?}", mixed.warnings);
        assert_eq!(mixed.matchers[0].name, "good");
        assert_eq!(mixed.warnings.len(), 2, "{:?}", mixed.warnings);
        assert!(mixed.warnings[0].contains("broken"), "{:?}", mixed.warnings);
        let garbage = MatcherSet::from_json("not json");
        assert!(garbage.matchers.is_empty());
        assert_eq!(garbage.warnings.len(), 1);

        // Custom rows suppress duplicate built-in locations; untouched built-ins pass through.
        let cc = MatcherSet::from_json(
            r##"[ { "name": "cc", "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+): (?P<severity>\\w+): (?P<message>.+)$" } ]"##,
        );
        let out = cc.scan_batch(
            "main.c:7:3: error: expected ';'\nerror[E0308]: mismatched types\n  --> src/lib.rs:2:1\n",
            "make",
        );
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].source, "cc");
        assert_eq!(out[1].source, "rustc");
    }

    /// #252, #1594: well-known `$names` filter built-in rows to their own tool
    /// (excluding mypy/other tools from `$gcc`), `$tsc-watch` carries background
    /// delimiters, and unknown names return `None`.
    #[test]
    fn well_known_matchers_filter_to_their_own_tool() {
        let mixed = "./main.go:4:6: declared and not used: unused\n\
                     web/a.js: line 2, col 1, Warning - Missing semicolon. (semi)\n\
                     Program.cs(3,1): error CS0103: The name 'x' does not exist\n\
                     main.c:7:3: error: expected ';'\n\
                     src/app.ts(4,10): error TS2322: nope\n\
                     app.py:2: error: Incompatible types in assignment\n";
        for (name, file) in [
            ("$gcc", "main.c"),
            ("$go", "./main.go"),
            ("$eslint-compact", "web/a.js"),
            ("$msCompile", "Program.cs"),
            ("$tsc", "src/app.ts"),
        ] {
            let out = well_known(name).unwrap().scan_batch(mixed);
            assert_eq!(out.len(), 1, "{name}: {out:?}");
            assert_eq!(out[0].file, file, "{name}");
        }
        assert!(well_known("$tsc-watch").unwrap().background.is_some());
        assert!(well_known("$made-up-name").is_none());
    }

    /// #252, #1240, #1594: `from_tasks_json` translates `$names` (reporting
    /// unknown names to OUTPUT · Matchers), inline VS Code objects with `base`
    /// and `background`, and matcher arrays in any order.
    #[test]
    fn tasks_json_translates_names_objects_and_lists() {
        assert_eq!(
            from_tasks_json(&serde_json::json!("$gcc")).unwrap().name,
            "gcc"
        );
        assert!(from_tasks_json(&serde_json::json!("$nosuch-1594")).is_none());
        let lines = crate::output::snapshot("Matchers").unwrap_or_default();
        assert!(
            lines.iter().any(|l| l.text.contains("\"$nosuch-1594\"")),
            "{lines:?}"
        );

        // Inline VS Code pattern object with numeric group indices.
        let inline = serde_json::json!({
            "owner": "mytool",
            "pattern": {
                "regexp": "^(.+?)\\|(\\d+)\\|(\\d+)\\|(error|warning)\\|(.+)$",
                "file": 1, "line": 2, "column": 3, "severity": 4, "message": 5
            }
        });
        let m = from_tasks_json(&inline).unwrap();
        let out = m.scan_batch("src/x.zig|4|2|warning|unused variable\n");
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].file, "src/x.zig");
        assert_eq!(out[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(out[0].source, "mytool");

        // `base` plus string-shaped `background` patterns.
        let based = serde_json::json!({
            "base": "$tsc",
            "background": { "beginsPattern": "Compiling…", "endsPattern": "Done\\." }
        });
        let m = from_tasks_json(&based).unwrap();
        assert!(m.background.is_some());
        assert_eq!(m.builtin_filter, Some("tsc"));

        // Array lists: every usable matcher runs in either order, any background
        // entry makes a watch task, and unknown entries are skipped.
        for list in [
            serde_json::json!(["$gcc", "$eslint-stylish"]),
            serde_json::json!(["$eslint-stylish", "$gcc"]),
        ] {
            let out = from_tasks_json(&list).unwrap().scan_batch(GCC_THEN_ESLINT);
            assert_eq!(
                out.iter().filter(|d| d.file == "bad.c").count(),
                2,
                "{list}: {out:?}"
            );
            assert_eq!(
                out.iter().filter(|d| d.file == "web/app.js").count(),
                2,
                "{list}: {out:?}"
            );
        }
        assert!(
            from_tasks_json(&serde_json::json!(["$gcc", "$tsc-watch"]))
                .unwrap()
                .background
                .is_some()
        );
        let single = from_tasks_json(&serde_json::json!(["$nope", "$gcc"]))
            .unwrap()
            .scan_batch(GCC_THEN_ESLINT);
        assert_eq!(single.len(), 2, "{single:?}");
        assert!(single.iter().all(|d| d.file == "bad.c"));
        assert_eq!(
            from_tasks_json(&serde_json::json!(["$nope", "$rustc"]))
                .unwrap()
                .name,
            "rustc"
        );
        assert!(from_tasks_json(&serde_json::json!(["$nope", "$also-nope"])).is_none());
    }

    /// #252: `WatchEngine` collects and republishes across cycles (including an
    /// empty batch on clean compile), restarts on nested `begins`, isolates
    /// task-owned panes from global matchers, and drops open windows on `reset`.
    #[test]
    fn watch_engine_cycles_restart_exclusivity_and_reset() {
        let tsc = Arc::new(well_known("$tsc-watch").unwrap());
        let empty = WatchSet::default();
        let mut engine = WatchEngine::default();
        assert!(engine.feed("stray line", &empty, Some(&tsc)).is_none());
        assert!(
            engine
                .feed("Starting compilation in watch mode...", &empty, Some(&tsc))
                .is_none()
        );
        assert!(
            engine
                .feed(
                    "src/app.ts(4,10): error TS2322: bad type.",
                    &empty,
                    Some(&tsc)
                )
                .is_none()
        );
        let batch = engine
            .feed(
                "Found 1 error. Watching for file changes.",
                &empty,
                Some(&tsc),
            )
            .unwrap()
            .resolve();
        assert_eq!(batch.len(), 1, "{batch:?}");
        assert_eq!(batch[0].file, "src/app.ts");
        assert!(
            engine
                .feed(
                    "File change detected. Starting incremental compilation...",
                    &empty,
                    Some(&tsc)
                )
                .is_none()
        );
        let clean = engine
            .feed(
                "Found 0 errors. Watching for file changes.",
                &empty,
                Some(&tsc),
            )
            .unwrap();
        assert!(clean.is_empty(), "clean compile clears PROBLEMS: {clean:?}");

        let watch = MatcherSet::from_json(
            r##"[ { "name": "watchy",
                   "pattern": "^(?P<file>\\S+): (?P<message>.+)$",
                   "background": { "begins": "^BUILD START$", "ends": "^BUILD END$" } } ]"##,
        )
        .watch_set();
        assert_eq!(watch.matchers.len(), 1);

        // Nested `begins` restarts the window and drops stale lines.
        let mut restarted = WatchEngine::default();
        for line in [
            "BUILD START",
            "stale.c: old error",
            "BUILD START",
            "fresh.c: new error",
        ] {
            assert!(restarted.feed(line, &watch, None).is_none());
        }
        let batch = restarted.feed("BUILD END", &watch, None).unwrap().resolve();
        assert_eq!(batch.len(), 1, "stale lines dropped: {batch:?}");
        assert_eq!(batch[0].file, "fresh.c");

        // Task-owned pane excludes global watch matchers.
        let mut owned = WatchEngine::default();
        for line in ["BUILD START", "stale.c: err", "BUILD END"] {
            assert!(
                owned.feed(line, &watch, Some(&tsc)).is_none(),
                "global matcher must not claim task pane"
            );
        }

        // `reset()` mid-window discards stale lines.
        let mut resettable = WatchEngine::default();
        assert!(resettable.feed("BUILD START", &watch, None).is_none());
        assert!(resettable.feed("a.c: boom", &watch, None).is_none());
        resettable.reset();
        assert!(resettable.feed("BUILD END", &watch, None).is_none());
    }

    /// #1541: `activeOnStart` opens only the initial cycle without `begins`, and
    /// task matchers hold lines until OSC `133;C` so tty and line-editor echoes
    /// of the command line never publish a false cycle.
    #[test]
    fn watch_engine_active_on_start_and_echo_gating() {
        let watch = WatchSet::default();
        let active = start_end_task(true);
        let mut engine = WatchEngine::default();
        engine.assign(Some(&active), std::time::Instant::now());
        engine.mark(true, Some(&active));
        assert!(
            engine
                .feed("a.c:1:2: boom", &watch, Some(&active))
                .is_none()
        );
        let batch = engine
            .feed("BUILD END", &watch, Some(&active))
            .unwrap()
            .resolve();
        assert_eq!(batch.len(), 1, "{batch:?}");
        assert_eq!(batch[0].file, "a.c");
        // Later cycles require `begins` again.
        assert!(
            engine
                .feed("b.c:1:2: boom", &watch, Some(&active))
                .is_none()
        );
        assert!(engine.feed("BUILD END", &watch, Some(&active)).is_none());

        let lazy = start_end_task(false);
        let mut engine = WatchEngine::default();
        engine.assign(Some(&lazy), std::time::Instant::now());
        engine.mark(true, Some(&lazy));
        assert!(engine.feed("a.c:1:2: boom", &watch, Some(&lazy)).is_none());
        assert!(engine.feed("BUILD END", &watch, Some(&lazy)).is_none());

        // Echoed command lines before prompt and before `133;C` are ignored.
        let echo = "sh -c 'echo BUILD START; echo a.c:1:2: boom; echo BUILD END'";
        for is_active in [false, true] {
            let task = start_end_task(is_active);
            let mut engine = WatchEngine::default();
            engine.assign(Some(&task), std::time::Instant::now());
            assert!(engine.feed("BUILD START", &watch, Some(&task)).is_none());
            assert!(engine.feed("BUILD END", &watch, Some(&task)).is_none());
            engine.mark(false, Some(&task));
            assert!(engine.feed(echo, &watch, Some(&task)).is_none());
            assert!(engine.feed("BUILD END", &watch, Some(&task)).is_none());
            assert_eq!(engine.deadline(), None, "a marked shell waits for 133;C");
            engine.mark(true, Some(&task));
            for line in ["BUILD START", "a.c:1:2: boom"] {
                assert!(engine.feed(line, &watch, Some(&task)).is_none());
            }
            let batch = engine.feed("BUILD END", &watch, Some(&task)).unwrap();
            assert_eq!(batch.len(), 1, "active={is_active}: {batch:?}");
        }
    }

    /// #1541: a shell with no integration sends no marks, so after the
    /// grace the held lines are the task's output after all, and a first
    /// cycle among them publishes; a late `133;C` still starts afresh.
    #[test]
    fn a_task_matcher_with_no_marks_feeds_its_lines_after_the_grace() {
        let watch = WatchSet::default();
        let task = start_end_task(true);
        let t0 = std::time::Instant::now();
        let mut engine = WatchEngine::default();
        engine.assign(Some(&task), t0);
        assert!(engine.feed("a.c:1:2: boom", &watch, Some(&task)).is_none());
        assert!(engine.feed("BUILD END", &watch, Some(&task)).is_none());
        assert_eq!(engine.deadline(), Some(t0 + TASK_START_GRACE));
        assert!(
            engine.expire(t0, &watch, Some(&task)).is_empty(),
            "too soon"
        );
        let batches = engine.expire(t0 + TASK_START_GRACE, &watch, Some(&task));
        assert_eq!(batches.len(), 1, "{batches:?}");
        assert_eq!(batches[0].len(), 1, "{batches:?}");
        assert_eq!(engine.deadline(), None);
        // Live now: the next cycle publishes as it ends.
        assert!(engine.feed("BUILD START", &watch, Some(&task)).is_none());
        assert!(engine.feed("BUILD END", &watch, Some(&task)).is_some());
        // A slow shell's late command mark restarts at its real output.
        assert!(engine.feed("BUILD START", &watch, Some(&task)).is_none());
        engine.mark(true, Some(&task));
        assert!(engine.feed("b.c:1:2: boom", &watch, Some(&task)).is_none());
        let batch = engine
            .feed("BUILD END", &watch, Some(&task))
            .unwrap()
            .resolve();
        assert_eq!(batch[0].file, "b.c", "{batch:?}");
    }

    #[test]
    fn tasks_json_file_location_resolves_relative_autodetect_absolute_and_search() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("src/pkg")).unwrap();
        std::fs::create_dir_all(ws.join("packages/ui/components")).unwrap();
        std::fs::write(ws.join("src/pkg/mod.py"), "x = undefined_name\n").unwrap();
        std::fs::write(ws.join("root.py"), "y = 1\n").unwrap();
        std::fs::write(ws.join("packages/ui/components/btn.ts"), "export {}\n").unwrap();

        // ["relative", "${workspaceFolder}/src"] (the #1065 repro)
        let rel_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["relative", "${workspaceFolder}/src"],
            "pattern": {
                "regexp": r"^(.+)\((\d+),(\d+)\): (error|warning) (\w+): (.+)$",
                "file": 1, "line": 2, "column": 3, "severity": 4, "code": 5, "message": 6
            }
        });
        let rel_m = from_tasks_json_in(&rel_val, ws).expect("relative matcher");
        let diags = rel_m.scan_batch("pkg/mod.py(2,12): error LNT001: undefined name");
        assert_eq!(diags.len(), 1);
        assert_eq!(PathBuf::from(&diags[0].file), ws.join("src/pkg/mod.py"));

        // ["autoDetect", "${workspaceFolder}/src"]: prefers src/ when present,
        // falls back to workspace root when the file sits there.
        let auto_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["autoDetect", "${workspaceFolder}/src"],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let auto_m = from_tasks_json_in(&auto_val, ws).expect("autoDetect matcher");
        let diags = auto_m.scan_batch("pkg/mod.py:1:1: in src\nroot.py:1:1: in root\n");
        assert_eq!(diags.len(), 2);
        assert_eq!(PathBuf::from(&diags[0].file), ws.join("src/pkg/mod.py"));
        assert_eq!(PathBuf::from(&diags[1].file), ws.join("root.py"));

        // "absolute" keeps absolute paths intact.
        let abs_file = ws.join("src/pkg/mod.py");
        let abs_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": "absolute",
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let abs_m = from_tasks_json_in(&abs_val, ws).expect("absolute matcher");
        let diags = abs_m.scan_batch(&format!("{}:1:1: abs err", abs_file.display()));
        assert_eq!(diags.len(), 1);
        assert_eq!(PathBuf::from(&diags[0].file), abs_file);

        // ["search", { "include": ["${workspaceFolder}/packages"] }] finds nested files.
        let search_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["search", { "include": ["${workspaceFolder}/packages"] }],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let search_m = from_tasks_json_in(&search_val, ws).expect("search matcher");
        let diags = search_m.scan_batch("components/btn.ts:1:1: found via search");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("packages/ui/components/btn.ts")
        );

        // Bare string `"search"` searches the workspace root.
        let bare_search_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": "search",
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let bare_search_m = from_tasks_json_in(&bare_search_val, ws).expect("bare search");
        let diags = bare_search_m.scan_batch("components/btn.ts:1:1: found via bare search");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("packages/ui/components/btn.ts")
        );

        // Excluded candidate paths (even when raw filename contains the
        // excluded folder prefix) must be skipped so allowed matches win.
        std::fs::create_dir_all(ws.join("vendor")).unwrap();
        std::fs::write(ws.join("vendor/a.ts"), "export const x = 0;\n").unwrap();
        std::fs::create_dir_all(ws.join("src/vendor")).unwrap();
        std::fs::write(ws.join("src/vendor/a.ts"), "export const x = 1;\n").unwrap();
        let excl_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["search", {
                "include": ["${workspaceFolder}"],
                "exclude": ["${workspaceFolder}/vendor"]
            }],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let excl_m = from_tasks_json_in(&excl_val, ws).expect("search with exclude");
        let diags = excl_m.scan_batch("vendor/a.ts:1:1: should skip excluded vendor/a.ts");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("src/vendor/a.ts"),
            "excluded direct candidate must be skipped in favor of allowed match"
        );

        // Extending a built-in base with only `fileLocation` still applies it.
        let base_val = serde_json::json!({
            "base": "$gcc",
            "fileLocation": ["relative", "${workspaceFolder}/src"]
        });
        let base_m = from_tasks_json_in(&base_val, ws).expect("base + fileLocation");
        let diags = base_m.scan_batch("pkg/mod.py:1:1: error: boom");
        assert_eq!(diags.len(), 1);
        assert_eq!(PathBuf::from(&diags[0].file), ws.join("src/pkg/mod.py"));

        // Search does not falsely match a file against the include root's own
        // trailing directory name (`include: [ws/src]` must not match
        // `ws/src/main.ts` when searching for `src/main.ts`).
        std::fs::write(ws.join("src/main.ts"), "export {};\n").unwrap();
        let root_name_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["search", { "include": ["${workspaceFolder}/src"] }],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let root_name_m = from_tasks_json_in(&root_name_val, ws).expect("root name search");
        let diags = root_name_m.scan_batch("src/main.ts:1:1: not nested under src/src");
        assert_eq!(diags[0].file, "src/main.ts");
    }

    /// #1065: `fileLocation: "search"` scales cleanly to large workspaces (600+
    /// packages) AND stays fast on thousands of distinct unresolved diagnostic
    /// paths because it uses a single-pass inverted basename index instead of
    /// O(dirs * files) `is_file()` probes.
    #[test]
    fn search_file_location_covers_600_packages_and_stays_bounded_on_unresolved_batches() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        for i in 0..605 {
            let pkg = ws.join(format!("pkg-{i:04}"));
            if i == 604 {
                std::fs::create_dir_all(pkg.join("src")).unwrap();
                std::fs::write(pkg.join("src/late_hit.ts"), "export const ok = 1;\n").unwrap();
            } else {
                std::fs::create_dir_all(&pkg).unwrap();
            }
        }
        let search_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": "search",
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let matcher = from_tasks_json_in(&search_val, ws).expect("search matcher");
        let mut output = String::from("src/late_hit.ts:1:1: found past dir 600\n");
        for i in 0..2_000 {
            output.push_str(&format!("missing_{i}.ts:1:1: unresolved\n"));
        }
        let started = std::time::Instant::now();
        let diags = matcher.scan_batch(&output);
        let elapsed = started.elapsed();
        assert_eq!(diags.len(), 2_001);
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("pkg-0604/src/late_hit.ts"),
            "search must discover files beyond 500 directories"
        );
        assert_eq!(diags[1].file, "missing_0.ts");
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "2,000 unresolved distinct paths across 605 dirs took too long: {elapsed:?}"
        );
    }

    /// #1065: `${cwd}` expands against the task's working directory; search
    /// follows symlinked directories (without looping on cycles), resolves
    /// nested `../...` paths, and finds source directories named `target`.
    #[test]
    fn file_location_supports_cwd_symlinks_parent_relative_and_target_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        let task_cwd = ws.join("subproj");
        std::fs::create_dir_all(task_cwd.join("src")).unwrap();
        std::fs::write(task_cwd.join("src/a.c"), "int main() {}\n").unwrap();

        // 1) ["relative", "${cwd}"] expands ${cwd} to the task's cwd, not workspace.
        let cwd_val = serde_json::json!({
            "owner": "cc",
            "fileLocation": ["relative", "${cwd}"],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let cwd_m = from_tasks_json_with_cwd(&cwd_val, &ws, Some(&task_cwd)).expect("cwd matcher");
        let diags = cwd_m.scan_batch("src/a.c:1:1: oops");
        assert_eq!(PathBuf::from(&diags[0].file), task_cwd.join("src/a.c"));

        // 2) Source directory named `target` is NOT silently excluded.
        std::fs::create_dir_all(ws.join("packages/app/src/target")).unwrap();
        std::fs::write(ws.join("packages/app/src/target/foo.ts"), "export {};\n").unwrap();

        // 3) Nested parent-relative path (`../src/main.c` from `packages/ui/build`).
        std::fs::create_dir_all(ws.join("packages/ui/src")).unwrap();
        std::fs::create_dir_all(ws.join("packages/ui/build")).unwrap();
        std::fs::write(ws.join("packages/ui/src/main.c"), "int x;\n").unwrap();

        // 4) Symlinked package directory + symlink cycle back to `packages`.
        #[cfg(unix)]
        {
            let ext = tmp.path().join("external/linked/src");
            std::fs::create_dir_all(&ext).unwrap();
            std::fs::write(ext.join("linked_mod.ts"), "export const v = 1;\n").unwrap();
            std::os::unix::fs::symlink(
                tmp.path().join("external/linked"),
                ws.join("packages/linked"),
            )
            .unwrap();
            std::os::unix::fs::symlink(ws.join("packages"), ws.join("packages/cycle")).unwrap();
        }

        let search_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["search", { "include": ["${workspaceFolder}/packages"] }],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let search_m = from_tasks_json_in(&search_val, &ws).expect("search matcher");
        let diags = search_m.scan_batch(
            "src/target/foo.ts:1:1: in target dir\n\
             ../src/main.c:1:1: parent relative\n\
             src/linked_mod.ts:1:1: via symlink\n",
        );
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("packages/app/src/target/foo.ts"),
            "source directory named `target` must still resolve"
        );
        assert_eq!(
            PathBuf::from(&diags[1].file),
            ws.join("packages/ui/src/main.c"),
            "nested `../src/main.c` must resolve via sibling build dir"
        );
        #[cfg(unix)]
        assert_eq!(
            PathBuf::from(&diags[2].file),
            ws.join("packages/linked/src/linked_mod.ts"),
            "symlinked directory must be followed without looping on cycles"
        );

        // 5) Overlapping include roots (`["${workspaceFolder}", "${workspaceFolder}/packages"]`)
        // must still resolve `packages/ui/src/main.c` through the outer root.
        let overlap_val = serde_json::json!({
            "owner": "lnt",
            "fileLocation": ["search", {
                "include": ["${workspaceFolder}", "${workspaceFolder}/packages"]
            }],
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        });
        let overlap_m = from_tasks_json_in(&overlap_val, &ws).expect("overlap matcher");
        let overlap_diags = overlap_m.scan_batch("packages/ui/src/main.c:1:1: nested include\n");
        assert_eq!(
            PathBuf::from(&overlap_diags[0].file),
            ws.join("packages/ui/src/main.c"),
            "overlapping include roots must not hide nested files from the outer root"
        );
    }

    fn plain_matcher(file_location: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "owner": "cc",
            "fileLocation": file_location,
            "pattern": {
                "regexp": r"^([^:]+):(\d+):(\d+): (.+)$",
                "file": 1, "line": 2, "column": 3, "message": 4
            }
        })
    }

    /// #1065: a symlink beside its target (`alias -> real`) is a second
    /// path to the same folder, not a cycle, so a diagnostic naming either
    /// path resolves to it, whichever the folder listing gives first.
    #[cfg(unix)]
    #[test]
    fn search_resolves_both_a_folder_and_a_symlink_to_it() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("packages/real/src")).unwrap();
        std::fs::write(ws.join("packages/real/src/a.c"), "int a;\n").unwrap();
        std::os::unix::fs::symlink(ws.join("packages/real"), ws.join("packages/alias")).unwrap();
        // A link back up still ends its branch.
        std::os::unix::fs::symlink(ws.join("packages"), ws.join("packages/real/up")).unwrap();
        let m = from_tasks_json_in(
            &plain_matcher(
                serde_json::json!(["search", { "include": ["${workspaceFolder}/packages"] }]),
            ),
            ws,
        )
        .unwrap();
        let diags = m.scan_batch("alias/src/a.c:1:1: one\nreal/src/a.c:1:1: two\n");
        assert_eq!(
            PathBuf::from(&diags[0].file),
            ws.join("packages/alias/src/a.c")
        );
        assert_eq!(
            PathBuf::from(&diags[1].file),
            ws.join("packages/real/src/a.c")
        );
    }

    /// #1065: with the task's working directory unknown (its `cwd` hands the
    /// shell a variable), a `fileLocation` naming `${cwd}` is left out and
    /// paths resolve against the pane as without one; a known one still
    /// applies.
    #[test]
    fn a_cwd_file_location_needs_a_known_task_cwd() {
        let ws = Path::new("/ws");
        let m = from_tasks_json_with_cwd(
            &plain_matcher(serde_json::json!(["relative", "${cwd}"])),
            ws,
            None,
        )
        .unwrap();
        assert_eq!(m.scan_batch("src/a.c:1:1: x")[0].file, "src/a.c");
        let m = from_tasks_json_with_cwd(
            &plain_matcher(serde_json::json!(["relative", "${cwd}"])),
            ws,
            Some(Path::new("/ws/subproj")),
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(&m.scan_batch("src/a.c:1:1: x")[0].file),
            PathBuf::from("/ws/subproj/src/a.c")
        );
        let m = from_tasks_json_with_cwd(
            &plain_matcher(serde_json::json!(["relative", "subproj"])),
            ws,
            None,
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(&m.scan_batch("src/a.c:1:1: x")[0].file),
            PathBuf::from("/ws/subproj/src/a.c"),
            "an explicit base croft knows is kept"
        );
    }

    /// #1065: `link/../main.c` with `link -> other/sub` names
    /// `other/main.c`, the file beside the link's target, not the one beside
    /// the link. Every location works a `..` out on the disk, on the worker:
    /// `.` goes, a `..` after a real folder folds (`src/../main.c` is the
    /// `main.c` an open editor names), and one the disk cannot answer for,
    /// after a missing folder, stays as joined. A join with no `..` reads no
    /// disk.
    #[cfg(unix)]
    #[test]
    fn a_parent_step_out_of_a_symlinked_folder_keeps_to_the_links_target() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("src/real")).unwrap();
        std::fs::create_dir_all(root.join("other/sub")).unwrap();
        std::fs::write(ws.join("src/main.c"), "beside the link\n").unwrap();
        std::fs::write(root.join("other/main.c"), "beside the target\n").unwrap();
        std::os::unix::fs::symlink(root.join("other/sub"), ws.join("src/link")).unwrap();
        let out = "link/../main.c:1:1: x\n./real/./../main.c:1:1: y\n";
        let opened = |file: &str| std::fs::read_to_string(file).unwrap();

        for location in [
            serde_json::json!(["relative", "${workspaceFolder}/src"]),
            serde_json::json!(["autoDetect", "${workspaceFolder}/src"]),
            serde_json::json!(["search", { "include": ["${workspaceFolder}/src"] }]),
        ] {
            let m = from_tasks_json_in(&plain_matcher(location.clone()), &ws).unwrap();
            let batch = m.scan(out);
            assert!(batch.reads_disk(), "{location}");
            let diags = batch.resolve();
            assert_eq!(
                PathBuf::from(&diags[0].file),
                root.join("other/main.c"),
                "{location}"
            );
            assert_eq!(opened(&diags[0].file), "beside the target\n");
            assert_eq!(
                PathBuf::from(&diags[1].file),
                ws.join("src/main.c"),
                "{location}: a real folder's `..` folds"
            );
        }

        let relative = from_tasks_json_in(
            &plain_matcher(serde_json::json!(["relative", "${workspaceFolder}/src"])),
            &ws,
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(&relative.scan("missing/../main.c:1:1: z\n").resolve()[0].file),
            ws.join("src/missing/../main.c"),
            "the disk cannot answer for a missing folder: the join stays"
        );
        let batch = relative.scan("./main.c:1:1: w\n");
        assert!(!batch.reads_disk(), "a join with no `..` reads no disk");
        assert_eq!(
            PathBuf::from(&batch.resolve()[0].file),
            ws.join("src/main.c")
        );

        // An `autoDetect` based on the workspace only joins, and works its
        // `..` out the same way.
        let joined =
            from_tasks_json_in(&plain_matcher(serde_json::json!("autoDetect")), &ws).unwrap();
        let batch = joined.scan("src/link/../main.c:1:1: v\n");
        assert!(batch.reads_disk());
        assert_eq!(
            PathBuf::from(&batch.resolve()[0].file),
            root.join("other/main.c")
        );
    }

    /// #1065: a search folder croft cannot work out (`${cwd}` of a task
    /// whose cwd only its shell knows) leaves the search out, and says so,
    /// rather than searching the whole workspace as if `include` were
    /// omitted and opening an unrelated `vendor/main.c`. An omitted
    /// `include` still searches the workspace.
    #[test]
    fn a_search_folder_croft_cannot_work_out_searches_nowhere() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("vendor")).unwrap();
        std::fs::write(ws.join("vendor/main.c"), "int v;\n").unwrap();
        let out = "main.c:1:1: x\n";
        for location in [
            serde_json::json!(["search", { "include": ["${cwd}/src-1065-include"] }]),
            serde_json::json!(["search", { "include": "${cwd}/src-1065-include" }]),
            serde_json::json!(["search", {
                "include": ["${workspaceFolder}"],
                "exclude": ["${cwd}/vendor-1065-exclude"]
            }]),
        ] {
            let m = from_tasks_json_with_cwd(&plain_matcher(location.clone()), ws, None)
                .expect("the matcher is kept");
            let batch = m.scan(out);
            assert!(!batch.reads_disk(), "{location}: nothing to search");
            assert_eq!(batch.resolve()[0].file, "main.c", "{location}");
        }
        let lines = crate::output::snapshot("Matchers").unwrap_or_default();
        for dir in ["${cwd}/src-1065-include", "${cwd}/vendor-1065-exclude"] {
            assert!(
                lines.iter().any(|l| l.text.contains(&format!("\"{dir}\""))),
                "{dir} is reported: {lines:?}"
            );
        }
        let omitted =
            from_tasks_json_with_cwd(&plain_matcher(serde_json::json!(["search", {}])), ws, None)
                .unwrap();
        assert_eq!(
            PathBuf::from(&omitted.scan_batch(out)[0].file),
            ws.join("vendor/main.c")
        );
    }

    /// #1065: `autoDetect` prefers its base for every diagnostic in a
    /// batch, the 300th distinct file as much as the first.
    #[test]
    fn auto_detect_prefers_its_base_however_many_files_come_first() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("main.c"), "int ws;\n").unwrap();
        std::fs::write(ws.join("src/main.c"), "int src;\n").unwrap();
        let m = from_tasks_json_in(
            &plain_matcher(serde_json::json!(["autoDetect", "${workspaceFolder}/src"])),
            ws,
        )
        .unwrap();
        let mut output = String::new();
        for i in 0..300 {
            output.push_str(&format!("missing_{i}.c:1:1: x\n"));
        }
        output.push_str("main.c:1:1: last\n");
        let batch = m.scan(&output);
        assert!(batch.reads_disk(), "a base apart from the workspace probes");
        let diags = batch.resolve();
        assert_eq!(PathBuf::from(&diags[300].file), ws.join("src/main.c"));
        // A base that is the workspace only joins, with no disk read.
        let joined =
            from_tasks_json_in(&plain_matcher(serde_json::json!("autoDetect")), ws).unwrap();
        assert!(!joined.scan("main.c:1:1: x\n").reads_disk());
    }
}

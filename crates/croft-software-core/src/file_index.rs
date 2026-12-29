//! Quick Open's file index: every file under the workspace roots, walked in
//! parallel under the ignore rules, with the folders croft never indexes
//! (dependency caches, build output, VCS stores, macOS's protected folders)
//! left out. Quick Open, the `@` file mentions, the file watcher, CodeQL and
//! test discovery build on it; nothing here draws (the picker is
//! `widgets::file_finder`).

use ignore::{WalkBuilder, WalkState};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: PathBuf,
    pub rel: String,
    pub rel_lower: String,
    /// Byte offset of the filename within `rel` (rendering's dir/file
    /// split). `rel_lower` gets its own offset below: lowercasing can
    /// change a component's byte length (e.g. `İ` → `i̇`), so one offset
    /// cannot index both strings.
    pub filename_start: usize,
    /// Byte offset of the filename within `rel_lower` — the scoring
    /// string. Slicing `rel_lower` with the `rel` offset panicked on a
    /// non-boundary whenever an earlier component's lowercase changed
    /// byte length (#148 review).
    pub filename_start_lower: usize,
    /// 64-bit character-presence bitmask over `rel_lower` (non-whitespace
    /// bytes). Quick Open checks `(entry.char_mask & needle_mask) == needle_mask`
    /// before touching `rel_lower`, rejecting most non-matching paths in one
    /// bitwise test without dereferencing heap strings.
    pub char_mask: u64,
}

/// Lookup table mapping ASCII bytes (after lowercasing) to bit positions in
/// `FileEntry::char_mask`. Whitespace maps to `0` so multi-term queries (where
/// spaces separate terms rather than matching path characters) stay sound.
const CHAR_MASK_LUT: [u64; 128] = {
    let mut lut = [0u64; 128];
    let mut b = 0usize;
    while b < 128 {
        let bit: i32 = match b as u8 {
            b'a'..=b'z' => (b - b'a' as usize) as i32,
            b'A'..=b'Z' => (b - b'A' as usize) as i32,
            b'0'..=b'9' => (26 + (b - b'0' as usize)) as i32,
            b'/' => 36,
            b'.' => 37,
            b'_' => 38,
            b'-' => 39,
            b'+' => 40,
            b'@' => 41,
            b'#' => 42,
            b'$' => 43,
            b'~' => 44,
            b'(' => 45,
            b')' => 46,
            b'[' => 47,
            b']' => 48,
            b'{' => 49,
            b'}' => 50,
            b':' => 51,
            b';' => 52,
            b'=' => 53,
            b',' => 54,
            b'!' => 55,
            b'%' => 56,
            b'&' => 57,
            b'\'' => 58,
            b'^' => 59,
            b'`' => 60,
            b'\\' => 61,
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => -1,
            _ => 62,
        };
        if bit >= 0 {
            lut[b] = 1u64 << (bit as u32);
        }
        b += 1;
    }
    lut
};

/// Compute the 64-bit non-whitespace character-presence mask for `s`.
/// Non-ASCII bytes set bit 63 conservatively so Unicode paths and queries
/// never suffer false negatives.
#[inline]
pub fn ascii_char_mask(s: &str) -> u64 {
    let mut mask = 0u64;
    for &b in s.as_bytes() {
        if b < 128 {
            mask |= CHAR_MASK_LUT[b as usize];
        } else {
            mask |= 1u64 << 63;
        }
    }
    mask
}

/// Directory names that are vendored / generated / VCS-internal and
/// will never be a useful Cmd+P target. Including these in the index
/// would drown signal in noise (every `.git/objects/*` blob,
/// `node_modules/**`, `target/debug/incremental/*`, etc.) and balloon
/// the walk by orders of magnitude. The match is exact on the path
/// component name - a real workspace file literally named `target.md`
/// is still indexed.
const NOISE_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".bzr",
    "node_modules",
    "target",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    ".cache",
    "dist",
    "build",
    ".gradle",
    ".idea",
    ".vscode-test",
    ".DS_Store",
    // Package-manager, language-toolchain, and agent caches that live in
    // $HOME. Never edit targets, and several (.cargo, .claude, .npm) are
    // written to continuously, so watching them turns a home-dir workspace
    // into a perpetual FS-event storm. Measured on a Linux remote opened at
    // /root: ~7000 inotify watches and 39% of CPU stuck in readlink
    // path-walks re-scanning these trees (~200% CPU total). They dominate
    // both the watch count and the churn, so excluding them is the fix.
    ".cargo",
    ".rustup",
    ".npm",
    ".nvm",
    ".bun",
    ".pnpm-store",
    ".deno",
    ".gem",
    ".pyenv",
    ".rbenv",
    ".m2",
    ".local",
    ".docker",
    ".claude",
    ".codex",
    // The same class of $HOME toolchain cache for the .NET, Dart and Go
    // ecosystems, plus oh-my-zsh's plugin tree. Measured on a Linux
    // remote opened at /root: .nuget 1127 dirs, .pub-cache 1271,
    // go/pkg/mod 1357 (below, by path) — together the top consumers of a
    // readlink storm that held ~210% CPU for 19 minutes without
    // finishing the walk.
    ".nuget",
    ".pub-cache",
    ".dart-tool",
    ".dotnet",
    ".oh-my-zsh",
];

/// Noise trees whose LEADING component is too generic to blacklist by
/// name: a workspace really can hold a `go/` source directory, so only
/// the module/checksum caches GOPATH parks in `$HOME` are pruned. Matched
/// as a consecutive component run anywhere in the path, so both the cache
/// root and everything under it are covered.
const NOISE_PATH_RUNS: &[&[&str]] = &[&["go", "pkg", "mod"], &["go", "pkg", "sumdb"]];

/// Number of `Normal` components in `path` — its depth, ignoring the root
/// prefix and any `.` / `..` the caller left in.
fn normal_component_count(path: &Path) -> usize {
    path.components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count()
}

/// True when `run` appears as consecutive `Normal` components of `path`
/// ENDING deeper than `min_end` components in — that is, the run must reach
/// below the first `min_end` components. `0` matches a run anywhere.
///
/// The depth bound is what lets a run straddle a workspace root: the head of
/// the run may lie in the root's own path as long as its tail does not.
fn has_component_run(path: &Path, run: &[&str], min_end: usize) -> bool {
    if run.is_empty() {
        return false;
    }
    // Zero-allocation sliding window over normal path components.
    // All NOISE_PATH_RUNS entries have length <= 3; fall back cleanly if longer.
    let mut ring: [&std::ffi::OsStr; 8] = [std::ffi::OsStr::new(""); 8];
    if run.len() <= ring.len() {
        let len = run.len();
        let mut count = 0usize;
        for c in path.components() {
            let std::path::Component::Normal(s) = c else {
                continue;
            };
            ring[count % len] = s;
            count += 1;
            if count >= len && count > min_end {
                let start = count % len;
                let matched = run
                    .iter()
                    .enumerate()
                    .all(|(k, want)| ring[(start + k) % len] == std::ffi::OsStr::new(want));
                if matched {
                    return true;
                }
            }
        }
        return false;
    }
    let comps: Vec<&std::ffi::OsStr> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    comps.windows(run.len()).enumerate().any(|(i, w)| {
        i + run.len() > min_end
            && w.iter()
                .zip(run)
                .all(|(a, b)| *a == std::ffi::OsStr::new(b))
    })
}

pub fn is_noise_dir(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| NOISE_DIR_NAMES.contains(&n))
}

/// True when `path` contains one of the [`NOISE_PATH_RUNS`] cache trees,
/// measured RELATIVE TO `root`: the run must REACH BELOW the root.
///
/// The relative part is load-bearing. The workspace root's OWN path is not
/// part of the workspace, so matching the absolute path would prune the
/// entire tree of anyone whose checkout happens to live under a matching
/// ancestor — opening a dependency inside `~/go/pkg/mod/...` to read it
/// would index zero files.
///
/// "Reaches below the root" rather than "lies below it", because a run can
/// STRADDLE the root. A workspace opened at `~/go` — the ordinary GOPATH —
/// keeps its cache at `pkg/mod`, a run whose first component is the root's
/// own last one. Stripping the root off and matching what remained missed
/// exactly that, re-admitting the tree this rule exists to prune.
pub fn has_noise_path_run(path: &Path, root: &Path) -> bool {
    // Components at or above the root cannot make an entry noise on their
    // own; they can only supply the head of a run whose tail is below it. A
    // path outside the root has no root to be measured against, so every
    // component of it counts, as it did before roots entered this rule.
    let depth = if path.starts_with(root) {
        normal_component_count(root)
    } else {
        0
    };
    NOISE_PATH_RUNS
        .iter()
        .any(|r| has_component_run(path, r, depth))
}

/// True when `path` is noise measured RELATIVE TO `root`: it carries a
/// noise-named component, or one of the [`NOISE_PATH_RUNS`] cache trees, at
/// or below the root.
///
/// This is the reading every EVENT path wants. [`is_path_under_noise_dir`]
/// answers the same question about a path in isolation, which is right for
/// the walk (it starts at the root, so everything it reaches is already
/// below it) and wrong for a watcher event, whose path is absolute: a
/// checkout at `~/build/myapp` would have `build` matched among its own
/// ancestors and every file in it classified as noise. The root's ancestors
/// are not part of the workspace, exactly as in [`has_noise_path_run`].
///
/// A `path` that is not under `root` is measured whole. There is no root for
/// its components to be relative to, and a path outside the workspace is not
/// workspace content whichever way it is read.
pub fn is_noise_path_under_root(path: &Path, root: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    is_path_under_noise_dir(rel) || has_noise_path_run(path, root)
}

/// True when `path` sits inside (or names) one of the noise dirs the
/// finder index already excludes from its walk. Callers use this to
/// avoid kicking a full index rebuild for FS events the finder would
/// have ignored anyway — e.g. cargo writing into `target/`, npm into
/// `node_modules/`, git into `.git/`. Without this gate, a sustained
/// cargo build produces a continuous index-rebuild storm that pegs
/// every core via the parallel walker.
pub fn is_path_under_noise_dir(path: &Path) -> bool {
    path.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s),
            _ => None,
        })
        .any(is_noise_dir)
}

/// Absolute paths to prune from the walk for two reasons:
///   1. `Library/Containers` and `Library/Group Containers` trigger a
///      macOS TCC consent prompt ("App would like to access data from
///      other apps") because they live behind
///      kTCCServiceSystemPolicyAppData.
///   2. The Library/Caches, Library/Application Support, Library/Mobile
///      Documents, Library/Developer, Library/CoreSimulator,
///      Library/Mail, Library/Messages, Library/CloudStorage,
///      Library/Safari, Library/Cookies trees collectively account
///      for ~1.4M of the ~1.5M files found by a `~`-rooted walk on a
///      typical developer Mac. None of those are useful Cmd+P
///      targets, and including them blows per-keystroke match
///      latency from ~5ms to ~300ms. Library/Logs is kept in because
///      log files DO get opened (the user's lsp.log lives at
///      `~/.croft/lsp.log` but `~/Library/Logs/*` is a reasonable
///      Cmd+P target too).
pub fn macos_blocked_paths() -> Vec<PathBuf> {
    match std::env::var_os("HOME") {
        Some(home) => macos_blocked_paths_for(&PathBuf::from(home)),
        None => Vec::new(),
    }
}

/// The pure half of [`macos_blocked_paths`], taking the home directory as
/// an argument so tests never repoint the process-global `$HOME` (#37):
/// the env var is resolved at call time by every concurrent reader (the
/// PDF rasteriser's cache dir, the session paths), and a substituted value
/// leaking across test threads made unrelated tests fail on paths inside
/// the fake home.
fn macos_blocked_paths_for(home: &Path) -> Vec<PathBuf> {
    let lib = home.join("Library");
    [
        "Containers",
        "Group Containers",
        "Caches",
        "Application Support",
        "Mobile Documents",
        "CloudStorage",
        "Developer",
        "CoreSimulator",
        "Mail",
        "Messages",
        "Safari",
        "Cookies",
        "Metadata",
        "Suggestions",
        "Biome",
        "Calendars",
        "Reminders",
        "PersonalizationPortrait",
        "HomeKit",
        "Photos",
        "Daemon Containers",
        "WebKit",
    ]
    .iter()
    .map(|leaf| lib.join(leaf))
    .collect()
}

pub fn build_file_index(root: &Path) -> Vec<FileEntry> {
    build_file_index_with_blocked(root, macos_blocked_paths(), None)
}

/// `index` with those of `files` it lacks and a walk of `roots` would find,
/// or `None` when it has them all. Only the folders on the way to them are
/// read, so a file made in a workspace of hundreds of thousands is found long
/// before a rebuild ends (#3304).
pub fn index_with_files(
    index: &[FileEntry],
    roots: &[PathBuf],
    mut files: HashSet<PathBuf>,
) -> Option<Vec<FileEntry>> {
    for entry in index {
        files.remove(&entry.path);
    }
    if files.is_empty() {
        return None;
    }
    let on_the_way = files
        .iter()
        .flat_map(|file| file.ancestors())
        .map(Path::to_path_buf)
        .collect();
    let found = build_index(roots, Some(&Arc::new(on_the_way)));
    if found.is_empty() {
        return None;
    }
    let mut all = Vec::with_capacity(index.len() + found.len());
    all.extend_from_slice(index);
    all.extend(found);
    if roots.len() == 1 {
        all.sort_by(|a, b| a.rel.cmp(&b.rel));
    }
    Some(all)
}

/// The Quick Open index over EVERY workspace root (#147). One root is the
/// plain per-root index; with more, each root's entries carry a
/// `<root-name>/` prefix on `rel` — the VS Code multi-root label rule — so
/// same-named files in different roots stay distinguishable and ranking
/// never mixes two projects' bare paths. `filename_start` shifts with the
/// prefix, keeping the filename-tier scoring anchored on the filename.
pub fn build_multi_file_index(roots: &[PathBuf]) -> Vec<FileEntry> {
    build_index(roots, None)
}

/// The paths a walk keeps to: files and every folder above them.
type Only = Arc<HashSet<PathBuf>>;

fn build_index(roots: &[PathBuf], only: Option<&Only>) -> Vec<FileEntry> {
    let walk = |root| build_file_index_with_blocked(root, macos_blocked_paths(), only.cloned());
    if let [root] = roots {
        return walk(root);
    }
    let labels = crate::workspace::root_display_labels(roots);
    let mut out = Vec::new();
    for (root, label) in roots.iter().zip(&labels) {
        let prefix = format!("{label}/");
        for mut e in walk(root) {
            e.rel = format!("{prefix}{}", e.rel);
            // Recompute BOTH offsets from the final strings: hand-shifting
            // by prefix.len() poisoned rel_lower's offset whenever the
            // label's lowercase changed byte length (#148 review).
            e.rel_lower = e.rel.to_lowercase();
            e.filename_start = e.rel.rfind('/').map(|i| i + 1).unwrap_or(0);
            e.filename_start_lower = e.rel_lower.rfind('/').map(|i| i + 1).unwrap_or(0);
            e.char_mask = ascii_char_mask(&e.rel_lower);
            out.push(e);
        }
    }
    out
}

/// Per-worker accumulator that flushes its collected entries into the shared
/// output once when the worker finishes, avoiding per-file mutex contention.
struct ThreadCollector {
    local: Vec<FileEntry>,
    shared: Arc<Mutex<Vec<FileEntry>>>,
}

impl Drop for ThreadCollector {
    fn drop(&mut self) {
        if !self.local.is_empty()
            && let Ok(mut g) = self.shared.lock()
        {
            g.append(&mut self.local);
        }
    }
}

/// Check a followed link at its boundary. Never let an alias of a protected
/// directory, or a link to a workspace ancestor such as `/`, turn one repo's
/// index or search into a walk of the user's entire machine. The walker
/// handles loops inside a linked directory.
pub fn linked_target(path: &Path, root: &Path, blocked: &[PathBuf]) -> Option<PathBuf> {
    let target = path.canonicalize().ok()?;
    if target.parent().is_none()
        || root.starts_with(&target)
        || blocked
            .iter()
            .any(|b| target.starts_with(b) || b.starts_with(&target))
    {
        return None;
    }
    Some(target)
}

/// Maximum times one canonical directory target may be expanded via symlinks
/// during a single index or search walk (#985). Permits a handful of explicit
/// aliases to the same shared directory while preventing a symlink DAG
/// (`d0/{a,b} -> d1/... -> d24`) from exploding exponentially (`2^N`).
const MAX_LINKED_DIR_PER_TARGET: usize = 4;

/// Total symlinked directory expansions allowed across one walk.
const MAX_LINKED_DIR_EXPANSIONS: usize = 2_048;

/// Thread-safe traversal budget for followed symlinked directories (#985).
pub struct LinkedDirBudget {
    state: Mutex<(std::collections::HashMap<PathBuf, usize>, usize)>,
}

impl LinkedDirBudget {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((std::collections::HashMap::new(), 0)),
        })
    }

    /// Admit a canonical symlink target into traversal. File symlinks are
    /// leaves and always admitted; directory symlinks are bounded both per
    /// canonical target and globally across the walk.
    pub fn admit(&self, target: &Path) -> bool {
        if !target.is_dir() {
            return true;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.1 >= MAX_LINKED_DIR_EXPANSIONS {
            return false;
        }
        let count = guard.0.entry(target.to_path_buf()).or_insert(0);
        if *count >= MAX_LINKED_DIR_PER_TARGET {
            return false;
        }
        *count += 1;
        guard.1 += 1;
        true
    }
}

/// [`build_file_index`] with the blocked-path set injected, so tests drive
/// the macOS exclusion rules against a fake home without mutating `$HOME`,
/// and with the walk kept to the paths of `only`.
fn build_file_index_with_blocked(
    root: &Path,
    blocked: Vec<PathBuf>,
    only: Option<Only>,
) -> Vec<FileEntry> {
    let collected: Arc<Mutex<Vec<FileEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let root_buf = root.to_path_buf();
    let root_depth = normal_component_count(root);
    // Only keep blocked paths that can actually be reached under `root`
    // (either `b` descends from `root` or `root` already lies inside `b`).
    // Cuts 22 `Path::starts_with` checks per walked entry to 0 for normal repos.
    let active_blocked: Vec<PathBuf> = blocked
        .iter()
        .filter(|b| b.starts_with(root) || root.starts_with(b))
        .cloned()
        .collect();
    let link_root = root.to_path_buf();
    let link_budget = LinkedDirBudget::new();
    let own_stores = crate::paths::own_stores();
    let walker = WalkBuilder::new(root)
        .git_ignore(true)
        .require_git(false)
        // Preserve workspace-relative aliases. `ignore` skips cycles (#985).
        .follow_links(true)
        // .hidden(false) so user dot-dirs (.croft, .cursor, .config,
        // .continue, .databridge) ARE walked - the user explicitly
        // wants to Cmd+P into them. NOISE_DIR_NAMES below prunes the
        // vendored / generated dot-dirs (.git, .venv, .mypy_cache,
        // .next, .cache, ...) that would otherwise drown the index.
        .hidden(false)
        .filter_entry(move |entry| {
            let depth = entry.depth();
            if depth == 0 {
                return true;
            }
            if only.as_ref().is_some_and(|only| !only.contains(entry.path())) {
                return false;
            }
            if is_noise_dir(entry.file_name()) || own_stores.iter().any(|s| s == entry.path()) {
                return false;
            }
            if NOISE_PATH_RUNS
                .iter()
                .any(|r| has_component_run(entry.path(), r, root_depth))
            {
                return false;
            }
            if entry.path_is_symlink() {
                // The fast path's active subset only covers lexical children.
                // A link can land anywhere, including a normally pruned tree.
                let Some(target) = linked_target(entry.path(), &link_root, &blocked) else {
                    return false;
                };
                if is_noise_path_under_root(&target, &link_root) {
                    return false;
                }
                if !link_budget.admit(&target) {
                    return false;
                }
            }
            // Hard-skip macOS app-data containers so readdir does not
            // trip a TCC consent prompt on every launch. starts_with
            // matches both the container root and any descendant.
            for b in &active_blocked {
                if entry.path().starts_with(b) {
                    return false;
                }
            }
            true
        })
        .build_parallel();
    walker.run(|| {
        let mut collector = ThreadCollector {
            local: Vec::with_capacity(256),
            shared: collected.clone(),
        };
        let root_buf = root_buf.clone();
        Box::new(move |entry| {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => return WalkState::Continue,
            };
            if !entry
                .file_type()
                .is_some_and(|t| t.is_file() || (t.is_symlink() && entry.path().is_file()))
            {
                return WalkState::Continue;
            }
            let path = entry.path().to_path_buf();
            let rel_path = path.strip_prefix(&root_buf).unwrap_or(&path);
            let rel = match rel_path.to_string_lossy() {
                std::borrow::Cow::Borrowed(s) if !s.contains('\\') => s.to_string(),
                other => other.replace('\\', "/"),
            };
            if rel.is_empty() {
                return WalkState::Continue;
            }
            let rel_lower = if rel.is_ascii() {
                rel.to_ascii_lowercase()
            } else {
                rel.to_lowercase()
            };
            let filename_start = rel.rfind('/').map(|i| i + 1).unwrap_or(0);
            let filename_start_lower = if rel.is_ascii() {
                filename_start
            } else {
                rel_lower.rfind('/').map(|i| i + 1).unwrap_or(0)
            };
            let char_mask = ascii_char_mask(&rel_lower);
            collector.local.push(FileEntry {
                path,
                rel,
                rel_lower,
                filename_start,
                filename_start_lower,
                char_mask,
            });
            WalkState::Continue
        })
    });
    let mut out = Arc::try_unwrap(collected)
        .map(|m| m.into_inner().unwrap_or_default())
        .unwrap_or_default();
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #147, #148: multi-root indexing omits prefixes for a single root,
    /// prefixes distinct roots while shifting `filename_start`, and
    /// disambiguates same-named roots with their parent directory.
    #[test]
    fn multi_root_index_prefixes_disambiguates_and_keeps_filename_offsets() {
        let outer = tempfile::tempdir().unwrap();
        let a_root = outer.path().join("alpha");
        let b_root = outer.path().join("beta");
        std::fs::create_dir(&a_root).unwrap();
        std::fs::create_dir(&b_root).unwrap();
        std::fs::write(a_root.join("main.rs"), "a\n").unwrap();
        std::fs::write(b_root.join("main.rs"), "b\n").unwrap();

        let idx = build_multi_file_index(&[a_root.clone(), b_root]);
        let rels: Vec<&str> = idx.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"alpha/main.rs"), "rels: {rels:?}");
        assert!(rels.contains(&"beta/main.rs"), "rels: {rels:?}");
        for e in &idx {
            assert_eq!(
                &e.rel[e.filename_start..],
                "main.rs",
                "filename_start must shift with the prefix so filename-tier scoring holds"
            );
            assert!(e.path.is_absolute() && e.path.ends_with("main.rs"));
        }

        // One root: the plain index, no prefixes.
        let single = build_multi_file_index(&[a_root]);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].rel, "main.rs");

        // Same-named roots label with their parents.
        let work = outer.path().join("work").join("api");
        let archive = outer.path().join("archive").join("api");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(work.join("main.rs"), "a\n").unwrap();
        std::fs::write(archive.join("main.rs"), "b\n").unwrap();
        let disambig = build_multi_file_index(&[work, archive]);
        let rels: Vec<&str> = disambig.iter().map(|e| e.rel.as_str()).collect();
        assert!(
            rels.contains(&"api (work)/main.rs") && rels.contains(&"api (archive)/main.rs"),
            "same-named roots label with their parents: {rels:?}"
        );
    }

    /// #3304: new files join an index under the walk's own rules, and one that
    /// holds them all is left as it is.
    #[test]
    fn new_files_join_an_index_by_the_same_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        for dir in [a.join("src"), a.join("logs"), a.join("target"), b.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(a.join(".gitignore"), "logs/\n*.tmp\n").unwrap();
        std::fs::write(a.join("z.rs"), "").unwrap();
        for roots in [vec![a.clone()], vec![a.clone(), b.clone()]] {
            let index = build_multi_file_index(&roots);
            let files = [
                a.join("src/new.rs"),
                a.join("src/not_asked_for.rs"),
                a.join("src/x.tmp"),
                a.join("logs/today.txt"),
                a.join("target/out.rs"),
                b.join("other.rs"),
            ];
            for file in &files {
                std::fs::write(file, "").unwrap();
            }
            let asked = |files: &[PathBuf]| files.iter().cloned().collect::<HashSet<_>>();
            let mut wanted = asked(&files);
            wanted.remove(&files[1]);
            wanted.insert(a.join("gone.rs"));
            let all = index_with_files(&index, &roots, wanted).unwrap();
            let rels: Vec<&str> = all.iter().map(|e| e.rel.as_str()).collect();
            if roots.len() == 1 {
                assert_eq!(rels, [".gitignore", "src/new.rs", "z.rs"]);
            } else {
                assert_eq!(
                    rels,
                    ["a/.gitignore", "a/z.rs", "a/src/new.rs", "b/other.rs"]
                );
            }
            assert!(index_with_files(&all, &roots, asked(&files[..1])).is_none());
            assert!(index_with_files(&all, &roots, asked(&files[2..3])).is_none());
            for file in &files {
                std::fs::remove_file(file).unwrap();
            }
        }
    }

    /// `build_file_index` walks regular files and user-owned dot-directories
    /// while honouring `.gitignore` and pruning vendored/generated noise dirs.
    #[test]
    fn build_file_index_walks_gitignore_dot_dirs_and_noise_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("alpha.rs"), "").unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();
        std::fs::write(tmp.path().join("sub").join("beta.rs"), "").unwrap();
        std::fs::write(tmp.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(tmp.path().join("ignored.txt"), "").unwrap();

        // User-owned dot-dirs must be walked (.hidden(false)).
        for (dir, file) in [(".croft", "lsp.log"), (".config", "init.toml")] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join(file), b"").unwrap();
        }

        // Vendored/generated noise dirs must stay excluded.
        let noise_dirs = [
            ".git",
            "node_modules",
            "target",
            "__pycache__",
            ".venv",
            ".tox",
            ".mypy_cache",
        ];
        for noise in noise_dirs {
            let dir = tmp.path().join(noise);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("blob"), b"").unwrap();
        }

        let entries = build_file_index(tmp.path());
        let names: Vec<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
        for expected in [
            "alpha.rs",
            "sub/beta.rs",
            ".croft/lsp.log",
            ".config/init.toml",
        ] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }
        assert!(
            !names.contains(&"ignored.txt"),
            "gitignored files must be excluded from the Cmd+P index"
        );
        for noise in noise_dirs {
            let excluded = format!("{noise}/blob");
            assert!(
                !names.contains(&excluded.as_str()),
                "{excluded} must be filtered out; got {names:?}"
            );
        }
    }

    /// #37: macOS AppData TCC-protected Library containers are pruned without
    /// mutating `$HOME`, while `Library/Logs` stays indexed.
    #[test]
    fn build_file_index_skips_macos_app_data_containers() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path();
        let containers = fake_home
            .join("Library")
            .join("Containers")
            .join("com.example.app")
            .join("Data");
        std::fs::create_dir_all(&containers).unwrap();
        std::fs::write(containers.join("private.sqlite"), b"").unwrap();
        let group = fake_home
            .join("Library")
            .join("Group Containers")
            .join("group.example")
            .join("shared");
        std::fs::create_dir_all(&group).unwrap();
        std::fs::write(group.join("shared.db"), b"").unwrap();
        let logs = fake_home.join("Library").join("Logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("app.log"), b"").unwrap();

        let entries =
            build_file_index_with_blocked(fake_home, macos_blocked_paths_for(fake_home), None);
        let names: Vec<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
        assert!(
            names.contains(&"Library/Logs/app.log"),
            "Library/Logs/app.log must still be indexed; got {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("Library/Containers/")),
            "Library/Containers/** must be excluded; got {names:?}"
        );
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with("Library/Group Containers/")),
            "Library/Group Containers/** must be excluded; got {names:?}"
        );
    }

    /// `build_file_index` prunes `go/pkg/mod` both below a normal root and
    /// when straddling a GOPATH root, yet still indexes workspaces opened
    /// inside the module cache or under a noise-named ancestor like `build/`.
    #[test]
    fn build_file_index_handles_noise_ancestors_and_go_module_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let gopath = tmp.path().join("go");
        std::fs::create_dir_all(gopath.join("pkg/mod/golang.org/x")).unwrap();
        std::fs::write(gopath.join("pkg/mod/golang.org/x/cached.go"), "x").unwrap();
        std::fs::create_dir_all(gopath.join("cmd")).unwrap();
        std::fs::write(gopath.join("cmd/main.go"), "x").unwrap();

        // Root above `go/pkg/mod`: keeps `go/cmd/main.go`, prunes `pkg/mod`.
        let from_home = build_file_index(tmp.path());
        let rels: Vec<&str> = from_home.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"go/cmd/main.go"), "{rels:?}");
        assert!(
            !rels.iter().any(|r| r.contains("pkg/mod")),
            "module cache leaked into the index: {rels:?}"
        );

        // Root AT the GOPATH (`tmp/go`): cache run straddles the root.
        let from_gopath = build_file_index(&gopath);
        let rels: Vec<&str> = from_gopath.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"cmd/main.go"), "{rels:?}");
        assert!(
            !rels.iter().any(|r| r.contains("pkg/mod")),
            "a GOPATH root's own module cache leaked into the index: {rels:?}"
        );

        // Workspace opened INSIDE the module cache still indexes its files.
        let dep = gopath.join("pkg/mod/github.com/x/y@v1.0.0");
        std::fs::create_dir_all(dep.join("internal")).unwrap();
        std::fs::write(dep.join("main.go"), "x").unwrap();
        std::fs::write(dep.join("internal/a.go"), "x").unwrap();
        let dep_idx = build_file_index(&dep);
        let rels: Vec<&str> = dep_idx.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(rels, ["internal/a.go", "main.go"]);

        // Workspace under a noise-named ancestor (`build/myapp`) still indexes.
        let under_build = tmp.path().join("build/myapp");
        std::fs::create_dir_all(under_build.join("src")).unwrap();
        std::fs::write(under_build.join("src/main.rs"), "x").unwrap();
        let build_idx = build_file_index(&under_build);
        let rels: Vec<&str> = build_idx.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(rels, ["src/main.rs"]);
    }

    /// `is_path_under_noise_dir` flags build/VCS outputs and `$HOME` tool
    /// caches without false positives on source files, while
    /// `is_noise_path_under_root` measures noise relative to the workspace root
    /// so ancestors like `build/` do not poison workspace events.
    #[test]
    fn noise_is_measured_from_the_workspace_root_not_the_filesystem_root() {
        for noise in [
            "/Users/v/proj/target/debug/build/croft-abcd",
            "/Users/v/proj/node_modules/foo/bar.js",
            "/Users/v/proj/.git/objects/ff/abcd",
            "/root/.cargo/registry/src/index/foo-1.0/src/lib.rs",
            "/root/.claude/projects/x/session.jsonl",
            "/root/.npm/_cacache/index-v5/aa/bb",
            "/root/.nvm/versions/node/v20/lib/x.js",
            "/root/.bun/install/cache/pkg/index.js",
            "/root/.local/share/pipx/venvs/tool/bin/x",
            "/root/.nuget/packages/microsoft.codeanalysis.common/5.0.0/lib/x.dll",
            "/root/.pub-cache/hosted/pub.dev/args-2.4.2/lib/args.dart",
            "/root/.dart-tool/pub/bin/x",
            "/root/.dotnet/sdk/8.0.100/x.dll",
            "/root/.oh-my-zsh/plugins/git/git.plugin.zsh",
        ] {
            assert!(is_path_under_noise_dir(Path::new(noise)), "{noise}");
        }
        for source in [
            "/Users/v/proj/src/app.rs",
            "/Users/v/proj/README.md",
            "/Users/v/proj/docs/target.md",
        ] {
            assert!(!is_path_under_noise_dir(Path::new(source)), "{source}");
        }

        let root = Path::new("/home/dev/build/myapp");
        assert!(
            !is_noise_path_under_root(&root.join("src/a.rs"), root),
            "a source file in a workspace under build/ is not noise"
        );
        assert!(
            !is_noise_path_under_root(root, root),
            "nor is the root itself"
        );
        for rel in ["target/debug/x", "node_modules/p/i.js", "go/pkg/mod/x"] {
            assert!(
                is_noise_path_under_root(&root.join(rel), root),
                "{rel} is noise below the root"
            );
        }
        assert!(is_noise_path_under_root(
            Path::new("/elsewhere/target/x"),
            root
        ));
        // Contrast: read absolutely, the workspace's own source file hits `build`.
        assert!(is_path_under_noise_dir(&root.join("src/a.rs")));
    }

    /// `has_component_run` matches consecutive whole components past `min_end`,
    /// and `has_noise_path_run` prunes Go module/sumdb caches (including when
    /// straddling a GOPATH root) while preserving real `go/` trees and roots
    /// opened inside the cache.
    #[test]
    fn a_gopath_root_still_prunes_the_module_cache_below_it() {
        for (label, path, min_end, expected) in [
            ("consecutive", "/a/go/pkg/mod/b", 0, true),
            ("non-consecutive", "/a/go/pkg/other/mod", 0, false),
            ("substring", "/a/cargo/pkg/mod", 0, false),
            ("ends at min_end", "/a/go/pkg/mod/b", 4, false),
            ("reaches past min_end", "/a/go/pkg/mod/b", 3, true),
        ] {
            assert_eq!(
                has_component_run(Path::new(path), &["go", "pkg", "mod"], min_end),
                expected,
                "{label}"
            );
        }

        for (label, path, root, expected) in [
            (
                "go mod cache under home",
                "/root/go/pkg/mod/golang.org/x/tools@v0.28.0/go/analysis/x.go",
                "/root",
                true,
            ),
            (
                "go sumdb under home",
                "/root/go/pkg/sumdb/sum.golang.org/lookup/x",
                "/root",
                true,
            ),
            (
                "straddling gopath mod",
                "/home/u/go/pkg/mod/x@v1/a.go",
                "/home/u/go",
                true,
            ),
            (
                "straddling gopath sumdb",
                "/home/u/go/pkg/sumdb/lookup/y",
                "/home/u/go",
                true,
            ),
            (
                "sibling source under gopath",
                "/home/u/go/src/app/main.go",
                "/home/u/go",
                false,
            ),
            (
                "dependency opened inside cache",
                "/home/u/go/pkg/mod/x@v1/a.go",
                "/home/u/go/pkg/mod/x@v1",
                false,
            ),
            (
                "boundary: cache itself is root (> vs >=)",
                "/home/u/go/pkg/mod/x/a.go",
                "/home/u/go/pkg/mod",
                false,
            ),
            (
                "boundary: one level shallower prunes again",
                "/home/u/go/pkg/mod/x/a.go",
                "/home/u/go/pkg",
                true,
            ),
        ] {
            assert_eq!(
                has_noise_path_run(Path::new(path), Path::new(root)),
                expected,
                "{label}"
            );
        }

        // Real Go source trees survive both path-run and noise-dir rules.
        let proj = Path::new("/Users/v/proj");
        for p in [
            "/Users/v/proj/go/main.go",
            "/Users/v/proj/go/pkg/handler/handler.go",
            "/Users/v/proj/src/mod/thing.rs",
            "/Users/v/proj/pkg/mod/thing.go",
        ] {
            assert!(!has_noise_path_run(Path::new(p), proj), "{p}");
            assert!(!is_path_under_noise_dir(Path::new(p)), "{p}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn build_file_index_follows_symlinks_skips_blocked_targets_and_survives_cycles() {
        use std::os::unix::fs::symlink;
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("ws");
        let shared = outer.path().join("shared_lib");
        let blocked = outer.path().join("blocked_dir");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&blocked).unwrap();

        std::fs::write(shared.join("helpers.py"), "SHARED_MARKER = 1\n").unwrap();
        std::fs::write(blocked.join("secret.txt"), "secret\n").unwrap();
        std::fs::write(root.join("target.txt"), "hello\n").unwrap();

        symlink(&shared, root.join("shared")).unwrap();
        symlink(root.join("target.txt"), root.join("link.txt")).unwrap();
        symlink(
            outer.path().join("does-not-exist"),
            root.join("dangling.txt"),
        )
        .unwrap();
        symlink(&root, root.join("self_loop")).unwrap();
        symlink(outer.path(), root.join("parent_loop")).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/secret"), "hidden").unwrap();
        symlink(root.join(".git"), root.join("repo-data")).unwrap();
        symlink(&blocked, root.join("to_blocked")).unwrap();

        let blocked_canon = std::fs::canonicalize(&blocked).unwrap();
        let idx = build_file_index_with_blocked(&root, vec![blocked_canon], None);
        let rels: Vec<&str> = idx.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"shared/helpers.py"), "{rels:?}");
        assert!(rels.contains(&"link.txt"), "{rels:?}");
        assert!(rels.contains(&"target.txt"), "{rels:?}");
        assert!(!rels.contains(&"dangling.txt"), "{rels:?}");
        assert!(
            !rels
                .iter()
                .any(|r| r.contains("secret") || r.starts_with("parent_loop/")),
            "{rels:?}"
        );
        assert!(
            !rels.iter().any(|r| r.contains("to_blocked")),
            "symlink pointing to blocked dir must be skipped: {rels:?}"
        );
    }

    /// A 24-level symlink DAG (`d0/{a,b} -> d1/... -> d24`) has no ancestor
    /// cycles and would produce `2^24` aliases without a linked-directory
    /// expansion budget (#985).
    #[cfg(unix)]
    #[test]
    fn build_file_index_bounds_symlink_dag_expansion() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        // On macOS /var is itself a symlink. Keep each absolute target to
        // one hop so the 25-link fixture stays below the kernel's limit.
        let dag = tmp.path().canonicalize().unwrap().join("dag");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..=24 {
            std::fs::create_dir_all(dag.join(format!("d{i}"))).unwrap();
        }
        for i in 0..24 {
            let next = dag.join(format!("d{}", i + 1));
            symlink(&next, dag.join(format!("d{i}/a"))).unwrap();
            symlink(&next, dag.join(format!("d{i}/b"))).unwrap();
        }
        std::fs::write(dag.join("d24/leaf.txt"), "marker\n").unwrap();
        symlink(dag.join("d0"), root.join("d0")).unwrap();

        let idx = build_file_index_with_blocked(&root, Vec::new(), None);
        assert!(
            !idx.is_empty() && idx.len() <= 64,
            "DAG expansion must be tightly bounded, got {} entries",
            idx.len()
        );
    }

    /// `ascii_char_mask` rejects non-matching paths in one bitwise check while
    /// never rejecting a valid subsequence, multi-term, or Unicode match.
    #[test]
    fn ascii_char_mask_has_no_false_negatives() {
        let path_mask = ascii_char_mask("src/widgets/editor_v2-beta.rs");
        for matching in [
            "ed",
            "editor.rs",
            "widgets editor",
            "v2-beta",
            "src/v2",
            "s_2.r",
        ] {
            let nm = ascii_char_mask(matching);
            assert_eq!(
                path_mask & nm,
                nm,
                "mask must accept matching query {matching:?}"
            );
        }
        let miss = ascii_char_mask("xyz");
        assert_ne!(path_mask & miss, miss, "unrelated letters should reject");

        let uni_mask = ascii_char_mask("src/café/naïve.rs");
        let uni_query = ascii_char_mask("café rs");
        assert_eq!(uni_mask & uni_query, uni_query);
    }

    /// Multi-root indexing prepends `<root>/` to `rel`/`rel_lower` and must
    /// recompute `char_mask` so root-qualified Quick Open queries match.
    #[test]
    fn multi_root_index_recomputes_char_mask_for_root_labels() {
        let tmp = tempfile::tempdir().unwrap();
        let alpha = tmp.path().join("alpha");
        let beta = tmp.path().join("beta");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        std::fs::write(alpha.join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(beta.join("main.rs"), "fn main() {}\n").unwrap();

        let entries = build_multi_file_index(&[alpha, beta]);
        assert_eq!(entries.len(), 2);
        for e in &entries {
            assert_eq!(
                e.char_mask,
                ascii_char_mask(&e.rel_lower),
                "stale char_mask on multi-root entry {:?}",
                e.rel
            );
        }
        let alpha_query = ascii_char_mask("alpha/main.rs");
        let alpha_entry = entries
            .iter()
            .find(|e| e.rel == "alpha/main.rs")
            .expect("alpha/main.rs entry");
        assert_eq!(alpha_entry.char_mask & alpha_query, alpha_query);
    }
}

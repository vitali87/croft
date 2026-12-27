//! Zero-dependency native Git fast paths for read-only metadata queries.
//!
//! Reads `.git` metadata, loose/packed refs, `.gitattributes`, and git config
//! files directly from disk so hot IDE operations (`current_branch`,
//! `repo_toplevel`, `path_filter`, `default_branch`, `local_branch_tip`,
//! `commit_template`, and worktree upstream resolution) skip spawning `git`
//! subprocesses in the common case.
//!
//! Every helper is strictly conservative: whenever an environment override
//! (`GIT_DIR`, `GIT_CONFIG_PARAMETERS`, etc.), a `reftable` backend, a chained
//! symref, an `include`/`includeIf` directive, or any unrecognized layout is
//! encountered, it returns a sentinel telling the caller to fall back to `git`.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Cap on single config/attributes files read in-process before falling back to
/// `git`. Real files are a few KiB; anything huge defers to `git`.
const MAX_FAST_FILE_BYTES: u64 = 256 * 1024;

/// Resolved repository paths for a non-bare working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RepoDirs {
    pub(super) toplevel: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) common_dir: PathBuf,
}

fn env_is_nonempty(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty())
}

fn has_git_env_override() -> bool {
    [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    ]
    .into_iter()
    .any(env_is_nonempty)
}

fn has_git_config_env_override() -> bool {
    if env_is_nonempty("GIT_CONFIG_PARAMETERS") {
        return true;
    }
    if let Some(count) = std::env::var_os("GIT_CONFIG_COUNT") {
        let s = count.to_string_lossy();
        if !s.is_empty() && s.trim() != "0" {
            return true;
        }
    }
    false
}

fn git_config_nosystem() -> bool {
    std::env::var_os("GIT_CONFIG_NOSYSTEM").is_some_and(|v| {
        let s = v.to_string_lossy();
        let t = s.trim();
        t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
    })
}

/// Resolve the shared common git directory for `git_dir` (for linked worktrees
/// whose `git_dir/commondir` points back to the main `.git` directory).
pub(super) fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    if let Ok(raw) = std::fs::read_to_string(git_dir.join("commondir")) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = Path::new(trimmed);
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            };
            return joined.canonicalize().unwrap_or(joined);
        }
    }
    git_dir.to_path_buf()
}

/// Outcome of native repository discovery without spawning `git`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RepoLookup {
    /// Definitely inside a non-bare working tree with resolved directories.
    Found(RepoDirs),
    /// Walked to the filesystem root with no env overrides and found no `.git`.
    NotInRepo,
    /// Ambiguous layout (env override, inside `.git/`, `core.worktree`, etc.):
    /// caller must defer to `git`.
    Unknown,
}

/// Metadata fingerprint of `<git_dir>/index` used to invalidate a persistent
/// `git cat-file --batch` worker's cached index state whenever `git add`,
/// `git reset`, or a merge atomically replaces the index file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndexStamp {
    len: u64,
    mtime_secs: i64,
    mtime_nanos: i64,
    ctime_secs: i64,
    ctime_nanos: i64,
    ino: u64,
}

/// Stat `<git_dir>/index` for `root` without spawning `git`. Returns `None`
/// if `root` cannot be resolved natively or has no index file yet.
pub(super) fn index_stamp(root: &Path) -> Option<IndexStamp> {
    let RepoLookup::Found(dirs) = lookup_repo_dirs(root) else {
        return None;
    };
    let meta = std::fs::metadata(dirs.git_dir.join("index")).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(IndexStamp {
            len: meta.len(),
            mtime_secs: meta.mtime(),
            mtime_nanos: meta.mtime_nsec(),
            ctime_secs: meta.ctime(),
            ctime_nanos: meta.ctime_nsec(),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(IndexStamp {
            len: meta.len(),
            mtime_secs: mtime.as_secs() as i64,
            mtime_nanos: mtime.subsec_nanos() as i64,
            ctime_secs: 0,
            ctime_nanos: 0,
            ino: 0,
        })
    }
}

/// True when `path` is owned by the current effective user on Unix so native
/// discovery defers dubiously-owned repositories to `git`'s `safe.directory`
/// policy.
fn is_owned_by_current_user(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path)
            .map(|m| m.uid() == unsafe { libc::geteuid() })
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Discover `(toplevel, git_dir, common_dir)` for `dir` without spawning `git`.
pub(super) fn lookup_repo_dirs(dir: &Path) -> RepoLookup {
    if has_git_env_override() {
        return RepoLookup::Unknown;
    }
    let Ok(start) = dir.canonicalize() else {
        return RepoLookup::Unknown;
    };
    if start
        .components()
        .any(|c| matches!(c, Component::Normal(name) if name == OsStr::new(".git")))
    {
        return RepoLookup::Unknown;
    }
    let mut cur = start.as_path();
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            if !dot_git.join("HEAD").is_file()
                || !is_owned_by_current_user(cur)
                || !is_owned_by_current_user(&dot_git)
            {
                return RepoLookup::Unknown;
            }
            let common_dir = resolve_common_dir(&dot_git);
            if !is_owned_by_current_user(&common_dir)
                || file_may_contain(&common_dir.join("config"), &[b"worktree", b"include"])
            {
                return RepoLookup::Unknown;
            }
            return RepoLookup::Found(RepoDirs {
                toplevel: cur.to_path_buf(),
                git_dir: dot_git,
                common_dir,
            });
        }
        if dot_git.is_file() {
            if !is_owned_by_current_user(cur) {
                return RepoLookup::Unknown;
            }
            let Ok(raw) = std::fs::read_to_string(&dot_git) else {
                return RepoLookup::Unknown;
            };
            let Some(target) = raw.trim().strip_prefix("gitdir:").map(str::trim) else {
                return RepoLookup::Unknown;
            };
            if target.is_empty() {
                return RepoLookup::Unknown;
            }
            let p = Path::new(target);
            let Ok(git_dir) = (if p.is_absolute() {
                p.to_path_buf()
            } else {
                cur.join(p)
            })
            .canonicalize() else {
                return RepoLookup::Unknown;
            };
            if !git_dir.join("HEAD").is_file() || !is_owned_by_current_user(&git_dir) {
                return RepoLookup::Unknown;
            }
            let common_dir = resolve_common_dir(&git_dir);
            if !is_owned_by_current_user(&common_dir) {
                return RepoLookup::Unknown;
            }
            return RepoLookup::Found(RepoDirs {
                toplevel: cur.to_path_buf(),
                git_dir,
                common_dir,
            });
        }
        if cur.join("HEAD").is_file()
            && (cur.join("objects").is_dir()
                || cur.join("commondir").is_file()
                || cur.join("config").is_file())
        {
            return RepoLookup::Unknown;
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => return RepoLookup::NotInRepo,
        }
    }
}

pub(super) fn resolve_repo_dirs(dir: &Path) -> Option<RepoDirs> {
    match lookup_repo_dirs(dir) {
        RepoLookup::Found(dirs) => Some(dirs),
        RepoLookup::NotInRepo | RepoLookup::Unknown => None,
    }
}

/// True when the repository uses git's classic loose/packed files ref backend
/// (returning `false` for `reftable` repos so callers fall back to `git`).
fn uses_files_ref_backend(dirs: &RepoDirs) -> bool {
    !dirs.common_dir.join("reftable").is_dir() && !dirs.git_dir.join("reftable").is_dir()
}

fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read the checked-out branch name from `.git/HEAD` directly.
///
/// Returns:
/// - `Some(Some(branch))` when on a normal local branch
/// - `Some(None)` when HEAD is detached or `root` is outside any git repository
/// - `None` when native resolution cannot be certain (caller falls back to `git`)
pub(super) fn current_branch(root: &Path) -> Option<Option<String>> {
    let dirs = match lookup_repo_dirs(root) {
        RepoLookup::Found(d) => d,
        RepoLookup::NotInRepo => return Some(None),
        RepoLookup::Unknown => return None,
    };
    if !uses_files_ref_backend(&dirs) {
        return None;
    }
    let raw = std::fs::read_to_string(dirs.git_dir.join("HEAD")).ok()?;
    let head = raw.trim();
    if let Some(target) = head.strip_prefix("ref:") {
        let target = target.trim();
        let short = target.strip_prefix("refs/heads/")?;
        if short.is_empty() {
            return None;
        }
        // If the loose branch ref itself is a chained symref (`ref: ...`),
        // defer to `git symbolic-ref --short HEAD` for exact resolution.
        for base in [&dirs.git_dir, &dirs.common_dir] {
            let p = base.join(target);
            if p.is_file() {
                let ref_text = std::fs::read_to_string(&p).ok()?;
                if ref_text.trim_start().starts_with("ref:") {
                    return None;
                }
                break;
            }
        }
        Some(Some(short.to_string()))
    } else if is_hex_oid(head) {
        Some(None)
    } else {
        None
    }
}

/// Resolve a full ref name (e.g. `refs/heads/main`) to its hex OID by reading
/// loose refs and `packed-refs`.
///
/// Returns:
/// - `Some(Some(oid))` if the ref exists and resolves cleanly
/// - `Some(None)` if the ref definitely does not exist
/// - `None` if unable to resolve natively (caller falls back to `git`)
pub(super) fn resolve_ref_oid(dirs: &RepoDirs, full_ref: &str) -> Option<Option<String>> {
    if !uses_files_ref_backend(dirs) || !full_ref.starts_with("refs/") {
        return None;
    }
    let mut cur = full_ref.to_string();
    for _ in 0..8 {
        let mut found_loose = false;
        for base in [&dirs.git_dir, &dirs.common_dir] {
            let p = base.join(&cur);
            if p.is_file() {
                found_loose = true;
                let text = std::fs::read_to_string(&p).ok()?;
                let trimmed = text.trim();
                if let Some(next) = trimmed.strip_prefix("ref:") {
                    let next = next.trim();
                    if next.is_empty() {
                        return None;
                    }
                    cur = next.to_string();
                    break;
                }
                if is_hex_oid(trimmed) {
                    return Some(Some(trimmed.to_string()));
                }
                return None;
            }
        }
        if found_loose {
            continue;
        }
        if let Some(oid) = lookup_packed_ref(&dirs.common_dir, &cur) {
            return Some(Some(oid));
        }
        return Some(None);
    }
    None
}

fn lookup_packed_ref(common_dir: &Path, full_ref: &str) -> Option<String> {
    let packed = std::fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in packed.lines() {
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = line.split_once(' ')
            && name.trim() == full_ref
            && is_hex_oid(oid)
        {
            return Some(oid.to_string());
        }
    }
    None
}

/// Fast native lookup for [`crate::git::local_branch_tip`].
pub(super) fn local_branch_tip(root: &Path, name: &str) -> Option<Option<String>> {
    if name.is_empty()
        || name.starts_with('-')
        || name.starts_with('/')
        || name.contains("..")
        || name.bytes().any(|b| b <= b' ' || b == b'\\')
    {
        return None;
    }
    let dirs = resolve_repo_dirs(root)?;
    resolve_ref_oid(&dirs, &format!("refs/heads/{name}"))
}

/// Fast native lookup for [`crate::git::default_branch`]: inspects
/// `refs/remotes/origin/HEAD` first, then checks local `main`, `master`,
/// `develop`, `trunk` in loose and packed refs. Returns `None` if unresolved
/// so the caller can fall back to `git` (which also handles non-branch refs).
pub(super) fn default_branch(root: &Path) -> Option<String> {
    let dirs = resolve_repo_dirs(root)?;
    if !uses_files_ref_backend(&dirs) {
        return None;
    }
    for base in [&dirs.git_dir, &dirs.common_dir] {
        let p = base.join("refs/remotes/origin/HEAD");
        if let Ok(raw) = std::fs::read_to_string(p)
            && let Some(target) = raw.trim().strip_prefix("ref:")
        {
            let target = target.trim();
            if let Some(short) = target
                .strip_prefix("refs/remotes/origin/")
                .or_else(|| target.strip_prefix("refs/remotes/"))
                && !short.is_empty()
            {
                return Some(short.to_string());
            }
        }
    }
    for candidate in ["main", "master", "develop", "trunk"] {
        if matches!(
            resolve_ref_oid(&dirs, &format!("refs/heads/{candidate}")),
            Some(Some(_))
        ) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Resolve a short upstream name (`origin/main`) to its full refname checking
/// both `git_dir` and its linked worktree `commondir` (loose + `packed-refs`).
pub(super) fn resolve_upstream_ref(git_dir: &Path, short: &str) -> Option<String> {
    if short.starts_with("refs/") {
        return Some(short.to_string());
    }
    let common_dir = resolve_common_dir(git_dir);
    let remote = format!("refs/remotes/{short}");
    let local = format!("refs/heads/{short}");
    for base in [git_dir, common_dir.as_path()] {
        if base.join(&remote).is_file() {
            return Some(remote);
        }
        if base.join(&local).is_file() {
            return Some(local);
        }
    }
    for base in [git_dir, common_dir.as_path()] {
        if let Ok(packed) = std::fs::read_to_string(base.join("packed-refs")) {
            for line in packed.lines() {
                if line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((_, r)) = line.split_once(' ') {
                    let r = r.trim();
                    if r == remote || r == local {
                        return Some(r.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Case-insensitive ASCII substring search over `haystack`.
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first_lo = needle[0].to_ascii_lowercase();
    let first_hi = needle[0].to_ascii_uppercase();
    let last = haystack.len() - needle.len();
    for i in 0..=last {
        let b = haystack[i];
        if (b == first_lo || b == first_hi)
            && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            return true;
        }
    }
    false
}

/// Returns `true` if `path` exists and either cannot be read safely (too large
/// or I/O error) or contains any of `needles` (ASCII case-insensitive).
/// Returns `false` if `path` does not exist or definitely contains none.
fn file_may_contain(path: &Path, needles: &[&[u8]]) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if !meta.is_file() {
        return false;
    }
    if meta.len() > MAX_FAST_FILE_BYTES {
        return true;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return true;
    };
    needles.iter().any(|n| contains_ascii_ci(&bytes, n))
}

/// Collect git configuration file paths (repo, worktree, global, system) that
/// apply to `dirs`, respecting `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`,
/// `GIT_CONFIG_NOSYSTEM`, `XDG_CONFIG_HOME`, and `HOME`.
fn git_config_paths(dirs: &RepoDirs) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(6);
    paths.push(dirs.common_dir.join("config"));
    if dirs.git_dir != dirs.common_dir {
        paths.push(dirs.git_dir.join("config.worktree"));
    }
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global.is_empty() && global != OsStr::new("/dev/null") {
            paths.push(PathBuf::from(global));
        }
    } else {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            paths.push(PathBuf::from(&home).join(".gitconfig"));
            if std::env::var_os("XDG_CONFIG_HOME").is_none_or(|v| v.is_empty()) {
                paths.push(PathBuf::from(&home).join(".config/git/config"));
            }
        }
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
            && xdg != OsStr::new("/dev/null")
        {
            paths.push(PathBuf::from(xdg).join("git/config"));
        }
    }
    if !git_config_nosystem() {
        if let Some(sys) = std::env::var_os("GIT_CONFIG_SYSTEM") {
            if !sys.is_empty() && sys != OsStr::new("/dev/null") {
                paths.push(PathBuf::from(sys));
            }
        } else {
            paths.push(PathBuf::from("/etc/gitconfig"));
        }
    }
    paths
}

/// Conservative check: returns `false` only when we can prove that none of the
/// git config files governing `root` contain any of `needles` (and no env
/// config override is active). Always include `b"include"` in `needles` so
/// `[include]` / `[includeIf]` falls back to `git`.
pub(super) fn config_may_contain(root: &Path, needles: &[&[u8]]) -> bool {
    if has_git_config_env_override() {
        return true;
    }
    let Some(dirs) = resolve_repo_dirs(root) else {
        return true;
    };
    git_config_paths(&dirs)
        .iter()
        .any(|p| file_may_contain(p, needles))
}

/// Conservative pre-check for [`crate::git::contents::path_filter`]: returns
/// `false` ONLY when we can prove no `filter` attribute (nor a `filter.*`
/// config driver or custom `core.attributesFile`) can apply to `rel_path`.
/// When `false`, `path_filter` skips spawning `git check-attr` altogether.
pub(super) fn may_have_filter_attr(root: &Path, rel_path: &str) -> bool {
    if has_git_config_env_override() {
        return true;
    }
    let Some(dirs) = resolve_repo_dirs(root) else {
        return true;
    };
    if git_config_paths(&dirs)
        .iter()
        .any(|p| file_may_contain(p, &[b"attributesfile", b"filter", b"include"]))
    {
        return true;
    }
    // Check repository-level attributes (`info/attributes`), user global
    // attributes, and system `/etc/gitattributes`.
    let mut attr_files = vec![dirs.git_dir.join("info/attributes")];
    if dirs.common_dir != dirs.git_dir {
        attr_files.push(dirs.common_dir.join("info/attributes"));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
        && xdg != OsStr::new("/dev/null")
    {
        attr_files.push(PathBuf::from(xdg).join("git/attributes"));
    } else if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        attr_files.push(PathBuf::from(home).join(".config/git/attributes"));
    }
    if !git_config_nosystem() {
        attr_files.push(PathBuf::from("/etc/gitattributes"));
    }
    if attr_files.iter().any(|p| file_may_contain(p, &[b"filter"])) {
        return true;
    }

    // Walk ancestor directories from `rel_path`'s parent up to `dirs.toplevel`
    // checking every `.gitattributes` file along the path.
    let rel = Path::new(rel_path);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return true;
    }
    let Ok(canon_root) = root.canonicalize() else {
        return true;
    };
    if !canon_root.starts_with(&dirs.toplevel) {
        return true;
    }
    let full = canon_root.join(rel);
    let mut cur = full.parent().unwrap_or(canon_root.as_path());
    loop {
        if file_may_contain(&cur.join(".gitattributes"), &[b"filter"]) {
            return true;
        }
        if cur == dirs.toplevel {
            break;
        }
        match cur.parent() {
            Some(parent) if parent.starts_with(&dirs.toplevel) => cur = parent,
            _ => return true,
        }
    }
    false
}

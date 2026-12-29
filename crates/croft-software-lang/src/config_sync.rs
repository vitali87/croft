//! Config sync (#262): the user's croft configuration follows them to a
//! remote over the SSH connection they already have.
//!
//! Connect to a fresh box today and you get default keybindings, no
//! snippets, no triggers — the binary follows you but the configuration
//! does not. This module names *what* may travel; [`crate::remote`] does
//! the travelling.
//!
//! # Why an allow-list, not a directory walk
//!
//! Every syncable file is named explicitly. Walking `config_dir()` and
//! excluding known-bad names would be shorter and is the wrong shape: a
//! file added later travels by default, and the failure is silent and
//! security-relevant. The same reasoning already governs
//! [`crate::settings_table::Scope`] and the remote install
//! stamp, whose deny-list ancestor once read a 98 GB `target.noindex`.
//!
//! Adding an entry here is a deliberate review decision: it means "this
//! file is safe to place on every machine the user connects to".

use std::path::PathBuf;

/// A file that may travel to a remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Syncable {
    /// The name it lands under in the remote's `~/.config/croft/`.
    pub name: &'static str,
    /// The local file under `~/.config/croft/` it comes from. The same as
    /// `name` for a file that travels whole; `config.json` for the synced
    /// settings layer, which travels as a projection (see [`local_source`]).
    pub source: &'static str,
    /// Whether a running croft applies this file when it changes on disk:
    /// `reload_config_for_path` has an arm for it, reached both by croft's
    /// own save and by [`ConfigWatch`], which notices a file that ARRIVES by
    /// sync (or any other writer) within [`ConfigWatch::INTERVAL`].
    pub hot_reloads: bool,
}

/// Files that travel, in the order the OUTPUT channel lists them.
///
/// `config.json` itself never travels. It carries MCP consent
/// (`mcp_consented`), trust-on-first-use tool fingerprints
/// (`mcp_tool_fingerprints`), and `disabled_extensions` in the same
/// document as the appearance settings a user would want synced: sent as a
/// file, consent granted on the laptop would silently become consent on
/// every box they connect to, and the push would clobber consent granted on
/// the remote. What travels instead is its projection onto the keys a
/// workspace layer may set ([`crate::layer_file::synced_projection`]),
/// landing as the remote's `config.synced.json`, a layer of its own that
/// the remote's loader filters by the same allowlist on the way in.
pub const SYNCABLE: &[Syncable] = &[
    Syncable {
        name: crate::layer_file::SYNCED_CONFIG_NAME,
        source: "config.json",
        hot_reloads: true,
    },
    Syncable {
        name: "keybindings.json",
        source: "keybindings.json",
        hot_reloads: true,
    },
    Syncable {
        name: "snippets.json",
        source: "snippets.json",
        hot_reloads: true,
    },
    Syncable {
        name: "triggers.json",
        source: "triggers.json",
        hot_reloads: true,
    },
    Syncable {
        name: "matchers.json",
        source: "matchers.json",
        hot_reloads: true,
    },
    Syncable {
        name: "macros.json",
        source: "macros.json",
        hot_reloads: true,
    },
];

/// Names that must never travel, with the reason, so a future edit to
/// [`SYNCABLE`] has to argue with something rather than merely compile.
///
/// Checked by a test rather than at runtime: the allow-list is already
/// deny-by-default, and this exists to make the *intent* explicit and to
/// fail loudly if someone adds one of these to it. That makes it test-only
/// by construction, not dead code awaiting a caller.
#[cfg(any(test, feature = "test-hooks"))]
pub const NEVER_SYNC: &[(&str, &str)] = &[
    (
        "config.json",
        "carries MCP consent and trust-on-first-use fingerprints; see #262",
    ),
    (
        "config.local.json",
        "the machine-local layer is machine-local by definition",
    ),
    (
        "history",
        "local history snapshots are per-machine working state",
    ),
    (
        "command_history.json",
        "command history is per-machine working state",
    ),
];

/// Notices croft's own config files changing on disk (#262).
///
/// The reload path used to run only when croft itself saved the file, so a
/// file that arrived by config sync, or was written by any other tool, was
/// not applied until the next launch. The editor's filesystem watcher covers
/// the workspace, not `~/.config/croft`, and a handful of known files does
/// not need one: this compares each file's modification time and length
/// every [`ConfigWatch::INTERVAL`]. A file that appears or disappears counts
/// as a change too, so deleting keybindings.json falls back to the defaults.
#[derive(Debug)]
pub struct ConfigWatch {
    files: Vec<(PathBuf, Option<Stamp>)>,
    next: std::time::Instant,
}

pub type Stamp = (std::time::SystemTime, u64);

pub fn stamp(path: &std::path::Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl ConfigWatch {
    /// How often the files are checked: a sync is noticed within this long.
    pub const INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

    /// Watch `paths`, taking their current state as already applied.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let files = paths
            .into_iter()
            .map(|p| {
                let s = stamp(&p);
                (p, s)
            })
            .collect();
        ConfigWatch {
            files,
            next: std::time::Instant::now() + Self::INTERVAL,
        }
    }

    /// The watched files that changed since they were last seen, once per
    /// [`Self::INTERVAL`]; empty between checks.
    pub fn poll(&mut self, now: std::time::Instant) -> Vec<PathBuf> {
        if now < self.next {
            return Vec::new();
        }
        self.next = now + Self::INTERVAL;
        let mut changed = Vec::new();
        for (path, seen) in &mut self.files {
            let current = stamp(path);
            if current != *seen {
                let before = std::mem::replace(seen, current);
                if !is_own_write(path, before, current) {
                    changed.push(path.clone());
                }
            }
        }
        changed
    }

    /// Also watch `path`, taking its current state as already applied. A
    /// path already watched is left as it is.
    pub fn watch(&mut self, path: PathBuf) {
        if !self.files.iter().any(|(p, _)| *p == path) {
            let s = stamp(&path);
            self.files.push((path, s));
        }
    }

    /// Record `path` as applied in its current state, so a reload croft has
    /// just done itself (on its own save) is not repeated by the next poll.
    pub fn note(&mut self, path: &std::path::Path) {
        if let Some((_, seen)) = self.files.iter_mut().find(|(p, _)| p == path) {
            *seen = stamp(path);
        }
    }

    /// Watch `paths` from now on (#1435): the settings chain follows the
    /// primary root and its `extends` targets, so the list changes after a
    /// re-merge. A path already watched keeps what was last seen of it, so a
    /// change it had before the switch is still reported; a new one is taken
    /// as already applied, like the paths given to [`Self::new`].
    pub fn set_paths(&mut self, paths: Vec<PathBuf>) {
        let mut known = std::mem::take(&mut self.files);
        self.files = paths
            .into_iter()
            .map(|p| match known.iter().position(|(q, _)| *q == p) {
                Some(i) => known.swap_remove(i),
                None => {
                    let s = stamp(&p);
                    (p, s)
                }
            })
            .collect();
    }

    /// Use worker-prepared stamps for new paths but keep the old baselines
    /// for shared files, just as `set_paths` does. A user edit made during a
    /// slow workspace switch must still surface on the next poll.
    pub fn install_prepared(&mut self, mut next: Self) {
        for (path, stamp) in &mut next.files {
            if let Some((_, seen)) = self.files.iter().find(|(old, _)| old == path) {
                *stamp = *seen;
            }
        }
        self.files = next.files;
    }

    /// Whether a file that `live` watches too changed since this watch
    /// stamped it: croft's own save or an outside edit made while a worker
    /// prepared a workspace, whose settings are then out of date (#3121).
    pub fn outdated_beside(&self, live: &Self) -> bool {
        self.files
            .iter()
            .any(|(path, seen)| live.files.iter().any(|(p, _)| p == path) && stamp(path) != *seen)
    }

    /// Whether `path` is one of the watched files.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn watches(&self, path: &std::path::Path) -> bool {
        self.files.iter().any(|(p, _)| p == path)
    }
}

/// What croft itself last wrote to each settings file, so the poll can
/// tell its own writes (a theme pick, the saved layout) from a change made
/// outside croft (#1435). The settings files are now watched, and croft
/// writes `config.json` far more often than a person does: without this,
/// every one of those writes would re-merge and re-apply every setting two
/// seconds later and replace the status bar's message with "Settings
/// reloaded".
///
/// Each entry is the file's state just before croft wrote it and just
/// after. A write is croft's own only when the watch last saw the file in
/// that before-state: a save that read an outside edit made since the last
/// poll carries that edit along, and it must still be applied.
static OWN_WRITES: std::sync::Mutex<Vec<(PathBuf, Option<Stamp>, Stamp)>> =
    std::sync::Mutex::new(Vec::new());

/// Record that croft has just written `path` itself, over the state
/// `before` (from [`stamp`], taken before the write), so a [`ConfigWatch`]
/// poll that last saw `before` and now sees the written state does not
/// report it. Back-to-back saves chain: the first one's before-state stands.
pub fn note_own_write(path: &std::path::Path, before: Option<Stamp>) {
    let Some(after) = stamp(path) else {
        return;
    };
    record_own_write(path, before, after);
}

/// Whether `path`'s basename is one of the syncable config files (or their
/// local source, e.g. `config.json`).
fn is_syncable_filename(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| SYNCABLE.iter().any(|s| s.name == n || s.source == n))
}

/// Whether `path` points to a syncable config file inside the user's croft
/// config directory or a profile directory (#1209).
pub fn is_syncable_config_path(path: &std::path::Path) -> bool {
    if !is_syncable_filename(path) {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    parent == crate::paths::config_dir()
        || parent.parent() == Some(crate::profiles::profiles_dir().as_path())
}

/// Acquire an exclusive sibling `.lock` file (`<stem>.lock`, matching
/// `workspace::update_json_store`) to coordinate writes to `path` between
/// running editors and `croft devcontainer --receive-config` (#1209).
pub fn lock_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let lock = open_lock_file(path)?;
    lock.lock()?;
    Ok(lock)
}

/// [`lock_file`], or a `TimedOut` error when another holds it for longer than
/// `limit`.
pub fn lock_file_within(
    path: &std::path::Path,
    limit: std::time::Duration,
) -> std::io::Result<std::fs::File> {
    let lock = open_lock_file(path)?;
    let deadline = std::time::Instant::now() + limit;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn open_lock_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let lock_path = path.with_extension("lock");
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock = opts.open(&lock_path)?;
    if !lock.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", lock_path.display()),
        ));
    }
    Ok(lock)
}

/// Write `contents` to `path` as croft's own write (#2874), for a write
/// croft applies itself: the watch does not report it back, but an outside
/// edit it had not seen when croft wrote is still reported, as for
/// [`note_own_write`]. The written state is read from the open file, not the
/// path, so a file another writer renames in straight after is not taken for
/// croft's.
pub fn write_own(path: &std::path::Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::Write;
    let _lock = is_syncable_filename(path)
        .then(|| lock_file(path))
        .transpose()?;
    let before = stamp(path);
    let mut file = std::fs::File::create(path)?;
    file.write_all(contents.as_ref())?;
    let meta = file.metadata()?;
    if let Ok(modified) = meta.modified() {
        record_own_write(path, before, (modified, meta.len()));
    }
    Ok(())
}

/// Like [`write_own`], but refuses to follow a symlink or write through a
/// non-regular file (such as a FIFO or directory) at `path`, for repository-owned
/// paths like `.croft/config.local.json`.
pub fn write_own_no_follow(
    path: &std::path::Path,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    use std::io::Write;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symlink — refusing to write through it",
                    path.display()
                ),
            ));
        }
        Ok(m) if !m.file_type().is_file() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} is not a regular file — refusing to write",
                    path.display()
                ),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let before = stamp(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is not a regular file — refusing to write",
                path.display()
            ),
        ));
    }
    file.set_len(0)?;
    file.write_all(contents.as_ref())?;
    let meta = file.metadata()?;
    if let Ok(modified) = meta.modified() {
        record_own_write(path, before, (modified, meta.len()));
    }
    Ok(())
}

/// Record croft's write of `path` from `before` to `after`. Back-to-back
/// writes chain: the first one's before-state stands.
fn record_own_write(path: &std::path::Path, before: Option<Stamp>, after: Stamp) {
    let mut own = OWN_WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match own.iter_mut().find(|(p, _, _)| p == path) {
        Some((_, pre, post)) => {
            if Some(*post) != before {
                *pre = before;
            }
            *post = after;
        }
        None => own.push((path.to_path_buf(), before, after)),
    }
}

/// Whether the change from `seen` to `current` is exactly croft's own
/// writes. The record is used up either way: the watch now knows the file
/// as `current`, so a later save chains from there, not from before.
fn is_own_write(path: &std::path::Path, seen: Option<Stamp>, current: Option<Stamp>) -> bool {
    let mut own = OWN_WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(i) = own.iter().position(|(p, _, _)| p == path) else {
        return false;
    };
    let (_, pre, post) = own.swap_remove(i);
    pre == seen && Some(post) == current
}

/// Source directory for `s`: profiled files (`config.json`, `keybindings.json`,
/// `snippets.json`) resolve under the active profile when one is selected,
/// while shared files stay under the base config directory (#1209).
fn local_source_dir(s: &Syncable) -> PathBuf {
    if crate::profiles::PROFILED_FILES.contains(&s.source) {
        crate::profiles::file(s.source)
            .parent()
            .map_or_else(crate::paths::config_dir, std::path::Path::to_path_buf)
    } else {
        crate::paths::config_dir()
    }
}

/// Local paths of the syncable files that actually exist.
///
/// A missing file is skipped rather than erroring: a user with no snippets
/// is the common case, not a fault, and pushing a zero-byte file would
/// blank whatever the remote had.
pub fn local_files() -> Vec<(Syncable, PathBuf)> {
    let out = projection_dir();
    SYNCABLE
        .iter()
        .filter_map(|s| {
            let dir = local_source_dir(s);
            Some((*s, local_source(s, &dir, &out)?))
        })
        .collect()
}

/// Where the synced settings projection is written before it is pushed.
fn projection_dir() -> PathBuf {
    crate::paths::croft_cache_dir().join("config-sync")
}

/// The local file to push for `s`, if there is one. A whole-file syncable
/// is its own source. The synced settings layer is built from `config.json`
/// in `dir`: its appearance and editor keys, and nothing else, written under
/// `out` as `s.name`. No `config.json`, an unreadable one, or one with none
/// of those keys means nothing to push, never an empty file that would
/// blank the remote's copy.
pub fn local_source(s: &Syncable, dir: &std::path::Path, out: &std::path::Path) -> Option<PathBuf> {
    let src = dir.join(s.source);
    if s.source == s.name {
        return src.is_file().then_some(src);
    }
    let text = std::fs::read_to_string(&src).ok()?;
    let doc: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&crate::jsonc::strip_jsonc(&text)).ok()?;
    let projected = crate::layer_file::synced_projection(&doc)?;
    let json = serde_json::to_string_pretty(&projected).ok()? + "\n";
    std::fs::create_dir_all(out).ok()?;
    let path = out.join(s.name);
    std::fs::write(&path, json).ok()?;
    Some(path)
}

/// Whether `host` is one config sync never pushes to (#262): the user's
/// `config_sync_excluded_hosts`, matched case-insensitively like the other
/// per-host lists (ssh aliases are not case-sensitive in practice).
pub fn host_excluded(host: &str, excluded: &[String]) -> bool {
    excluded.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// Split `files` into what travels and the names the user excluded with
/// `config_sync_excluded_files` (#262), so the push can say what it skipped
/// rather than leave a missing file looking like a failed one.
pub fn apply_exclusions(
    files: Vec<(Syncable, PathBuf)>,
    excluded: &[String],
) -> (Vec<(Syncable, PathBuf)>, Vec<&'static str>) {
    let mut keep = Vec::new();
    let mut skipped = Vec::new();
    for (s, p) in files {
        if excluded.iter().any(|e| e == s.name) {
            skipped.push(s.name);
        } else {
            keep.push((s, p));
        }
    }
    (keep, skipped)
}

/// Every syncable file's local path, present or not: what a live re-push
/// watches, so a file created mid-session is sent too.
pub fn watched_local_paths() -> Vec<PathBuf> {
    SYNCABLE
        .iter()
        .map(|s| local_source_dir(s).join(s.source))
        .collect()
}

/// The syncable files among `changed` that exist now, as pushes to make.
/// A deleted file is not pushed: the remote keeps its copy, the same rule
/// the push at connect time follows for a file the laptop does not have.
pub fn repush_targets(changed: &[PathBuf], dir: &std::path::Path) -> Vec<(Syncable, PathBuf)> {
    repush_targets_into(changed, dir, &projection_dir())
}

/// [`repush_targets`] with the projection written under `out`. When `dir` is
/// the base config directory, profiled sources (`config.json`,
/// `keybindings.json`, `snippets.json`) validate against the active profile
/// directory so mid-session profile edits re-push (#1209).
fn repush_targets_into(
    changed: &[PathBuf],
    dir: &std::path::Path,
    out: &std::path::Path,
) -> Vec<(Syncable, PathBuf)> {
    let profile_dir = (dir == crate::paths::config_dir()).then(|| {
        crate::profiles::file("config.json")
            .parent()
            .map_or_else(crate::paths::config_dir, std::path::Path::to_path_buf)
    });
    repush_targets_for_dirs(changed, dir, profile_dir.as_deref(), out)
}

fn repush_targets_for_dirs(
    changed: &[PathBuf],
    dir: &std::path::Path,
    profile_dir: Option<&std::path::Path>,
    out: &std::path::Path,
) -> Vec<(Syncable, PathBuf)> {
    changed
        .iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            let s = SYNCABLE.iter().find(|s| s.source == name)?;
            let expected_dir = if crate::profiles::PROFILED_FILES.contains(&s.source) {
                profile_dir.unwrap_or(dir)
            } else {
                dir
            };
            if p.parent() != Some(expected_dir) || !p.is_file() {
                return None;
            }
            Some((*s, local_source(s, expected_dir, out)?))
        })
        .collect()
}

/// The rsync destination for `name` on `host`, as an rsync remote spec.
///
/// `.config/croft` rather than `$XDG_CONFIG_HOME`: rsync gets no shell on
/// the remote side to expand a variable, and the remote's own
/// `config_dir()` honours XDG. A remote that sets XDG_CONFIG_HOME would
/// read from elsewhere, which is a known gap rather than a silent one.
pub fn remote_dest(host: &str, name: &str) -> String {
    format!("{host}:.config/croft/{name}")
}

/// The sha256 of `bytes`, as the hex `sha256sum` prints.
pub fn content_hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// The remote shell script that prints `sha256sum`'s `<hash>  <name>` for
/// each syncable file present in `~/.config/croft`, and nothing for one
/// that is absent. `shasum -a 256` for a box without coreutils.
pub fn remote_hash_script() -> String {
    let names: Vec<&str> = SYNCABLE.iter().map(|s| s.name).collect();
    let names = names.join(" ");
    format!(
        "echo {HASHES_HEADER}; cd ~/.config/croft 2>/dev/null || exit 0; for f in {names}; do [ -f \"$f\" ] || continue; \
         if command -v sha256sum >/dev/null 2>&1; then sha256sum \"$f\"; else shasum -a 256 \"$f\"; fi; done"
    )
}

/// The first line [`remote_hash_script`] prints, so an empty read can't
/// pass for a remote with no config files (#1247).
pub const HASHES_HEADER: &str = "croft-config-hashes";

/// [`remote_hash_script`]'s output as file name → hash, or `None` when the
/// header is missing: the listing was not read, so nothing is known about
/// the remote and nothing may be pushed over it.
pub fn parse_remote_listing(out: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let mut lines = out.lines().skip_while(|l| l.trim().is_empty());
    (lines.next()?.trim() == HASHES_HEADER).then(|| parse_remote_hashes(out))
}

/// Parse [`remote_hash_script`]'s output into file name → hash. Only
/// syncable names count: anything else on the line is not ours to trust.
pub fn parse_remote_hashes(out: &str) -> std::collections::BTreeMap<String, String> {
    out.lines()
        .filter_map(|l| {
            let (hash, name) = l.trim().split_once(char::is_whitespace)?;
            let name = name.trim().trim_start_matches('*');
            let known = SYNCABLE.iter().any(|s| s.name == name);
            (known && hash.len() == 64).then(|| (name.to_string(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// What config sync last agreed with one file on one host (#262).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileState {
    /// The hash last pushed there. A remote copy still at this hash is
    /// ours to replace; anything else was edited there since.
    #[serde(default)]
    pub pushed: Option<String>,
    /// "Keep the remote copy": its hash, and the local hash it was kept
    /// against. The push leaves it alone until either side changes.
    #[serde(default)]
    pub kept: Option<(String, String)>,
    /// What was being installed there when this was written, for an
    /// extension. Still here later, nobody saw how that ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sending: Option<String>,
}

/// Config sync's memory, per host (ssh alias, lowercased) and file. Kept
/// in croft's cache dir: losing it only makes the next push ask about a
/// remote copy that differs, never overwrite one.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub hosts: std::collections::BTreeMap<String, std::collections::BTreeMap<String, FileState>>,
}

impl SyncState {
    pub fn path() -> PathBuf {
        crate::paths::croft_cache_dir().join("config-sync.json")
    }

    /// Unreadable or absent state is empty state, which is the careful one.
    pub fn load(path: &std::path::Path) -> SyncState {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Not flushed to the disk: a session waits for this before it opens.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        // Renamed in whole: a read meanwhile must not find half of it, which
        // is empty state.
        crate::private_file::write_private_cache(path, &self.to_bytes()?)
            .map_err(std::io::Error::other)
    }

    fn to_bytes(&self) -> std::io::Result<Vec<u8>> {
        serde_json::to_vec_pretty(self).map_err(std::io::Error::other)
    }

    /// Change what is kept at `path`, one croft and thread at a time, so
    /// neither of two that write at once loses the other's change. Flushed.
    pub fn update(
        path: &std::path::Path,
        change: impl FnOnce(&mut SyncState),
    ) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("json.lock"))?;
        // Released when `lock` is dropped at the end of the call.
        lock.lock()?;
        let mut state = SyncState::load(path);
        change(&mut state);
        crate::private_file::write_private_atomically(path, &state.to_bytes()?)
            .map_err(std::io::Error::other)
    }

    pub fn file(&self, host: &str, name: &str) -> Option<&FileState> {
        self.hosts.get(&host.to_ascii_lowercase())?.get(name)
    }

    pub fn file_mut(&mut self, host: &str, name: &str) -> &mut FileState {
        self.hosts
            .entry(host.to_ascii_lowercase())
            .or_default()
            .entry(name.to_string())
            .or_default()
    }
}

/// What the push does with one file (#262).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Absent there, or still what croft last pushed: send it.
    Push,
    /// The remote already has exactly this content.
    UpToDate,
    /// The user chose to keep the remote copy, and neither side changed.
    Kept,
    /// Edited on the remote since the last push (or never pushed, and
    /// different): left alone until the user chooses.
    Conflict,
}

/// Decide one file's fate from its local hash, the remote's (if the file
/// exists there), and what was last agreed. Local is the source of truth,
/// but never over an edit made on the remote.
pub fn plan(local: &str, remote: Option<&str>, state: Option<&FileState>) -> Plan {
    let Some(remote) = remote else {
        return Plan::Push;
    };
    if remote == local {
        return Plan::UpToDate;
    }
    let state = state.cloned().unwrap_or_default();
    if state
        .kept
        .as_ref()
        .is_some_and(|(r, l)| r == remote && l == local)
    {
        return Plan::Kept;
    }
    if state.pushed.as_deref() == Some(remote) {
        return Plan::Push;
    }
    Plan::Conflict
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #262: security and path invariants for `SYNCABLE` — trust-carrying files
    /// never sync, every name is a bare hot-reloading filename landing under
    /// `.config/croft/`, `watched_local_paths` tracks `config.json` (not the
    /// synced output), and `local_files` lists only existing files.
    #[test]
    fn syncable_allowlist_and_destination_invariants() {
        for (never, why) in NEVER_SYNC {
            assert!(
                !SYNCABLE.iter().any(|s| s.name == *never),
                "{never} must never sync: {why}"
            );
        }
        assert_eq!(
            remote_dest("box", "keybindings.json"),
            "box:.config/croft/keybindings.json"
        );
        for s in SYNCABLE {
            assert!(!s.name.is_empty(), "an empty name would sync the dir");
            assert!(
                !s.name.contains('/') && !s.name.contains('\\') && !s.name.contains(".."),
                "{} must be a bare file name, not a path",
                s.name
            );
            assert!(s.hot_reloads, "{} must reload live", s.name);
            let dest = remote_dest("h", s.name);
            assert!(
                dest.starts_with("h:.config/croft/"),
                "{dest} escaped the remote config dir"
            );
        }

        let watched = watched_local_paths();
        assert!(
            watched.iter().any(|p| p.ends_with("config.json")),
            "{watched:?}"
        );
        assert!(
            !watched
                .iter()
                .any(|p| p.ends_with(crate::layer_file::SYNCED_CONFIG_NAME)),
            "the synced layer is written by other machines, not watched for pushing"
        );

        for (_, path) in local_files() {
            assert!(
                path.is_file(),
                "{} was listed but is not a file",
                path.display()
            );
        }
    }

    /// #262: live re-push sends only existing syncable files in `dir`, and
    /// projects `config.json` to `config.synced.json` without MCP trust keys
    /// (pushing nothing when no shareable keys exist or JSON is unreadable).
    #[test]
    fn repush_targets_filter_and_project_config_without_trust() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keybindings.json");
        let gone = dir.path().join("snippets.json");
        let config = dir.path().join("config.json");
        std::fs::write(&keys, "[]").unwrap();
        std::fs::write(&config, "{}").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let stray = elsewhere.path().join("keybindings.json");
        std::fs::write(&stray, "[]").unwrap();
        let got = repush_targets(&[keys.clone(), gone, config.clone(), stray], dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0.name, &got[0].1), ("keybindings.json", &keys));

        // Projection strips trust keys and writes config.synced.json under `out`.
        let out = tempfile::tempdir().unwrap();
        std::fs::write(
            &config,
            r#"{ // Use the same JSONC syntax as the preferences loader.
                "theme": "light", "mcp_consented": ["srv"], "mcp_tool_fingerprints": {"srv": "f"},
            }"#,
        )
        .unwrap();
        let projected = repush_targets_into(std::slice::from_ref(&config), dir.path(), out.path());
        assert_eq!(projected.len(), 1);
        let (s, path) = &projected[0];
        assert_eq!(s.name, crate::layer_file::SYNCED_CONFIG_NAME);
        assert_ne!(path, &config, "config.json itself never travels");
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(sent, serde_json::json!({ "theme": "light" }));

        for (label, contents) in [
            ("nothing shareable", r#"{ "mcp_consented": ["srv"] }"#),
            ("unreadable json", "not json"),
        ] {
            std::fs::write(&config, contents).unwrap();
            assert!(
                repush_targets_into(std::slice::from_ref(&config), dir.path(), out.path())
                    .is_empty(),
                "{label}: should push nothing"
            );
        }
    }

    /// #1209 review fix: when a profile is active, live re-push accepts
    /// profiled sources from the profile directory and shared sources from the
    /// base config directory while rejecting stale base-dir profiled files.
    #[test]
    fn repush_targets_accepts_profiled_files_and_shared_files() {
        let base = tempfile::tempdir().unwrap();
        let profile = base.path().join("profiles/work");
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(&profile).unwrap();

        let prof_cfg = profile.join("config.json");
        let prof_keys = profile.join("keybindings.json");
        let base_keys = base.path().join("keybindings.json");
        let shared_triggers = base.path().join("triggers.json");
        std::fs::write(&prof_cfg, r#"{"theme":"light"}"#).unwrap();
        std::fs::write(&prof_keys, "[1]\n").unwrap();
        std::fs::write(&base_keys, "[0]\n").unwrap();
        std::fs::write(&shared_triggers, "[]\n").unwrap();

        let got = repush_targets_for_dirs(
            &[
                prof_cfg,
                prof_keys.clone(),
                base_keys,
                shared_triggers.clone(),
            ],
            base.path(),
            Some(&profile),
            out.path(),
        );
        let names: Vec<&str> = got.iter().map(|(s, _)| s.name).collect();
        assert_eq!(
            names,
            vec![
                crate::layer_file::SYNCED_CONFIG_NAME,
                "keybindings.json",
                "triggers.json"
            ]
        );
        assert_eq!(got[1].1, prof_keys);
        assert_eq!(got[2].1, shared_triggers);
    }

    /// #262: host exclusions match case-insensitively and file exclusions split
    /// out the named syncables while preserving the rest.
    #[test]
    fn exclusions_filter_hosts_and_files() {
        let excluded = [String::from("Shared-Box")];
        assert!(host_excluded("shared-box", &excluded));
        assert!(!host_excluded("dev", &excluded));
        assert!(!host_excluded("shared-box", &[]));

        let files: Vec<(Syncable, PathBuf)> = SYNCABLE
            .iter()
            .map(|s| (*s, PathBuf::from(s.name)))
            .collect();
        let (keep, skipped) = apply_exclusions(files, &[String::from("keybindings.json")]);
        assert_eq!(skipped, ["keybindings.json"]);
        assert!(keep.iter().all(|(s, _)| s.name != "keybindings.json"));
        assert_eq!(
            keep.len(),
            SYNCABLE.len() - 1,
            "only the excluded one stays"
        );
    }

    /// #1247: remote hash parsing accepts only syncable names, requires
    /// `HASHES_HEADER` so empty reads are unknown rather than absent, and
    /// round-trips the shell hash script against both populated and empty homes.
    #[test]
    fn remote_hash_listing_parses_syncables_and_requires_header() {
        let h = "a".repeat(64);
        let raw = format!("{h}  keybindings.json\n{h} *snippets.json\n{h}  config.json\nnoise\n");
        let parsed = parse_remote_hashes(&raw);
        assert_eq!(parsed.len(), 2, "{parsed:?}");
        assert_eq!(parsed.get("snippets.json"), Some(&h));
        assert!(!parsed.contains_key("config.json"));

        // An empty read or missing header must read as unknown (`None`), never absent.
        assert_eq!(parse_remote_listing(""), None);
        assert_eq!(parse_remote_listing(&format!("{h}  snippets.json\n")), None);
        let with_hdr =
            parse_remote_listing(&format!("{HASHES_HEADER}\n{h}  snippets.json\n")).unwrap();
        assert_eq!(with_hdr.get("snippets.json"), Some(&h));
        assert_eq!(content_hash(b"").len(), 64);

        // Real shell execution: populated config dir lists only syncables.
        let populated = tempfile::tempdir().unwrap();
        let dir = populated.path().join(".config/croft");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keybindings.json"), "{}\n").unwrap();
        std::fs::write(dir.join("config.json"), "{}\n").unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &remote_hash_script()])
            .env("HOME", populated.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        let got = parse_remote_listing(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            [(String::from("keybindings.json"), content_hash(b"{}\n"))]
        );

        // Real shell execution: empty HOME (no config dir) answers with header alone.
        let empty = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &remote_hash_script()])
            .env("HOME", empty.path())
            .output()
            .unwrap();
        assert_eq!(
            parse_remote_listing(&String::from_utf8_lossy(&out.stdout)),
            Some(Default::default())
        );
    }

    /// #262: `plan` pushes to fresh/unchanged remotes, skips matching or kept
    /// copies, flags any remote edit or drift as a conflict, and `SyncState`
    /// round-trips per host case-insensitively (defaulting when absent).
    #[test]
    fn plan_and_sync_state_protect_remote_edits() {
        let pushed = FileState {
            pushed: Some("L1".into()),
            kept: None,
            sending: None,
        };
        let kept = FileState {
            pushed: Some("L1".into()),
            kept: Some(("R".into(), "L2".into())),
            sending: None,
        };
        for (label, local, remote, state, expected) in [
            ("fresh remote", "L2", None, None, Plan::Push),
            (
                "remote still at last push",
                "L2",
                Some("L1"),
                Some(&pushed),
                Plan::Push,
            ),
            ("already identical", "L2", Some("L2"), None, Plan::UpToDate),
            (
                "edited on remote",
                "L2",
                Some("R"),
                Some(&pushed),
                Plan::Conflict,
            ),
            (
                "never pushed and differs",
                "L2",
                Some("R"),
                None,
                Plan::Conflict,
            ),
            ("kept unchanged", "L2", Some("R"), Some(&kept), Plan::Kept),
            (
                "kept but local moved",
                "L3",
                Some("R"),
                Some(&kept),
                Plan::Conflict,
            ),
            (
                "kept but remote moved",
                "L2",
                Some("R2"),
                Some(&kept),
                Plan::Conflict,
            ),
        ] {
            assert_eq!(plan(local, remote, state), expected, "{label}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let mut st = SyncState::default();
        st.file_mut("DevBox", "keybindings.json").pushed = Some("x".into());
        st.save(&path).unwrap();
        let back = SyncState::load(&path);
        assert_eq!(
            back.file("devbox", "keybindings.json")
                .and_then(|f| f.pushed.as_deref()),
            Some("x")
        );
        assert_eq!(
            SyncState::load(&dir.path().join("none")),
            SyncState::default()
        );
    }

    #[test]
    fn updates_at_once_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/s.json");
        std::thread::scope(|scope| {
            for n in 0..8 {
                let path = &path;
                scope.spawn(move || {
                    SyncState::update(path, |state| {
                        state.file_mut("box", &n.to_string()).pushed = Some(String::from("x"));
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(SyncState::load(&path).hosts["box"].len(), 8);
    }

    /// #262, #1435: `ConfigWatch` reports modify/create/delete events once per
    /// interval, suppresses changes acknowledged via `note`, and preserves
    /// known state while adopting new / dropping removed paths on `set_paths`.
    #[test]
    fn config_watch_tracks_lifecycle_note_and_set_paths() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("keybindings.json");
        let fresh = dir.path().join("snippets.json");
        std::fs::write(&kept, "[]").unwrap();
        let mut watch = ConfigWatch::new(vec![kept.clone(), fresh.clone()]);
        let t0 = std::time::Instant::now();
        let later = |n: u32| t0 + ConfigWatch::INTERVAL * n;
        assert!(watch.poll(later(1)).is_empty(), "nothing changed yet");
        // Different lengths register as a change even within mtime resolution.
        std::fs::write(&kept, r#"[{"key": "ctrl+k"}]"#).unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        assert!(watch.poll(later(1)).is_empty(), "between checks");
        assert_eq!(watch.poll(later(2)), [kept.clone(), fresh.clone()]);
        assert!(watch.poll(later(3)).is_empty(), "reported once");
        std::fs::remove_file(&fresh).unwrap();
        assert_eq!(watch.poll(later(4)), [fresh]);

        // `note` marks a change as already applied.
        std::fs::write(&kept, "[ ]").unwrap();
        watch.note(&kept);
        assert!(watch.poll(later(5)).is_empty(), "noted change suppressed");

        // `set_paths` keeps known last-seen state, adopts new, drops removed.
        let cfg = dir.path().join("config.json");
        let old_root = dir.path().join("old.json");
        let new_root = dir.path().join("new.json");
        for f in [&cfg, &old_root, &new_root] {
            std::fs::write(f, "{}").unwrap();
        }
        let mut chain = ConfigWatch::new(vec![cfg.clone(), old_root.clone()]);
        std::fs::write(&cfg, r#"{ "theme": "dark" }"#).unwrap();
        chain.set_paths(vec![cfg.clone(), new_root.clone()]);
        assert!(chain.watches(&new_root) && !chain.watches(&old_root));
        std::fs::write(&old_root, r#"{ "theme": "light" }"#).unwrap();
        let t_chain = std::time::Instant::now() + ConfigWatch::INTERVAL * 2;
        assert_eq!(chain.poll(t_chain), [cfg], "the new file was not changed");
    }

    #[test]
    fn workspace_switch_preserves_changes_during_preparation() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("user.json");
        let added = dir.path().join("workspace.json");
        let mut live = ConfigWatch::new(vec![shared.clone(), dir.path().join("gone.json")]);
        std::fs::write(&shared, "{}").unwrap();
        let ready = ConfigWatch::new(vec![shared.clone(), added.clone()]);
        std::fs::write(&added, "{}").unwrap();
        assert!(
            !ready.outdated_beside(&live),
            "only the new root's file moved"
        );
        assert!(!live.outdated_beside(&ConfigWatch::new(vec![added.clone()])));
        assert!(live.outdated_beside(&ready), "the shared file moved");
        live.install_prepared(ready);
        let later = std::time::Instant::now() + ConfigWatch::INTERVAL * 2;
        assert_eq!(live.poll(later), [shared, added]);
        assert!(!live.watches(&dir.path().join("gone.json")));
    }

    /// #1435, #2874: croft's own writes (`write_own` and `Prefs::save`, including
    /// chained back-to-back saves) are suppressed by `ConfigWatch`, whereas a
    /// subsequent external edit or an unseen external edit carried along by a
    /// croft write is still reported.
    #[test]
    fn own_writes_suppress_self_reloads_but_surface_outside_edits() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keybindings.json");
        let mut key_watch = ConfigWatch::new(vec![keys.clone()]);
        let later = |n: u32| std::time::Instant::now() + ConfigWatch::INTERVAL * n;
        write_own(&keys, "[]").unwrap();
        assert!(key_watch.poll(later(2)).is_empty(), "croft's own write");
        std::fs::write(&keys, r#"[{"key": "ctrl+k"}]"#).unwrap();
        assert_eq!(key_watch.poll(later(4)), std::slice::from_ref(&keys));
        std::fs::write(&keys, r#"[{"key": "ctrl+j"}, {}]"#).unwrap();
        write_own(&keys, r#"[{"key": "ctrl+j"}, {}, {}]"#).unwrap();
        assert_eq!(key_watch.poll(later(6)), [keys], "the outside edit");

        // `Prefs::save` (`note_own_write`) suppressed; later external edit reported.
        let cfg1 = dir.path().join("config1.json");
        std::fs::write(&cfg1, "{}").unwrap();
        let mut w1 = ConfigWatch::new(vec![cfg1.clone()]);
        let mut prefs = crate::prefs::Prefs::load_for_update(&cfg1).unwrap();
        prefs.osk_split = true;
        prefs.save(&cfg1).unwrap();
        let t1 = std::time::Instant::now();
        assert!(w1.poll(t1 + ConfigWatch::INTERVAL * 2).is_empty());
        std::fs::write(&cfg1, r#"{ "render_whitespace": "all" }"#).unwrap();
        assert_eq!(w1.poll(t1 + ConfigWatch::INTERVAL * 4), [cfg1]);

        // Unseen external edit carried through `Prefs::save` is reported;
        // back-to-back croft saves over a seen state chain cleanly.
        let cfg2 = dir.path().join("config2.json");
        std::fs::write(&cfg2, "{}").unwrap();
        let mut w2 = ConfigWatch::new(vec![cfg2.clone()]);
        std::fs::write(&cfg2, r#"{ "render_whitespace": "all" }"#).unwrap();
        let mut prefs = crate::prefs::Prefs::load_for_update(&cfg2).unwrap();
        prefs.osk_split = true;
        prefs.save(&cfg2).unwrap();
        let t2 = std::time::Instant::now();
        assert_eq!(
            w2.poll(t2 + ConfigWatch::INTERVAL * 2),
            std::slice::from_ref(&cfg2)
        );

        let mut prefs = crate::prefs::Prefs::load_for_update(&cfg2).unwrap();
        prefs.osk_split = false;
        prefs.save(&cfg2).unwrap();
        let mut prefs = crate::prefs::Prefs::load_for_update(&cfg2).unwrap();
        prefs.vim_mode = true;
        prefs.save(&cfg2).unwrap();
        assert!(w2.poll(t2 + ConfigWatch::INTERVAL * 4).is_empty());
    }
}

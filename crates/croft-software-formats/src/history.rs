//! Local history: a per-save snapshot store, VS Code's Local History /
//! Timeline "local" source. Every write of an editor buffer records the file's
//! contents under `~/.config/croft/history/<key>/<epoch-millis>.snap`, so a
//! version is recoverable even when it was never committed. Snapshots surface
//! in the Explorer TIMELINE alongside git commits and can be diffed against the
//! working file or restored.
//!
//! The store is keyed by a hash of the file's absolute path (no index file to
//! keep in sync), consecutive identical saves are de-duplicated, each file
//! keeps at most [`MAX_SNAPSHOTS_PER_FILE`] snapshots, and a save over
//! [`MAX_SNAPSHOT_BYTES`] takes none, so the directory can't grow without
//! bound.

use std::path::{Path, PathBuf};

/// Cap per file so a hot save loop can't fill the disk; oldest pruned first.
const MAX_SNAPSHOTS_PER_FILE: usize = 50;

/// Saves this close to the newest snapshot replace it instead of appending
/// (VS Code's `workbench.localHistory.mergeWindow`, default 10s). Without it
/// the 1s auto save turns the capped store into a log of the last minute.
const MERGE_WINDOW_MILLIS: u64 = 10_000;

const SNAP_EXT: &str = "snap";

/// Files bigger than this get no snapshot on save (VS Code's
/// `workbench.localHistory.maxFileSize`, 256 KB). Each snapshot is a full
/// copy, so saving a 20 MB dump grew the store by 20 MB a time, about 1 GB
/// per file at the 50-snapshot cap (#1011). Kept records (a restore, a
/// review baseline) are not saves and are still taken.
pub const MAX_SNAPSHOT_BYTES: u64 = 256 * 1024;

/// Whether a save of `len` bytes is past [`MAX_SNAPSHOT_BYTES`].
pub fn too_large_to_snapshot(len: u64) -> bool {
    len > MAX_SNAPSHOT_BYTES
}

/// One recorded version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Milliseconds since the Unix epoch when the snapshot was taken.
    pub millis: u64,
    /// The `.snap` file holding the version's contents.
    pub file: PathBuf,
}

/// The real history root, `~/.config/croft/history`. The App caches this in a
/// field so tests can point it at a tempdir.
pub fn history_dir() -> PathBuf {
    crate::paths::config_dir().join("history")
}

/// The `short_hash` sentinel prefix marking a TIMELINE row as a local
/// snapshot rather than a git commit; the milliseconds follow.
pub const LOCAL_PREFIX: &str = "local:";

/// Map snapshots to TIMELINE rows (`crate::git::FileHistoryEntry`) so they
/// render in the same panel as commits. The author reads `You`, the summary
/// the checkpoint label or `Local snapshot`, and the `short_hash` carries the [`LOCAL_PREFIX`]
/// sentinel + millis so a click opens the snapshot diff instead of `git show`.
pub fn to_timeline_entries(
    snaps: &[Snapshot],
    now_millis: u64,
) -> Vec<crate::git::FileHistoryEntry> {
    snaps
        .iter()
        .map(|s| crate::git::FileHistoryEntry {
            short_hash: row_hash(s),
            summary: label_for_snapshot(&s.file).unwrap_or_else(|| "Local snapshot".to_string()),
            author: "You".to_string(),
            age_secs: (now_millis.saturating_sub(s.millis) / 1000) as i64,
        })
        .collect()
}

/// Merge git commits and local snapshots into one newest-first TIMELINE, the
/// way VS Code's Timeline interleaves its sources. Both inputs are already
/// newest-first; the stable sort by age keeps a snapshot and a commit from the
/// same instant in commit-before-snapshot order.
pub fn merged_timeline(
    commits: Vec<crate::git::FileHistoryEntry>,
    snaps: &[Snapshot],
    now_millis: u64,
) -> Vec<crate::git::FileHistoryEntry> {
    let mut all = commits;
    all.extend(to_timeline_entries(snaps, now_millis));
    all.sort_by_key(|e| e.age_secs);
    all
}

/// The snapshot millis encoded in a TIMELINE row's `short_hash`, or `None`
/// when the row is an ordinary git commit.
pub fn snapshot_millis(short_hash: &str) -> Option<u64> {
    let row = short_hash.strip_prefix(LOCAL_PREFIX)?;
    row.split('@').next()?.parse().ok()
}

/// A TIMELINE row's `short_hash`: when its snapshot was taken, then the store
/// it was listed from, so the row stays that snapshot whatever the path comes
/// to name (#983).
fn row_hash(snap: &Snapshot) -> String {
    let store = snap.file.parent().and_then(Path::file_name);
    let store = store.map(|s| s.to_string_lossy()).unwrap_or_default();
    format!("{LOCAL_PREFIX}{}@{store}", snap.millis)
}

/// The `.snap` file a TIMELINE row was made from, if it is still there. `None`
/// in the outer option when the row doesn't say which store it came from.
pub fn snapshot_file_of_row(root_dir: &Path, short_hash: &str) -> Option<Option<PathBuf>> {
    let millis = snapshot_millis(short_hash)?;
    let (_, store) = short_hash.split_once('@')?;
    if store.is_empty() || !store.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let file = root_dir.join(store).join(format!("{millis}.{SNAP_EXT}"));
    Some(file.is_file().then_some(file))
}

/// The `.snap` file for `abs_path` at `millis` under `root_dir`, if it exists.
pub fn snapshot_file_in(root_dir: &Path, abs_path: &Path, millis: u64) -> Option<PathBuf> {
    let resolved = resolve_path(abs_path);
    snapshot_file_in_resolved(root_dir, abs_path, &resolved, millis)
}

/// The `.snap` file for `abs_path` using a previously captured canonical target
/// `resolved` so retargeting a symlink cannot resolve another target's snapshot
/// that shares the same millisecond (#983).
pub fn snapshot_file_in_resolved(
    root_dir: &Path,
    abs_path: &Path,
    resolved: &Path,
    millis: u64,
) -> Option<PathBuf> {
    let name = format!("{millis}.{SNAP_EXT}");
    let primary = raw_dir_for(root_dir, resolved).join(&name);
    if primary.is_file() {
        return Some(primary);
    }
    let alias = alias_dir_for_resolved(root_dir, abs_path, resolved)?.join(name);
    alias.is_file().then_some(alias)
}

/// Return the canonical store path for `abs_path` (see [`resolve_path`]).
pub fn resolved_path(abs_path: &Path) -> PathBuf {
    resolve_path(abs_path)
}

/// Canonical path used as the store key for `abs_path` so symlinks and
/// symlinked ancestor directories share history with their target (#983).
/// Falls back to canonicalising the deepest existing ancestor when the leaf
/// does not exist yet (such as the old path after a rename/move or synthetic
/// paths in unit tests).
fn resolve_path(abs_path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(abs_path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = abs_path;
    while let Some(name) = cur.file_name() {
        tail.push(name);
        let Some(parent) = cur.parent() else {
            return abs_path.to_path_buf();
        };
        if parent.as_os_str().is_empty() {
            return abs_path.to_path_buf();
        }
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cur = parent;
    }
    abs_path.to_path_buf()
}

/// Stable directory name for `abs_path`: FNV-1a 64 of its string form, so two
/// files never collide and no path-to-key index is needed. Hand-rolled because
/// the store outlives the binary: `DefaultHasher`'s algorithm is unspecified
/// across Rust releases, and a key that moves orphans every stored snapshot.
fn key_for(abs_path: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in abs_path.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The key pre-FNV builds used (`DefaultHasher`); only consulted to migrate.
fn legacy_key_for(abs_path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    abs_path.to_string_lossy().hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The store directory for an exact path string, renaming a legacy-keyed
/// directory to the stable key on first touch so pre-FNV snapshots stay
/// reachable.
fn raw_dir_for(root_dir: &Path, path: &Path) -> PathBuf {
    let dir = root_dir.join(key_for(path));
    if !dir.exists() {
        let legacy = root_dir.join(legacy_key_for(path));
        if legacy.is_dir() {
            let _ = std::fs::rename(&legacy, &dir);
        }
    }
    dir
}

/// The canonical store directory for `abs_path`.
fn dir_for(root_dir: &Path, abs_path: &Path) -> PathBuf {
    raw_dir_for(root_dir, &resolve_path(abs_path))
}

/// Legacy literal-path store directory when `abs_path` resolves to a different
/// canonical path `resolved` and older snapshots already exist under the
/// uncanonicalised key (#983).
fn alias_dir_for_resolved(root_dir: &Path, abs_path: &Path, resolved: &Path) -> Option<PathBuf> {
    if resolved == abs_path {
        return None;
    }
    let canon = raw_dir_for(root_dir, resolved);
    let alias = raw_dir_for(root_dir, abs_path);
    (alias != canon && alias.is_dir()).then_some(alias)
}

fn alias_dir_for(root_dir: &Path, abs_path: &Path) -> Option<PathBuf> {
    let resolved = resolve_path(abs_path);
    alias_dir_for_resolved(root_dir, abs_path, &resolved)
}

/// Record `content` (the file's raw on-disk bytes, so non-UTF-8 encodings
/// round-trip) as a new snapshot of `abs_path` under `root_dir` (the history
/// root; separated out so tests can point it at a tempdir). A no-op when
/// `content` matches the newest snapshot; a save within
/// [`MERGE_WINDOW_MILLIS`] of the newest replaces it instead of appending.
/// Prunes to [`MAX_SNAPSHOTS_PER_FILE`]. Best-effort: any IO error is
/// returned but a caller may ignore it (history is a convenience, not a
/// guarantee).
#[cfg(any(test, feature = "test-hooks"))]
pub fn record_in(
    root_dir: &Path,
    abs_path: &Path,
    content: &[u8],
    millis: u64,
) -> std::io::Result<()> {
    let resolved = resolve_path(abs_path);
    let _lock = lock_stores(root_dir)?;
    record_impl(root_dir, abs_path, &resolved, content, millis, false, None).map(|_| ())
}

/// Record `content` as a snapshot the merge window neither merges into nor
/// later replaces: a restore's before and after, and a review baseline.
/// Merged like a save, the restore replaced (deleted) the version it was
/// overwriting when that was seconds old, and an autosave right after
/// "mark reviewed" deleted the baseline the review diff points at.
pub fn record_kept_in(
    root_dir: &Path,
    abs_path: &Path,
    content: &[u8],
    millis: u64,
) -> std::io::Result<()> {
    record_kept_resolved_in(root_dir, &resolve_path(abs_path), content, millis).map(|_| ())
}

/// [`record_kept_in`] for a file whose key is `key` exactly: a canonical path
/// the caller has already checked, which a link swapped in since must not
/// change, or a name that has to keep finding it wherever it leads. Returns
/// the time the snapshot holding `content` is kept under.
pub fn record_kept_resolved_in(
    root_dir: &Path,
    key: &Path,
    content: &[u8],
    millis: u64,
) -> std::io::Result<u64> {
    let _lock = lock_stores(root_dir)?;
    record_impl(root_dir, key, key, content, millis, true, None)
}

/// Record `content` as a kept snapshot with a human-readable TIMELINE label
/// (for example `"Before Replace All"`, #983), returning the
/// millisecond key of the snapshot holding `content`. `key` is the file's
/// canonical path, used as it is (see [`record_kept_resolved_in`]). Unlike an
/// ordinary save,
/// a labelled checkpoint is never coalesced into an earlier unlabelled save so
/// TIMELINE always shows a fresh recovery point right before the operation.
pub fn record_kept_labeled_in(
    root_dir: &Path,
    key: &Path,
    content: &[u8],
    millis: u64,
    label: &str,
) -> std::io::Result<u64> {
    let clean = sanitize_label(label);
    let label = (!clean.is_empty()).then_some(clean.as_str());
    let _lock = lock_stores(root_dir)?;
    record_impl(root_dir, key, key, content, millis, true, label)
}

/// Held while snapshots are recorded, merged, pruned or moved. A save's worker
/// that picked the newest snapshot to merge into would otherwise delete a
/// checkpoint recorded in that place meanwhile, here or in another croft.
struct StoresLock {
    _file: Option<std::fs::File>,
    _here: std::sync::MutexGuard<'static, ()>,
}

/// Lock every store under `root_dir`. Recording takes milliseconds, so one
/// that is still locked after [`LOCK_PATIENCE`] is held by a croft that is
/// stopped, and waiting longer would stop this one too.
fn lock_stores(root_dir: &Path) -> std::io::Result<StoresLock> {
    const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);
    static HERE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let here = HERE.lock().unwrap_or_else(|e| e.into_inner());
    if !root_dir.is_dir() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(root_dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(root_dir.join(".lock"))?;
    let since = std::time::Instant::now();
    let locked = loop {
        match file.try_lock() {
            Ok(()) => break true,
            Err(std::fs::TryLockError::WouldBlock) if since.elapsed() < LOCK_PATIENCE => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::other("local history is locked"));
            }
            // A filesystem without locks: only this croft can be told.
            Err(std::fs::TryLockError::Error(_)) => break false,
        }
    };
    Ok(StoresLock {
        _file: locked.then_some(file),
        _here: here,
    })
}

/// Whether the snapshot at `millis` in `dir` is kept (see [`record_kept_in`]).
fn is_kept(dir: &Path, millis: u64) -> bool {
    keep_path(dir, millis).exists()
}

fn keep_path(dir: &Path, millis: u64) -> PathBuf {
    dir.join(format!("{millis}.{KEEP_EXT}"))
}

const KEEP_EXT: &str = "keep";

/// Optional sidecar holding a human-readable TIMELINE label for a snapshot
/// (such as a pre-Replace-All checkpoint, #983).
const LABEL_EXT: &str = "label";

fn label_path(dir: &Path, millis: u64) -> PathBuf {
    dir.join(format!("{millis}.{LABEL_EXT}"))
}

fn label_for_snapshot(snap_file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(snap_file.with_extension(LABEL_EXT)).ok()?;
    let clean = sanitize_label(&text);
    (!clean.is_empty()).then_some(clean)
}

/// Normalise a snapshot label to a single bounded line for TIMELINE rows.
fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars().take(120) {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn record_impl(
    root_dir: &Path,
    abs_path: &Path,
    resolved: &Path,
    content: &[u8],
    millis: u64,
    keep: bool,
    label: Option<&str>,
) -> std::io::Result<u64> {
    if !keep && too_large_to_snapshot(content.len() as u64) {
        return Ok(millis);
    }
    let dir = raw_dir_for(root_dir, resolved);
    let alias_dir = alias_dir_for_resolved(root_dir, abs_path, resolved);
    // First, so the merge path below and a directory an older build made
    // (or a migrated legacy one) are owner-only too.
    create_private_dir(&dir)?;
    let taken = |millis: u64| {
        std::iter::once(&dir)
            .chain(&alias_dir)
            .any(|d| d.join(format!("{millis}.{SNAP_EXT}")).exists())
    };
    if let Some(latest) = entries_in_dir(&dir).first() {
        // Skip when the newest snapshot already holds this exact content
        // (and, for a labelled checkpoint, the same label — an earlier
        // unlabelled save from an hour ago must not hide a fresh "Before
        // Replace All" point in TIMELINE, #983). A kept record marks it kept
        // instead of adding a duplicate.
        let same_label = match label {
            None => true,
            Some(want) => label_for_snapshot(&latest.file).as_deref() == Some(want),
        };
        if same_label && std::fs::read(&latest.file).is_ok_and(|prev| prev == content) {
            if keep {
                write_staged(&dir, latest.millis, KEEP_EXT, b"")?;
            }
            return Ok(latest.millis);
        }
        // Inside the merge window: this save supersedes the newest snapshot
        // rather than appending, so a 1s auto save can't churn out history.
        // Never for a kept record, and never over a kept snapshot: neither
        // the newest nor, with the clock set back, an older one of this very
        // millisecond.
        if !keep
            && !is_kept(&dir, latest.millis)
            && (millis == latest.millis || !taken(millis))
            && millis.saturating_sub(latest.millis) < MERGE_WINDOW_MILLIS
        {
            // The sidecar described the bytes about to be replaced, at either
            // timestamp: two saves in one millisecond overwrite `<millis>.snap`
            // in place, and a sidecar left beside it would describe the
            // previous content. Removed BEFORE the replacement is published,
            // so an interruption in between leaves a snapshot with no seats
            // (every line unknown) rather than a snapshot wearing the seats
            // of text it does not hold.
            let _ = std::fs::remove_file(seats_path(&dir, millis));
            let _ = std::fs::remove_file(label_path(&dir, millis));
            write_snapshot(&dir, millis, content)?;
            if latest.millis != millis {
                let _ = std::fs::remove_file(&latest.file);
                let _ = std::fs::remove_file(seats_path(&dir, latest.millis));
                let _ = std::fs::remove_file(label_path(&dir, latest.millis));
            }
            return Ok(millis);
        }
    }
    // Never over a snapshot already at this millisecond: a restore keeps the
    // bytes on disk and then records the restored ones, often within one
    // millisecond, and the second write renamed over the first. A later
    // millisecond keeps the order (newest last). Leftover sidecars at the
    // chosen timestamp would describe bytes that are not there.
    let mut millis = millis;
    while taken(millis) {
        millis += 1;
    }
    let _ = std::fs::remove_file(seats_path(&dir, millis));
    let _ = std::fs::remove_file(label_path(&dir, millis));
    if !keep {
        let _ = std::fs::remove_file(keep_path(&dir, millis));
    }
    write_snapshot(&dir, millis, content)?;
    if keep {
        write_staged(&dir, millis, KEEP_EXT, b"")?;
    }
    if let Some(label) = label {
        write_staged(&dir, millis, LABEL_EXT, label.as_bytes())?;
    }
    prune_dir(&dir, Some(millis));
    if !dir.join(format!("{millis}.{SNAP_EXT}")).is_file() {
        return Err(std::io::Error::other(
            "snapshot did not survive retention pruning",
        ));
    }
    Ok(millis)
}

/// Create `dir` (and missing parents) owner-only: snapshots copy the files
/// they record, a 0600 `.env` included, and the umask's 0755 let any local
/// user list and read them. `DirBuilder::mode` only applies to directories
/// it creates, so `dir` and the history root above it are tightened when an
/// older build left them open, and so are the snapshots already inside.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        if let Some(root) = dir.parent() {
            make_owner_only(root, false);
        }
        make_owner_only(dir, true);
    }
    Ok(())
}

/// Set `dir` to 0700 when group or others can reach it, and with `files`
/// its entries to 0600. Best-effort: history still records if it fails.
#[cfg(unix)]
fn make_owner_only(dir: &Path, files: bool) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    if meta.permissions().mode() & 0o077 == 0 {
        return;
    }
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    if !files {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o600));
        }
    }
}

/// Put `content` at `<millis>.snap` under `dir` so that the entry is never
/// listed before its bytes are all there. The save path records off the UI
/// thread while readers (`entries_in` from the history picker, or a test's
/// byte-exact check) list the same directory, and a plain `fs::write`
/// creates the file empty first: a reader in that window saw a listed
/// snapshot with no bytes (#492). The bytes go to a sibling staging name
/// (see [`staging_path`]), which `entries_in` skips on extension, and are
/// renamed over the final name afterwards; a rename is atomic on the same
/// filesystem. On failure the staging file is removed rather than left to
/// look like history.
///
/// The writer holds an exclusive advisory lock on its staging file from the
/// write through the rename, so the sweep of abandoned staging files (see
/// `sweep_abandoned_staging`) can tell a writer that is merely slow from one
/// that died: age alone must not decide it, or a writer paused past the
/// window would come back to find its bytes swept and its rename failing.
fn write_snapshot(dir: &Path, millis: u64, content: &[u8]) -> std::io::Result<()> {
    write_staged(dir, millis, SNAP_EXT, content)
}

/// The staged write behind [`write_snapshot`], for any of a snapshot's files
/// (`ext` names which): bytes to the staging name, then a rename over
/// `<millis>.<ext>`.
fn write_staged(dir: &Path, millis: u64, ext: &str, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let final_path = dir.join(format!("{millis}.{ext}"));
    let tmp = staging_path(dir, millis);
    let written = (|| {
        // Owner-only, like the directory (see `create_private_dir`).
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.lock()?;
        file.write_all(content)?;
        // Windows cannot rename a file that is open; the lock is released
        // with the handle there, and the sweep falls back to age alone.
        #[cfg(windows)]
        drop(file);
        std::fs::rename(&tmp, &final_path)?;
        #[cfg(not(windows))]
        drop(file);
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The extension every staging file carries, so `entries_in` and the
/// cleanup in `prune_in` recognise one without parsing the rest of its name.
const STAGING_EXT: &str = "tmp";

/// Staging files older than this, and not locked by a live writer, are
/// abandoned (a crash between the write and the rename) and swept by
/// `prune_in`. The age keeps the sweep away from the instant between a
/// writer creating its file and taking the lock; the lock is what protects
/// a writer that is merely slow.
const STAGING_ABANDONED_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// A staging name unique to this writer: `<millis>.snap.<pid>-<seq>.tmp`
/// (the `snap` is fixed whatever the final extension: a `.seats` sidecar
/// stages under the same shape, and the sweep keys on `.tmp` alone).
/// Two saves of one file in the same millisecond (two croft instances, or
/// an explicit save racing the auto save) must not share a staging file, or
/// each would report success while the final snapshot held only one's
/// bytes. The pid separates processes and the counter separates threads
/// inside one.
fn staging_path(dir: &Path, millis: u64) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!("{millis}.{SNAP_EXT}.{pid}-{seq}.{STAGING_EXT}"))
}

/// Remove staging files left behind by a writer that died between its write
/// and its rename. Listing and retention both ignore them, so without this
/// sweep every interrupted save would leave a hidden snapshot-sized file
/// forever. A file goes only when it is older than
/// [`STAGING_ABANDONED_AFTER`] AND its writer's lock can be taken: a writer
/// still alive holds that lock (see `write_snapshot`), however long it has
/// been paused, so it is never swept out from under a rename.
fn sweep_abandoned_staging(dir: &Path, now: std::time::SystemTime) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some(STAGING_EXT) {
            continue;
        }
        let old_enough = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > STAGING_ABANDONED_AFTER);
        if !old_enough {
            continue;
        }
        // Taking the lock proves no writer holds it; it is released with
        // the handle once the file is gone.
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        if file.try_lock().is_ok() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The extension of the sidecar that records who typed each line of a
/// snapshot (#349): `<millis>.seats` beside `<millis>.snap`, JSON, written
/// through the same staging-and-rename as the snapshot so it is never
/// listed half-written, and removed whenever its snapshot is.
const SEATS_EXT: &str = "seats";

/// Record who typed each line beside the snapshot taken at `millis` (#349).
/// A map with nothing attributed writes nothing: an absent sidecar and an
/// empty one read the same, and the common case (a file nobody's seat has
/// touched) should not grow the history dir.
fn record_seats_in(
    root_dir: &Path,
    resolved: &Path,
    millis: u64,
    seats: &crate::provenance::Provenance,
) -> std::io::Result<()> {
    if seats.attributed() == 0 {
        return Ok(());
    }
    let dir = raw_dir_for(root_dir, resolved);
    let json = serde_json::to_vec(seats).map_err(std::io::Error::other)?;
    create_private_dir(&dir)?;
    write_staged(&dir, millis, SEATS_EXT, &json)
}

/// Record `content` as [`record_in`] does, then the seats beside whichever
/// snapshot now holds that content: the one just written, or the newest
/// existing one when the save changed nothing (`record_in` skips those).
pub fn record_with_seats_in(
    root_dir: &Path,
    abs_path: &Path,
    content: &[u8],
    millis: u64,
    seats: &crate::provenance::Provenance,
) -> std::io::Result<()> {
    record_seated(root_dir, abs_path, content, millis, seats, false)
}

/// [`record_with_seats_in`] for a snapshot that is kept (see
/// [`record_kept_in`]).
pub fn record_kept_with_seats_in(
    root_dir: &Path,
    abs_path: &Path,
    content: &[u8],
    millis: u64,
    seats: &crate::provenance::Provenance,
) -> std::io::Result<()> {
    record_seated(root_dir, abs_path, content, millis, seats, true)
}

fn record_seated(
    root_dir: &Path,
    abs_path: &Path,
    content: &[u8],
    millis: u64,
    seats: &crate::provenance::Provenance,
    keep: bool,
) -> std::io::Result<()> {
    if !keep && too_large_to_snapshot(content.len() as u64) {
        return Ok(());
    }
    let resolved = resolve_path(abs_path);
    let _lock = lock_stores(root_dir)?;
    let holder_millis = record_impl(root_dir, abs_path, &resolved, content, millis, keep, None)?;
    // Nothing attributed writes nothing (see `record_seats_in`), so skip the
    // sidecar write.
    if seats.attributed() == 0 {
        return Ok(());
    }
    record_seats_in(root_dir, &resolved, holder_millis, seats)
}

/// The seats recorded beside the snapshot taken at `millis`, if any (#349).
/// A sidecar that does not parse reads as nothing: a line is unknown, never
/// guessed from a record that cannot be trusted.
pub fn seats_for(
    root_dir: &Path,
    abs_path: &Path,
    millis: u64,
) -> Option<crate::provenance::Provenance> {
    let resolved = resolve_path(abs_path);
    seats_for_resolved(root_dir, abs_path, &resolved, millis)
}

/// The seats recorded beside the exact snapshot resolved for `(abs_path,
/// resolved)` at `millis` (#349, #983). Reads the sidecar only from the same
/// store directory as the selected `.snap` file so a canonical snapshot without
/// authorship never borrows an unrelated legacy alias sidecar.
pub fn seats_for_resolved(
    root_dir: &Path,
    abs_path: &Path,
    resolved: &Path,
    millis: u64,
) -> Option<crate::provenance::Provenance> {
    let snap = snapshot_file_in_resolved(root_dir, abs_path, resolved, millis)?;
    seats_beside(&snap)
}

/// The seats recorded beside the snapshot file `snap`, if any.
pub fn seats_beside(snap: &Path) -> Option<crate::provenance::Provenance> {
    let bytes = std::fs::read(snap.with_extension(SEATS_EXT)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The seats recorded beside the snapshot at `millis` that holds exactly
/// `content`. A snapshot pruned since it was read has none, and another one
/// taken at the same time never lends its own (#983).
pub fn seats_of_content(
    root_dir: &Path,
    abs_path: &Path,
    resolved: &Path,
    millis: u64,
    content: &[u8],
) -> Option<crate::provenance::Provenance> {
    let snap = candidates_in_resolved(root_dir, abs_path, resolved)
        .into_iter()
        .filter(|s| s.millis == millis)
        .find(|s| std::fs::read(&s.file).is_ok_and(|held| held == content))?;
    seats_beside(&snap.file)
}

/// The sidecar path for the snapshot taken at `millis`, for removal with it.
fn seats_path(dir: &Path, millis: u64) -> PathBuf {
    dir.join(format!("{millis}.{SEATS_EXT}"))
}

/// Snapshots stored inside a single store directory `dir`, newest first.
fn entries_in_dir(dir: &Path) -> Vec<Snapshot> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Snapshot> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let file = e.path();
            if file.extension().and_then(|x| x.to_str()) != Some(SNAP_EXT) {
                return None;
            }
            let millis: u64 = file.file_stem()?.to_str()?.parse().ok()?;
            Some(Snapshot { millis, file })
        })
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.millis));
    out
}

/// Snapshots of `abs_path` under `root_dir` using a previously captured
/// canonical target `resolved`, newest first (#983).
pub fn entries_in_resolved(root_dir: &Path, abs_path: &Path, resolved: &Path) -> Vec<Snapshot> {
    let mut out = entries_in_dir(&raw_dir_for(root_dir, resolved));
    if let Some(alias) = alias_dir_for_resolved(root_dir, abs_path, resolved) {
        let seen: std::collections::HashSet<u64> = out.iter().map(|s| s.millis).collect();
        out.extend(
            entries_in_dir(&alias)
                .into_iter()
                .filter(|s| !seen.contains(&s.millis)),
        );
        out.sort_by_key(|s| std::cmp::Reverse(s.millis));
    }
    out
}

/// [`entries_in_resolved`], with both snapshots where the canonical store and
/// the one kept under the link's own name each have one from the same time.
fn candidates_in_resolved(root_dir: &Path, abs_path: &Path, resolved: &Path) -> Vec<Snapshot> {
    let mut out = entries_in_dir(&raw_dir_for(root_dir, resolved));
    if let Some(alias) = alias_dir_for_resolved(root_dir, abs_path, resolved) {
        out.extend(entries_in_dir(&alias));
        out.sort_by_key(|s| std::cmp::Reverse(s.millis));
    }
    out
}

/// Every snapshot that may hold an earlier version of `abs_path`, newest
/// first, for a caller that checks the contents (#1051, #983).
pub fn candidates_in(root_dir: &Path, abs_path: &Path) -> Vec<Snapshot> {
    candidates_in_resolved(root_dir, abs_path, &resolve_path(abs_path))
}

/// Snapshots of `abs_path` under `root_dir`, newest first.
pub fn entries_in(root_dir: &Path, abs_path: &Path) -> Vec<Snapshot> {
    let resolved = resolve_path(abs_path);
    entries_in_resolved(root_dir, abs_path, &resolved)
}

/// Delete the oldest snapshots in `dir` beyond the cap while preserving
/// `protect_millis` (so a newly recorded checkpoint survives even if the wall
/// clock moved backward behind 50 newer snapshots, #983), and sweep any
/// abandoned staging file (see `sweep_abandoned_staging`).
fn prune_dir(dir: &Path, protect_millis: Option<u64>) {
    let all = entries_in_dir(dir);
    let mut to_remove = all.len().saturating_sub(MAX_SNAPSHOTS_PER_FILE);
    for old in all.into_iter().rev() {
        if to_remove == 0 {
            break;
        }
        if Some(old.millis) == protect_millis {
            continue;
        }
        let _ = std::fs::remove_file(&old.file);
        let _ = std::fs::remove_file(seats_path(dir, old.millis));
        let _ = std::fs::remove_file(keep_path(dir, old.millis));
        let _ = std::fs::remove_file(label_path(dir, old.millis));
        to_remove -= 1;
    }
    sweep_abandoned_staging(dir, std::time::SystemTime::now());
}

/// Move or merge one history store directory `from` into `to`, keeping `to`'s
/// snapshots on same-millisecond clashes and pruning `to` afterward.
fn move_dir_contents(from: &Path, to: &Path) {
    if from == to || !from.is_dir() {
        return;
    }
    if !to.exists() && std::fs::rename(from, to).is_ok() {
        return;
    }
    if create_private_dir(to).is_err() {
        return;
    }
    // Instants the target already holds, read before anything moves in, so
    // a clashing snapshot's sidecars stay behind with it.
    let taken: std::collections::HashSet<u64> =
        entries_in_dir(to).into_iter().map(|s| s.millis).collect();
    if let Ok(read) = std::fs::read_dir(from) {
        for entry in read.filter_map(|e| e.ok()) {
            let file = entry.path();
            let millis = file
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok());
            if millis.is_some_and(|m| taken.contains(&m)) {
                continue;
            }
            let _ = std::fs::rename(&file, to.join(entry.file_name()));
        }
    }
    let _ = std::fs::remove_dir_all(from);
    prune_dir(to, None);
}

/// Carry the history of `old` to `new` after an Explorer rename or move, so
/// TIMELINE keeps listing the file's snapshots under its new name (the store
/// is keyed by path, so they were otherwise orphaned). A moved folder carries
/// every file under it, walked at `new` since `old` is gone. Snapshots `new`
/// already has are kept: on a clash at the same instant the target's wins,
/// with its own sidecars. Best-effort, like recording.
pub fn move_path(root_dir: &Path, old: &Path, new: &Path) {
    // Nothing recorded yet, nothing to carry.
    if !root_dir.is_dir() {
        return;
    }
    if let Ok(_lock) = lock_stores(root_dir) {
        move_path_locked(root_dir, old, new);
    }
}

fn move_path_locked(root_dir: &Path, old: &Path, new: &Path) {
    let meta = std::fs::symlink_metadata(new).ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        let Ok(read) = std::fs::read_dir(new) else {
            return;
        };
        for entry in read.filter_map(|e| e.ok()) {
            let name = entry.file_name();
            move_path_locked(root_dir, &old.join(&name), &new.join(&name));
        }
        return;
    }
    // Renaming a symlink moves only the link entry itself, not its target:
    // keep any legacy literal-link snapshots under the new link's literal
    // key instead of merging them into the target's canonical store (#983).
    if meta.as_ref().is_some_and(|m| m.is_symlink()) {
        let from = raw_dir_for(root_dir, old);
        let to = raw_dir_for(root_dir, new);
        move_dir_contents(&from, &to);
        return;
    }
    let to = dir_for(root_dir, new);
    move_dir_contents(&dir_for(root_dir, old), &to);
    // Legacy history kept under a link's name goes along to a destination that
    // is reached by a link too, under that name. It never joins a canonical
    // store: the link may have led to other files before, and nothing in a
    // store says which file a snapshot was of. At a destination with no other
    // name than its canonical one it stays where it is, which loses nothing
    // and shows nobody another file's text (#983).
    if let Some(alias) = alias_dir_for(root_dir, old) {
        let new_raw = raw_dir_for(root_dir, new);
        if new_raw != to {
            move_dir_contents(&alias, &new_raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Core snapshot recording lists newest first, skips unknown files, deduplicates
    /// identical saves, merges saves inside the merge window, isolates paths, and
    /// preserves raw non-UTF-8 bytes.
    #[test]
    fn record_lists_dedups_merges_isolates_and_preserves_raw_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(entries_in(root, Path::new("/nope.rs")).is_empty());

        let a = Path::new("/work/a.rs");
        record_in(root, a, b"v1", 1_000).unwrap();
        record_in(root, a, b"v2", 60_000).unwrap();
        record_in(root, a, b"v3", 120_000).unwrap();
        let e = entries_in(root, a);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].millis, 120_000, "newest first");
        assert_eq!(e[2].millis, 1_000);
        assert_eq!(std::fs::read_to_string(&e[0].file).unwrap(), "v3");

        // Identical consecutive save is a no-op; a real change still records.
        record_in(root, a, b"v3", 180_000).unwrap();
        assert_eq!(entries_in(root, a).len(), 3, "unchanged save must dedup");
        record_in(root, a, b"v4", 240_000).unwrap();
        assert_eq!(entries_in(root, a).len(), 4);

        // 5s after v4: inside the 10s merge window, so v5 replaces v4 while v3 survives.
        record_in(root, a, b"v5", 245_000).unwrap();
        let e = entries_in(root, a);
        assert_eq!(e.len(), 4, "within-window save must merge, not append");
        assert_eq!(e[0].millis, 245_000);
        assert_eq!(std::fs::read(&e[0].file).unwrap(), b"v5");
        assert_eq!(
            std::fs::read(&e[1].file).unwrap(),
            b"v3",
            "history older than the window survives the churn"
        );

        // Distinct files never share a store key.
        let b = Path::new("/work/b.rs");
        record_in(root, b, b"b", 1_000).unwrap();
        assert_eq!(entries_in(root, a).len(), 4);
        assert_eq!(entries_in(root, b).len(), 1);
        assert_eq!(
            std::fs::read_to_string(&entries_in(root, b)[0].file).unwrap(),
            "b"
        );

        // Non-UTF-8 bytes (e.g. UTF-16) round-trip byte-for-byte.
        let u16_file = Path::new("/work/u16.txt");
        let utf16 = b"\xff\xfeh\x00i\x00";
        record_in(root, u16_file, utf16, 1_000).unwrap();
        assert_eq!(
            std::fs::read(&entries_in(root, u16_file)[0].file).unwrap(),
            utf16
        );
    }

    /// Kept snapshots resist merge-window replacement and same-millisecond overwrites,
    /// and newly created store directories and snapshots are owner-only on Unix.
    #[test]
    fn kept_snapshots_resist_merge_same_ms_collision_and_stay_owner_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let env_file = Path::new("/work/.env");
        record_in(root, env_file, b"v2", 1_000).unwrap();
        // A restore 2s later keeps both what it overwrites and what it writes.
        record_kept_in(root, env_file, b"v2", 3_000).unwrap();
        record_kept_in(root, env_file, b"v1", 3_001).unwrap();
        // An autosave right after does not replace the kept snapshot.
        record_in(root, env_file, b"v1 edited", 4_000).unwrap();
        let held: Vec<Vec<u8>> = entries_in(root, env_file)
            .iter()
            .map(|s| std::fs::read(&s.file).unwrap())
            .collect();
        assert_eq!(
            held,
            [b"v1 edited".as_slice(), b"v1".as_slice(), b"v2".as_slice(),]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = dir_for(root, env_file);
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            let snap = &entries_in(root, env_file)[0].file;
            assert_eq!(
                std::fs::metadata(snap).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Two kept records in the same millisecond advance the second instead of clobbering.
        let same_ms = Path::new("/work/a.rs");
        record_kept_in(root, same_ms, b"before restore", 5_000).unwrap();
        record_kept_in(root, same_ms, b"restored", 5_000).unwrap();
        let held: Vec<(u64, Vec<u8>)> = entries_in(root, same_ms)
            .iter()
            .map(|s| (s.millis, std::fs::read(&s.file).unwrap()))
            .collect();
        assert_eq!(
            held,
            [
                (5_001, b"restored".to_vec()),
                (5_000, b"before restore".to_vec()),
            ]
        );
        assert!(is_kept(&dir_for(root, same_ms), 5_000) && is_kept(&dir_for(root, same_ms), 5_001));
    }

    /// History an older build left world-readable is tightened on the next
    /// record, the snapshots already inside included.
    #[cfg(unix)]
    #[test]
    fn history_left_open_by_an_older_build_becomes_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("history");
        let f = Path::new("/work/.env");
        let dir = root.join(key_for(f));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1000.snap"), b"SECRET=1").unwrap();
        for (p, mode) in [
            (&root, 0o755),
            (&dir, 0o755),
            (&dir.join("1000.snap"), 0o644),
        ] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        // Inside the merge window: the path that never created a directory.
        record_in(&root, f, b"SECRET=2", 1500).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&dir), 0o700);
        for snap in entries_in(&root, f) {
            assert_eq!(mode(&snap.file), 0o600, "{}", snap.file.display());
        }
    }

    /// Per-file retention prunes oldest snapshots beyond `MAX_SNAPSHOTS_PER_FILE`, and
    /// saves past `MAX_SNAPSHOT_BYTES` are skipped while exact-cap and kept records
    /// are stored (#1011).
    #[test]
    fn retention_cap_and_size_cap_enforce_storage_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let f = Path::new("/work/a.rs");
        for i in 0..(MAX_SNAPSHOTS_PER_FILE as u64 + 10) {
            record_in(root, f, format!("v{i}").as_bytes(), (i + 1) * 60_000).unwrap();
        }
        let e = entries_in(root, f);
        assert_eq!(e.len(), MAX_SNAPSHOTS_PER_FILE, "capped");
        assert_eq!(
            e[0].millis,
            (MAX_SNAPSHOTS_PER_FILE as u64 + 10) * 60_000,
            "the newest survives"
        );
        assert!(
            e.last().unwrap().millis > 10 * 60_000,
            "the oldest snapshots were pruned, not the newest"
        );

        let cap = MAX_SNAPSHOT_BYTES as usize;
        let big = Path::new("/work/dump.sql");
        record_in(root, big, &vec![b'x'; cap + 1], 60_000).unwrap();
        let seats = crate::provenance::Provenance::new();
        record_with_seats_in(root, big, &vec![b'y'; cap + 1], 120_000, &seats).unwrap();
        assert!(entries_in(root, big).is_empty());
        record_kept_in(root, big, &vec![b'z'; cap + 1], 180_000).unwrap();
        assert_eq!(entries_in(root, big).len(), 1, "a kept record is taken");
        let edge = Path::new("/work/edge.txt");
        record_in(root, edge, &vec![b'x'; cap], 60_000).unwrap();
        assert_eq!(entries_in(root, edge).len(), 1, "the cap itself is allowed");
    }

    /// Staging files carry unique per-writer `.tmp` names hidden from listings (#492),
    /// abandoned ones are swept while fresh ones survive, and failed renames leave no
    /// staging leftovers behind.
    #[test]
    fn staging_files_are_unique_hidden_cleaned_on_error_and_swept_when_abandoned() {
        let store = Path::new("/store");
        let p1 = staging_path(store, 1_000);
        let p2 = staging_path(store, 1_000);
        assert_ne!(p1, p2, "two writers, two staging files");
        for p in [&p1, &p2] {
            assert_eq!(p.extension().and_then(|x| x.to_str()), Some(STAGING_EXT));
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                name.starts_with(&format!("1000.{SNAP_EXT}.{}-", std::process::id())),
                "{name}"
            );
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let f = Path::new("/work/a.rs");
        record_in(root, f, b"v1", 1_000).unwrap();
        let dir = dir_for(root, f);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&String::from("1000.snap")), "{names:?}");
        assert!(
            !names.iter().any(|n| n.starts_with("1000.snap.")),
            "a completed record leaves no staging file: {names:?}"
        );

        // Stale staging file is swept on next record; a fresh one is ignored by listing and survives.
        let stale = staging_path(&dir, 900);
        std::fs::write(&stale, b"half").unwrap();
        let long_ago = std::time::SystemTime::now() - STAGING_ABANDONED_AFTER * 10;
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let fresh = staging_path(&dir, 2_000);
        std::fs::write(&fresh, b"half").unwrap();
        let snaps = entries_in(root, f);
        assert_eq!(snaps.len(), 1, "staging files are not listed: {snaps:?}");
        assert_eq!(snaps[0].millis, 1_000);

        record_in(root, f, b"v2", 120_000).unwrap();
        assert!(!stale.exists(), "the abandoned staging file was swept");
        assert!(fresh.exists(), "the live one was left alone");
        assert_eq!(entries_in(root, f).len(), 2, "and the snapshots are intact");

        // A rename failure surfaces an error and removes its staging file.
        let blocked = Path::new("/work/blocked.rs");
        let bdir = dir_for(root, blocked);
        std::fs::create_dir_all(bdir.join("1000.snap")).unwrap();
        assert!(
            record_in(root, blocked, b"v1", 1_000).is_err(),
            "a snapshot that cannot land is reported"
        );
        let leftovers: Vec<String> = std::fs::read_dir(&bdir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(STAGING_EXT))
            .collect();
        assert!(
            leftovers.is_empty(),
            "and its staging file is gone: {leftovers:?}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_slow_writer_keeps_its_staging_file_however_old_it_looks() {
        // Age alone must not decide a sweep: a writer paused between its
        // write and its rename still holds the lock on its staging file, and
        // the sweep skips it. Once the writer lets go, the same file goes.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let f = Path::new("/work/a.rs");
        record_in(root, f, b"v1", 1000).unwrap();
        let dir = dir_for(root, f);
        let paused = staging_path(&dir, 900);
        let holder = std::fs::File::create(&paused).unwrap();
        holder.lock().unwrap();
        holder
            .set_modified(std::time::SystemTime::now() - STAGING_ABANDONED_AFTER * 10)
            .unwrap();
        record_in(root, f, b"v2", 120_000).unwrap();
        assert!(
            paused.exists(),
            "a locked staging file is not swept, whatever its age"
        );
        drop(holder);
        record_in(root, f, b"v3", 240_000).unwrap();
        assert!(
            !paused.exists(),
            "released, it is swept like any abandoned one"
        );
    }

    /// Directory keys stay pinned to FNV-1a 64 and migrate legacy `DefaultHasher`
    /// directories on first touch.
    #[test]
    fn store_key_is_stable_fnv_and_migrates_legacy_directories() {
        let f = Path::new("/work/a.rs");
        assert_eq!(key_for(f), "04a67ef4ed166070");

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old_dir = root.join(legacy_key_for(f));
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join("1000.snap"), b"old").unwrap();
        let e = entries_in(root, f);
        assert_eq!(e.len(), 1, "pre-FNV snapshots must be found via migration");
        assert!(
            root.join(key_for(f)).is_dir() && !old_dir.exists(),
            "the legacy directory must be renamed to the stable key"
        );
    }

    /// Timeline helpers tag local snapshots with `local:<millis>`, compute ages, parse
    /// snapshot timestamps, and interleave commits and snapshots newest-first.
    #[test]
    fn timeline_entries_tag_snapshots_and_interleave_with_commits() {
        use crate::git::FileHistoryEntry;
        let snaps = [
            Snapshot {
                millis: 9_000,
                file: PathBuf::from("/x/9000.snap"),
            },
            Snapshot {
                millis: 3_000,
                file: PathBuf::from("/x/3000.snap"),
            },
        ];
        let rows = to_timeline_entries(&snaps, 10_000);
        assert_eq!(rows[0].short_hash, "local:9000@x");
        assert_eq!(rows[0].author, "You");
        assert_eq!(rows[0].summary, "Local snapshot");
        assert_eq!(rows[0].age_secs, 1, "(10000-9000)/1000 = 1s");
        assert_eq!(rows[1].age_secs, 7);
        assert_eq!(snapshot_millis("local:9000"), Some(9_000));
        assert_eq!(
            snapshot_millis("abc123"),
            None,
            "a git hash is not a snapshot"
        );

        let commits = vec![
            FileHistoryEntry {
                short_hash: "c1".into(),
                summary: "new".into(),
                author: "a".into(),
                age_secs: 2,
            },
            FileHistoryEntry {
                short_hash: "c2".into(),
                summary: "old".into(),
                author: "a".into(),
                age_secs: 100,
            },
        ];
        let mid_snap = [Snapshot {
            millis: 5_000,
            file: PathBuf::from("/x/5000.snap"),
        }];
        let merged = merged_timeline(commits, &mid_snap, 10_000);
        let hashes: Vec<&str> = merged.iter().map(|e| e.short_hash.as_str()).collect();
        assert_eq!(hashes, ["c1", "local:5000@x", "c2"], "sorted by age");
    }

    /// Seat provenance sidecars round-trip beside snapshots, attach to the existing
    /// holder on unchanged saves, stay absent for unattributed maps, and are deleted
    /// when a snapshot is superseded or pruned (#349).
    #[test]
    fn seats_sidecars_round_trip_attach_and_clean_up_on_merge_or_prune() {
        use crate::provenance::{Provenance, Seat};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Round-trip & merge-window supersede cleanup.
        let a = tmp.path().join("a.txt");
        record_in(root, &a, b"one\ntwo\n", 1_000).unwrap();
        let mut seats = Provenance::new();
        seats.record(0..1, Seat::Navigator);
        seats.record(1..2, Seat::Peer(String::from("ada")));
        record_seats_in(root, &a, 1_000, &seats).unwrap();
        let back = seats_for(root, &a, 1_000).expect("the record is read back");
        assert_eq!(back.seat(0), Some(&Seat::Navigator));
        assert_eq!(back.seat(1), Some(&Seat::Peer(String::from("ada"))));
        assert_eq!(back.seat(2), None);
        assert!(seats_for(root, &a, 2_000).is_none());

        record_in(root, &a, b"v2\n", 5_000).unwrap();
        assert!(
            seats_for(root, &a, 1_000).is_none(),
            "the superseded snapshot's seats are gone"
        );

        // Identical save attaches seats to existing holder; empty provenance writes no sidecar.
        let attach = tmp.path().join("attach.txt");
        record_in(root, &attach, b"v1\n", 1_000).unwrap();
        let mut gen_seats = Provenance::new();
        gen_seats.record(0..1, Seat::Generated);
        record_with_seats_in(root, &attach, b"v1\n", 60_000, &gen_seats).unwrap();
        assert!(
            seats_for(root, &attach, 1_000).is_some(),
            "attached to the holder"
        );
        assert!(
            seats_for(root, &attach, 60_000).is_none(),
            "nothing at the skipped time"
        );

        let plain = tmp.path().join("plain.txt");
        record_with_seats_in(root, &plain, b"plain\n", 1_000, &Provenance::new()).unwrap();
        let sidecars = std::fs::read_dir(dir_for(root, &plain))
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some(SEATS_EXT))
            .count();
        assert_eq!(sidecars, 0, "an unattributed map writes no sidecar");

        // Pruning beyond the cap removes the evicted snapshot's sidecar and keeps the newest.
        let pruned = tmp.path().join("pruned.txt");
        let mut me = Provenance::new();
        me.record(0..1, Seat::Me);
        for n in 0..=MAX_SNAPSHOTS_PER_FILE as u64 {
            let millis = 60_000 * (n + 1);
            record_in(root, &pruned, format!("v{n}\n").as_bytes(), millis).unwrap();
            record_seats_in(root, &pruned, millis, &me).unwrap();
        }
        assert!(
            seats_for(root, &pruned, 60_000).is_none(),
            "the evicted first snapshot's seats are gone"
        );
        let newest = 60_000 * (MAX_SNAPSHOTS_PER_FILE as u64 + 1);
        assert!(
            seats_for(root, &pruned, newest).is_some(),
            "the newest keeps its seats"
        );
    }

    fn snap_millis(root: &Path, f: &Path) -> Vec<u64> {
        entries_in(root, f).iter().map(|s| s.millis).collect()
    }

    /// `move_path` carries a renamed file's snapshots and sidecars, moves whole folders
    /// recursively, merges conflicting target history with target precedence, and leaves
    /// unrelated files untouched (#1246).
    #[test]
    fn move_path_transfers_files_folders_merges_conflicts_and_isolates_siblings() {
        let hist = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();

        // Untouched sibling and no-op move of a path with no history.
        let other = work.path().join("c.txt");
        record_in(hist.path(), &other, b"c", 1_000).unwrap();
        let (ghost_old, ghost_new) = (work.path().join("ghost1"), work.path().join("ghost2"));
        std::fs::write(&ghost_new, b"x").unwrap();
        move_path(hist.path(), &ghost_old, &ghost_new);
        assert_eq!(snap_millis(hist.path(), &other), [1_000]);
        assert!(entries_in(hist.path(), &ghost_new).is_empty());

        // File rename carries snapshots and `.keep` sidecar.
        let (old, new) = (
            work.path().join("notes.txt"),
            work.path().join("journal.txt"),
        );
        std::fs::write(&new, b"v3").unwrap();
        record_in(hist.path(), &old, b"v1", 1_000).unwrap();
        record_kept_in(hist.path(), &old, b"v2", 60_000).unwrap();
        move_path(hist.path(), &old, &new);
        assert_eq!(snap_millis(hist.path(), &new), [60_000, 1_000]);
        assert!(
            is_kept(&dir_for(hist.path(), &new), 60_000),
            "sidecars travel too"
        );
        assert!(entries_in(hist.path(), &old).is_empty());

        // Folder move carries every nested file.
        let (old_dir, new_dir) = (work.path().join("docs"), work.path().join("notes"));
        std::fs::create_dir_all(new_dir.join("deep")).unwrap();
        std::fs::write(new_dir.join("a.md"), b"a").unwrap();
        std::fs::write(new_dir.join("deep").join("b.md"), b"b").unwrap();
        record_in(hist.path(), &old_dir.join("a.md"), b"a0", 1_000).unwrap();
        record_in(
            hist.path(),
            &old_dir.join("deep").join("b.md"),
            b"b0",
            2_000,
        )
        .unwrap();
        move_path(hist.path(), &old_dir, &new_dir);
        assert_eq!(snap_millis(hist.path(), &new_dir.join("a.md")), [1_000]);
        assert_eq!(
            snap_millis(hist.path(), &new_dir.join("deep").join("b.md")),
            [2_000]
        );
        assert!(entries_in(hist.path(), &old_dir.join("a.md")).is_empty());

        // Merge into existing target history: on same-ms clash the target wins, sidecars and all.
        let (src, dst) = (work.path().join("a.txt"), work.path().join("b.txt"));
        std::fs::write(&dst, b"x").unwrap();
        record_in(hist.path(), &src, b"old-1", 1_000).unwrap();
        record_kept_in(hist.path(), &src, b"old-clash", 50_000).unwrap();
        record_in(hist.path(), &dst, b"new-clash", 50_000).unwrap();
        move_path(hist.path(), &src, &dst);
        assert_eq!(snap_millis(hist.path(), &dst), [50_000, 1_000]);
        let clash = snapshot_file_in(hist.path(), &dst, 50_000).unwrap();
        assert_eq!(std::fs::read(clash).unwrap(), b"new-clash");
        assert!(
            !is_kept(&dir_for(hist.path(), &dst), 50_000),
            "the losing snapshot's sidecar does not attach to the winner"
        );
        assert!(entries_in(hist.path(), &src).is_empty());
        assert_eq!(snap_millis(hist.path(), &other), [1_000]);
    }

    /// #983: a labelled checkpoint records a fresh kept snapshot even when an
    /// older unlabelled save held identical bytes, and surfaces its label in
    /// TIMELINE rows instead of the generic `"Local snapshot"`.
    #[test]
    fn kept_labeled_snapshot_surfaces_in_timeline_and_is_not_coalesced_with_unlabeled_save() {
        let hist = tempfile::tempdir().unwrap();
        let f = Path::new("/work/app.py");
        record_in(hist.path(), f, b"def foo(x):\n", 1_000).unwrap();
        let snap_ms = record_kept_labeled_in(
            hist.path(),
            f,
            b"def foo(x):\n",
            3_601_000,
            "Before Replace All",
        )
        .unwrap();
        assert_eq!(snap_ms, 3_601_000);
        let snaps = entries_in(hist.path(), f);
        assert_eq!(snaps.len(), 2);
        let rows = to_timeline_entries(&snaps, 3_601_500);
        assert_eq!(rows[0].summary, "Before Replace All");
        assert_eq!(rows[0].age_secs, 0);
        assert_eq!(rows[1].summary, "Local snapshot");
    }

    /// #983: checkpoints written under a canonical target are visible through
    /// symlink aliases, while legacy snapshots previously saved under the
    /// literal alias path stay readable and are never shadowed at the same ms.
    #[cfg(unix)]
    #[test]
    fn symlink_aliases_share_canonical_history_and_preserve_legacy_alias_snapshots() {
        use crate::provenance::{Provenance, Seat};
        use std::os::unix::fs::symlink;

        let hist = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let real = work.path().join("real.py");
        let alias = work.path().join("alias.py");
        std::fs::write(&real, b"v1\n").unwrap();
        symlink(&real, &alias).unwrap();

        // Simulate legacy pre-fix history stored under the literal symlink path.
        let legacy_dir = hist.path().join(key_for(&alias));
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join("1000.snap"), b"legacy\n").unwrap();
        let mut legacy_seats = Provenance::new();
        legacy_seats.record(0..1, Seat::Navigator);
        std::fs::write(
            seats_path(&legacy_dir, 1_000),
            serde_json::to_vec(&legacy_seats).unwrap(),
        )
        .unwrap();

        // A checkpoint written under the canonical target at a later instant
        // is visible through the alias alongside the legacy entry.
        let canonical_target = real.canonicalize().unwrap();
        let snap_ms = record_kept_labeled_in(
            hist.path(),
            &canonical_target,
            b"v1\n",
            2_000,
            "Before Replace All: v1 -> v2",
        )
        .unwrap();
        assert_eq!(snap_ms, 2_000);

        // Recording through the alias at the exact legacy timestamp advances
        // instead of shadowing the legacy entry.
        let bumped = record_impl(
            hist.path(),
            &alias,
            &canonical_target,
            b"v2\n",
            1_000,
            true,
            Some("Before Replace All: v2 -> v3"),
        )
        .unwrap();
        assert_eq!(bumped, 1_001);

        let snaps = entries_in(hist.path(), &alias);
        let millis: Vec<u64> = snaps.iter().map(|s| s.millis).collect();
        assert_eq!(millis, [2_000, 1_001, 1_000]);
        let rows = to_timeline_entries(&snaps, 3_000);
        assert_eq!(rows[0].summary, "Before Replace All: v1 -> v2");
        assert_eq!(rows[1].summary, "Before Replace All: v2 -> v3");
        assert_eq!(rows[2].summary, "Local snapshot");

        assert_eq!(
            std::fs::read(snapshot_file_in(hist.path(), &alias, 2_000).unwrap()).unwrap(),
            b"v1\n"
        );
        assert_eq!(
            std::fs::read(snapshot_file_in(hist.path(), &alias, 1_000).unwrap()).unwrap(),
            b"legacy\n"
        );
        assert_eq!(
            seats_for(hist.path(), &alias, 1_000).unwrap().seat(0),
            Some(&Seat::Navigator)
        );
        // If a canonical snapshot exists at a timestamp with NO `.seats`
        // sidecar, `seats_for` must read only from that canonical store and
        // never borrow a same-ms legacy alias sidecar (#983).
        let canon_dir = raw_dir_for(hist.path(), &canonical_target);
        std::fs::write(canon_dir.join("1500.snap"), b"canon\n").unwrap();
        std::fs::write(
            seats_path(&legacy_dir, 1_500),
            serde_json::to_vec(&legacy_seats).unwrap(),
        )
        .unwrap();
        assert!(
            seats_for(hist.path(), &alias, 1_500).is_none(),
            "canonical snapshot without seats must not borrow legacy alias seats"
        );

        // #983: renaming a retargeted symlink keeps its legacy alias history
        // on the new link path instead of merging it into the new target's
        // canonical store.
        let other = work.path().join("other.py");
        std::fs::write(&other, b"other\n").unwrap();
        let renamed_link = work.path().join("renamed_alias.py");
        std::fs::remove_file(&alias).unwrap();
        symlink(&other, &renamed_link).unwrap();
        move_path(hist.path(), &alias, &renamed_link);
        assert!(
            entries_in(hist.path(), &other).is_empty(),
            "legacy symlink snapshots must not leak into the new target's canonical store"
        );
        assert_eq!(
            snap_millis(hist.path(), &renamed_link),
            [1_000],
            "legacy symlink snapshots travel with the link's own alias store"
        );
    }

    /// #983: even when the wall clock jumps backward behind 50 newer snapshots,
    /// a newly recorded checkpoint survives retention pruning instead of being
    /// immediately evicted while returning Ok.
    #[test]
    fn checkpoint_survives_retention_when_clock_moves_backward() {
        let hist = tempfile::tempdir().unwrap();
        let f = Path::new("/work/clock_skew.py");
        for i in 0..MAX_SNAPSHOTS_PER_FILE as u64 {
            let ms = 1_000_000 + i * 60_000;
            record_in(hist.path(), f, format!("future-{i}").as_bytes(), ms).unwrap();
        }
        let skew_ms = record_kept_labeled_in(
            hist.path(),
            f,
            b"before replace\n",
            5_000,
            "Before Replace All: a -> b",
        )
        .unwrap();
        assert_eq!(skew_ms, 5_000);
        let snap = snapshot_file_in(hist.path(), f, skew_ms)
            .expect("newly written checkpoint must survive pruning");
        assert_eq!(std::fs::read(snap).unwrap(), b"before replace\n");
        assert_eq!(entries_in(hist.path(), f).len(), MAX_SNAPSHOTS_PER_FILE);
    }

    /// #983: recording waits for whoever else is recording, so a save's worker
    /// can't delete the snapshot a checkpoint is being kept as.
    #[test]
    fn recording_waits_for_the_lock_on_the_stores() {
        let hist = tempfile::tempdir().unwrap();
        let f = Path::new("/work/busy.py");
        let held = lock_stores(hist.path()).unwrap();
        let root = hist.path().to_owned();
        let saver = std::thread::spawn(move || record_in(&root, f, b"b\n", 1_000));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(entries_in(hist.path(), f).is_empty());
        drop(held);
        saver.join().unwrap().unwrap();
        assert_eq!(snap_millis(hist.path(), f), [1_000]);

        // Saves and checkpoints of one instant, over and over: every
        // checkpoint outlives them.
        for round in 0..40u64 {
            let millis = 10_000_000 * (round + 1);
            let root = hist.path().to_owned();
            let saver = std::thread::spawn(move || {
                record_in(&root, f, format!("save {round}\n").as_bytes(), millis + 1).unwrap();
            });
            let kept = format!("checkpoint {round}\n");
            let at =
                record_kept_labeled_in(hist.path(), f, kept.as_bytes(), millis, "Kept").unwrap();
            saver.join().unwrap();
            let snap = snapshot_file_in(hist.path(), f, at).expect("the checkpoint");
            assert_eq!(std::fs::read(snap).unwrap(), kept.as_bytes());
        }
    }

    /// #983: with the clock set back, a save at the very time of a checkpoint
    /// goes beside it and leaves its text and label alone.
    #[test]
    fn a_save_at_the_time_of_an_older_checkpoint_leaves_it_whole() {
        let hist = tempfile::tempdir().unwrap();
        let f = Path::new("/work/back.py");
        record_kept_labeled_in(hist.path(), f, b"kept\n", 1_000, "Before").unwrap();
        record_in(hist.path(), f, b"later\n", 100_000).unwrap();
        record_in(hist.path(), f, b"now\n", 1_000).unwrap();
        assert_eq!(snap_millis(hist.path(), f), [100_000, 1_001, 1_000]);
        let kept = snapshot_file_in(hist.path(), f, 1_000).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"kept\n");
        assert_eq!(label_for_snapshot(&kept).as_deref(), Some("Before"));
    }

    /// #983: a TIMELINE row leads to the snapshot it was made from, also once
    /// another file is behind the path and has a snapshot from the same time.
    #[test]
    fn a_timeline_row_keeps_the_store_it_was_listed_from() {
        let hist = tempfile::tempdir().unwrap();
        let (a, b) = (Path::new("/work/a.py"), Path::new("/work/b.py"));
        record_in(hist.path(), a, b"a\n", 1_000).unwrap();
        record_in(hist.path(), b, b"b\n", 1_000).unwrap();
        let row = |f| {
            to_timeline_entries(&entries_in(hist.path(), f), 2_000)[0]
                .short_hash
                .clone()
        };
        for (f, held) in [(a, b"a\n"), (b, b"b\n")] {
            assert_eq!(snapshot_millis(&row(f)), Some(1_000));
            let snap = snapshot_file_of_row(hist.path(), &row(f)).unwrap().unwrap();
            assert_eq!(&std::fs::read(snap).unwrap(), held);
        }
        std::fs::remove_dir_all(dir_for(hist.path(), a)).unwrap();
        assert_eq!(
            snapshot_file_of_row(hist.path(), &format!("local:1000@{}", key_for(a))),
            Some(None)
        );
        assert_eq!(snapshot_file_of_row(hist.path(), "local:1000"), None);
        assert_eq!(snapshot_file_of_row(hist.path(), "local:1000@../x"), None);
    }

    /// #983: legacy history kept under a link's name may be of other files the
    /// link led to, so it follows a move within linked folders and never joins
    /// the canonical store of a file moved out of one.
    #[cfg(unix)]
    #[test]
    fn history_kept_under_a_link_never_joins_a_canonical_store() {
        let hist = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let work = work.path().canonicalize().unwrap();
        let (real, link) = (work.join("real"), work.join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        for (name, to, moved) in [("within", &link, true), ("out", &work, false)] {
            let (old, new) = (link.join(name), to.join("moved"));
            let store = raw_dir_for(hist.path(), &old);
            std::fs::create_dir_all(&store).unwrap();
            std::fs::write(store.join("1000.snap"), b"v1\n").unwrap();
            std::fs::write(&new, b"v1\n").unwrap();
            move_path(hist.path(), &old, &new);
            let expected: &[u64] = if moved { &[1_000] } else { &[] };
            assert_eq!(snap_millis(hist.path(), &new), expected, "{name}");
            assert_eq!(store.exists(), !moved, "{name}");
        }
    }
}

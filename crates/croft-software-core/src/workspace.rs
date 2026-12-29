//! The workspace's root-folder set (multi-root Phase 1a, #143).
//!
//! croft historically held ONE workspace root as a bare `PathBuf` threaded
//! through every subsystem. Multi-root workspaces (VS Code's ordered
//! "workspace folders") need the set to be a first-class value with two
//! distinct questions answered explicitly:
//!
//! - [`WorkspaceRoots::primary`] — the FIRST root: the launch identity.
//!   Session sockets, the collab relay, pair records, and the window title
//!   stay keyed on it (the drop-relay precedent in `remote.rs`: identity
//!   follows the launch argument, never the mutable folder set).
//! - [`WorkspaceRoots::owning_root`] — which root contains a given file:
//!   the longest-prefix match, the base every per-root subsystem (watcher,
//!   git worker, Cmd+P index, label rule) resolves against once more than
//!   one root exists.
//!
//! The set is never empty: croft always opens SOMETHING, and "no folder"
//! has no meaning anywhere in the app, so the type makes the invariant
//! unrepresentable instead of sprinkling `Option` through ~40 call sites.

use std::path::{Path, PathBuf};

/// An ordered, never-empty set of workspace root folders. Order is the
/// user's: the first entry is the primary root, later entries render (and
/// resolve) in the order they were added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRoots {
    roots: Vec<PathBuf>,
}

impl WorkspaceRoots {
    /// The single-root workspace every croft session starts as.
    pub fn single(root: PathBuf) -> Self {
        Self { roots: vec![root] }
    }

    /// The first root: the workspace's launch identity, and — while the
    /// set holds one entry — exactly what `workspace_root` meant before
    /// this type existed.
    pub fn primary(&self) -> &Path {
        &self.roots[0]
    }

    /// The root that owns `path`, by LONGEST prefix match — with nested
    /// roots (a repo and a crate inside it both added), the deeper root
    /// wins, matching VS Code's resolution for overlapping folders. `None`
    /// for a path outside every root (out-of-root files keep their
    /// existing behavior: absolute-path display, no per-root features).
    pub fn owning_root(&self, path: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .filter(|r| path.starts_with(r))
            .max_by_key(|r| r.components().count())
            .map(PathBuf::as_path)
    }

    /// Replace the whole set with one root: what a single-root re-root
    /// (Make Root, the zoxide jump, post-clone) means today. Once
    /// add/remove-folder exists this stays the semantic for those
    /// gestures — they change what the window IS, not the folder list.
    pub fn replace_primary(&mut self, root: PathBuf) {
        self.roots = vec![root];
    }

    /// Append `root` to the folder set (Add Folder to Workspace, #147).
    /// A root already present is a no-op; returns whether the set grew.
    pub fn add(&mut self, root: PathBuf) -> bool {
        if self.roots.contains(&root) {
            return false;
        }
        self.roots.push(root);
        true
    }

    /// Drop `root` from the set (Remove Folder from Workspace, #147).
    /// The PRIMARY root is refused — it is the launch identity everything
    /// session-shaped is keyed on; changing it is `replace_primary`'s
    /// job (a re-root), never a removal. Returns whether the set shrank.
    pub fn remove(&mut self, root: &Path) -> bool {
        if self.primary() == root {
            return false;
        }
        let before = self.roots.len();
        self.roots.retain(|r| r != root);
        self.roots.len() < before
    }

    /// Every root in user order; the first is always the primary.
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(PathBuf::as_path)
    }

    /// More than one folder: the point where the multi-root label rule
    /// (root-name prefixes) and per-root fan-outs engage.
    pub fn is_multi(&self) -> bool {
        self.roots.len() > 1
    }

    /// Borrow the ordered slice of workspace root paths.
    pub fn as_slice(&self) -> &[PathBuf] {
        &self.roots
    }
}

/// Display labels for a root set, disambiguated: the folder name alone
/// when unique; colliding names gain their parent (`api (work)` vs
/// `api (archive)`), and a still-colliding pair falls back to the full
/// path — so Quick Open / search prefixes never render two different
/// roots identically (#148 review).
pub fn root_display_labels(roots: &[PathBuf]) -> Vec<String> {
    let names: Vec<String> = roots
        .iter()
        .map(|r| {
            r.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| r.display().to_string())
        })
        .collect();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if names.iter().filter(|n| *n == name).count() == 1 {
                return name.clone();
            }
            let with_parent = |idx: usize| {
                roots[idx]
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|s| format!("{} ({})", names[idx], s.to_string_lossy()))
            };
            let mine = with_parent(i);
            let unique = mine.as_ref().is_some_and(|label| {
                names
                    .iter()
                    .enumerate()
                    .filter(|(j, n)| *j != i && *n == name)
                    .all(|(j, _)| with_parent(j).as_ref() != Some(label))
            });
            match mine {
                Some(label) if unique => label,
                _ => roots[i].display().to_string(),
            }
        })
        .collect()
}

/// The persisted folder-set store (#153): `~/.config/croft/
/// workspace_folders.json`, a map from the PRIMARY root's display path to
/// its secondary folders — the `terminal_session.rs` model exactly. An
/// empty list prunes its key, so plain single-folder workspaces never
/// grow the file.
pub fn folders_store_path() -> PathBuf {
    crate::paths::config_dir().join("workspace_folders.json")
}

/// Load the whole map for READING: a missing file is an empty map (the
/// normal first-run state); any other failure also reads empty, since a
/// read-only consumer can do nothing better.
pub fn load_folders(path: &Path) -> std::collections::HashMap<String, Vec<PathBuf>> {
    load_folders_checked(path).unwrap_or_default()
}

/// Load for WRITING: a missing file is `Ok(empty)`, but an unreadable or
/// unparsable one is an error — the read-modify-write in
/// [`save_folders_for_root`] must never treat a corrupt store as empty
/// and silently replace every other workspace's saved arrangement with
/// just the current one (#156 review).
fn load_folders_checked(
    path: &Path,
) -> Result<std::collections::HashMap<String, Vec<PathBuf>>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Read-modify-write one primary root's secondary-folder list; an empty
/// list removes the key. Runs under [`update_json_store`]'s exclusive
/// lock: refuses a store it cannot parse and writes atomically.
pub fn save_folders_for_root(
    path: &Path,
    primary: &str,
    folders: Vec<PathBuf>,
) -> Result<(), String> {
    update_json_store::<Vec<PathBuf>, _>(path, |map| {
        if folders.is_empty() {
            map.remove(primary);
        } else {
            map.insert(primary.to_string(), folders.clone());
        }
    })
}

/// Add `add` to one primary root's secondary-folder list and take `remove`
/// out, keeping every other entry another window or an earlier run saved.
/// Nothing to change writes nothing. `remove` worked out from an earlier
/// read of the list, given as `read`, is skipped when the list has changed
/// since.
pub fn change_folders_for_root(
    path: &Path,
    primary: &str,
    add: &[PathBuf],
    remove: &[PathBuf],
    read: Option<&[PathBuf]>,
) -> Result<(), String> {
    if add.is_empty() && remove.is_empty() {
        return Ok(());
    }
    update_json_store::<Vec<PathBuf>, _>(path, |map| {
        let folders = map.entry(primary.to_string()).or_default();
        if read.is_none_or(|read| read == folders.as_slice()) {
            folders.retain(|folder| !remove.contains(folder));
        }
        for folder in add {
            if !folders.contains(folder) {
                folders.push(folder.clone());
            }
        }
        if folders.is_empty() {
            map.remove(primary);
        }
    })
}

/// The shared read-modify-write for croft's per-workspace JSON stores
/// (`workspace_folders.json`, `terminal_sessions.json`): the whole
/// load→mutate→rename transaction holds an exclusive lock on a sibling
/// `.lock` file, so two croft windows saving concurrently serialize
/// instead of overwriting each other's keys (#158 review); the write
/// lands through a per-process-unique temp file renamed into place; a
/// store that exists but cannot be read or parsed refuses the update
/// and keeps its bytes, while a missing store is the normal first run.
pub fn update_json_store<V, F>(path: &Path, mutate: F) -> Result<(), String>
where
    V: serde::Serialize + serde::de::DeserializeOwned,
    F: FnOnce(&mut std::collections::HashMap<String, V>),
{
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let lock_path = path.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("open {}: {e}", lock_path.display()))?;
    lock.lock()
        .map_err(|e| format!("lock {}: {e}", lock_path.display()))?;
    // Held to end of scope; unlock on drop covers every early return.
    let mut map: std::collections::HashMap<String, V> = match std::fs::read_to_string(path) {
        Ok(raw) => {
            serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    mutate(&mut map);
    let json = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    // Owner-only: these stores hold per-workspace state, the terminal one a
    // transcript of each pane's last lines, and a plain write left them at
    // the umask's 0644 for any other user to read.
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        // Created fresh (O_EXCL), never opened through a symlink someone
        // planted at the temp name.
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(json.as_bytes())
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write {}: {e}", tmp.display())
    })?;
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

/// The definition explicitly opened from a `.code-workspace` file.
/// The first folder is the primary root, even in a single-folder file.
#[derive(Debug, Clone)]
pub struct WorkspaceFile {
    pub path: PathBuf,
    pub folders: Vec<PathBuf>,
    /// Explicit folder labels keyed by resolved path, independent of
    /// missing, duplicate or subsequently removed folders.
    pub names: std::collections::BTreeMap<PathBuf, String>,
    /// The workspace-level launch.json object, with inputs and compounds.
    pub launch: Option<serde_json::Value>,
}

/// Return just the resolved folder list, in file order (#163).
#[cfg(any(test, feature = "test-hooks"))]
pub fn parse_workspace_file(path: &Path) -> Result<Vec<PathBuf>, String> {
    read_workspace_file(path).map(|w| w.folders)
}

/// Read a JSONC workspace. Resolve folder paths against its directory
/// and retain their names and the launch block for the debugger (#1425).
/// An empty folder list is invalid. Settings and tasks remain separate.
pub fn read_workspace_file(path: &Path) -> Result<WorkspaceFile, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    // `crate::jsonc::strip_jsonc` walks CHARS. The copy that used to live
    // here walked BYTES and rebuilt every multi-byte character as mojibake,
    // so a workspace folder named "Caf\u{e9} Noir" arrived as "CafÃ© Noir"
    // with no error anywhere: the JSON still parsed (#396).
    //
    // The two treat comments, trailing commas and string literals alike, so
    // the swap changes what happens to non-ASCII input and nothing else.
    let stripped = crate::jsonc::strip_jsonc(&raw);
    let v: serde_json::Value =
        serde_json::from_str(&stripped).map_err(|e| format!("parse {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let folders = v
        .get("folders")
        .and_then(|f| f.as_array())
        .ok_or_else(|| format!("{}: no folders array", path.display()))?;
    let mut out = Vec::new();
    let mut names = std::collections::BTreeMap::new();
    for f in folders {
        // An entry without a string `path` is a malformed FILE, not a
        // skippable row: silently dropping it would open a partial
        // workspace that looks complete (#164 review).
        let p = f
            .get("path")
            .and_then(|p| p.as_str())
            .ok_or_else(|| format!("{}: folder entry without a path", path.display()))?;
        let root = resolve_folder(base, p);
        if let Some(name) = f
            .get("name")
            .and_then(|n| n.as_str())
            .filter(|n| !n.trim().is_empty())
        {
            names
                .entry(root.clone())
                .or_insert_with(|| name.to_string());
        }
        out.push(root);
    }
    if out.is_empty() {
        return Err(format!("{}: no folders", path.display()));
    }
    Ok(WorkspaceFile {
        path: path.to_path_buf(),
        folders: out,
        names,
        launch: v.get("launch").filter(|v| v.is_object()).cloned(),
    })
}

/// A `folders[].path` as it opens: against the workspace file's directory
/// `base` unless absolute, canonicalised when it exists.
fn resolve_folder(base: &Path, p: &str) -> PathBuf {
    let p = Path::new(p);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    abs.canonicalize().unwrap_or(abs)
}

/// Write the folder set as a `.code-workspace` (#163), or update the one
/// already at `path`, as [`workspace_file_update`] says. A file that
/// already lists exactly these folders is not touched.
pub fn write_workspace_file(path: &Path, folders: &[PathBuf]) -> Result<(), String> {
    let Some(text) = workspace_file_update(path, folders)? else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The text that makes the `.code-workspace` at `path` list `folders`, or
/// `None` when it already does.
///
/// A new file names each folder relative to the file's directory where
/// possible (VS Code's recommendation, so the file survives being moved
/// with its folders), absolute otherwise.
///
/// An existing file is usually a team's committed one (#1012), so only its
/// `folders` array changes, edited in place by [`crate::jsonc_edit`]: its
/// settings, launch and task configs, recommended extensions and comments
/// stay as written, and a folder it already lists keeps its entry, `name`
/// and path spelling included, and its place: new folders go after the
/// listed ones, whatever order `folders` has. Rebuilt from scratch, the file lost all of
/// that. A file that is not a JSONC object, or cannot be edited in place,
/// is an error rather than replaced.
pub fn workspace_file_update(path: &Path, folders: &[PathBuf]) -> Result<Option<String>, String> {
    use serde_json::Value;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let left = |why: &str| format!("{} {why}; it was left as it is", path.display());
    let mut doc = match &existing {
        Some(text) => serde_json::from_str::<Value>(&crate::jsonc::strip_jsonc(text))
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| left("is not a workspace file"))?,
        None => serde_json::json!({}),
    };
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let base_canon = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let listed = doc
        .get("folders")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let want: Vec<PathBuf> = folders
        .iter()
        .map(|f| f.canonicalize().unwrap_or_else(|_| f.clone()))
        .collect();
    let names = |e: &Value, w: &Path| {
        e.get("path")
            .and_then(Value::as_str)
            .is_some_and(|p| resolve_folder(base, p) == w)
    };
    // Entries the file already has keep its order, and new folders follow
    // them: the array editor keeps the text only of entries left in place,
    // so one moved would lose the comments inside it.
    let mut placed = vec![false; want.len()];
    let mut entries = Vec::new();
    for e in &listed {
        if let Some(i) = want.iter().position(|w| names(e, w))
            && !placed[i]
        {
            placed[i] = true;
            entries.push(e.clone());
        }
    }
    for (f, _) in folders.iter().zip(&placed).filter(|(_, placed)| !**placed) {
        entries.push(serde_json::json!({ "path": relative_to_base(base, &base_canon, f) }));
    }
    doc["folders"] = Value::Array(entries);
    let Some(text) = existing else {
        return serde_json::to_string_pretty(&doc)
            .map(Some)
            .map_err(|e| e.to_string());
    };
    let updated =
        crate::jsonc_edit::update(&text, &doc).ok_or_else(|| left("cannot be edited in place"))?;
    Ok((updated != text).then_some(updated))
}

/// One folder's entry for the workspace file: relative to the file's own
/// directory when the two really are related, absolute when they are not.
///
/// Tries the caller's spelling first, so a folder the user deliberately
/// added through a symlink (`~/work` → `~/projects/alpha`) is persisted as
/// they named it — this file is shareable, and resolving the link would
/// bake in a target the user never typed and cannot recover from the file.
/// Only when that spelling shares no useful prefix does it retry through
/// canonical forms, which is what rescues the case where the two name one
/// directory differently (macOS hands croft `/var/…` for `/private/var/…`).
/// A folder that does not exist on disk cannot be canonicalised and simply
/// keeps the first answer.
fn relative_to_base(base: &Path, base_canon: &Path, target: &Path) -> String {
    let direct = relative_or_absolute(base, target);
    let target_canon = target.canonicalize().ok();
    if !Path::new(&direct).is_absolute() {
        // A `..` walk is resolved by the OS AFTER following any symlink in
        // `base`: from `~/link/ws` (link -> /data/x), `../../other` opens
        // `/data/other`, not `~/other`. Keep the spelling only when it
        // reopens the same directory; otherwise save the folder absolute.
        let reopens = match &target_canon {
            Some(want) => base.join(&direct).canonicalize().ok().as_ref() == Some(want),
            // A folder not on disk cannot be checked; keep its spelling.
            None => true,
        };
        return if reopens {
            direct
        } else {
            target.display().to_string()
        };
    }
    let Some(target_canon) = target_canon else {
        return direct;
    };
    let via_canon = relative_or_absolute(base_canon, &target_canon);
    if Path::new(&via_canon).is_absolute() {
        // Genuinely unrelated (different mount points): keep the caller's
        // spelling rather than swapping in a resolved one for no gain.
        return direct;
    }
    via_canon
}

/// `target` relative to `base` with `..` steps where they help (the
/// file's own directory becomes `.`), or the absolute path when the two
/// share no useful prefix (different mount points, or a walk that would
/// be all `..`): VS Code's recommendation is relative folders so a
/// workspace file survives moving with its folders.
fn relative_or_absolute(base: &Path, target: &Path) -> String {
    let base: Vec<_> = base.components().collect();
    let tgt: Vec<_> = target.components().collect();
    let common = base
        .iter()
        .zip(tgt.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if common <= 1 {
        // Only the root (or nothing) shared: relative would be noise.
        return target.display().to_string();
    }
    let ups = base.len() - common;
    let mut out = PathBuf::new();
    for _ in 0..ups {
        out.push("..");
    }
    for c in &tgt[common..] {
        out.push(c.as_os_str());
    }
    if out.as_os_str().is_empty() {
        return String::from(".");
    }
    out.display().to_string()
}

/// True when `path` names a VS Code workspace file.
pub fn is_workspace_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "code-workspace")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `WorkspaceRoots` mutations (`single`, `add`, `remove`, `replace_primary`),
    /// longest-prefix component-wise `owning_root`, and `root_display_labels`
    /// collision disambiguation (#143, #147, #148).
    #[test]
    fn workspace_roots_mutations_ownership_and_labels() {
        let mut ws = WorkspaceRoots::single(PathBuf::from("/w/a"));
        assert_eq!(ws.primary(), Path::new("/w/a"));
        assert_eq!(ws.roots, [PathBuf::from("/w/a")]);

        assert!(ws.add(PathBuf::from("/w/b")), "a new folder grows the set");
        assert!(!ws.add(PathBuf::from("/w/b")), "adding it again is a no-op");
        assert!(ws.is_multi());
        assert_eq!(
            ws.iter().collect::<Vec<_>>(),
            [Path::new("/w/a"), Path::new("/w/b")]
        );
        assert!(
            !ws.remove(Path::new("/w/a")),
            "the primary root is the launch identity; removal is refused"
        );
        assert!(ws.remove(Path::new("/w/b")), "a secondary root removes");
        assert!(!ws.is_multi());
        assert_eq!(ws.primary(), Path::new("/w/a"));

        ws.add(PathBuf::from("/w/b"));
        ws.replace_primary(PathBuf::from("/w/c"));
        assert_eq!(ws.primary(), Path::new("/w/c"));
        assert_eq!(
            ws.roots,
            [PathBuf::from("/w/c")],
            "a re-root collapses the set to the new primary"
        );

        let mut nested = WorkspaceRoots::single(PathBuf::from("/w/repo"));
        nested.add(PathBuf::from("/w/repo/crates/foo"));
        assert_eq!(
            nested.owning_root(Path::new("/w/repo/crates/foo/src/lib.rs")),
            Some(Path::new("/w/repo/crates/foo")),
            "with nested roots the deeper root owns the file"
        );
        assert_eq!(
            nested.owning_root(Path::new("/w/repo/README.md")),
            Some(Path::new("/w/repo")),
        );
        assert_eq!(
            nested.owning_root(Path::new("/elsewhere/x.rs")),
            None,
            "a path outside every root belongs to none"
        );
        assert_eq!(
            nested.owning_root(Path::new("/w/repo2/x.rs")),
            None,
            "prefix matching is component-wise, never textual"
        );

        let roots = [
            PathBuf::from("/work/api"),
            PathBuf::from("/archive/api"),
            PathBuf::from("/work/web"),
        ];
        assert_eq!(
            root_display_labels(&roots),
            ["api (work)", "api (archive)", "web"],
            "colliding folder names gain their parent; unique ones stay bare"
        );
        let twins = [PathBuf::from("/x/api"), PathBuf::from("/y/x/api")];
        let labels = root_display_labels(&twins);
        assert_ne!(
            labels[0], labels[1],
            "still-colliding parent names fall back to distinct full paths: {labels:?}"
        );
    }

    /// `.code-workspace` writing and parsing round-trips relative/`.`/`..`
    /// paths, missing folders, JSONC comments/trailing commas, non-ASCII paths
    /// (#163, #164, #396), and rejects malformed or pathless entries.
    #[test]
    fn workspace_file_round_trip_jsonc_unicode_and_missing_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("alpha");
        let b = tmp.path().join("beta");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let a_canon = a.canonicalize().unwrap();
        let b_canon = b.canonicalize().unwrap();

        let file = tmp.path().join("proj.code-workspace");
        write_workspace_file(&file, &[a.clone(), b.clone()]).unwrap();
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(
            raw.contains("\"alpha\"") && raw.contains("\"beta\""),
            "folders under the file's dir are written relative: {raw}"
        );
        assert_eq!(
            parse_workspace_file(&file).unwrap(),
            [a_canon.clone(), b_canon.clone()]
        );

        // File inside a folder relativises itself as `.` and its sibling via `..`.
        let inside = a.join("self.code-workspace");
        write_workspace_file(&inside, &[a_canon.clone(), b_canon.clone()]).unwrap();
        let raw2 = std::fs::read_to_string(&inside).unwrap();
        assert!(raw2.contains("\".\""), "own dir is '.': {raw2}");
        assert!(raw2.contains("../beta"), "sibling uses ..: {raw2}");
        assert_eq!(
            parse_workspace_file(&inside).unwrap(),
            [a_canon.clone(), b_canon.clone()]
        );

        // A folder not on disk cannot be canonicalised but still relativises.
        let base_canon = tmp.path().canonicalize().unwrap();
        let ghost_file = base_canon.join("ghost.code-workspace");
        write_workspace_file(&ghost_file, &[base_canon.join("ghost")]).unwrap();
        let ghost_raw = std::fs::read_to_string(&ghost_file).unwrap();
        assert!(
            ghost_raw.contains("\"ghost\""),
            "a missing folder still writes relative: {ghost_raw}"
        );

        // Line comments + absolute paths preserve file order.
        let commented = tmp.path().join("c.code-workspace");
        std::fs::write(
            &commented,
            format!(
                "{{\n  // the arrangement\n  \"folders\": [\n    {{ \"path\": \"{}\" }},\n    {{ \"path\": \"alpha\" }}\n  ]\n}}\n",
                b.display()
            ),
        )
        .unwrap();
        assert_eq!(
            parse_workspace_file(&commented).unwrap(),
            [b_canon.clone(), a_canon.clone()]
        );

        // Block comments and trailing commas parse (#164).
        let jsonc = tmp.path().join("jsonc.code-workspace");
        std::fs::write(
            &jsonc,
            "{\n  /* block\n     comment */\n  \"folders\": [\n    { \"path\": \"alpha\" }, // tail\n    { \"path\": \"beta\" },\n  ],\n}\n",
        )
        .unwrap();
        assert_eq!(parse_workspace_file(&jsonc).unwrap(), [a_canon, b_canon]);

        // Non-ASCII folder names survive JSONC stripping intact (#396).
        for name in [
            "caf\u{e9}",
            "\u{4e2d}\u{6587}",
            "\u{444}\u{430}\u{439}\u{43b}",
        ] {
            std::fs::create_dir_all(tmp.path().join(name)).unwrap();
        }
        let accents = tmp.path().join("accents.code-workspace");
        std::fs::write(
            &accents,
            "{\n  // a comment, so the stripper definitely runs\n  \"folders\": [\n    { \"path\": \"caf\u{e9}\" },\n    { \"path\": \"\u{4e2d}\u{6587}\" },\n    { \"path\": \"\u{444}\u{430}\u{439}\u{43b}\" },\n  ],\n}\n",
        )
        .unwrap();
        let names: Vec<String> = parse_workspace_file(&accents)
            .expect("a commented file with non-ASCII paths parses")
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "caf\u{e9}",
                "\u{4e2d}\u{6587}",
                "\u{444}\u{430}\u{439}\u{43b}"
            ],
            "non-ASCII folder names must arrive intact rather than as mojibake"
        );

        // Malformed JSON and entries without a string path reject the file.
        let bad = tmp.path().join("bad.code-workspace");
        std::fs::write(&bad, "{ nope").unwrap();
        assert!(parse_workspace_file(&bad).is_err());
        assert!(is_workspace_file(&bad));
        assert!(!is_workspace_file(Path::new("x.rs")));

        let mixed = tmp.path().join("mixed.code-workspace");
        std::fs::write(
            &mixed,
            "{ \"folders\": [ { \"path\": \"alpha\" }, { \"name\": \"nope\" } ] }",
        )
        .unwrap();
        assert!(
            parse_workspace_file(&mixed).is_err(),
            "an entry without a path rejects the whole file"
        );
    }

    /// Symlinked bases, deliberate folder symlinks, `..` walks out of a
    /// symlink, and uncanonicalised symlinked roots preserve the user's
    /// spelling when safe and always reopen the intended directory.
    #[cfg(unix)]
    #[test]
    fn workspace_file_symlink_relativisation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();

        // 1. A `..` walk through a symlinked base would climb out of the
        // target's parent, so `relative_to_base` falls back to reopening cleanly.
        let base_case = root.join("base_case");
        std::fs::create_dir_all(base_case.join("data/x/ws")).unwrap();
        std::fs::create_dir_all(base_case.join("other")).unwrap();
        std::os::unix::fs::symlink(base_case.join("data/x"), base_case.join("link")).unwrap();
        let base = base_case.join("link/ws");
        let saved = relative_to_base(
            &base,
            &base.canonicalize().unwrap(),
            &base_case.join("other"),
        );
        assert_eq!(
            base.join(&saved).canonicalize().unwrap(),
            base_case.join("other"),
            "saved as {saved}"
        );

        // 2. A deliberate folder symlink keeps the user's spelling, not target.
        let delib = root.join("delib");
        let alpha = delib.join("alpha");
        std::fs::create_dir_all(&alpha).unwrap();
        let work = delib.join("work");
        std::os::unix::fs::symlink(&alpha, &work).unwrap();
        let delib_file = delib.join("proj.code-workspace");
        write_workspace_file(&delib_file, std::slice::from_ref(&work)).unwrap();
        let raw = std::fs::read_to_string(&delib_file).unwrap();
        assert!(raw.contains("\"work\""), "user spelling persisted: {raw}");
        assert!(!raw.contains("\"alpha\""), "symlink not resolved: {raw}");

        // 3. A `..` walk from a symlinked dir must resolve beside the link's
        // target (`REAL`), never the same-named decoy beside the link itself.
        let walk = root.join("walk");
        let deep = walk.join("deep");
        std::fs::create_dir_all(deep.join("real")).unwrap();
        let shallow = walk.join("shallow");
        std::os::unix::fs::symlink(deep.join("real"), &shallow).unwrap();
        std::fs::create_dir(deep.join("sibling")).unwrap();
        std::fs::write(deep.join("sibling/REAL"), "x").unwrap();
        std::fs::create_dir(walk.join("sibling")).unwrap();
        std::fs::write(walk.join("sibling/DECOY"), "x").unwrap();
        let walk_file = shallow.join("w.code-workspace");
        write_workspace_file(&walk_file, &[shallow.join("..").join("sibling")]).unwrap();
        let parsed = parse_workspace_file(&walk_file).unwrap();
        assert!(
            parsed[0].join("REAL").exists(),
            "resolves beside link target: {parsed:?}"
        );
        assert!(
            !parsed[0].join("DECOY").exists(),
            "not decoy beside link itself: {parsed:?}"
        );

        // 4. An uncanonicalised symlinked root still relativises and round-trips.
        let uncanon = tmp.path().join("uncanon");
        let real = uncanon.join("real");
        let sub = real.join("alpha");
        std::fs::create_dir_all(&sub).unwrap();
        let link = uncanon.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let link_file = link.join("proj.code-workspace");
        write_workspace_file(&link_file, &[link.join("alpha")]).unwrap();
        let raw = std::fs::read_to_string(&link_file).unwrap();
        assert!(raw.contains("\"alpha\""), "relativises: {raw}");
        assert!(!raw.contains("/alpha\""), "not written absolute: {raw}");
        assert_eq!(
            parse_workspace_file(&link_file).unwrap(),
            [sub.canonicalize().unwrap()]
        );
    }

    /// The issue's committed team file, with the comments a team leaves.
    const TEAM_FILE: &str = r#"{
  // Opened by the whole team: keep folder names short.
  "folders": [
    { "path": "." },
    // vendored helpers
    { "path": "../wsx_lib", "name": "shared lib" }
  ],
  "settings": {
    "python.defaultInterpreterPath": ".venv/bin/python", // the project venv
    "editor.formatOnSave": true
  },
  /* F5 runs the app */
  "launch": { "version": "0.2.0", "configurations": [ { "name": "Run app", "type": "debugpy", "request": "launch", "program": "${workspaceFolder}/app.py" } ] },
  "extensions": { "recommendations": ["ms-python.python"] }
}
"#;

    /// `wsx` holding the team file, beside `wsx_lib` and `extra`.
    fn team_workspace() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for d in ["wsx", "wsx_lib", "extra"] {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        let file = root.join("wsx/wsx.code-workspace");
        std::fs::write(&file, TEAM_FILE).unwrap();
        (tmp, root, file)
    }

    /// #1012: in-place updates leave an unchanged or reordered team workspace
    /// file untouched, patch only `folders` on add/remove while preserving
    /// comments and non-folder sections, and refuse non-JSON files.
    #[test]
    fn team_workspace_file_in_place_updates_preserve_structure() {
        let (_tmp, root, file) = team_workspace();
        let same = [root.join("wsx"), root.join("wsx_lib")];
        assert_eq!(workspace_file_update(&file, &same), Ok(None));
        write_workspace_file(&file, &same).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), TEAM_FILE);

        // Reordering existing folders moves no entries; adding `extra` ahead of
        // them still appends it after the existing entries in file order.
        let reordered = [root.join("wsx_lib"), root.join("wsx")];
        assert_eq!(workspace_file_update(&file, &reordered), Ok(None));
        let with_extra = [root.join("extra"), root.join("wsx_lib"), root.join("wsx")];
        write_workspace_file(&file, &with_extra).unwrap();
        let out = std::fs::read_to_string(&file).unwrap();
        assert!(
            out.starts_with(&TEAM_FILE[..TEAM_FILE.find("\"shared lib\" }").unwrap()]),
            "{out}"
        );
        assert!(out.contains("\"path\": \"../extra\""), "{out}");

        // Reset to TEAM_FILE: verify exact in-place add, then remove.
        std::fs::write(&file, TEAM_FILE).unwrap();
        let three = [root.join("wsx"), root.join("wsx_lib"), root.join("extra")];
        write_workspace_file(&file, &three).unwrap();
        let out = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            out,
            TEAM_FILE.replace(
                "\"shared lib\" }\n",
                "\"shared lib\" },\n    {\n      \"path\": \"../extra\"\n    }\n"
            )
        );
        assert_eq!(parse_workspace_file(&file).unwrap(), three);

        write_workspace_file(&file, &[root.join("wsx"), root.join("extra")]).unwrap();
        let out = std::fs::read_to_string(&file).unwrap();
        assert!(!out.contains("wsx_lib"), "{out}");
        assert!(out.contains("// the project venv"), "{out}");
        let mut want: serde_json::Value =
            serde_json::from_str(&crate::jsonc::strip_jsonc(TEAM_FILE)).unwrap();
        want["folders"] = serde_json::json!([{ "path": "." }, { "path": "../extra" }]);
        let got: serde_json::Value =
            serde_json::from_str(&crate::jsonc::strip_jsonc(&out)).unwrap();
        assert_eq!(got, want);

        // Negative: a file that is not a workspace is refused and untouched.
        let notes = root.join("notes.code-workspace");
        std::fs::write(&notes, "my notes, not JSON").unwrap();
        let err = write_workspace_file(&notes, &[root.join("wsx")]).unwrap_err();
        assert!(err.contains("not a workspace file"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&notes).unwrap(),
            "my notes, not JSON"
        );
    }

    /// JSON folder stores refuse to overwrite corrupt files (#156), degrade
    /// safely on read, round-trip and prune keys on fresh files, and rewrite
    /// with owner-only `0600` permissions on Unix.
    #[test]
    fn folders_store_safety_corruption_and_owner_only_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let corrupt = tmp.path().join("folders.json");
        std::fs::write(&corrupt, "{ not valid json").unwrap();
        let err = save_folders_for_root(&corrupt, "/w/a", vec![PathBuf::from("/w/b")]);
        assert!(err.is_err(), "a corrupt store must refuse the update");
        assert_eq!(
            std::fs::read_to_string(&corrupt).unwrap(),
            "{ not valid json",
            "corrupt bytes stay untouched for inspection"
        );
        assert!(
            load_folders(&corrupt).is_empty(),
            "read-only load degrades to empty"
        );

        let fresh = tmp.path().join("fresh.json");
        save_folders_for_root(&fresh, "/w/a", vec![PathBuf::from("/w/b")]).unwrap();
        assert_eq!(
            load_folders(&fresh).get("/w/a"),
            Some(&vec![PathBuf::from("/w/b")])
        );
        save_folders_for_root(&fresh, "/w/a", Vec::new()).unwrap();
        assert!(
            load_folders(&fresh).is_empty(),
            "saving an empty folder list prunes the key"
        );
        let change = |add: &[&str], remove: &[&str]| {
            let paths = |of: &[&str]| of.iter().map(PathBuf::from).collect::<Vec<_>>();
            change_folders_for_root(&fresh, "/w/a", &paths(add), &paths(remove), None).unwrap();
            load_folders(&fresh).remove("/w/a").unwrap_or_default()
        };
        assert_eq!(change(&["/w/b"], &[]), [PathBuf::from("/w/b")]);
        assert_eq!(
            change(&["/w/c", "/w/b"], &["/w/gone"]),
            [PathBuf::from("/w/b"), PathBuf::from("/w/c")]
        );
        assert_eq!(change(&[], &["/w/b"]), [PathBuf::from("/w/c")]);
        // What an older list said is gone is not taken out of a newer one.
        let old = [PathBuf::from("/w/b"), PathBuf::from("/w/c")];
        change_folders_for_root(&fresh, "/w/a", &[], &old[1..], Some(&old)).unwrap();
        assert_eq!(load_folders(&fresh)["/w/a"], old[1..]);
        change_folders_for_root(&fresh, "/w/a", &[], &old[1..], Some(&old[1..])).unwrap();
        assert!(load_folders(&fresh).is_empty());
        assert!(
            change_folders_for_root(&corrupt, "/w/a", &[PathBuf::from("/w/b")], &[], None).is_err()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm_store = tmp.path().join("store.json");
            std::fs::write(&perm_store, "{}").unwrap();
            std::fs::set_permissions(&perm_store, std::fs::Permissions::from_mode(0o644)).unwrap();
            update_json_store::<String, _>(&perm_store, |m| {
                m.insert("k".into(), "v".into());
            })
            .unwrap();
            let mode = std::fs::metadata(&perm_store).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "store is rewritten owner-only");
        }
    }

    /// #158: concurrent saves hold the sibling lock so no writer's key is lost.
    #[test]
    fn concurrent_saves_serialize_instead_of_overwriting_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("folders.json");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = store.clone();
                std::thread::spawn(move || {
                    save_folders_for_root(
                        &store,
                        &format!("/w/root{i}"),
                        vec![PathBuf::from(format!("/w/extra{i}"))],
                    )
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let map = load_folders(&store);
        assert_eq!(map.len(), 8, "every writer's key survives: {map:?}");
    }
}

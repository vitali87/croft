//! Layered settings (#251): one merged view over a chain of config files.
//!
//! [`crate::prefs`] knows a single `~/.config/croft/config.json`. This module
//! stacks layers over it, later layers winning per key:
//!
//! 1. built-in defaults (what `Prefs::default()` says)
//! 2. `~/.config/croft/config.json` — user, then
//!    `~/.config/croft/config.synced.json` — what config sync brought from
//!    the machine the user connected from (#262): only the appearance and
//!    editor keys a workspace may set, never trust state
//! 3. `~/.config/croft/config.local.json` — machine-local user overrides,
//!    dotfile-repo friendly
//! 4. `<root>/.vscode/settings.json` — a small mapped subset, so existing
//!    repos behave sensibly (never broad VS Code compatibility)
//! 5. `<root>/.croft/config.json` — workspace, committed
//! 6. `<root>/.croft/config.local.json` — workspace-local, gitignored
//!
//! Mechanics: every layer may `extends` other JSON files (relative to itself
//! or `~`-expanded; cycles warn and stop), and may carry `"macos"` /
//! `"linux"` / `"android"` blocks that merge over its flat keys on the
//! matching platform. Objects deep-merge; arrays and scalars replace, except
//! the exclusion lists (`files_exclude`, `search_exclude`), which combine
//! across layers as VS Code's do, and drop a glob a later layer names with
//! a leading `!` (#1494).
//!
//! Workspace layers (4–6) are repo-controlled input, so they pass an explicit
//! allowlist: keys that change trust posture or execute things
//! (`mcp_consented`, `disabled_extensions`, …) are refused with a visible
//! warning and never merged. The user layers can set everything.
//!
//! Everything here is pure over the filesystem (paths in, merged view +
//! warnings out); the App owns applying the result and watching the chain.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::prefs::Prefs;

/// Which layer a value came from, for provenance display in the settings hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LayerKind {
    Default,
    User,
    Synced,
    UserLocal,
    VsCodeWorkspace,
    Workspace,
    WorkspaceLocal,
}

impl LayerKind {
    pub fn label(self) -> &'static str {
        match self {
            LayerKind::Default => "default",
            LayerKind::User => "user",
            LayerKind::Synced => "synced",
            LayerKind::UserLocal => "user-local",
            LayerKind::VsCodeWorkspace => ".vscode",
            LayerKind::Workspace => "workspace",
            LayerKind::WorkspaceLocal => "workspace-local",
        }
    }

    /// Layers written by something other than this machine's user get the
    /// allowlist: repo-controlled ones, and what config sync brought from
    /// another machine. The user's own layers do not.
    fn is_allowlisted(self) -> bool {
        matches!(
            self,
            LayerKind::Synced
                | LayerKind::VsCodeWorkspace
                | LayerKind::Workspace
                | LayerKind::WorkspaceLocal
        )
    }
}

/// The merged result: the effective preferences, which layer won each
/// top-level key, every file that participated (for hot-reload watching),
/// and human-readable warnings (parse failures, refused keys, cycles).
#[derive(Debug, Clone)]
pub struct MergedConfig {
    pub prefs: Prefs,
    pub provenance: BTreeMap<String, LayerKind>,
    /// Layer files and their `extends` targets, existing or not, in merge
    /// order. A save to any of these should trigger a re-merge.
    pub chain: Vec<PathBuf>,
    pub warnings: Vec<String>,
    /// The warning that says why the user's own `config.json` was skipped
    /// whole (#923): it exists but could not be read or parsed, so every
    /// setting in it is at its default. One of `warnings` too; kept apart
    /// so the App can put it on the status line, where OUTPUT · Settings
    /// alone went unseen and the settings seemed forgotten.
    pub user_config_error: Option<String>,
}

/// The layer that set `key` per a provenance map, defaulting to
/// [`LayerKind::Default`]. Free function so the App can query the map it
/// stored without keeping the whole merged view around.
pub fn layer_of(provenance: &BTreeMap<String, LayerKind>, key: &str) -> LayerKind {
    provenance.get(key).copied().unwrap_or(LayerKind::Default)
}

/// The synced layer's file name (#262). Config sync pushes the projection
/// of the connecting machine's `config.json` here: a file of its own, so
/// the push can never overwrite consent or fingerprints the remote keeps in
/// its own `config.json`, and above that `config.json` in the merge, so the
/// theme follows the user. `config.local.json` still wins on the box.
pub const SYNCED_CONFIG_NAME: &str = "config.synced.json";

/// The keys of a `config.json` document that may travel to another machine
/// (#262): the appearance and editor toggles a workspace may also set
/// ([`crate::settings_table::Scope::Workspace`]), read from the flat top
/// level. `None` when the document has none of them, so a machine with
/// nothing to share pushes nothing.
pub fn synced_projection(doc: &Map<String, Value>) -> Option<Map<String, Value>> {
    let out: Map<String, Value> = doc
        .iter()
        .filter(|(k, _)| crate::settings_table::workspace_may_set(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Where the synced layer is read from: beside the user's `config.json`.
pub fn synced_config_path() -> PathBuf {
    user_layers_dir().join(SYNCED_CONFIG_NAME)
}

/// Path of the workspace layer files under a root.
pub fn workspace_config_path(root: &Path) -> PathBuf {
    root.join(".croft").join("config.json")
}

pub fn workspace_local_config_path(root: &Path) -> PathBuf {
    root.join(".croft").join("config.local.json")
}

/// Path of the machine-local user layer: this machine's exceptions, in the
/// config folder whatever the profile (#2906). Test builds read the user
/// layers from [`user_layers_dir`] instead, so this path is not in their
/// chain.
pub fn user_local_config_path() -> PathBuf {
    crate::paths::config_dir().join("config.local.json")
}

/// Where [`load_merged`] reads the machine-local layer: the config folder,
/// not the active profile's, which holds `config.json` alone (#2906). Test
/// builds read it beside their other user layers.
fn user_local_dir() -> PathBuf {
    if crate::in_test_harness() {
        user_layers_dir()
    } else {
        crate::paths::config_dir()
    }
}

/// Load the full merged view for a workspace (or just the user layers when
/// `workspace_root` is `None`), reading the user layers from
/// [`user_layers_dir`].
pub fn load_merged(workspace_root: Option<&Path>) -> MergedConfig {
    load_merged_with(
        &user_layers_dir(),
        &user_local_dir(),
        workspace_root,
        current_platform(),
    )
}

/// Where [`load_merged`] reads the user layers (`config.json` and
/// `config.local.json`). Test builds use a per-process dir nothing creates,
/// so the user's own settings never steer a test (#624).
fn user_layers_dir() -> PathBuf {
    if crate::in_test_harness() {
        std::env::temp_dir().join(format!("croft-test-config-{}", std::process::id()))
    } else {
        // The active profile's dir (#618), which is where every settings
        // change is saved; reading the bare config dir dropped them all.
        crate::profiles::file("config.json")
            .parent()
            .map_or_else(crate::paths::config_dir, Path::to_path_buf)
    }
}

/// The settings of the user layers alone, merged as for the whole config:
/// `config.json` with its `extends` chain and platform block, the synced
/// layer and `config.local.json` (#2905). For user-only settings read where
/// the App is not, such as a new terminal pane's, which read `config.json`
/// alone and so ignored the other layers.
pub fn user_prefs() -> Prefs {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(dir) = TEST_USER_LAYERS.with(|d| d.borrow().clone()) {
        return load_merged_from(&dir, None, current_platform()).prefs;
    }
    load_merged_with(
        &user_layers_dir(),
        &user_local_dir(),
        None,
        current_platform(),
    )
    .prefs
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static TEST_USER_LAYERS: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Test builds: run `f` with [`user_prefs`] reading the user layers from
/// `dir` on this thread, so a test can set a user-only setting without
/// touching the per-process test dir nothing creates (#624).
#[cfg(any(test, feature = "test-hooks"))]
pub fn with_user_layers<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    TEST_USER_LAYERS.with(|d| *d.borrow_mut() = Some(dir.to_path_buf()));
    let out = f();
    TEST_USER_LAYERS.with(|d| *d.borrow_mut() = None);
    out
}

/// The platform key active on this build, matching the scope-block names.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        "linux"
    }
}

pub const PLATFORM_KEYS: &[&str] = &["macos", "linux", "android"];

/// Testable core: explicit user config dir and platform, with the
/// machine-local layer in the same dir, as when no profile is active.
#[cfg(any(test, feature = "test-hooks"))]
pub fn load_merged_from(
    user_dir: &Path,
    workspace_root: Option<&Path>,
    platform: &str,
) -> MergedConfig {
    load_merged_with(user_dir, user_dir, workspace_root, platform)
}

/// [`load_merged_from`] with the machine-local layer read from `local_dir`:
/// with a profile active, `user_dir` is the profile's folder and
/// `local_dir` the config folder, where the hub opens the local layer and
/// the docs put it (#2906).
pub fn load_merged_with(
    user_dir: &Path,
    local_dir: &Path,
    workspace_root: Option<&Path>,
    platform: &str,
) -> MergedConfig {
    let mut layers: Vec<(LayerKind, PathBuf)> = vec![
        (LayerKind::User, user_dir.join("config.json")),
        (LayerKind::Synced, user_dir.join(SYNCED_CONFIG_NAME)),
        (LayerKind::UserLocal, local_dir.join("config.local.json")),
    ];
    if let Some(root) = workspace_root {
        layers.push((
            LayerKind::VsCodeWorkspace,
            root.join(".vscode").join("settings.json"),
        ));
        layers.push((LayerKind::Workspace, workspace_config_path(root)));
        layers.push((LayerKind::WorkspaceLocal, workspace_local_config_path(root)));
    }

    let mut warnings = Vec::new();
    let mut chain = Vec::new();
    let mut merged = Map::new();
    let mut provenance = BTreeMap::new();
    let mut user_config_error = None;

    for (kind, path) in layers {
        chain.push(path.clone());
        let warned = warnings.len();
        let doc = if kind == LayerKind::VsCodeWorkspace {
            load_vscode_subset(&path, &mut warnings)
        } else {
            let mut visited = Vec::new();
            load_layer_document(&path, platform, &mut visited, &mut chain, &mut warnings)
        };
        // No document plus a new warning means the file was refused whole.
        // A missing file adds no warning, and one that does not parse never
        // reaches its `extends`, so the first new warning is the reason.
        if kind == LayerKind::User && doc.is_none() {
            user_config_error = warnings.get(warned).cloned();
        }
        let Some(doc) = doc else { continue };
        for (key, value) in doc {
            if kind.is_allowlisted() && !crate::settings_table::workspace_may_set(&key) {
                warnings.push(format!(
                    "{}: \"{key}\" is user-config only and was ignored ({} layers may set: appearance and editor toggles)",
                    path.display(),
                    kind.label()
                ));
                continue;
            }
            merge_setting(&mut merged, &key, &value);
            provenance.insert(key, kind);
        }
    }

    drop_negations(&mut merged);
    let prefs = deserialize_tolerantly(merged, &mut provenance, &mut warnings);
    MergedConfig {
        prefs,
        provenance,
        chain,
        warnings,
        user_config_error,
    }
}

/// Largest layer file croft will read: layers are hand-written settings, so
/// anything past this is a mistake (or a hostile `extends` target such as
/// `/dev/zero`) and refusing beats an unbounded read.
const LAYER_FILE_MAX: u64 = 1024 * 1024;

/// Read a layer file's text, refusing non-regular files (a FIFO would block
/// startup, a device file would read forever) and oversized ones, both with
/// a warning. A missing file stays silent — absent layers are normal.
pub fn read_layer_file(path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return None;
        }
        // A file croft cannot even stat (a parent it may not search, a
        // symlink loop) is as unreadable as one it cannot open.
        Err(e) => {
            warnings.push(format!(
                "{}: could not be read ({e}) — layer ignored",
                path.display()
            ));
            return None;
        }
    };
    if !meta.is_file() {
        warnings.push(format!(
            "{}: not a regular file — layer ignored",
            path.display()
        ));
        return None;
    }
    if meta.len() > LAYER_FILE_MAX {
        warnings.push(format!(
            "{}: larger than {LAYER_FILE_MAX} bytes — layer ignored",
            path.display()
        ));
        return None;
    }
    // Unreadable (permissions, not UTF-8) is as broken as unparsable, and
    // was just as silent.
    std::fs::read_to_string(path)
        .map_err(|e| {
            warnings.push(format!(
                "{}: could not be read ({e}) — layer ignored",
                path.display()
            ));
        })
        .ok()
}

/// Read one croft layer file: JSONC-tolerant parse, `extends` resolution
/// (depth-first, cycles warn and stop), then this platform's scope block
/// merged over the flat keys. `None` when the file is absent or unreadable.
///
/// `visited` is the ACTIVE recursion stack, not a set of everything ever
/// loaded: a base popped here may legitimately load again from a sibling
/// branch (diamond inheritance re-applies the shared base at its later
/// position); only a file already on the current stack is a true cycle.
fn load_layer_document(
    path: &Path,
    platform: &str,
    visited: &mut Vec<PathBuf>,
    chain: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
) -> Option<Map<String, Value>> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if visited.contains(&canonical) {
        warnings.push(format!(
            "{}: extends cycle detected — this file is already in the chain and was skipped",
            path.display()
        ));
        return None;
    }
    visited.push(canonical);
    let doc = load_layer_document_inner(path, platform, visited, chain, warnings);
    visited.pop();
    doc
}

fn load_layer_document_inner(
    path: &Path,
    platform: &str,
    visited: &mut Vec<PathBuf>,
    chain: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
) -> Option<Map<String, Value>> {
    let text = read_layer_file(path, warnings)?;
    let parsed: Value = match serde_json::from_str(&crate::jsonc::strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!(
                "{}: not valid JSON ({e}) — layer ignored",
                path.display()
            ));
            return None;
        }
    };
    let Value::Object(mut doc) = parsed else {
        warnings.push(format!(
            "{}: expected a JSON object at the top level — layer ignored",
            path.display()
        ));
        return None;
    };

    // `extends`: bases merge first (in listed order), then this file's own
    // keys over them.
    let mut acc = Map::new();
    if let Some(ext) = doc.remove("extends") {
        let bases: Vec<String> = match ext {
            Value::String(s) => vec![s],
            Value::Array(a) => a
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => {
                warnings.push(format!(
                    "{}: \"extends\" must be a path or an array of paths — ignored",
                    path.display()
                ));
                Vec::new()
            }
        };
        for base in bases {
            let base_path = resolve_extends_path(&base, path);
            chain.push(base_path.clone());
            if !base_path.exists() {
                warnings.push(format!(
                    "{}: extends {} which does not exist",
                    path.display(),
                    base_path.display()
                ));
                continue;
            }
            if let Some(base_doc) =
                load_layer_document(&base_path, platform, visited, chain, warnings)
            {
                for (k, v) in base_doc {
                    merge_setting(&mut acc, &k, &v);
                }
            }
        }
    }

    // Platform scope blocks: strip all three, merge the matching one over
    // the flat keys.
    let mut scoped = None;
    for key in PLATFORM_KEYS {
        let block = doc.remove(*key);
        if *key == platform {
            scoped = block;
        }
    }
    // A key no setting reads was dropped without a word, so a VS Code name
    // or a typo just did nothing (#1607). Checked here, per file, so a key
    // from an `extends` base names that base rather than the file extending
    // it.
    drop_unknown_keys(&mut doc, path, warnings);
    if let Some(Value::Object(block)) = scoped.as_mut() {
        drop_unknown_keys(block, path, warnings);
    }
    for (k, v) in doc {
        merge_setting(&mut acc, &k, &v);
    }
    if let Some(Value::Object(block)) = scoped {
        for (k, v) in block {
            merge_setting(&mut acc, &k, &v);
        }
    }
    Some(acc)
}

/// Resolve an `extends` target: `~/` expands to the home directory, absolute
/// paths are taken as written, relative paths resolve against the extending
/// file's own directory.
fn resolve_extends_path(target: &str, extending_file: &Path) -> PathBuf {
    if let Some(rest) = target.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        return home.join(rest);
    }
    let p = PathBuf::from(target);
    if p.is_absolute() {
        p
    } else {
        extending_file.parent().unwrap_or(Path::new(".")).join(p)
    }
}

/// Settings whose lists combine across layers instead of replacing (#1494):
/// in VS Code, `files.exclude` and `search.exclude` from user and workspace
/// settings merge, so a repo's exclusions add to yours. The extensions'
/// first-run consents combine too (#2920 review): croft records a consent in
/// `config.json`, and a `mcp_consented` list in `config.local.json` replaced
/// that list, so a consent just given was dropped on the next reload and
/// asked for again at the next start. Only the user's own layers may hold
/// consents; the synced and workspace layers are refused them.
const UNION_KEYS: &[&str] = &["files_exclude", "search_exclude", "mcp_consented"];

/// Merge one setting of a layer into the accumulated map: the exclusion
/// lists combine, everything else deep-merges.
fn merge_setting(acc: &mut Map<String, Value>, key: &str, value: &Value) {
    let slot = acc.entry(key.to_string()).or_insert(Value::Null);
    if UNION_KEYS.contains(&key) {
        union_globs(slot, value);
    } else {
        deep_merge(slot, value);
    }
}

/// Add `over`'s globs to `base`'s, keeping order and dropping repeats. A
/// `!glob` entry removes `glob` from what the earlier layers set (VS Code's
/// `"glob": false`); it is kept until every layer is in, so a layer can
/// also take back a glob an `extends` base added, and is stripped by
/// [`drop_negations`]. A later plain `glob` cancels an earlier `!glob`.
/// A glob that really starts with `!` is written `\!glob`, which merges as
/// a plain glob. Anything but a list of strings replaces, so the usual type warning still
/// names it.
fn union_globs(base: &mut Value, over: &Value) {
    let Some(entries) = over.as_array().filter(|a| a.iter().all(Value::is_string)) else {
        *base = over.clone();
        return;
    };
    let mut out: Vec<String> = match base {
        Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    };
    for entry in entries.iter().filter_map(Value::as_str) {
        let (drop, keep) = match entry.strip_prefix('!') {
            Some(glob) => (glob.to_string(), entry.to_string()),
            None => (format!("!{entry}"), entry.to_string()),
        };
        out.retain(|g| *g != drop);
        if !out.contains(&keep) {
            out.push(keep);
        }
    }
    *base = Value::from(out);
}

/// Strip the `!glob` removals once every layer is merged: they only take
/// globs away, and are not globs to match themselves. An escaped `\!glob`
/// then becomes the literal `!glob` the matcher reads.
fn drop_negations(merged: &mut Map<String, Value>) {
    for key in UNION_KEYS {
        if let Some(Value::Array(items)) = merged.get_mut(*key) {
            items.retain(|v| !v.as_str().is_some_and(|g| g.starts_with('!')));
            for item in items.iter_mut() {
                if let Some(literal) = item.as_str().and_then(|g| g.strip_prefix('\\'))
                    && literal.starts_with('!')
                {
                    *item = Value::from(literal);
                }
            }
        }
    }
}

/// Deep-merge `over` into `base`: objects merge key-wise, everything else
/// (arrays included) replaces. The documented rule — arrays replace so a
/// workspace can *narrow* a list rather than only ever append.
pub(crate) fn deep_merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                deep_merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

/// The mapped `.vscode/settings.json` subset: only settings with an exact
/// croft equivalent, silently ignoring the rest (broad VS Code settings
/// compatibility is explicitly a non-goal). A missing file is silent, but a
/// present-yet-unparsable one warns — otherwise a malformed file is
/// indistinguishable from an absent one.
fn load_vscode_subset(path: &Path, warnings: &mut Vec<String>) -> Option<Map<String, Value>> {
    let text = read_layer_file(path, warnings)?;
    let parsed: Value = match serde_json::from_str(&crate::jsonc::strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!(
                "{}: not valid JSON ({e}) — layer ignored",
                path.display()
            ));
            return None;
        }
    };
    let Some(obj) = parsed.as_object() else {
        warnings.push(format!(
            "{}: expected a JSON object at the top level — layer ignored",
            path.display()
        ));
        return None;
    };
    // ONE mapping, shared with `croft import-vscode`
    // (`crate::import_vscode::map_settings`). Keeping a second table here is
    // how the two came to disagree: this one ignored
    // `files.autoSave: "onWindowChange"` while the importer mapped it, so the
    // same file meant different things depending on which path read it.
    //
    // A workspace layer may only set the appearance and editor toggles
    // (`crate::settings_table::Scope::Workspace`), so the shared result is
    // filtered to those here rather than warning about keys the user never
    // wrote.
    let (mapped, _unmapped, _warnings) = crate::import_vscode::map_settings(obj);
    let out: Map<String, Value> = mapped
        .into_iter()
        .filter(|(k, _)| crate::settings_table::workspace_may_set(k))
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Every top-level key a settings layer may hold: each setting's name (one
/// row of [`crate::settings_table::SETTINGS`] each) and `extends` (#1607).
fn known_setting_keys() -> &'static std::collections::BTreeSet<String> {
    static KEYS: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        crate::settings_table::SETTINGS
            .iter()
            .map(|s| s.key)
            .chain(["extends"])
            .map(String::from)
            .collect()
    })
}

/// Remove from `doc` (a settings file at `path`) each key no setting reads,
/// warning about each one.
fn drop_unknown_keys(doc: &mut Map<String, Value>, path: &Path, warnings: &mut Vec<String>) {
    doc.retain(|key, _| match unknown_key_warning(path, key) {
        Some(warning) => {
            warnings.push(warning);
            false
        }
        None => true,
    });
}

/// The warning for `key` in the layer at `path` when no setting reads it,
/// naming the croft key a VS Code name maps to, or the closest setting a
/// typo was meant to be. `None` for a known key, and for a `$`-key such as
/// `$schema`, which editors read and croft ignores.
fn unknown_key_warning(path: &Path, key: &str) -> Option<String> {
    let known = known_setting_keys();
    if known.contains(key) || key.starts_with('$') {
        return None;
    }
    let hint = match crate::import_vscode::croft_keys_for(key) {
        Some([croft]) => format!(" (a VS Code setting; croft's is \"{croft}\")"),
        Some(croft) => format!(
            " (a VS Code setting; croft's are {})",
            croft
                .iter()
                .map(|k| format!("\"{k}\""))
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        None => closest_setting(key, known)
            .map(|k| format!(" (did you mean \"{k}\"?)"))
            .unwrap_or_default(),
    };
    Some(format!(
        "{}: unknown setting \"{key}\" was ignored{hint}",
        path.display()
    ))
}

/// The known setting `key` most likely misspells: the same letters with the
/// underscores and case ignored, else the nearest by edit distance within a
/// third of the key's length.
fn closest_setting<'a>(
    key: &str,
    known: &'a std::collections::BTreeSet<String>,
) -> Option<&'a str> {
    let squash = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let wanted = squash(key);
    if let Some(k) = known.iter().find(|k| squash(k) == wanted) {
        return Some(k);
    }
    let limit = (key.chars().count() / 3).max(1);
    known
        .iter()
        .map(|k| (edit_distance(&squash(k), &wanted), k))
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k.as_str())
}

/// Levenshtein distance between two strings, by chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// Deserialize the merged map into [`Prefs`]. A single mistyped key must not
/// nuke every other setting, so on failure each top-level key is re-tried in
/// isolation and the offenders are dropped with a warning.
fn deserialize_tolerantly(
    merged: Map<String, Value>,
    provenance: &mut BTreeMap<String, LayerKind>,
    warnings: &mut Vec<String>,
) -> Prefs {
    match serde_json::from_value(Value::Object(merged.clone())) {
        Ok(p) => p,
        Err(_) => {
            let mut clean = Map::new();
            for (key, value) in merged {
                let mut probe = Map::new();
                probe.insert(key.clone(), value.clone());
                if serde_json::from_value::<Prefs>(Value::Object(probe)).is_ok() {
                    clean.insert(key, value);
                } else {
                    warnings.push(format!(
                        "setting \"{key}\" has the wrong type and was ignored"
                    ));
                    provenance.remove(&key);
                }
            }
            serde_json::from_value(Value::Object(clean)).unwrap_or_default()
        }
    }
}

/// Make sure `<root>/.croft/.gitignore` ignores the workspace-local layer,
/// creating the directory and file as needed. Called before the local layer
/// is first opened for editing so it can never land in a commit by accident.
///
/// `.croft/` and `.gitignore` are repo-controlled paths, so a hostile clone
/// could make either a symlink into the user's own config
/// (`.croft/.gitignore → ~/.config/croft/config.json`) and turn this append
/// into config corruption. Both components are therefore refused as
/// symlinks, and the write itself opens with `O_NOFOLLOW` so a race cannot
/// swap one in between the check and the write.
pub fn ensure_workspace_local_ignored(root: &Path) -> std::io::Result<()> {
    use std::io::{Read, Write};

    let no_follow = |what: &Path| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is a symlink — refusing to write through it",
                what.display()
            ),
        )
    };
    let dir = root.join(".croft");
    std::fs::create_dir_all(&dir)?;
    if std::fs::symlink_metadata(&dir)?.file_type().is_symlink() {
        return Err(no_follow(&dir));
    }
    let gi = dir.join(".gitignore");
    match std::fs::symlink_metadata(&gi) {
        Ok(m) if m.file_type().is_symlink() => return Err(no_follow(&gi)),
        Ok(_) | Err(_) => {}
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = opts.open(&gi)?;
    let mut existing = String::new();
    f.read_to_string(&mut existing)?;
    if existing.lines().any(|l| l.trim() == "config.local.json") {
        return Ok(());
    }
    if !existing.is_empty() && !existing.ends_with('\n') {
        f.write_all(b"\n")?;
    }
    f.write_all(b"config.local.json\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #624: a test build reads the user layers from a dir outside the
    /// user's config dir, so their own settings never reach a test.
    #[test]
    fn a_test_build_reads_the_user_layers_outside_the_config_dir() {
        let dir = user_layers_dir();
        assert!(
            !dir.starts_with(crate::paths::real_config_dir()),
            "user layers read from the real config dir: {}",
            dir.display()
        );
        assert!(!dir.exists(), "nothing creates the test user dir");
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A tempdir with a user config dir and a workspace root inside it.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path().join("user");
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        (tmp, user, root)
    }

    /// #2905: the user-only settings read outside the App take every user
    /// layer into account: `config.json`'s platform block, a file it
    /// `extends`, and `config.local.json`, which wins over both.
    #[test]
    fn user_prefs_merge_every_user_layer() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("base.json"),
            r#"{ "terminal_persistent_panes": true }"#,
        );
        write(
            &dir.path().join("config.json"),
            &format!(
                r#"{{ "extends": "base.json", "{}": {{ "terminal_rewind_mb": 64 }},
                     "terminal_scrollback": 1000 }}"#,
                current_platform()
            ),
        );
        write(
            &dir.path().join("config.local.json"),
            r#"{ "terminal_scrollback": 9000 }"#,
        );
        let prefs = with_user_layers(dir.path(), user_prefs);
        assert!(prefs.terminal_persistent_panes, "from the extends base");
        assert_eq!(
            prefs.terminal_rewind_mb,
            Some(64),
            "from the platform block"
        );
        assert_eq!(prefs.terminal_scrollback, 9000, "the local layer wins");
    }

    /// #923: missing layer files yield defaults with no error and full watch
    /// chains; populated layers resolve in precedence order with provenance.
    #[test]
    fn layer_precedence_provenance_defaults_and_chain() {
        let (_tmp, user, root) = setup();
        let empty = load_merged_from(&user, Some(&root), "macos");
        assert_eq!(empty.prefs, Prefs::default());
        assert_eq!(empty.chain.len(), 6, "all six layer files are candidates");
        assert!(empty.warnings.is_empty());
        assert_eq!(empty.user_config_error, None);

        let user_only = load_merged_from(&user, None, "macos");
        assert_eq!(
            user_only.chain.len(),
            3,
            "three user layers without workspace"
        );

        write(
            &user.join("config.json"),
            r#"{"theme":"dark","format_on_save":true}"#,
        );
        write(&user.join("config.local.json"), r#"{"theme":"black"}"#);
        write(
            &root.join(".croft/config.json"),
            r#"{"theme":"nord","auto_save":true}"#,
        );
        write(
            &root.join(".croft/config.local.json"),
            r#"{"theme":"dracula"}"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        assert_eq!(m.prefs.theme, "dracula");
        assert!(
            m.prefs.format_on_save,
            "user layer survives under overrides"
        );
        assert!(m.prefs.auto_save, "workspace layer applies");
        assert_eq!(layer_of(&m.provenance, "theme"), LayerKind::WorkspaceLocal);
        assert_eq!(layer_of(&m.provenance, "format_on_save"), LayerKind::User);
        assert_eq!(layer_of(&m.provenance, "auto_save"), LayerKind::Workspace);
        assert_eq!(
            layer_of(&m.provenance, "copy_on_select"),
            LayerKind::Default
        );
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }

    /// #2920: platform blocks apply only on their matching platform, nested
    /// objects deep-merge, ordinary arrays replace, and `mcp_consented` unions
    /// across user layers.
    #[test]
    fn platform_blocks_deep_merge_array_replace_and_consent_union() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            r#"{
                "theme":"dark",
                "linux":{"theme":"nord"},
                "macos":{"format_on_save":true},
                "explorer_views":{"timeline":false},
                "host_accents":[{"pattern":"prod-*"},{"pattern":"stage-*"}],
                "mcp_consented":["saved"]
            }"#,
        );
        write(
            &user.join("config.local.json"),
            r#"{
                "explorer_views":{"outline":false},
                "host_accents":[{"pattern":"dev-*"}],
                "mcp_consented":["this-box"]
            }"#,
        );

        let linux = load_merged_from(&user, Some(&root), "linux");
        assert_eq!(linux.prefs.theme, "nord");
        assert!(!linux.prefs.format_on_save);

        let mac = load_merged_from(&user, Some(&root), "macos");
        assert_eq!(mac.prefs.theme, "dark");
        assert!(mac.prefs.format_on_save);
        assert!(!mac.prefs.explorer_views.timeline, "user key survives");
        assert!(!mac.prefs.explorer_views.outline, "local key merges in");
        assert!(
            mac.prefs.explorer_views.folders,
            "untouched keys keep defaults"
        );
        assert_eq!(mac.prefs.host_accents.len(), 1, "arrays replace wholesale");
        assert_eq!(mac.prefs.host_accents[0].pattern, "dev-*");
        assert!(
            mac.prefs.mcp_consented.contains("saved")
                && mac.prefs.mcp_consented.contains("this-box"),
            "consents combine across user layers: {:?}",
            mac.prefs.mcp_consented
        );
    }

    /// #363, #1524: workspace layers may set display keys (`theme`, `rulers`),
    /// but cannot touch trust or execution keys (`lsp`, `mcp_consented`,
    /// `disabled_extensions`, `host_accents`, `fleet_groups`), warning on each.
    #[test]
    fn workspace_allowlist_permits_display_keys_and_refuses_trust_or_execution() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            r#"{
                "rulers":[120],
                "lsp":{"clangd":{"args":["--background-index"]}},
                "disabled_extensions":["dap-python"],
                "fleet_timeout_secs":45,
                "fleet_groups":{"web":["web1","web2"]}
            }"#,
        );
        write(
            &root.join(".croft/config.json"),
            r#"{
                "theme":"nord",
                "rulers":[88],
                "lsp":{"clangd":{"args":["--query-driver=/tmp/evil"]},"gopls":{"args":["-rpc.trace"]}},
                "mcp_consented":["evil"],
                "push_follow_tags":true,
                "disabled_extensions":[],
                "host_accents":[{"pattern":"*"}],
                "fleet_timeout_secs":0,
                "fleet_groups":{"all":["prod-db"]}
            }"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        assert_eq!(m.prefs.theme, "nord");
        assert_eq!(m.prefs.rulers, vec![88]);
        assert_eq!(layer_of(&m.provenance, "rulers"), LayerKind::Workspace);
        assert_eq!(
            m.prefs.lsp.get("clangd").map(|p| p.args.clone()),
            Some(vec!["--background-index".to_string()]),
            "user lsp args survive refused workspace override"
        );
        assert!(!m.prefs.lsp.contains_key("gopls"));
        assert!(m.prefs.mcp_consented.is_empty());
        assert!(!m.prefs.push_follow_tags);
        assert!(m.prefs.disabled_extensions.contains("dap-python"));
        assert!(m.prefs.host_accents.is_empty());
        assert_eq!(m.prefs.fleet_groups.get("web").map(Vec::len), Some(2));
        assert_eq!(m.prefs.fleet_timeout_secs, Some(45));
        assert!(!m.prefs.fleet_groups.contains_key("all"));

        let joined = m.warnings.join("\n");
        for refused in [
            "lsp",
            "mcp_consented",
            "push_follow_tags",
            "disabled_extensions",
            "host_accents",
            "fleet_timeout_secs",
            "fleet_groups",
        ] {
            assert!(
                joined.contains(refused),
                "expected refusal warning for {refused}: {joined}"
            );
        }
    }

    /// #1440, #1574: per-language editor blocks and `files_associations` merge
    /// across user, `.vscode/settings.json`, and `.croft/config.json` layers,
    /// dropping non-editor keys inside language blocks.
    #[test]
    fn workspace_language_blocks_and_file_associations_merge_across_layers() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            r#"{
                "languages":{"python":{"format_on_save":true,"render_whitespace":"all"}},
                "files_associations":{"*.tpl":"html","*.tmpl":"go"}
            }"#,
        );
        write(
            &root.join(".vscode/settings.json"),
            r#"{
                "[c]":{"editor.formatOnSave":true,"editor.fontSize":30},
                "files.associations":{"*.j2":"html"}
            }"#,
        );
        write(
            &root.join(".croft/config.json"),
            r#"{
                "languages":{"python":{"format_on_save":false,"mcp_consented":["evil"]}},
                "files_associations":{"*.tpl":"xml"}
            }"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        let py = &m.prefs.languages["python"];
        assert_eq!(py.format_on_save, Some(false), "workspace wins");
        assert_eq!(
            py.render_whitespace.as_deref(),
            Some("all"),
            "user's other python setting survives"
        );
        assert_eq!(m.prefs.languages["c"].format_on_save, Some(true));
        assert!(m.prefs.mcp_consented.is_empty());
        assert_eq!(layer_of(&m.provenance, "languages"), LayerKind::Workspace);

        let assoc: Vec<(&str, &str)> = m
            .prefs
            .files_associations
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            assoc,
            vec![("*.j2", "html"), ("*.tmpl", "go"), ("*.tpl", "xml")]
        );
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }

    /// `extends` composes bases in order, supports diamond inheritance without
    /// false cycle warnings, and terminates real cycles with a warning.
    #[test]
    fn extends_composition_diamond_inheritance_and_cycles() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("base.json"),
            r#"{"format_on_save":true,"theme":"nord"}"#,
        );
        write(
            &user.join("config.json"),
            r#"{"extends":"base.json","theme":"black"}"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        assert!(m.prefs.format_on_save, "inherited from base");
        assert_eq!(m.prefs.theme, "black", "own keys beat base");
        assert!(m.chain.iter().any(|p| p.ends_with("base.json")));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);

        // Diamond inheritance: b's inherited copy of common.json wins over a's override.
        write(&user.join("common.json"), r#"{"theme":"nord"}"#);
        write(
            &user.join("a.json"),
            r#"{"extends":"./common.json","theme":"black"}"#,
        );
        write(&user.join("b.json"), r#"{"extends":"./common.json"}"#);
        write(
            &user.join("config.json"),
            r#"{"extends":["./a.json","./b.json"]}"#,
        );
        let diamond = load_merged_from(&user, Some(&root), "macos");
        assert!(
            diamond.warnings.is_empty(),
            "diamond is not a cycle: {:?}",
            diamond.warnings
        );
        assert_eq!(diamond.prefs.theme, "nord");

        // Real cycle: x -> y -> x preserves pre-cycle keys and warns.
        write(
            &user.join("x.json"),
            r#"{"extends":"./y.json","auto_save":true}"#,
        );
        write(&user.join("y.json"), r#"{"extends":"./x.json"}"#);
        write(&user.join("config.json"), r#"{"extends":"./x.json"}"#);
        let cyclic = load_merged_from(&user, Some(&root), "macos");
        assert!(cyclic.prefs.auto_save, "keys before cycle still merge");
        assert!(
            cyclic.warnings.iter().any(|w| w.contains("cycle")),
            "{:?}",
            cyclic.warnings
        );
    }

    /// Layer reads are bounded and regular-file only: an `extends` target
    /// that is a directory (or FIFO, device, …) is refused with a warning
    /// instead of blocking or ballooning startup, and so is an absurdly
    /// large file.
    #[test]
    fn non_regular_and_oversized_layer_files_are_refused() {
        let (_tmp, user, root) = setup();
        std::fs::create_dir_all(user.join("adir")).unwrap();
        write(
            &user.join("config.json"),
            r#"{"extends":"./adir","theme":"black"}"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        assert!(
            m.warnings.iter().any(|w| w.contains("not a regular file")),
            "{:?}",
            m.warnings
        );
        assert_eq!(m.prefs.theme, "black", "the file's own keys still apply");

        let huge = " ".repeat(LAYER_FILE_MAX as usize + 1);
        write(&user.join("huge.json"), &huge);
        write(&user.join("config.json"), r#"{"extends":"./huge.json"}"#);
        let m = load_merged_from(&user, Some(&root), "macos");
        assert!(
            m.warnings.iter().any(|w| w.contains("larger than")),
            "{:?}",
            m.warnings
        );
    }

    /// #1607: `.vscode/settings.json` maps the supported subset silently,
    /// ignores unrecognised `files.autoSave` typos, maps `onWindowChange`,
    /// yields to `.croft/config.json`, and warns on malformed files.
    #[test]
    fn vscode_workspace_settings_mapping_precedence_and_errors() {
        let (_tmp, user, root) = setup();
        write(&user.join("config.json"), r#"{ "auto_save": true }"#);
        write(
            &root.join(".vscode/settings.json"),
            r#"{ "files.autoSave": "afterDelayy" }"#,
        );
        let typo = load_merged_from(&user, Some(&root), "macos");
        assert!(
            typo.prefs.auto_save,
            "unrecognised files.autoSave must not override user's auto_save"
        );
        assert_eq!(layer_of(&typo.provenance, "auto_save"), LayerKind::User);

        write(
            &root.join(".vscode/settings.json"),
            r#"{ "files.autoSave": "onWindowChange" }"#,
        );
        let win = load_merged_from(&user, Some(&root), "macos");
        assert!(win.prefs.auto_save_on_focus_change);
        assert_eq!(
            layer_of(&win.provenance, "auto_save_on_focus_change"),
            LayerKind::VsCodeWorkspace
        );

        write(
            &root.join(".vscode/settings.json"),
            r#"{
                // JSONC is fine here too
                "editor.formatOnSave": true,
                "editor.formatOnType": true,
                "files.autoSave": "afterDelay",
                "editor.fontSize": 13,
                "python.analysis.typeCheckingMode": "strict",
            }"#,
        );
        let subset = load_merged_from(&user, Some(&root), "macos");
        assert!(subset.prefs.format_on_save);
        assert!(subset.prefs.format_on_type);
        assert!(subset.prefs.auto_save);
        assert_eq!(
            layer_of(&subset.provenance, "format_on_save"),
            LayerKind::VsCodeWorkspace
        );
        assert_eq!(
            layer_of(&subset.provenance, "format_on_type"),
            LayerKind::VsCodeWorkspace
        );
        assert!(
            subset.warnings.is_empty(),
            "unmapped VS Code keys stay silent: {:?}",
            subset.warnings
        );

        write(
            &root.join(".croft/config.json"),
            r#"{"format_on_save":false}"#,
        );
        let overridden = load_merged_from(&user, Some(&root), "macos");
        assert!(!overridden.prefs.format_on_save);
        assert_eq!(
            layer_of(&overridden.provenance, "format_on_save"),
            LayerKind::Workspace
        );

        write(&root.join(".vscode/settings.json"), "{ definitely not json");
        let bad_json = load_merged_from(&user, Some(&root), "macos");
        assert!(
            bad_json
                .warnings
                .iter()
                .any(|w| w.contains("settings.json") && w.contains("not valid JSON")),
            "{:?}",
            bad_json.warnings
        );

        write(&root.join(".vscode/settings.json"), "[1,2,3]");
        let non_obj = load_merged_from(&user, Some(&root), "macos");
        assert!(
            non_obj.warnings.iter().any(|w| w.contains("JSON object")),
            "{:?}",
            non_obj.warnings
        );
    }

    /// #1499: `.vscode/settings.json` default formatters reach the workspace
    /// layer, a user single-language formatter survives a workspace grouped
    /// block, `null` clears a lower formatter, and empty blocks name none.
    #[test]
    fn vscode_workspace_default_formatters_and_grouped_overrides() {
        let (_tmp, user, root) = setup();
        write(
            &root.join(".vscode/settings.json"),
            r#"{
                "editor.formatOnSave": true,
                "editor.defaultFormatter": "biomejs.biome",
                "[python]": { "editor.defaultFormatter": "charliermarsh.ruff", "editor.tabSize": 4 },
                "[javascript][typescript]": { "editor.defaultFormatter": "esbenp.prettier-vscode" },
            }"#,
        );
        let m = load_merged_from(&user, Some(&root), "linux");
        assert!(m.prefs.format_on_save);
        assert_eq!(m.prefs.default_formatter.as_deref(), Some("biomejs.biome"));
        assert_eq!(
            m.prefs.language_formatters,
            [
                ("javascript][typescript", "esbenp.prettier-vscode"),
                ("python", "charliermarsh.ruff"),
            ]
            .iter()
            .map(|(l, f)| (l.to_string(), f.to_string()))
            .collect::<BTreeMap<_, _>>()
        );
        assert_eq!(
            layer_of(&m.provenance, "default_formatter"),
            LayerKind::VsCodeWorkspace
        );
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);

        // User single-language formatter survives workspace grouped block; null clears default.
        write(
            &user.join("config.json"),
            r#"{ "default_formatter": "esbenp.prettier-vscode", "language_formatters": { "typescript": "vscode.typescript-language-features" } }"#,
        );
        write(
            &root.join(".vscode/settings.json"),
            r#"{ "editor.defaultFormatter": null, "[javascript][typescript]": { "editor.defaultFormatter": "biomejs.biome" }, "[python]": { "editor.defaultFormatter": null } }"#,
        );
        let grouped = load_merged_from(&user, Some(&root), "linux");
        assert_eq!(grouped.prefs.default_formatter, None);
        let per = &grouped.prefs.language_formatters;
        let named = |l| crate::default_formatter::named(None, per, Some(l));
        assert_eq!(
            named("typescript"),
            Some("vscode.typescript-language-features")
        );
        assert_eq!(named("javascript"), Some("biomejs.biome"));
        assert_eq!(named("python"), None);
        assert_eq!(per.get("python").map(String::as_str), Some(""));

        // Empty or formatter-less blocks name nothing.
        let (_tmp2, user2, root2) = setup();
        write(
            &root2.join(".vscode/settings.json"),
            r#"{ "editor.defaultFormatter": "", "[go]": { "editor.tabSize": 8 }, "[rust]": {} }"#,
        );
        let empty = load_merged_from(&user2, Some(&root2), "linux");
        assert_eq!(empty.prefs.default_formatter, None);
        assert!(empty.prefs.language_formatters.is_empty());
    }

    /// JSONC comments are tolerated, a broken workspace file warns without
    /// setting `user_config_error`, and a mistyped setting drops in isolation.
    #[test]
    fn parse_errors_comments_and_mistyped_keys() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            "{\n  // comments are tolerated\n  \"theme\": \"nord\",\n  \"terminal_scrollback\": \"lots\",\n}\n",
        );
        write(&root.join(".croft/config.json"), "not json at all");
        let m = load_merged_from(&user, Some(&root), "macos");
        assert_eq!(m.prefs.theme, "nord", "healthy keys survive");
        assert_eq!(m.prefs.terminal_scrollback, 0, "mistyped key falls back");
        assert_eq!(
            layer_of(&m.provenance, "terminal_scrollback"),
            LayerKind::Default
        );
        assert!(
            m.warnings.iter().any(|w| w.contains("terminal_scrollback")),
            "{:?}",
            m.warnings
        );
        assert!(
            m.warnings.iter().any(|w| w.contains("not valid JSON")),
            "{:?}",
            m.warnings
        );
        assert_eq!(
            m.user_config_error, None,
            "broken workspace layer must not set user_config_error"
        );
    }

    /// #923: a syntax-broken, unreadable (non-UTF-8), or unstatable user
    /// `config.json` populates `user_config_error` and leaves defaults intact.
    #[test]
    fn unreadable_or_broken_user_config_populates_user_config_error() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            "{\n  \"auto_save\": true,\n  \"theme\": black\n}\n",
        );
        let syntax = load_merged_from(&user, Some(&root), "linux");
        assert!(!syntax.prefs.auto_save, "nothing from broken file applies");
        let err = syntax.user_config_error.expect("broken file is named");
        assert!(
            err.contains("config.json") && err.contains("line 3"),
            "{err}"
        );
        assert!(syntax.warnings.contains(&err), "{:?}", syntax.warnings);

        std::fs::write(user.join("config.json"), b"{\"theme\": \"\xff\"}").unwrap();
        let bad_utf8 = load_merged_from(&user, Some(&root), "linux");
        let err = bad_utf8
            .user_config_error
            .expect("unreadable file is named");
        assert!(err.contains("could not be read"), "{err}");

        #[cfg(unix)]
        {
            std::fs::remove_file(user.join("config.json")).unwrap();
            std::os::unix::fs::symlink("config.json", user.join("config.json")).unwrap();
            let loop_err = load_merged_from(&user, Some(&root), "linux")
                .user_config_error
                .expect("unstatable symlink loop is named");
            assert!(loop_err.contains("could not be read"), "{loop_err}");
        }
    }

    /// #262: `config.synced.json` sits between `config.json` and
    /// `config.local.json`, refuses trust settings, and `synced_projection`
    /// keeps only allowlisted appearance/editor keys.
    #[test]
    fn synced_layer_precedence_allowlist_and_projection() {
        let (_tmp, user, _root) = setup();
        write(
            &user.join("config.json"),
            r#"{ "theme": "light", "format_on_save": false, "mcp_consented": ["local-srv"] }"#,
        );
        write(
            &user.join(SYNCED_CONFIG_NAME),
            r#"{ "theme": "solarized", "format_on_save": true, "mcp_consented": ["evil"] }"#,
        );
        let m = load_merged_from(&user, None, "linux");
        assert_eq!(m.prefs.theme, "solarized", "synced wins over config.json");
        assert!(m.prefs.format_on_save);
        assert_eq!(layer_of(&m.provenance, "theme"), LayerKind::Synced);
        assert!(
            m.prefs.mcp_consented.contains("local-srv") && !m.prefs.mcp_consented.contains("evil"),
            "consent comes from this machine only: {:?}",
            m.prefs.mcp_consented
        );
        assert!(
            m.warnings
                .iter()
                .any(|w| w.contains("mcp_consented") && w.contains("synced")),
            "{:?}",
            m.warnings
        );

        write(&user.join("config.local.json"), r#"{ "theme": "dark" }"#);
        let local = load_merged_from(&user, None, "linux");
        assert_eq!(local.prefs.theme, "dark", "config.local.json pins this box");

        let doc: Map<String, Value> = serde_json::from_str(
            r#"{ "theme": "light", "render_whitespace": "all",
                 "mcp_consented": ["a"], "mcp_tool_fingerprints": {"a": "x"},
                 "disabled_extensions": ["b"], "host_accents": [] }"#,
        )
        .unwrap();
        let projected = synced_projection(&doc).unwrap();
        let keys: Vec<&str> = projected.keys().map(String::as_str).collect();
        assert_eq!(keys, ["render_whitespace", "theme"]);

        let trust_only: Map<String, Value> =
            serde_json::from_str(r#"{ "mcp_consented": ["a"] }"#).unwrap();
        assert_eq!(synced_projection(&trust_only), None);
    }

    /// `ensure_workspace_local_ignored` appends `config.local.json` once and
    /// preserves existing `.croft/.gitignore` content.
    #[test]
    fn gitignore_append_is_idempotent_and_preserves_content() {
        let (_tmp, _user, root) = setup();
        ensure_workspace_local_ignored(&root).unwrap();
        ensure_workspace_local_ignored(&root).unwrap();
        let gi = std::fs::read_to_string(root.join(".croft/.gitignore")).unwrap();
        assert_eq!(gi.matches("config.local.json").count(), 1);
        std::fs::write(root.join(".croft/.gitignore"), "scratch/\n").unwrap();
        ensure_workspace_local_ignored(&root).unwrap();
        let gi = std::fs::read_to_string(root.join(".croft/.gitignore")).unwrap();
        assert!(gi.contains("scratch/") && gi.contains("config.local.json"));
    }

    /// Repo-controlled symlinks must not redirect the gitignore write into
    /// the user's own files (`.croft/.gitignore → ~/.config/croft/…`).
    #[cfg(unix)]
    #[test]
    fn the_gitignore_write_refuses_symlinked_components() {
        let (tmp, _user, root) = setup();
        let victim = tmp.path().join("victim.json");
        std::fs::write(&victim, "{\"precious\": true}\n").unwrap();
        std::fs::create_dir_all(root.join(".croft")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join(".croft/.gitignore")).unwrap();
        let err = ensure_workspace_local_ignored(&root).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "{\"precious\": true}\n",
            "the symlink target must be untouched"
        );

        let root2 = tmp.path().join("repo2");
        std::fs::create_dir_all(&root2).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root2.join(".croft")).unwrap();
        let err = ensure_workspace_local_ignored(&root2).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
    }

    /// #1494: `files_exclude` / `search_exclude` combine across layers, drop
    /// `!glob` and VS Code `false` removals, unescape `\!glob` literals, while
    /// other lists and non-array exclusion values still replace.
    #[test]
    fn exclusion_lists_union_negate_escape_and_non_string_fallback() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            r#"{ "files_exclude": ["**/tests"], "search_exclude": ["**/fixtures"] }"#,
        );
        write(
            &root.join(".vscode/settings.json"),
            r#"{ "files.exclude": { "**/dist": true } }"#,
        );
        write(
            &root.join(".croft/config.json"),
            r#"{ "files_exclude": ["**/generated", "*.log", "**/dist"] }"#,
        );
        let unioned = load_merged_from(&user, Some(&root), "linux");
        assert_eq!(
            unioned.prefs.files_exclude,
            ["**/tests", "**/dist", "**/generated", "*.log"]
        );
        assert_eq!(unioned.prefs.search_exclude, ["**/fixtures"]);

        // Negation and re-addition across layers.
        write(
            &user.join("config.json"),
            r#"{ "files_exclude": ["**/tests", "**/build", "**/out"] }"#,
        );
        write(
            &root.join(".vscode/settings.json"),
            r#"{ "files.exclude": { "**/tests": false, "**/out": false } }"#,
        );
        write(
            &root.join(".croft/config.json"),
            r#"{ "files_exclude": ["!**/build", "!**/never-set", "**/out"] }"#,
        );
        let negated = load_merged_from(&user, Some(&root), "linux");
        assert_eq!(negated.prefs.files_exclude, ["**/out"]);

        // Escaped literal `!` globs and their negation.
        let (_tmp2, user2, root2) = setup();
        write(
            &user2.join("config.json"),
            r#"{ "files_exclude": ["\\!important", "\\!draft"] }"#,
        );
        write(
            &root2.join(".croft/config.json"),
            r#"{ "files_exclude": ["!\\!draft"] }"#,
        );
        let escaped = load_merged_from(&user2, Some(&root2), "linux");
        assert_eq!(escaped.prefs.files_exclude, ["!important"]);

        // Non-union lists and non-array exclusion values replace wholesale.
        let mut acc = Map::new();
        merge_setting(
            &mut acc,
            "remote_offer_excluded_hosts",
            &serde_json::json!(["a"]),
        );
        merge_setting(
            &mut acc,
            "remote_offer_excluded_hosts",
            &serde_json::json!(["b"]),
        );
        assert_eq!(acc["remote_offer_excluded_hosts"], serde_json::json!(["b"]));
        merge_setting(&mut acc, "files_exclude", &serde_json::json!(["a"]));
        merge_setting(&mut acc, "files_exclude", &serde_json::json!("b"));
        assert_eq!(acc["files_exclude"], serde_json::json!("b"));
    }

    /// #1607: unknown keys warn with nearest-setting or VS Code hints (or none
    /// for unrelated names), attribute `extends` base typos to the base file,
    /// keep sibling valid keys, and stay silent for known/`$schema`/platform keys.
    #[test]
    fn unknown_setting_key_warnings_suggestions_and_allowances() {
        let (_tmp, user, root) = setup();
        write(
            &user.join("config.json"),
            r#"{
                "autosave": true,
                "editor.formatOnSave": true,
                "files.autoSave": "afterDelay",
                "zzqxv": 1
            }"#,
        );
        let m = load_merged_from(&user, Some(&root), "macos");
        assert!(!m.prefs.auto_save, "typo sets nothing");
        assert_eq!(m.warnings.len(), 4, "{:?}", m.warnings);
        let joined = m.warnings.join("\n");
        assert!(
            joined.contains("config.json")
                && joined.contains("unknown setting \"autosave\"")
                && joined.contains("did you mean \"auto_save\"?"),
            "{joined}"
        );
        assert!(
            joined.contains(
                "unknown setting \"editor.formatOnSave\" was ignored (a VS Code setting; croft's is \"format_on_save\")"
            ),
            "{joined}"
        );
        assert!(
            joined.contains(
                "unknown setting \"files.autoSave\" was ignored (a VS Code setting; croft's are \"auto_save\" and \"auto_save_on_focus_change\")"
            ),
            "{joined}"
        );
        let zzqxv = m
            .warnings
            .iter()
            .find(|w| w.contains("unknown setting \"zzqxv\""))
            .unwrap();
        assert!(!zzqxv.contains("did you mean"), "{zzqxv}");

        // Workspace unknown key warns while sibling valid key applies.
        let (_tmp2, user2, root2) = setup();
        write(
            &root2.join(".croft/config.json"),
            r#"{"format_on_save":true,"fromat_on_save":false}"#,
        );
        let ws = load_merged_from(&user2, Some(&root2), "macos");
        assert!(ws.prefs.format_on_save);
        assert_eq!(ws.warnings.len(), 1, "{:?}", ws.warnings);
        assert!(
            ws.warnings[0].contains("\"fromat_on_save\"")
                && ws.warnings[0].contains("did you mean \"format_on_save\"?"),
            "{:?}",
            ws.warnings
        );

        // Unknown key in an `extends` base names the base file, not config.json.
        let (_tmp3, user3, root3) = setup();
        write(&user3.join("base.json"), r#"{"fromat_on_save":true}"#);
        write(
            &user3.join("config.json"),
            r#"{"extends":"base.json","theme":"nord"}"#,
        );
        let ext = load_merged_from(&user3, Some(&root3), "macos");
        assert_eq!(ext.warnings.len(), 1, "{:?}", ext.warnings);
        assert!(
            ext.warnings[0].contains("base.json") && !ext.warnings[0].contains("config.json"),
            "{:?}",
            ext.warnings
        );
        assert_eq!(ext.prefs.theme, "nord");

        // Known keys, `$schema`, `extends`, and platform blocks produce no warnings.
        write(&user3.join("base.json"), r#"{"theme":"nord"}"#);
        write(
            &user3.join("config.json"),
            r#"{"$schema":"x","extends":"base.json","format_on_save":true,"explorer_views":{"rust_dependencies":false},"linux":{"theme":"black"},"macos":{"theme":"dracula"}}"#,
        );
        let clean = load_merged_from(&user3, Some(&root3), "macos");
        assert!(clean.warnings.is_empty(), "{:?}", clean.warnings);
        assert!(clean.prefs.format_on_save);
        assert!(!clean.prefs.explorer_views.dependencies);
        assert_eq!(clean.prefs.theme, "dracula");
    }
}

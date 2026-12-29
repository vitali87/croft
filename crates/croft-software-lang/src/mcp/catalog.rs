//! The curated MCP-server catalog: the "Available" tier of the Extensions
//! panel. Catalog entries (bundled in [`manifest::CATALOG_MANIFESTS`]) are
//! vetted sidecars the user can *add*; adding one writes its manifest into the
//! user extensions dir, after which it loads like any installed extension —
//! Available → Add → Installed → Enable → (provision on first use).
//!
//! This module owns only the data + the add action; the panel surfaces it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::ext_manifest::{self as manifest, ExtensionSummary};

/// Every catalog entry's identity (id/name/description), unfiltered.
fn catalog_summaries() -> Vec<ExtensionSummary> {
    manifest::summaries(manifest::CATALOG_MANIFESTS)
}

/// The catalog manifest source whose declared id matches `id`, if any.
fn find_source(id: &str) -> Option<&'static str> {
    manifest::CATALOG_MANIFESTS
        .iter()
        .copied()
        .find(|s| manifest::parse(s).map(|m| m.id == id).unwrap_or(false))
}

/// Ids of the bundled built-ins, which are installed everywhere.
pub fn bundled_ids() -> BTreeSet<String> {
    manifest::summaries(manifest::BUNDLED_MANIFESTS)
        .into_iter()
        .map(|s| s.id)
        .collect()
}

/// Ids already installed: the bundled built-ins plus every manifest under the
/// user extensions dir. A catalog entry whose id is here is no longer "available".
pub fn installed_ids(user_dir: &Path) -> BTreeSet<String> {
    let mut ids = bundled_ids();
    for src in manifest::read_extension_sources(user_dir) {
        if let Ok(m) = manifest::parse(&src) {
            ids.insert(m.id);
        }
    }
    ids
}

/// Catalog entries not in `installed` — pure, for hermetic testing.
fn available_from(installed: &BTreeSet<String>) -> Vec<ExtensionSummary> {
    catalog_summaries()
        .into_iter()
        .filter(|s| !installed.contains(&s.id))
        .collect()
}

/// The entries available to add (not yet installed): the bundled catalog plus
/// the signed remote index, deduped (bundled wins) and minus what's installed.
/// Reads the real user extensions dir and the verified index cache.
pub fn available() -> Vec<ExtensionSummary> {
    let installed = installed_ids(&manifest::user_extensions_dir());
    let mut out = available_from(&installed);
    let bundled_catalog_ids: BTreeSet<String> =
        catalog_summaries().into_iter().map(|s| s.id).collect();
    out.extend(crate::mcp::registry_index::available_summaries(
        &bundled_catalog_ids,
        &installed,
    ));
    out
}

/// Write a catalog entry's manifest into `dir/<id>/extension.toml` — pure over
/// the target dir, for hermetic testing.
fn write_into(dir: &Path, id: &str, was_disabled: bool) -> Result<PathBuf> {
    let source = find_source(id).with_context(|| format!("no catalog entry '{id}'"))?;
    let _held = hold_now(dir)?;
    let body = source.as_bytes();
    let there = holds_already(dir, id, body)?;
    crate::mcp::registry_index::put_manifest(dir, id, there, body, was_disabled, None)
}

/// Whether the user's settings beside the extensions folder `dir` have `id`
/// disabled.
pub fn is_disabled(dir: &Path, id: &str) -> bool {
    dir.parent()
        .is_some_and(|config_dir| crate::config_layers::is_extension_disabled_in(config_dir, id))
}

/// Whether the manifest of `id` in `dir` is exactly `body` already, and `None`
/// when there is none. An error
/// when it has one croft may not replace: the user's own, or one that cannot be
/// read to tell.
pub(super) fn holds_already(dir: &Path, id: &str, body: &[u8]) -> Result<Option<bool>> {
    let path = dir.join(id).join("extension.toml");
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {path:?}")),
        Ok(there) if there == body => Ok(Some(true)),
        Ok(_) if is_removable(dir, id) => Ok(Some(false)),
        Ok(_) => anyhow::bail!(
            "'{id}' is already there as an extension of your own; move {:?} away first",
            dir.join(id)
        ),
    }
}

/// Add (install) an entry. A bundled catalog entry materializes from its
/// embedded manifest into `extensions_dir` (the app's own, as for
/// [`uninstall_in`]); a remote (signed-index) entry is fetched and its sha256
/// verified against the index before it is written there. Either way it loads like any installed extension on next refresh.
/// `was_disabled` is whether it was disabled ([`is_disabled`]) when the user
/// asked for it, which turns it on.
pub fn install_in(extensions_dir: &Path, id: &str, was_disabled: bool) -> Result<PathBuf> {
    if find_source(id).is_some() {
        write_into(extensions_dir, id, was_disabled)
    } else {
        crate::mcp::registry_index::install_remote_in(extensions_dir, id, was_disabled)
    }
}

/// Whether `id` names a catalog entry. Only catalog-sourced extensions are
/// croft-removable: croft wrote their manifest and can re-create it from the
/// catalog with one keystroke, so uninstalling is reversible. A user-dropped
/// manifest (not in the catalog) is the user's own file and is never deleted
/// by croft — see the "never delete user files unilaterally" rule.
pub fn is_catalog_entry(id: &str) -> bool {
    find_source(id).is_some()
}

/// The file beside a manifest croft installed that says so: the sha256 of each manifest croft put there, one per line. The index
/// can drop an entry, and a machine that installs from bundles never has one.
const ADDED_BY_CROFT: &str = ".croft-added";

/// Note that croft is about to put a manifest with `sha256` into `ext_dir`.
/// The earlier ones stay, since the manifest is replaced only after this, and
/// so does one that croft put there before it kept notes.
pub(super) fn note_added(ext_dir: &Path, sha256: &str) -> Result<()> {
    let path = ext_dir.join(ADDED_BY_CROFT);
    let mut known = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        std::fs::read(ext_dir.join("extension.toml"))
            .map(|there| format!("{}\n", crate::net::sha256_hex(&there)))
            .unwrap_or_default()
    });
    if !known.lines().any(|line| line == sha256) {
        known.push_str(sha256);
        known.push('\n');
        write_whole(&path, known.as_bytes())?;
    }
    Ok(())
}

/// Write `path`, whole or not at all.
pub(super) fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.trim_start_matches('.');
    let tmp = path.with_file_name(format!(".{name}.tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("writing {path:?}"))
}

/// Whether croft noted that it installed `id`, or cannot tell. Such a croft
/// also saves which manifest a consent is for, so a consent that does not say
/// may be about an earlier manifest, whose note went with an uninstall.
pub fn has_install_note(dir: &Path, id: &str) -> bool {
    std::fs::symlink_metadata(dir.join(id).join(ADDED_BY_CROFT))
        .map_or_else(|e| e.kind() != std::io::ErrorKind::NotFound, |_| true)
}

/// Whether croft may uninstall the `id` in the extensions folder `dir`: croft
/// wrote its manifest, so nothing of the user's is lost. That is what the note
/// beside it says, for as long as the manifest is the one croft wrote. Without
/// a note it was added before croft kept notes, and an entry in the catalog or the signed index counts. Any other manifest
/// is the user's own file and never deleted; see the "never delete user files
/// unilaterally" rule.
pub fn is_removable(dir: &Path, id: &str) -> bool {
    let ext_dir = dir.join(id);
    match std::fs::read_to_string(ext_dir.join(ADDED_BY_CROFT)) {
        Ok(known) => std::fs::read(ext_dir.join("extension.toml")).is_ok_and(|manifest| {
            let sha256 = crate::net::sha256_hex(&manifest);
            known.lines().any(|line| line == sha256)
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => is_listed(id),
        // There is a note, and it cannot be read: nothing says it is croft's.
        Err(_) => false,
    }
}

/// An installed extension that the catalog or the index lists with a manifest
/// other than the one that is there.
#[derive(Debug, PartialEq, Eq)]
pub struct Relisted {
    pub id: String,
    /// The versions the two manifests give, if they give one.
    pub installed: Option<String>,
    pub listed: Option<String>,
    /// Whether the listed one was installed before and then replaced, as by an
    /// offline bundle.
    pub had_before: bool,
}

/// The extensions in `dir` that croft installed ([`is_removable`]) and that are
/// [`Relisted`] now. The user's own are never among them.
pub fn relisted(dir: &Path) -> Vec<Relisted> {
    let sources = manifest::read_extension_sources(dir);
    let installed = sources.iter().filter_map(|src| {
        let there = manifest::parse(src).ok()?;
        let (sha256, listed) = match find_source(&there.id) {
            Some(src) => (
                crate::net::sha256_hex(src.as_bytes()),
                manifest::parse(src).ok()?.version,
            ),
            None => crate::mcp::registry_index::listed_manifest(&there.id)
                .map(|(sha256, version)| (sha256, Some(version)))?,
        };
        if manifest_sha256(dir, &there.id)? == sha256 || !is_removable(dir, &there.id) {
            return None;
        }
        let known = std::fs::read_to_string(dir.join(&there.id).join(ADDED_BY_CROFT));
        Some(Relisted {
            had_before: known.is_ok_and(|known| known.lines().any(|line| line == sha256)),
            id: there.id,
            installed: there.version,
            listed,
        })
    });
    installed.collect()
}

/// Whether AVAILABLE can list `id` once it is uninstalled. One that came from
/// a bundle need not be in the index this machine has.
pub fn is_listed(id: &str) -> bool {
    is_catalog_entry(id) || crate::mcp::registry_index::is_index_entry(id)
}

/// Keep other croft processes from installing or uninstalling in `dir` while
/// the result is held: a program and the manifest that names it are two steps.
/// `None` when another one is at it and `wait` is false.
pub(super) fn hold(dir: &Path, wait: bool) -> Result<Option<std::fs::File>> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {dir:?}"))?;
    let path = dir.join(".lock");
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {path:?}"))?;
    if wait {
        file.lock().with_context(|| format!("locking {path:?}"))?;
        return Ok(Some(file));
    }
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e).with_context(|| format!("locking {path:?}")),
    }
}

/// [`hold`] for the UI thread, which does not wait for another croft to finish.
/// It does try for a moment: a child process croft is just starting shares a
/// lock already released here until it runs its own program.
fn hold_now(dir: &Path) -> Result<std::fs::File> {
    for _ in 0..10 {
        if let Some(held) = hold(dir, false)? {
            return Ok(held);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    anyhow::bail!("another croft is changing the extensions; try again when it is done")
}

/// Remove an added entry's manifest under `dir`, for hermetic testing.
/// Errors unless croft added `id` ([`is_removable`]): an index entry such as
/// CodeQL (#1842) uninstalls too. Called on the UI thread, so it does not wait
/// for an install elsewhere to end.
fn remove_from(dir: &Path, store: &Path, id: &str, seen: Option<&str>) -> Result<()> {
    let _held = hold_now(dir)?;
    if let Some(seen) = seen
        && manifest_sha256(dir, id).is_some_and(|now| now != seen)
    {
        anyhow::bail!("it was replaced in the meantime; look at it again first");
    }
    if !is_removable(dir, id) {
        anyhow::bail!(
            "'{id}' is not from the catalog or the extension index; croft only uninstalls what it added"
        );
    }
    // Only the manifest croft wrote: anything else in the dir is the user's,
    // so the dir goes only once it is empty.
    let ext_dir = dir.join(id);
    let manifest = ext_dir.join("extension.toml");
    let brings_program = std::fs::read_to_string(&manifest)
        .ok()
        .and_then(|src| crate::ext_manifest::parse(&src).ok())
        .is_some_and(|m| m.runtime.is_some());
    if manifest.exists() {
        std::fs::remove_file(&manifest).with_context(|| format!("removing {manifest:?}"))?;
    }
    let _ = std::fs::remove_file(ext_dir.join(ADDED_BY_CROFT));
    let _ = std::fs::remove_dir(&ext_dir);
    // Its program goes with it, after the manifest that names it. Only croft
    // writes there, so nothing of the user's is in it.
    if brings_program {
        crate::ext_payload::remove(store, id)?;
    }
    Ok(())
}

/// Remove an added catalog extension from an explicit user-extensions dir (see
/// `prefs::save_mcp_consent_in` for why the dir is a parameter).
///
/// `seen` is the [`manifest_sha256`] of the one the user confirmed: another
/// that was installed over it since stays.
pub fn uninstall_in(extensions_dir: &Path, id: &str, seen: Option<&str>) -> Result<()> {
    remove_from(extensions_dir, &crate::ext_payload::store_dir()?, id, seen)
}

/// The sha256 of the manifest `id` has in `dir`, if it has one.
pub fn manifest_sha256(dir: &Path, id: &str) -> Option<String> {
    let manifest = std::fs::read(dir.join(id).join("extension.toml")).ok()?;
    Some(crate::net::sha256_hex(&manifest))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #465: csvlens is offered under AVAILABLE and leaves the list once added.
    #[test]
    fn csvlens_is_in_the_catalog_until_installed() {
        let none = BTreeSet::new();
        assert!(
            available_from(&none).iter().any(|s| s.id == "csvlens"),
            "csvlens is a catalog entry"
        );
        let installed: BTreeSet<String> = ["csvlens".to_string()].into_iter().collect();
        assert!(!available_from(&installed).iter().any(|s| s.id == "csvlens"));
    }

    /// #1842: CodeQL is neither built in nor bundled in the catalog. It comes
    /// from the signed index, under AVAILABLE until added, and croft can
    /// uninstall it again: an index entry is croft's to remove too.
    #[test]
    fn codeql_comes_from_the_index_and_uninstalls() {
        use crate::mcp::registry_index::{CODEQL_MANIFEST, available_summaries};
        assert!(!bundled_ids().contains("codeql"));
        assert!(!is_catalog_entry("codeql"));
        let cache = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
        crate::mcp::registry_index::cache_index_for_test(&[CODEQL_MANIFEST]);
        let dir = tempfile::tempdir().unwrap();
        let offered = |dir: &Path| {
            available_summaries(&BTreeSet::new(), &installed_ids(dir))
                .iter()
                .any(|s| s.id == "codeql" && !s.builtin)
        };
        assert!(offered(dir.path()), "under AVAILABLE");
        let added = dir.path().join("codeql");
        std::fs::create_dir_all(&added).unwrap();
        std::fs::write(added.join("extension.toml"), CODEQL_MANIFEST).unwrap();
        assert!(!offered(dir.path()), "added, it leaves AVAILABLE");
        uninstall_in(dir.path(), "codeql", None).expect("an index entry uninstalls");
        assert!(!added.exists());
        assert!(offered(dir.path()), "and is back under AVAILABLE");
    }

    /// #3095: what croft installed and the catalog or the index now lists with
    /// another manifest is on offer again; the user's own never is.
    #[test]
    fn a_replaced_listing_is_seen_and_the_users_own_is_left_out() {
        use crate::mcp::registry_index::{CODEQL_MANIFEST, cache_index_for_test};
        let cache = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
        cache_index_for_test(&[CODEQL_MANIFEST]);
        let dir = tempfile::tempdir().unwrap();
        let put = |id: &str, body: &str, noted: bool| {
            let ext = dir.path().join(id);
            std::fs::create_dir_all(&ext).unwrap();
            if noted {
                note_added(&ext, &crate::net::sha256_hex(body.as_bytes())).unwrap();
            }
            std::fs::write(ext.join("extension.toml"), body).unwrap();
        };
        let time = find_source("mcp-time").unwrap();
        put("codeql", CODEQL_MANIFEST, true);
        put("mcp-time", time, true);
        assert_eq!(relisted(dir.path()), [], "both are what is listed");

        let older = format!("{CODEQL_MANIFEST}# older\n");
        put("codeql", &older, true);
        put("mcp-time", &format!("{time}# mine\n"), false);
        let there = relisted(dir.path());
        assert_eq!(there.len(), 1, "{there:?}");
        assert_eq!(there[0].id, "codeql");
        assert_eq!(there[0].listed.as_deref(), Some("1.0.0"));
        assert!(there[0].had_before, "the listed one was here first");
    }

    #[test]
    fn catalog_lists_the_seeded_servers() {
        let ids: Vec<String> = catalog_summaries().into_iter().map(|s| s.id).collect();
        for id in ["mcp-fetch", "mcp-time", "mcp-markitdown"] {
            assert!(
                ids.contains(&id.to_string()),
                "catalog missing {id}: {ids:?}"
            );
        }
    }

    #[test]
    fn available_excludes_installed_ids() {
        let mut installed = BTreeSet::new();
        installed.insert("mcp-fetch".to_string());
        let avail: Vec<String> = available_from(&installed)
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(
            !avail.contains(&"mcp-fetch".to_string()),
            "added entry must drop out"
        );
        assert!(
            avail.contains(&"mcp-time".to_string()),
            "others stay available"
        );
    }

    #[test]
    fn install_writes_a_loadable_manifest_and_rejects_unknown() {
        let tmp = std::env::temp_dir().join(format!("croft-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let path = write_into(&tmp, "mcp-time", false).expect("writes the manifest");
        assert!(path.is_file());
        let m = manifest::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(m.id, "mcp-time");
        assert_eq!(m.mcp_servers.len(), 1);
        assert_eq!(m.commands.len(), 1);
        assert!(write_into(&tmp, "no-such-entry", false).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn uninstall_removes_a_catalog_entry_and_refuses_non_catalog_ids() {
        let tmp = std::env::temp_dir().join(format!("croft-catalog-rm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // Install then uninstall round-trips the manifest dir off disk.
        let path = write_into(&tmp, "mcp-time", false).expect("writes the manifest");
        assert!(path.is_file());
        remove_from(&tmp, Path::new("/nonexistent"), "mcp-time", None)
            .expect("uninstalls the catalog entry");
        assert!(!tmp.join("mcp-time").exists(), "manifest dir must be gone");
        // A file the user put beside the manifest stays, and so its dir.
        write_into(&tmp, "mcp-time", false).unwrap();
        std::fs::write(tmp.join("mcp-time/notes.md"), "mine").unwrap();
        remove_from(&tmp, Path::new("/nonexistent"), "mcp-time", None)
            .expect("uninstalls the catalog entry");
        assert!(!tmp.join("mcp-time/extension.toml").exists());
        assert!(
            tmp.join("mcp-time/notes.md").is_file(),
            "the user's file stays"
        );
        // One installed over the one that was confirmed stays.
        let path = write_into(&tmp, "mcp-time", false).unwrap();
        let seen = Some("0".repeat(64));
        let why = remove_from(&tmp, Path::new("/nonexistent"), "mcp-time", seen.as_deref());
        assert!(why.unwrap_err().to_string().contains("replaced"));
        assert!(path.is_file());
        // Once edited it is the user's: neither removed nor replaced.
        let path = write_into(&tmp, "mcp-time", false).unwrap();
        std::fs::write(&path, "# mine").unwrap();
        assert!(remove_from(&tmp, Path::new("/nonexistent"), "mcp-time", None).is_err());
        assert!(write_into(&tmp, "mcp-time", false).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# mine");
        // One that cannot be read is not taken for missing.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let why = write_into(&tmp, "mcp-time", false).unwrap_err().to_string();
        assert!(why.contains("reading"), "{why}");
        // A user-dropped (non-catalog) extension is the user's file: refuse it,
        // and leave any such dir untouched.
        let user_dir = tmp.join("my-own-ext");
        std::fs::create_dir_all(&user_dir).unwrap();
        assert!(remove_from(&tmp, Path::new("/nonexistent"), "my-own-ext", None).is_err());
        assert!(user_dir.exists(), "a non-catalog dir is never deleted");
        // Uninstalling an absent catalog entry is a no-op success (idempotent).
        remove_from(&tmp, Path::new("/nonexistent"), "mcp-fetch", None)
            .expect("absent catalog entry is a no-op");
        assert!(is_catalog_entry("mcp-fetch"));
        assert!(!is_catalog_entry("my-own-ext"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A bundled entry written over another manifest of its id, as one from an
    /// older croft, does not take over what the user allowed that one to run.
    #[test]
    fn a_replaced_catalog_entry_loses_its_consent() {
        let config = tempfile::tempdir().unwrap();
        let dir = config.path().join("extensions");
        let consented = || {
            let prefs = crate::prefs::Prefs::load(&config.path().join("config.json"));
            prefs.unwrap().mcp_consented.contains("mcp-time")
        };
        std::fs::create_dir_all(dir.join("mcp-time")).unwrap();
        let older = format!("{}\n# older\n", find_source("mcp-time").unwrap());
        std::fs::write(dir.join("mcp-time/extension.toml"), &older).unwrap();
        let sha256 = crate::net::sha256_hex(older.as_bytes());
        crate::prefs::save_mcp_consent_in(config.path(), "mcp-time", &sha256).unwrap();
        assert!(!has_install_note(&dir, "mcp-time"));
        assert!(consented());
        let commands = crate::mcp::registry::command_ids_of_in_dir(config.path(), "mcp-time");
        let trusted = |print| crate::prefs::trust_mcp_tool_in(config.path(), &commands[0], print);
        assert!(trusted("older") && !trusted("newer"));
        // A write that fails leaves the older one croft's to manage.
        let blocked = format!("mcp-time/.extension.toml.tmp{}", std::process::id());
        std::fs::create_dir(dir.join(&blocked)).unwrap();
        write_into(&dir, "mcp-time", false).unwrap_err();
        std::fs::remove_dir(dir.join(&blocked)).unwrap();
        assert!(is_removable(&dir, "mcp-time"));
        crate::prefs::save_mcp_consent_in(config.path(), "mcp-time", &sha256).unwrap();
        assert!(trusted("older") && !trusted("newer"));
        write_into(&dir, "mcp-time", false).unwrap();
        assert!(!consented());
        assert!(trusted("older") && !trusted("newer"), "nor its tools");
        assert!(has_install_note(&dir, "mcp-time"));
        crate::prefs::save_mcp_consent_in(config.path(), "mcp-time", "sum").unwrap();
        write_into(&dir, "mcp-time", false).unwrap();
        assert!(consented(), "the same manifest again keeps it");
    }

    /// Every uv-provisioned catalog server, run at its pinned version, must
    /// answer `initialize`: an upstream dependency drift (mcp 2.x breaking
    /// the 2026.6.4 Time and Fetch servers, #1297) fails here before a user
    /// hits it. Needs uv and network; run with
    /// `cargo test --bin croft -- --ignored catalog_uv_servers`.
    #[test]
    #[ignore = "needs uv and network"]
    fn catalog_uv_servers_answer_initialize_at_their_pins() {
        use std::io::Write;
        let mut checked = 0;
        for src in manifest::CATALOG_MANIFESTS {
            let doc: toml::Value = toml::from_str(src).unwrap();
            for server in doc
                .get("mcp_servers")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(p) = server.get("provision") else {
                    continue;
                };
                if p.get("kind").and_then(toml::Value::as_str) != Some("uv") {
                    continue;
                }
                let field = |k: &str| p.get(k).and_then(toml::Value::as_str).unwrap().to_string();
                let spec = format!("{}=={}", field("package"), field("version"));
                let mut child = std::process::Command::new("uvx")
                    .args(["--from", &spec, &field("bin")])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"croft","version":"test"}}}"#;
                writeln!(child.stdin.take().unwrap(), "{init}").unwrap();
                let out = child.wait_with_output().unwrap();
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    stdout.contains(r#""id":1,"result""#),
                    "{spec} did not answer initialize:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                checked += 1;
            }
        }
        assert!(checked >= 3, "found {checked} uv catalog servers");
    }
}

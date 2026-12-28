//! An extension as one file, for a machine that cannot reach the index
//! (#3095): `croft extension bundle` writes it where there is a network, and
//! `croft extension install` adds it where there is none.
//!
//! The file is a tar of what an online install downloads: the index and its
//! signature, the manifest, and the program for one target. Installing makes
//! the same checks an online install makes, against the same baked key, so a
//! bundle needs no trust of its own.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::registry_index::{self as index, IndexEntry, SUPPORTED_API_VERSION};
use crate::ext_payload::{self, MAX_PAYLOAD_BYTES};

const INDEX: &str = "index.json";
const SIGNATURE: &str = "index.json.sig";
const MANIFEST: &str = "extension.toml";
const PAYLOAD_SUFFIX: &str = ".tar.xz";

/// Ceiling on each part but the program.
const MAX_PART_BYTES: u64 = 1024 * 1024;

/// What a bundle holds.
#[derive(Default)]
struct Parts {
    index: Vec<u8>,
    signature: Vec<u8>,
    manifest: Vec<u8>,
    /// The program's target triple and archive, for an extension with one.
    payload: Option<(String, Vec<u8>)>,
}

impl Parts {
    fn write(&self) -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut add = |name: &str, body: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o600);
            tar.append_data(&mut header, name, body)
        };
        add(INDEX, &self.index)?;
        add(SIGNATURE, &self.signature)?;
        add(MANIFEST, &self.manifest)?;
        if let Some((triple, body)) = &self.payload {
            add(&format!("{triple}{PAYLOAD_SUFFIX}"), body)?;
        }
        Ok(tar.into_inner()?)
    }

    fn read(from: impl Read) -> Result<Self> {
        let mut parts = Self::default();
        for entry in tar::Archive::new(from).entries()? {
            let entry = entry?;
            let name = entry.path()?.to_string_lossy().into_owned();
            let read = |max| crate::net::read_capped(entry, max);
            match name.strip_suffix(PAYLOAD_SUFFIX) {
                Some(triple) => parts.payload = Some((triple.into(), read(MAX_PAYLOAD_BYTES)?)),
                None => match name.as_str() {
                    INDEX => parts.index = read(MAX_PART_BYTES)?,
                    SIGNATURE => parts.signature = read(MAX_PART_BYTES)?,
                    MANIFEST => parts.manifest = read(MAX_PART_BYTES)?,
                    _ => bail!("it holds {name:?}, which is no part of a bundle"),
                },
            }
        }
        for (name, part) in [
            (INDEX, &parts.index),
            (SIGNATURE, &parts.signature),
            (MANIFEST, &parts.manifest),
        ] {
            ensure!(!part.is_empty(), "it has no {name}");
        }
        Ok(parts)
    }
}

/// The index row for `id`, refused when this croft is too old for it.
fn entry_for(index_bytes: &[u8], id: &str) -> Result<IndexEntry> {
    let entry = index::parse_index(index_bytes)
        .context("the extension index is newer than this croft; update croft")?
        .into_iter()
        .find(|e| e.id == id)
        .with_context(|| format!("the extension index has no '{id}'"))?;
    ensure!(
        entry.api_version <= SUPPORTED_API_VERSION,
        "'{id}' needs a newer croft; update croft"
    );
    Ok(entry)
}

/// Download `id` and everything needed to install it offline on `triple` (this
/// machine's when `None`), checked as an install would check it. Returns the
/// bundle's bytes. The index has one version of each; with `only`, any but the
/// one whose manifest has that sha256 is refused.
pub fn download(id: &str, triple: Option<&str>, only: Option<&str>) -> Result<Vec<u8>> {
    let (index_bytes, signature) = index::fetch_verified_index()?;
    let entry = entry_for(&index_bytes, id)?;
    ensure!(
        only.is_none_or(|sha256| entry.sha256.eq_ignore_ascii_case(sha256)),
        "the extension index has another version of '{id}' than this machine"
    );
    let manifest = index::http_get(&entry.manifest_url)?;
    let parsed = index::checked_manifest(&entry, &manifest)?;
    let payload = if parsed.runtime.is_some() {
        let triple = triple
            .or(ext_payload::host_triple())
            .context("name the machine it is for with --target")?;
        let row = entry.payload_for(Some(triple)).with_context(|| {
            let known: Vec<&str> = entry.payloads.keys().map(String::as_str).collect();
            format!(
                "'{id}' has no program for {triple}; it has: {}",
                known.join(", ")
            )
        })?;
        let body = index::fetch_payload(row)?;
        ext_payload::check(id, row, &body)?;
        Some((triple.to_string(), body))
    } else {
        None
    };
    Parts {
        index: index_bytes,
        signature,
        manifest,
        payload,
    }
    .write()
}

/// Install the bundle at `path` into `extensions_dir` without touching the
/// network. Unless `keep_disabled`, one the user has disabled is turned on.
/// Returns the extension's id.
pub fn install(path: &Path, extensions_dir: &Path, keep_disabled: bool) -> Result<String> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let parts = Parts::read(std::io::BufReader::new(file))
        .with_context(|| format!("{} is not an extension bundle", path.display()))?;
    install_parts(
        parts,
        extensions_dir,
        &ext_payload::store_dir()?,
        &index::INDEX_PUBLIC_KEY,
        keep_disabled,
    )
}

fn install_parts(
    parts: Parts,
    extensions_dir: &Path,
    store: &Path,
    pubkey: &[u8],
    keep_disabled: bool,
) -> Result<String> {
    ensure!(
        index::verify_signature(&parts.index, &parts.signature, pubkey),
        "the bundle's index is not signed by croft; nothing was installed"
    );
    let named = std::str::from_utf8(&parts.manifest)
        .context("manifest is not UTF-8")
        .and_then(|text| Ok(crate::ext_manifest::parse(text)?))?;
    let entry = entry_for(&parts.index, &named.id)?;
    let _: PathBuf = index::install_entry(
        extensions_dir,
        store,
        &entry,
        &parts.manifest,
        !keep_disabled && super::catalog::is_disabled(extensions_dir, &named.id),
        &|_| match &parts.payload {
            Some((triple, body)) if Some(triple.as_str()) == ext_payload::host_triple() => {
                Ok(body.clone())
            }
            Some((triple, _)) => bail!("this bundle is for {triple}, not for this machine"),
            None => bail!("this bundle is missing the extension's program"),
        },
    )?;
    Ok(entry.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::registry_index::CODEQL_MANIFEST;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn signed_bundle(manifest: &str, sha256: &str) -> (Vec<u8>, Vec<u8>) {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let index = serde_json::json!({ "schema": 1, "extensions": [{
            "id": "codeql", "name": "CodeQL", "version": "1.0.0", "api_version": 1,
            "sha256": sha256, "manifest_url": "https://example.invalid",
        }]})
        .to_string()
        .into_bytes();
        let bundle = Parts {
            signature: key.sign(&index).as_ref().to_vec(),
            index,
            manifest: manifest.as_bytes().to_vec(),
            payload: None,
        }
        .write()
        .unwrap();
        (bundle, key.public_key().as_ref().to_vec())
    }

    /// #3095: a machine with no network and no cached index installs from the
    /// file alone, and croft can remove what it added, and only that: the other
    /// extensions in the bundle's index are not thereby croft's.
    #[test]
    fn a_bundle_installs_offline_and_counts_as_croft_s_own() {
        let tmp = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(&tmp.path().join("cache"));
        let (dir, store) = (tmp.path().join("ext"), tmp.path().join("store"));
        let sha = crate::net::sha256_hex(CODEQL_MANIFEST.as_bytes());
        let (bundle, pubkey) = signed_bundle(CODEQL_MANIFEST, &sha);
        let removable = |id| crate::mcp::catalog::is_removable(&dir, id);
        assert!(!removable("codeql"));
        let settings = tmp.path().join("config.json");
        std::fs::write(
            &settings,
            r#"{"disabled_extensions":["codeql"],"mcp_consented":["codeql","other"]}"#,
        )
        .unwrap();
        let parts = Parts::read(bundle.as_slice()).unwrap();
        assert_eq!(
            install_parts(parts, &dir, &store, &pubkey, false).unwrap(),
            "codeql"
        );
        let written = std::fs::read_to_string(dir.join("codeql/extension.toml")).unwrap();
        assert_eq!(written, CODEQL_MANIFEST);
        assert!(removable("codeql"));
        assert!(!index::is_index_entry("codeql"), "the cache is left alone");
        let prefs = crate::prefs::Prefs::load(&settings).unwrap();
        assert!(prefs.disabled_extensions.is_empty(), "added is enabled");
        assert_eq!(
            prefs.mcp_consented,
            ["other".to_string()].into(),
            "what an earlier codeql was allowed to run is forgotten"
        );

        // One that is only sent along stays off where the user has it so.
        crate::prefs::set_extension_disabled_in(tmp.path(), "codeql", true).unwrap();
        let sent = Parts::read(bundle.as_slice()).unwrap();
        install_parts(sent, &dir, &store, &pubkey, true).unwrap();
        let prefs = crate::prefs::Prefs::load(&settings).unwrap();
        assert!(prefs.disabled_extensions.contains("codeql"));

        // The same one again repairs it, and what was allowed stays allowed.
        crate::prefs::save_mcp_consent_in(tmp.path(), "codeql", &sha).unwrap();
        let again = || Parts::read(bundle.as_slice()).unwrap();
        install_parts(again(), &dir, &store, &pubkey, false).unwrap();
        let prefs = crate::prefs::Prefs::load(&settings).unwrap();
        assert!(prefs.mcp_consented.contains("codeql"));

        // An upgrade whose manifest cannot be written leaves the old one as
        // the user had it: switched off.
        crate::prefs::set_extension_disabled_in(tmp.path(), "codeql", true).unwrap();
        let next = format!("{CODEQL_MANIFEST}\n# next\n");
        let next_sha = crate::net::sha256_hex(next.as_bytes());
        let (upgrade, upgrade_key) = signed_bundle(&next, &next_sha);
        let blocked = format!(".extension.toml.tmp{}", std::process::id());
        let blocked = dir.join("codeql").join(blocked);
        std::fs::create_dir(&blocked).unwrap();
        let parts = Parts::read(upgrade.as_slice()).unwrap();
        install_parts(parts, &dir, &store, &upgrade_key, false).unwrap_err();
        std::fs::remove_dir(&blocked).unwrap();
        let prefs = crate::prefs::Prefs::load(&settings).unwrap();
        assert!(prefs.disabled_extensions.contains("codeql"));
        assert!(removable("codeql"), "the old one is still croft's");

        // Edited, it is the user's: neither removed nor replaced.
        let mine = format!("{CODEQL_MANIFEST}\n# mine\n");
        std::fs::write(dir.join("codeql/extension.toml"), &mine).unwrap();
        assert!(!removable("codeql"));
        let why = install_parts(again(), &dir, &store, &pubkey, false).unwrap_err();
        assert!(why.to_string().contains("of your own"), "{why}");
        let kept = std::fs::read_to_string(dir.join("codeql/extension.toml")).unwrap();
        assert_eq!(kept, mine);

        // Nor is one whose record cannot be read, whatever the index lists.
        index::cache_index_for_test(&[CODEQL_MANIFEST]);
        let note = dir.join("codeql/.croft-added");
        std::fs::write(&note, [0xff, 0xfe]).unwrap();
        assert!(!removable("codeql"));
        std::fs::remove_file(&note).unwrap();
        assert!(removable("codeql"), "added before croft kept records");
    }

    /// An install elsewhere is not cut in half by an uninstall here.
    #[test]
    fn an_uninstall_does_not_run_beside_an_install() {
        let tmp = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(&tmp.path().join("cache"));
        let (dir, store) = (tmp.path().join("ext"), tmp.path().join("store"));
        let sha = crate::net::sha256_hex(CODEQL_MANIFEST.as_bytes());
        let (bundle, pubkey) = signed_bundle(CODEQL_MANIFEST, &sha);
        let parts = Parts::read(bundle.as_slice()).unwrap();
        install_parts(parts, &dir, &store, &pubkey, false).unwrap();
        let held = crate::mcp::catalog::hold(&dir, true).unwrap();
        let why = crate::mcp::catalog::uninstall_in(&dir, "codeql", None).unwrap_err();
        assert!(why.to_string().contains("another croft"), "{why}");
        drop(held);
        crate::mcp::catalog::uninstall_in(&dir, "codeql", None).unwrap();
        assert!(!dir.join("codeql").exists(), "the note goes too");
    }

    #[test]
    fn a_bundle_that_fails_a_check_installs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(&tmp.path().join("cache"));
        let (dir, store) = (tmp.path().join("ext"), tmp.path().join("store"));
        let sha = crate::net::sha256_hex(CODEQL_MANIFEST.as_bytes());
        let refuse = |bundle: &[u8], pubkey: &[u8], why: &str| {
            let parts = Parts::read(bundle).unwrap();
            let e = install_parts(parts, &dir, &store, pubkey, false).unwrap_err();
            assert!(e.to_string().contains(why), "{why}: {e}");
            assert!(!dir.exists(), "{why}");
        };
        let (bundle, pubkey) = signed_bundle(CODEQL_MANIFEST, &sha);
        refuse(&bundle, &index::INDEX_PUBLIC_KEY, "not signed by croft");
        drop(pubkey);
        let (edited, pubkey) = signed_bundle(&format!("{CODEQL_MANIFEST}\n# edited\n"), &sha);
        refuse(&edited, &pubkey, "sha256 mismatch");

        assert!(Parts::read(&b"not a tar"[..]).is_err());
        let empty = tar::Builder::new(Vec::new()).into_inner().unwrap();
        assert!(Parts::read(empty.as_slice()).is_err(), "no parts");
    }

    #[test]
    fn a_program_travels_with_its_target() {
        let parts = Parts {
            index: b"i".to_vec(),
            signature: b"s".to_vec(),
            manifest: b"m".to_vec(),
            payload: Some(("aarch64-apple-darwin".into(), b"p".to_vec())),
        };
        let back = Parts::read(parts.write().unwrap().as_slice()).unwrap();
        assert_eq!(back.payload, parts.payload);
    }
}

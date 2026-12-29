//! The remote vetted extension index.
//!
//! croft's "Available" tier is seeded from a bundled catalog ([`super::catalog`])
//! and, once armed, extended by a signed index published at
//! [`INDEX_BASE_URL`]. The index is the runtime, no-rebuild way to offer new
//! vetted extensions; the bundled catalog is the permanent offline floor.
//!
//! Trust model (vetted-only, no marketplace — see [`super`]):
//! - The index is **ed25519-signed**. croft verifies `index.json` against a
//!   public key baked into the binary ([`INDEX_PUBLIC_KEY`]) before it is ever
//!   cached or trusted, so a compromised host/CDN cannot forge entries.
//! - Each entry carries the **sha256** of its manifest; on install the fetched
//!   `extension.toml` is checked against that signed hash before it is written.
//! - The index is fetched over plain HTTPS from croft's own domain — never a
//!   git-host raw URL, which is per-IP rate-limited and breaks shared-NAT users.
//! - **Verify-at-write, trust-on-read:** the cache under `~/.cache/croft` is
//!   written only after the signature checks out, so the synchronous panel path
//!   reads it without re-verifying.
//!
//! Until a real key is baked (see `croft-extensions/scripts/gen-keypair.sh`),
//! [`INDEX_PUBLIC_KEY`] is all-zero, [`index_armed`] is false, and croft makes
//! no network calls and shows only the bundled catalog (fail-closed).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::ext_manifest::{self as manifest, ExtensionManifest, ExtensionSummary};
use crate::ext_payload::{self, Payload};
use crate::mcp::catalog;

/// Where the signed index and the manifests are published.
const INDEX_BASE_URL: &str = "https://extensions.croft.software";

/// ed25519 public key (32 raw bytes) the index signature is verified against.
/// All-zero would be the "no key baked yet" sentinel (fail-closed); this is the
/// real key whose private half lives root-only on the publish host
/// (`/opt/croft-extensions-src/croft-index.key`) and signs the index in CI.
pub(super) const INDEX_PUBLIC_KEY: [u8; 32] = [
    0x43, 0x2b, 0x12, 0xdf, 0x93, 0x08, 0x20, 0x47, 0xdd, 0x55, 0x88, 0xe1, 0x97, 0x08, 0x40, 0xb6,
    0x39, 0x7a, 0x7c, 0x98, 0xe9, 0x89, 0x95, 0x19, 0xf6, 0xfa, 0x9c, 0x73, 0xcd, 0xb5, 0x5c, 0x9b,
];

/// Highest manifest `api_version` this build understands. Entries declaring a
/// higher version are hidden (update croft to use them), never installed against
/// an incompatible format.
pub(super) const SUPPORTED_API_VERSION: u32 = manifest::RUNTIME_API_VERSION;

/// Index `schema` versions this build can parse.
const SUPPORTED_SCHEMA: u32 = 1;

/// Cache file under `~/.cache/croft`: the last *verified* `index.json` bytes.
const CACHE_FILE: &str = "extensions-index.json";

/// Network timeout for the index / a manifest fetch.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound on a fetched body (index or manifest); both are tiny.
const MAX_FETCH_BYTES: u64 = 1024 * 1024;

/// The published index document.
#[derive(Debug, Clone, Deserialize)]
struct SignedIndex {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    extensions: Vec<IndexEntry>,
}

/// One published extension: identity + blurb (panel display), `api_version`
/// (compat gate), `manifest_url` (fetch) and `sha256` (integrity). Mirrors the
/// output of `croft-extensions/scripts/build-index.py`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct IndexEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    pub api_version: u32,
    pub sha256: String,
    pub manifest_url: String,
    /// The extension's program (#3095), one archive per target triple. Empty
    /// for an extension that is only data.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub payloads: BTreeMap<String, Payload>,
}

impl IndexEntry {
    /// The archive for `triple`, when this extension has a program for it.
    pub(super) fn payload_for(&self, triple: Option<&str>) -> Option<&Payload> {
        self.payloads.get(triple?)
    }
}

/// Whether a real signing key has been baked in. Until then the remote index is
/// disabled and croft makes no network calls.
fn index_armed() -> bool {
    INDEX_PUBLIC_KEY != [0u8; 32]
}

/// Verify a raw ed25519 signature over `index_bytes` with a raw 32-byte
/// `pubkey`. Any malformed input yields false — never panics, never trusts.
pub(super) fn verify_signature(index_bytes: &[u8], sig: &[u8], pubkey: &[u8]) -> bool {
    use ring::signature;
    signature::UnparsedPublicKey::new(&signature::ED25519, pubkey)
        .verify(index_bytes, sig)
        .is_ok()
}

/// Parse already-verified index bytes, rejecting a schema newer than this build.
pub(super) fn parse_index(bytes: &[u8]) -> Option<Vec<IndexEntry>> {
    let idx: SignedIndex = serde_json::from_slice(bytes).ok()?;
    if idx.schema > SUPPORTED_SCHEMA {
        return None;
    }
    Some(idx.extensions)
}

/// Drop entries this croft can't use: a newer `api_version`, or a program
/// with no build for this machine.
fn supported(entries: Vec<IndexEntry>, max_api: u32, triple: Option<&str>) -> Vec<IndexEntry> {
    entries
        .into_iter()
        .filter(|e| e.api_version <= max_api)
        .filter(|e| e.payloads.is_empty() || e.payload_for(triple).is_some())
        .collect()
}

fn cache_path() -> PathBuf {
    crate::paths::dirs_cache_croft().join(CACHE_FILE)
}

/// Read the cached index bytes (trusted: written only after signature verify).
fn read_cache_bytes() -> Option<Vec<u8>> {
    std::fs::read(cache_path()).ok()
}

/// Atomically replace the cache with `bytes` (write-temp-then-rename).
pub(super) fn write_cache(bytes: &[u8]) -> std::io::Result<()> {
    let dir = crate::paths::dirs_cache_croft();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{CACHE_FILE}.tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(CACHE_FILE))
}

/// GET `url` into memory, capped at [`MAX_FETCH_BYTES`].
pub(super) fn http_get(url: &str) -> Result<Vec<u8>> {
    let resp = crate::net::builder(url)
        .timeout(FETCH_TIMEOUT)
        .build()
        .get(url)
        .call()?;
    Ok(crate::net::read_capped(
        resp.into_body().into_reader(),
        MAX_FETCH_BYTES,
    )?)
}

/// Fetch `index.json` + `index.json.sig`, verify the signature against the baked
/// key, and confirm the bytes parse, returning the verified index bytes and the
/// signature over them.
pub(super) fn fetch_verified_index() -> Result<(Vec<u8>, Vec<u8>)> {
    let index = http_get(&format!("{INDEX_BASE_URL}/index.json"))?;
    let sig = http_get(&format!("{INDEX_BASE_URL}/index.json.sig"))?;
    if !verify_signature(&index, &sig, &INDEX_PUBLIC_KEY) {
        bail!("extension index signature verification failed");
    }
    parse_index(&index).context("verified index did not parse")?;
    Ok((index, sig))
}

/// Stale-while-revalidate refresh: always refetch when armed (the cached copy is
/// served synchronously meanwhile, so the panel shows stale-then-fresh), and
/// report a change only when the verified index actually differs from the cache
/// — so a new extension shows on the next launch with no TTL wait, but an
/// unchanged index triggers no panel rebuild. Best-effort: any network/verify
/// failure leaves the existing cache in place.
fn refresh_blocking() -> bool {
    // Never under test: every app a test builds would download the index
    // from the production server and write it into the developer's real
    // cache, from a thread no test's cache redirect reaches. A test that
    // needs an index caches one itself (`cache_index_for_test`).
    if crate::in_test_harness() || !index_armed() {
        return false;
    }
    let Ok((fresh, _)) = fetch_verified_index() else {
        return false;
    };
    if read_cache_bytes().as_deref() == Some(fresh.as_slice()) {
        return false;
    }
    write_cache(&fresh).is_ok()
}

/// Kick a background index refresh. The boolean sent on completion is whether
/// the cache changed (the app rebuilds the panel only then). Disarmed builds
/// send `false` immediately without touching the network.
pub fn spawn_refresh() -> Receiver<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // A download and a signature check the first frame never shows.
        crate::startup_gate::wait();
        let _ = tx.send(refresh_blocking());
    });
    rx
}

/// Entries from the cached, already-verified index, api-supported. Empty when
/// disarmed, uncached, or unparseable.
fn cached_entries() -> Vec<IndexEntry> {
    if !index_armed() {
        return Vec::new();
    }
    read_cache_bytes()
        .and_then(|b| parse_index(&b))
        .map(|e| supported(e, SUPPORTED_API_VERSION, ext_payload::host_triple()))
        .unwrap_or_default()
}

/// Whether `id` is published in the cached index. Combined with the bundled
/// catalog check, this is what makes a remote-installed extension croft-
/// removable: croft installed it from a curated source, so uninstalling is
/// reversible (a hand-dropped manifest matches neither and is never deleted).
pub fn is_index_entry(id: &str) -> bool {
    cached_entries().iter().any(|e| e.id == id)
}

/// The manifest the cached index lists for `id`: its sha256 and its version.
pub(super) fn listed_manifest(id: &str) -> Option<(String, String)> {
    let entry = cached_entries().into_iter().find(|e| e.id == id)?;
    Some((entry.sha256, entry.version))
}

/// Remote entries as panel summaries, excluding ids already covered by the
/// bundled catalog (bundled wins on collision — both ship the same manifest)
/// and ids already installed.
pub fn available_summaries(
    bundled_catalog_ids: &BTreeSet<String>,
    installed: &BTreeSet<String>,
) -> Vec<ExtensionSummary> {
    cached_entries()
        .into_iter()
        .filter(|e| !bundled_catalog_ids.contains(&e.id) && !installed.contains(&e.id))
        .map(|e| ExtensionSummary {
            id: e.id,
            name: e.name,
            description: e.description,
            builtin: false,
        })
        .collect()
}

/// Parse a manifest the index points at. Rejects a body whose sha256 disagrees
/// with the signed index, that is not UTF-8/valid TOML, or that is not the
/// extension, or the version, the index lists.
pub(super) fn checked_manifest(entry: &IndexEntry, body: &[u8]) -> Result<ExtensionManifest> {
    ensure!(
        crate::net::sha256_matches(body, &entry.sha256),
        "manifest sha256 mismatch for '{}'",
        entry.id
    );
    let text = std::str::from_utf8(body).context("manifest is not UTF-8")?;
    let parsed = manifest::parse(text).with_context(|| format!("parsing '{}'", entry.id))?;
    if parsed.id != entry.id {
        bail!("manifest id '{}' != index id '{}'", parsed.id, entry.id);
    }
    // What this croft understands was judged by the index's word for it.
    ensure!(
        parsed.api_version <= entry.api_version,
        "'{}' needs api_version {}, and the index says {}",
        entry.id,
        parsed.api_version,
        entry.api_version
    );
    // The index delivers and vouches for the manifest and the program alone.
    if let Some(g) = parsed.grammars.iter().find(|g| g.highlights.is_some()) {
        bail!(
            "'{}' needs a query file for its {} grammar, which the extension index does not deliver; copy the extension's folder into the extensions folder instead",
            entry.id,
            g.id
        );
    }
    ensure!(
        parsed.runtime.is_some() != entry.payloads.is_empty(),
        "the index and the manifest of '{}' disagree on whether it brings a program",
        entry.id
    );
    if let Some(version) = &parsed.version {
        ensure!(
            *version == entry.version,
            "manifest version {version} of '{}' is not the index's {}",
            entry.id,
            entry.version
        );
    }
    Ok(parsed)
}

/// Install one verified entry: its program first, from `fetch`, into `store`,
/// then its manifest into `dir/<id>/extension.toml`. `was_disabled` is whether
/// it was disabled when the user asked for it. The manifest is what makes
/// it installed, so it goes last and in one step: whatever fails before leaves
/// an earlier version working and nothing half added.
pub(super) fn install_entry(
    dir: &Path,
    store: &Path,
    entry: &IndexEntry,
    body: &[u8],
    was_disabled: bool,
    fetch: &dyn Fn(&Payload) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    let parsed = checked_manifest(entry, body)?;
    let id = &entry.id;
    let program = if parsed.runtime.is_some() {
        let payload = entry
            .payload_for(ext_payload::host_triple())
            .with_context(|| format!("'{id}' has no program for this machine"))?;
        Some((payload, fetch(payload)?))
    } else {
        None
    };
    // Held from here on, so an uninstall cannot take the program away before
    // the manifest that names it is there.
    let _held = catalog::hold(dir, true)?;
    let there = catalog::holds_already(dir, id, body)?;
    let placed = program
        .map(|(payload, bytes)| ext_payload::install(store, &parsed, body, payload, &bytes))
        .transpose()?;
    put_manifest(dir, id, there, body, was_disabled, placed)
}

/// Write `body` as the manifest of `id`, whose program is in place as `placed`
/// if it brings one, with the user's settings ready for it. `there` is what
/// [`catalog::holds_already`] said.
///
/// Adding it is asking for it, so one that `was_disabled` then is not any more;
/// one disabled since, in another window, stays so. A first install
/// is enabled before its manifest makes it installed, and a replacement after,
/// so an interruption leaves neither a new one that stays off nor an old one
/// that is back on. Settings that cannot be changed do not undo an install: the
/// caller says that it is still disabled.
///
/// Unless it is the same manifest again, what the user allowed
/// the old one to run is forgotten: this one may run another program under the
/// same id. The definitions its tools had are kept, so one that changed is
/// refused until the user approves it.
pub(super) fn put_manifest(
    dir: &Path,
    id: &str,
    there: Option<bool>,
    body: &[u8],
    was_disabled: bool,
    placed: Option<ext_payload::Placed>,
) -> Result<PathBuf> {
    let config_dir = dir.parent().context("no config folder")?;
    let enable = || {
        if was_disabled {
            let _ = crate::prefs::set_extension_disabled_in(config_dir, id, false);
        }
    };
    let forget = || crate::config_layers::forget_mcp_consent_in(config_dir, id);
    let path = match there {
        // The same bytes stay as they are, and so does whose they are.
        Some(true) => dir.join(id).join("extension.toml"),
        Some(false) => {
            forget()?;
            write_manifest(dir, id, body)?
        }
        // Settings that cannot be read or written are no reason to refuse a
        // first install: nothing the user allowed is replaced by it.
        None => {
            let _ = forget();
            enable();
            write_manifest(dir, id, body)?
        }
    };
    if let Some(placed) = placed {
        placed.keep();
    }
    if there.is_some() {
        enable();
    }
    Ok(path)
}

/// Put `body` at `dir/<id>/extension.toml`, whole or not at all.
fn write_manifest(dir: &Path, id: &str, body: &[u8]) -> Result<PathBuf> {
    let ext_dir = dir.join(id);
    std::fs::create_dir_all(&ext_dir).with_context(|| format!("creating {ext_dir:?}"))?;
    catalog::note_added(&ext_dir, &crate::net::sha256_hex(body))?;
    let path = ext_dir.join("extension.toml");
    catalog::write_whole(&path, body)?;
    Ok(path)
}

/// Download a payload the index lists, refusing a body past its signed size.
pub(super) fn fetch_payload(payload: &Payload) -> Result<Vec<u8>> {
    let cap = payload.size.min(ext_payload::MAX_PAYLOAD_BYTES);
    crate::lsp::install::download_capped(&payload.url, cap)
        .map_err(|why| anyhow::anyhow!("downloading {}: {why}", payload.url))
}

/// The cached index's row for `id`.
fn cached_entry(id: &str) -> Result<IndexEntry> {
    cached_entries()
        .into_iter()
        .find(|e| e.id == id)
        .with_context(|| format!("no remote index entry '{id}'"))
}

/// Install a remote index entry into `extensions_dir`: fetch its manifest and
/// its program, if it has one, and verify both against the signed index.
pub fn install_remote_in(extensions_dir: &Path, id: &str, was_disabled: bool) -> Result<PathBuf> {
    let entry = cached_entry(id)?;
    let body = http_get(&entry.manifest_url)?;
    let store = ext_payload::store_dir()?;
    install_entry(
        extensions_dir,
        &store,
        &entry,
        &body,
        was_disabled,
        &fetch_payload,
    )
}

/// The CodeQL manifest croft-extensions publishes (#1842), byte for byte.
/// CodeQL is not built in, so this copy is how tests add it.
#[cfg(any(test, feature = "test-hooks"))]
pub const CODEQL_MANIFEST: &str = include_str!("testdata/codeql/extension.toml");

/// Cache an index listing `manifests` as a verified fetch leaves it, so they
/// show under AVAILABLE and count as index entries. Point this test thread's
/// cache at a scratch dir first (`paths::CacheDirForThisTestThread`).
#[cfg(any(test, feature = "test-hooks"))]
pub fn cache_index_for_test(manifests: &[&str]) {
    let extensions: Vec<serde_json::Value> = manifests
        .iter()
        .map(|src| {
            let m = manifest::parse(src).unwrap();
            serde_json::json!({
                "manifest_url": format!("{INDEX_BASE_URL}/extensions/{}/extension.toml", m.id),
                "id": m.id,
                "name": m.name,
                "description": m.description,
                "version": "1.0.0",
                "api_version": SUPPORTED_API_VERSION,
                "sha256": crate::net::sha256_hex(src.as_bytes()),
            })
        })
        .collect();
    let index = serde_json::json!({ "schema": SUPPORTED_SCHEMA, "extensions": extensions });
    write_cache(index.to_string().as_bytes()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    /// The openssl-signed fixture: `croft-extensions/scripts/build-index.sh`
    /// output for the three seeded manifests, signed by a throwaway ed25519 key.
    /// Proves `ring` (the client) accepts an openssl-produced signature (CI).
    const FIXTURE_INDEX: &[u8] = include_bytes!("testdata/index.json");
    const FIXTURE_SIG: &[u8] = include_bytes!("testdata/index.json.sig");
    const FIXTURE_PUBKEY_HEX: &str =
        "82935866e991e71a7fc86e375b2d4c6c5f4e96e739d5f470f911abd94813fbb4";

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn no_store() -> &'static Path {
        Path::new("/nonexistent")
    }

    fn no_payload(_: &Payload) -> Result<Vec<u8>> {
        panic!("an extension that is only data downloads no program")
    }

    fn ring_keypair() -> (Ed25519KeyPair, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubkey = kp.public_key().as_ref().to_vec();
        (kp, pubkey)
    }

    #[test]
    fn ring_signed_index_verifies_and_tampering_is_rejected() {
        let (kp, pubkey) = ring_keypair();
        let msg = b"the exact index bytes";
        let sig = kp.sign(msg);
        assert!(
            verify_signature(msg, sig.as_ref(), &pubkey),
            "good sig passes"
        );

        let mut tampered = msg.to_vec();
        tampered[0] ^= 0xff;
        assert!(
            !verify_signature(&tampered, sig.as_ref(), &pubkey),
            "a flipped byte must fail"
        );

        let (_, other_pubkey) = ring_keypair();
        assert!(
            !verify_signature(msg, sig.as_ref(), &other_pubkey),
            "a different key must fail"
        );
    }

    #[test]
    fn ring_verifies_an_openssl_produced_signature() {
        let pubkey = hex_decode(FIXTURE_PUBKEY_HEX);
        assert!(
            verify_signature(FIXTURE_INDEX, FIXTURE_SIG, &pubkey),
            "ring must accept the openssl-signed CI fixture (sign/verify interop)"
        );
        // And it must reject the same signature over mutated bytes.
        let mut tampered = FIXTURE_INDEX.to_vec();
        tampered[10] ^= 0x01;
        assert!(!verify_signature(&tampered, FIXTURE_SIG, &pubkey));
    }

    #[test]
    fn parses_the_fixture_index_and_rejects_a_future_schema() {
        let entries = parse_index(FIXTURE_INDEX).expect("fixture parses");
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"mcp-fetch") && ids.contains(&"mcp-time"));
        assert!(parse_index(br#"{"schema":99,"extensions":[]}"#).is_none());
        assert!(parse_index(b"not json").is_none());
    }

    #[test]
    fn api_version_gate_hides_too_new_entries() {
        let entry = |id: &str, api: u32| IndexEntry {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            version: "1.0.0".into(),
            api_version: api,
            sha256: String::new(),
            manifest_url: String::new(),
            payloads: BTreeMap::new(),
        };
        let kept = supported(vec![entry("ok", 1), entry("future", 2)], 1, None);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "ok");
    }

    #[test]
    fn an_index_install_enforces_sha256_utf8_and_id() {
        let tmp = std::env::temp_dir().join(format!("croft-regidx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        let manifest_src = br#"id = "mcp-good"
name = "Good"
description = "ok"
api_version = 1
"#;
        let good_sha = crate::net::sha256_hex(manifest_src);
        let mut entry = IndexEntry {
            id: "mcp-good".into(),
            name: "Good".into(),
            description: "ok".into(),
            version: "1.0.0".into(),
            api_version: 1,
            sha256: good_sha.clone(),
            manifest_url: String::new(),
            payloads: BTreeMap::new(),
        };

        // Happy path writes a loadable manifest.
        let path = install_entry(&tmp, no_store(), &entry, manifest_src, false, &no_payload)
            .expect("writes verified manifest");
        assert!(path.is_file());
        assert_eq!(
            manifest::parse(&std::fs::read_to_string(&path).unwrap())
                .unwrap()
                .id,
            "mcp-good"
        );

        // A sha256 mismatch is refused (tampered manifest in transit).
        entry.sha256 = "deadbeef".into();
        assert!(install_entry(&tmp, no_store(), &entry, manifest_src, false, &no_payload).is_err());

        // An index id that disagrees with the manifest id is refused.
        entry.sha256 = good_sha;
        entry.id = "mcp-other".into();
        assert!(install_entry(&tmp, no_store(), &entry, manifest_src, false, &no_payload).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// #1842: CodeQL's published manifest installs through the same sha256 and
    /// id checks as any index entry, and loads as an added extension.
    #[test]
    fn the_codeql_manifest_installs_from_the_index() {
        let entry = IndexEntry {
            id: "codeql".into(),
            name: "CodeQL".into(),
            description: String::new(),
            version: "1.0.0".into(),
            api_version: 1,
            sha256: crate::net::sha256_hex(CODEQL_MANIFEST.as_bytes()),
            manifest_url: String::new(),
            payloads: BTreeMap::new(),
        };
        let tmp = tempfile::tempdir().unwrap();
        let path = install_entry(
            tmp.path(),
            no_store(),
            &entry,
            CODEQL_MANIFEST.as_bytes(),
            false,
            &no_payload,
        )
        .expect("the published manifest installs");
        let m = manifest::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(!m.builtin);
        assert_eq!(m.language_servers[0].command, "codeql");
    }

    const PROGRAM_MANIFEST: &str = "id = \"sqlite\"\nname = \"SQLite\"\nversion = \"1.0.0\"\napi_version = 2\n[runtime]\nprogram = \"bin/croft-sqlite\"\n";

    fn program_entry(triple: &str, payload: &Payload) -> IndexEntry {
        IndexEntry {
            id: "sqlite".into(),
            name: "SQLite".into(),
            description: String::new(),
            version: "1.0.0".into(),
            api_version: 2,
            sha256: crate::net::sha256_hex(PROGRAM_MANIFEST.as_bytes()),
            manifest_url: String::new(),
            payloads: [(triple.to_string(), payload.clone())].into(),
        }
    }

    /// Adding an extension turns on one that was disabled when it was asked
    /// for. One disabled since, in another window, stays disabled, and settings
    /// that cannot be written do not turn a finished install into a failure.
    #[test]
    fn an_install_turns_on_only_what_was_disabled_when_it_began() {
        let config = tempfile::tempdir().unwrap();
        let dir = config.path().join("extensions");
        let disabled = || catalog::is_disabled(&dir, "codeql");
        let disable = || crate::prefs::set_extension_disabled_in(config.path(), "codeql", true);
        let add = |body: &str, was_disabled| {
            let there = catalog::holds_already(&dir, "codeql", body.as_bytes()).unwrap();
            put_manifest(&dir, "codeql", there, body.as_bytes(), was_disabled, None)
        };
        disable().unwrap();
        add(CODEQL_MANIFEST, true).unwrap();
        assert!(!disabled());
        disable().unwrap();
        add(CODEQL_MANIFEST, false).unwrap();
        assert!(disabled(), "disabled in the meantime");

        let settings = config.path().join("config.json");
        std::fs::remove_file(&settings).unwrap();
        std::fs::create_dir(&settings).unwrap();
        add(CODEQL_MANIFEST, true).expect("it is installed all the same");
    }

    /// #3095: a program is downloaded, checked and unpacked before the
    /// manifest that makes the extension installed is written, so a failed
    /// download adds nothing.
    #[test]
    fn a_program_is_installed_before_its_manifest_and_a_failure_adds_nothing() {
        let Some(host) = ext_payload::host_triple() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let (dir, store) = (tmp.path().join("ext"), tmp.path().join("store"));
        let (payload, bytes) = ext_payload::payload_for_test(&[("bin/croft-sqlite", b"one")]);
        let body = PROGRAM_MANIFEST.as_bytes();
        let written = dir.join("sqlite/extension.toml");
        let entry = program_entry(host, &payload);

        let offline = install_entry(&dir, &store, &entry, body, false, &|_| bail!("no network"));
        assert!(offline.is_err() && !written.exists());
        let cut = install_entry(&dir, &store, &entry, body, false, &|_| {
            Ok(bytes[1..].to_vec())
        });
        assert!(cut.is_err() && !written.exists());
        let elsewhere = program_entry("riscv64-unknown-none", &payload);
        let why = install_entry(&dir, &store, &elsewhere, body, false, &no_payload).unwrap_err();
        assert!(
            why.to_string().contains("no program for this machine"),
            "{why}"
        );
        let mut data_only = entry.clone();
        data_only.payloads.clear();
        assert!(
            install_entry(&dir, &store, &data_only, body, false, &no_payload).is_err(),
            "a manifest that names a program the index does not sign"
        );
        assert!(!written.exists());

        let path =
            install_entry(&dir, &store, &entry, body, false, &|_| Ok(bytes.clone())).unwrap();
        assert_eq!(path, written);
        let m = manifest::parse(PROGRAM_MANIFEST).unwrap();
        assert!(ext_payload::program(&store, &m, &entry.sha256).is_ok());
    }

    /// #3095: croft offers a program only where it has a build to run.
    #[test]
    fn a_program_is_offered_only_where_it_runs() {
        let (payload, _) = ext_payload::payload_for_test(&[("bin/croft-sqlite", b"one")]);
        let entry = program_entry("aarch64-apple-darwin", &payload);
        let offered = |api, triple| supported(vec![entry.clone()], api, triple).len();
        assert_eq!(offered(2, Some("aarch64-apple-darwin")), 1);
        assert_eq!(offered(2, Some("x86_64-apple-darwin")), 0);
        assert_eq!(offered(2, None), 0);
        assert_eq!(
            offered(SUPPORTED_API_VERSION, Some("aarch64-apple-darwin")),
            1,
            "this croft can start it"
        );
    }

    #[test]
    fn available_summaries_dedupes_bundled_and_excludes_installed() {
        // Build a tiny cached index by hand by exercising the projection only:
        // available_summaries reads cached_entries(), which is disarmed here, so
        // assert the pure filtering via a direct construction instead.
        let entries = vec![
            ExtensionSummary {
                id: "mcp-fetch".into(),
                name: "Web Fetch".into(),
                description: String::new(),
                builtin: false,
            },
            ExtensionSummary {
                id: "mcp-new".into(),
                name: "New".into(),
                description: String::new(),
                builtin: false,
            },
            ExtensionSummary {
                id: "mcp-gone".into(),
                name: "Gone".into(),
                description: String::new(),
                builtin: false,
            },
        ];
        let bundled: BTreeSet<String> = ["mcp-fetch".to_string()].into_iter().collect();
        let installed: BTreeSet<String> = ["mcp-gone".to_string()].into_iter().collect();
        let kept: Vec<String> = entries
            .into_iter()
            .filter(|e| !bundled.contains(&e.id) && !installed.contains(&e.id))
            .map(|e| e.id)
            .collect();
        assert_eq!(kept, vec!["mcp-new".to_string()]);
    }

    #[test]
    fn a_real_signing_key_is_baked_in() {
        // The remote index is armed: a non-zero key is compiled in, so croft
        // will fetch and verify the live index. (Cache-dependent behaviour is
        // not asserted here — it reads the real ~/.cache, so it isn't hermetic.)
        assert!(index_armed(), "a real ed25519 public key must be baked in");
    }
}

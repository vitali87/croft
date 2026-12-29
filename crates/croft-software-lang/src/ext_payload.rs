//! The program an extension brings (#3095): where it is unpacked, and the
//! checks between the signed index and the disk.
//!
//! An extension with a `[runtime]` in its manifest is a program as well as
//! data. The signed index lists one payload per target, an archive with its
//! size and sha256. [`install`] unpacks one into
//! `~/.croft/extensions/<id>/<version>-<hash>/`, beside croft's managed language
//! servers, and [`program`] is the only way to the file croft may run: the one
//! the manifest names, in the folder of that very manifest, whose sha256 the
//! hash is from. So writing the manifest is what switches programs, and an
//! install that fails or is interrupted leaves the installed one as it was.
//! The folder of a replaced program goes once nothing runs from it: whoever
//! runs one [says so](in_use) with a lock.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::ext_manifest::ExtensionManifest;

/// Ceiling on a payload, packed or unpacked, whatever the index declares.
pub const MAX_PAYLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// One target's archive (`.tar.xz`) as the signed index lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Payload {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// The target triple whose payloads run here, named as croft's own release
/// binaries are: static musl on Linux whatever libc this croft was built for.
/// `None` where no payload is built.
pub fn host_triple() -> Option<&'static str> {
    triple_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// The target triple of the payloads for a machine, named as in
/// [`std::env::consts`].
pub fn triple_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("android", "aarch64") => Some("aarch64-linux-android"),
        _ => None,
    }
}

/// Where payloads are unpacked: `~/.croft/extensions`.
pub fn store_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(Path::new(&home).join(".croft").join("extensions"))
}

/// The folder of the program that came with the manifest with this `sha256`.
fn payload_dir(store: &Path, id: &str, version: &str, sha256: &str) -> PathBuf {
    store.join(id).join(format!("{version}-{}", short(sha256)))
}

/// Hold the programs of the extension `id`: while this lock lives, no croft puts
/// one in another's place, so the one that was checked is the one that starts.
/// It waits for another that holds them, `patience` at the longest.
pub fn hold(store: &Path, id: &str, patience: Option<Duration>) -> Result<std::fs::File> {
    // No id has a space in it, so this is no extension's folder.
    let path = store.join(format!("program {id}.toml"));
    let held = match patience {
        Some(limit) => crate::config_sync::lock_file_within(&path, limit),
        None => crate::config_sync::lock_file(&path),
    };
    held.with_context(|| format!("locking {path:?}"))
}

/// The file beside a program croft unpacked with the sha256 of the archive it is
/// from.
const PAYLOAD_NOTE: &str = ".croft-payload";

/// The file that marks a folder whose program was replaced while it ran, to be
/// deleted later.
const REPLACED_NOTE: &str = ".croft-replaced";

/// What a consent to run the extension `id` is about: the sha256 of its
/// manifest, and with a program that croft unpacked, one of that and the archive
/// it came in. The index can list another archive for the same manifest.
pub fn approval(store: &Path, id: &str, manifest_sha256: &str) -> String {
    let hash = short(manifest_sha256);
    let payload = std::fs::read_dir(store.join(id))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.rsplit_once('-').is_some_and(|(_, of)| of == hash)
        })
        .find_map(|entry| std::fs::read_to_string(entry.path().join(PAYLOAD_NOTE)).ok());
    match payload {
        Some(payload) => crate::net::sha256_hex(format!("{manifest_sha256}\n{payload}").as_bytes()),
        None => manifest_sha256.to_string(),
    }
}

fn short(sha256: &str) -> &str {
    sha256.get(..16).unwrap_or(sha256)
}

/// Check a download for `id` against the row the signed index has for it.
pub fn check(id: &str, payload: &Payload, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() as u64 == payload.size,
        "the download for '{id}' is {} bytes where the signed index says {}",
        bytes.len(),
        payload.size
    );
    ensure!(
        crate::net::sha256_matches(bytes, &payload.sha256),
        "the download for '{id}' does not match the sha256 in the signed index"
    );
    Ok(())
}

/// Check `bytes` against the signed `payload` and unpack them for `manifest`,
/// whose text is `body`. The folder appears whole or not at all: the
/// archive is unpacked beside it and moved into place once the program the
/// manifest names is there. What was there before comes back unless the result
/// is [kept](Placed::keep), which its caller does once the rest of the install
/// is done too.
pub fn install(
    store: &Path,
    manifest: &ExtensionManifest,
    body: &[u8],
    payload: &Payload,
    bytes: &[u8],
) -> Result<Placed> {
    let (version, program) = named_program(manifest)?;
    let id = &manifest.id;
    check(id, payload, bytes)?;
    let home = store.join(id);
    std::fs::create_dir_all(&home).with_context(|| format!("creating {home:?}"))?;
    let staged = Staged::new(&home);
    std::fs::create_dir(&staged.0).with_context(|| format!("creating {:?}", staged.0))?;
    crate::lsp::install::unpack_tar_xz(bytes, &staged.0, MAX_PAYLOAD_BYTES)
        .with_context(|| format!("unpacking '{id}' {version}"))?;
    let unpacked = staged.0.join(program);
    ensure!(
        is_regular_file(&unpacked),
        "the archive for '{id}' {version} holds no {program:?}"
    );
    crate::lsp::install::set_executable(&unpacked)?;

    let held = hold(store, id, None)?;
    // Only a folder with a note is ever swept, and that is done under this lock.
    let note = staged.0.join(PAYLOAD_NOTE);
    std::fs::write(&note, &payload.sha256).with_context(|| format!("writing {note:?}"))?;
    let dir = payload_dir(store, id, version, &crate::net::sha256_hex(body));
    // The same manifest again is a repair: the old folder steps aside until the
    // install is done. A program running from it keeps its file.
    let aside = dir.exists().then(|| scratch_path(&home));
    if let Some(aside) = &aside {
        std::fs::rename(&dir, aside).with_context(|| format!("replacing {dir:?}"))?;
    }
    // From here on the folder that was there is out of the way, so dropping
    // this deletes nothing but the new one.
    let placed = Placed {
        program: dir.join(program),
        _held: held,
        aside,
        dir,
    };
    std::fs::rename(&staged.0, &placed.dir)
        .with_context(|| format!("moving '{id}' {version} into place"))?;
    Ok(placed)
}

/// A version just unpacked into its place. Dropping it puts back what was
/// there before.
#[derive(Debug)]
#[must_use = "dropping it undoes the install"]
pub struct Placed {
    dir: PathBuf,
    program: PathBuf,
    /// No other install and no start comes in between until it is settled.
    _held: std::fs::File,
    /// Where the folder of the same manifest stepped aside to for this one.
    aside: Option<PathBuf>,
}

impl Placed {
    /// Settle on the new version, whose manifest is written. Returns its
    /// program's path.
    pub fn keep(mut self) -> PathBuf {
        self.aside = None;
        // With no folder set, nothing is left for `drop` to undo.
        sweep(&std::mem::take(&mut self.dir), false);
        std::mem::take(&mut self.program)
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if self.dir.as_os_str().is_empty() {
            return;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        match self.aside.take() {
            // If it cannot go back, it stays where it stepped aside to.
            Some(aside) => {
                let _ = std::fs::rename(aside, &self.dir);
            }
            None => {
                if let Some(home) = self.dir.parent() {
                    let _ = std::fs::remove_dir(home);
                }
            }
        }
    }
}

/// Delete the other programs beside the folder `current`, but for those that are
/// running: they are marked, and go when this is called again. With
/// `only_marked`, no other is looked at. Called while the extension is
/// [held](hold), so none starts meanwhile. What cannot be deleted is left.
fn sweep(current: &Path, only_marked: bool) {
    let beside = current.parent().and_then(|home| home.read_dir().ok());
    for entry in beside.into_iter().flatten().flatten() {
        let dir = entry.path();
        if dir == current || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let marked = dir.join(REPLACED_NOTE);
        if only_marked && !marked.exists() {
            continue;
        }
        let note = std::fs::File::options()
            .read(true)
            .write(true)
            .open(dir.join(PAYLOAD_NOTE));
        // Without a note, it is still being unpacked.
        let Ok(note) = note else { continue };
        let _ = match note.try_lock() {
            Ok(()) => std::fs::remove_dir_all(&dir),
            Err(_) => std::fs::write(&marked, ""),
        };
    }
}

/// Keep the folder of `manifest`'s program for as long as the result lives, for
/// one that is about to start from it, and delete those it replaced that no
/// longer run. Called while the extension is [held](hold).
pub fn in_use(store: &Path, manifest: &ExtensionManifest, sha256: &str) -> Result<std::fs::File> {
    let (version, _) = named_program(manifest)?;
    let dir = payload_dir(store, &manifest.id, version, sha256);
    let path = dir.join(PAYLOAD_NOTE);
    let note = std::fs::File::open(&path).with_context(|| format!("opening {path:?}"))?;
    note.try_lock_shared()
        .with_context(|| format!("locking {path:?}"))?;
    sweep(&dir, true);
    Ok(note)
}

/// The program to run for `manifest`, whose text has this `sha256`: the file it names
/// among those that came with it, and nothing else. An error says what is missing.
pub fn program(store: &Path, manifest: &ExtensionManifest, sha256: &str) -> Result<PathBuf> {
    let path = place(store, manifest, sha256)?;
    ensure!(
        is_regular_file(&path),
        "'{}' {} is not fully installed: {path:?} is missing",
        manifest.id,
        manifest.version.as_deref().unwrap_or_default()
    );
    Ok(path)
}

/// Where [`program`] is once it is installed.
pub fn place(store: &Path, manifest: &ExtensionManifest, sha256: &str) -> Result<PathBuf> {
    let (version, program) = named_program(manifest)?;
    Ok(payload_dir(store, &manifest.id, version, sha256).join(program))
}

/// Delete every version unpacked for `id`. Nothing there is not an error.
pub fn remove(store: &Path, id: &str) -> Result<()> {
    let dir = store.join(id);
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {dir:?}"))
        }
        _ => Ok(()),
    }
}

/// The version and program path `manifest` names. Both were checked to stay
/// inside the store when the manifest was parsed.
fn named_program(manifest: &ExtensionManifest) -> Result<(&str, &str)> {
    match (&manifest.version, &manifest.runtime) {
        (Some(version), Some(runtime)) => Ok((version, &runtime.program)),
        _ => bail!("'{}' brings no program", manifest.id),
    }
}

/// A real file, not a link to one: nothing outside the store is ever run.
fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// A new path beside the versions in `home`. The dot keeps it apart from a
/// version, whose name never starts with one.
fn scratch_path(home: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    home.join(format!(".unpack-{}-{n}", std::process::id()))
}

/// A scratch folder, deleted when it is dropped.
#[derive(Debug)]
struct Staged(PathBuf);

impl Staged {
    fn new(home: &Path) -> Self {
        Self(scratch_path(home))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `.tar.xz` holding `files`, and the index row that describes it.
#[cfg(any(test, feature = "test-hooks"))]
pub fn payload_for_test(files: &[(&str, &[u8])]) -> (Payload, Vec<u8>) {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, body) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        tar.append_data(&mut header, path, *body).unwrap();
    }
    let mut bytes = Vec::new();
    lzma_rs::xz_compress(&mut tar.into_inner().unwrap().as_slice(), &mut bytes).unwrap();
    let payload = Payload {
        url: "https://example.invalid/payload.tar.xz".into(),
        size: bytes.len() as u64,
        sha256: crate::net::sha256_hex(&bytes),
    };
    (payload, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(version: &str) -> String {
        format!(
            "id = \"sqlite\"\nname = \"SQLite\"\nversion = \"{version}\"\napi_version = 2\n[runtime]\nprogram = \"bin/croft-sqlite\"\n"
        )
    }

    fn install(store: &Path, source: &str, payload: &Payload, bytes: &[u8]) -> Result<Placed> {
        let manifest = crate::ext_manifest::parse(source).unwrap();
        super::install(store, &manifest, source.as_bytes(), payload, bytes)
    }

    fn program(store: &Path, source: &str) -> Result<PathBuf> {
        let manifest = crate::ext_manifest::parse(source).unwrap();
        super::program(store, &manifest, &crate::net::sha256_hex(source.as_bytes()))
    }

    /// The name of the folder the program of `source` is in.
    fn folder(version: &str) -> String {
        let sha256 = crate::net::sha256_hex(source(version).as_bytes());
        format!("{version}-{}", &sha256[..16])
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// What `scripts/pack_extension.py` packs for a release is what `install`
    /// unpacks, for every extension this repository has the program of.
    #[test]
    fn a_packed_extension_installs() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tmp = tempfile::tempdir().unwrap();
        let built = tmp.path().join("built");
        std::fs::write(&built, "the program").unwrap();
        let folders = std::fs::read_dir(repo.join("extensions")).unwrap();
        for folder in folders.map(|f| f.unwrap().path()) {
            let packed = crate::proc::command("python3")
                .arg(repo.join("scripts/pack_extension.py"))
                .args([&folder, &built])
                .arg("x86_64-unknown-linux-musl")
                .arg(tmp.path())
                .output()
                .unwrap();
            assert!(packed.status.success(), "{packed:?}");
            let archive = String::from_utf8(packed.stdout).unwrap();
            let bytes = std::fs::read(archive.trim()).unwrap();
            let payload = Payload {
                url: String::new(),
                size: bytes.len() as u64,
                sha256: crate::net::sha256_hex(&bytes),
            };
            let source = std::fs::read_to_string(folder.join("extension.toml")).unwrap();
            let store = tmp.path().join("store");
            install(&store, &source, &payload, &bytes).unwrap().keep();
            let program = program(&store, &source).unwrap();
            assert_eq!(std::fs::read(program).unwrap(), b"the program");
        }
    }

    /// A program is checked and started under this lock, so none can take its
    /// place in between.
    #[test]
    fn no_program_takes_anothers_place_while_the_store_is_held() {
        let store = tempfile::tempdir().unwrap();
        let body = crate::ext_host::script_manifest_for_test("held");
        let m = crate::ext_manifest::parse(&body).unwrap();
        let (payload, bytes) = payload_for_test(&[("run", b"one")]);
        let held = super::hold(store.path(), "held", None).unwrap();
        std::thread::scope(|scope| {
            let install = scope.spawn(|| {
                super::install(store.path(), &m, body.as_bytes(), &payload, &bytes)
                    .unwrap()
                    .keep()
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            let sha256 = crate::net::sha256_hex(body.as_bytes());
            assert!(super::program(store.path(), &m, &sha256).is_err());
            drop(held);
            assert!(install.join().unwrap().exists());
        });
        // Nor while an install is not settled: undoing it gives the place back.
        let (other, bytes) = payload_for_test(&[("run", b"two")]);
        let placed = super::install(store.path(), &m, body.as_bytes(), &other, &bytes).unwrap();
        let path = placed.program.clone();
        std::thread::scope(|scope| {
            let next = scope.spawn(|| {
                drop(super::hold(store.path(), "held", None));
                std::fs::read(&path).unwrap()
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(std::fs::read(&path).unwrap(), b"two");
            drop(super::hold(store.path(), "another", None).unwrap());
            drop(placed);
            assert_eq!(next.join().unwrap(), b"one");
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
    }

    #[test]
    fn a_payload_is_unpacked_whole_and_only_its_named_program_runs() {
        let store = tempfile::tempdir().unwrap();
        let m = source("1.0.0");
        assert!(program(store.path(), &m).is_err(), "nothing installed yet");
        let (payload, bytes) =
            payload_for_test(&[("bin/croft-sqlite", b"one"), ("LICENSE", b"MIT")]);
        let path = install(store.path(), &m, &payload, &bytes).unwrap().keep();
        assert_eq!(
            path,
            store
                .path()
                .join("sqlite")
                .join(folder("1.0.0"))
                .join("bin/croft-sqlite")
        );
        assert_eq!(program(store.path(), &m).unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "marked executable");
        }
        assert_eq!(names_in(&store.path().join("sqlite")), [folder("1.0.0")]);

        std::fs::remove_file(&path).unwrap();
        let why = program(store.path(), &m).unwrap_err().to_string();
        assert!(why.contains("not fully installed"), "{why}");

        let repaired = install(store.path(), &m, &payload, &bytes);
        repaired.expect("the same version repairs").keep();
        assert_eq!(names_in(&store.path().join("sqlite")), [folder("1.0.0")]);

        remove(store.path(), "sqlite").unwrap();
        remove(store.path(), "sqlite").expect("nothing left is fine");
        assert_eq!(names_in(store.path()), ["program sqlite.lock"]);
    }

    /// Every way a download can be wrong leaves the installed version working
    /// and no trace of the new one.
    #[test]
    fn a_refused_upgrade_leaves_the_installed_version_alone() {
        let store = tempfile::tempdir().unwrap();
        let old = source("1.0.0");
        let (payload, bytes) = payload_for_test(&[("bin/croft-sqlite", b"one")]);
        install(store.path(), &old, &payload, &bytes)
            .unwrap()
            .keep();

        let new = source("1.1.0");
        let wrong_hash = Payload {
            sha256: "0".repeat(64),
            ..payload.clone()
        };
        let wrong_size = Payload {
            size: payload.size + 1,
            ..payload.clone()
        };
        let (no_program, no_program_bytes) = payload_for_test(&[("README", b"hi")]);
        let garbage = b"not an archive".to_vec();
        let garbage_row = Payload {
            size: garbage.len() as u64,
            sha256: crate::net::sha256_hex(&garbage),
            ..payload.clone()
        };
        for (row, body, why) in [
            (&wrong_hash, &bytes, "sha256"),
            (&wrong_size, &bytes, "bytes where"),
            (&no_program, &no_program_bytes, "holds no"),
            (&garbage_row, &garbage, "unpacking"),
        ] {
            let e = install(store.path(), &new, row, body).unwrap_err();
            assert!(e.to_string().contains(why), "{why}: {e}");
            assert_eq!(
                names_in(&store.path().join("sqlite")),
                [folder("1.0.0")],
                "{why}"
            );
            assert!(program(store.path(), &old).is_ok(), "{why}");
        }
    }

    /// An install that stops after its program is in place, because its
    /// manifest cannot be written, leaves the program that was there before.
    #[test]
    fn a_program_that_is_not_kept_gives_its_place_back() {
        let store = tempfile::tempdir().unwrap();
        let m = source("1.0.0");
        let (one, one_bytes) = payload_for_test(&[("bin/croft-sqlite", b"one")]);
        let (two, two_bytes) = payload_for_test(&[("bin/croft-sqlite", b"two")]);
        drop(install(store.path(), &m, &one, &one_bytes).unwrap());
        assert_eq!(
            names_in(store.path()),
            ["program sqlite.lock"],
            "there was none"
        );

        let path = install(store.path(), &m, &one, &one_bytes).unwrap().keep();
        let placed = install(store.path(), &m, &two, &two_bytes).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let sha256 = crate::net::sha256_hex(m.as_bytes());
        let approval = || super::approval(store.path(), "sqlite", &sha256);
        let of_two = approval();
        drop(placed);
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        assert_ne!(approval(), of_two, "a consent is for one program");
        assert_ne!(approval(), sha256);
        assert_eq!(super::approval(store.path(), "other", &sha256), sha256);
        assert_eq!(names_in(&store.path().join("sqlite")), [folder("1.0.0")]);
    }

    /// A new manifest that kept its version, and the program of the one that is
    /// still installed: until the manifest is replaced, the old one has its own.
    #[test]
    fn two_manifests_of_one_version_each_have_their_program() {
        let store = tempfile::tempdir().unwrap();
        let old = source("1.0.0");
        let new = format!("{old}# changed\n");
        let (one, one_bytes) = payload_for_test(&[("bin/croft-sqlite", b"one")]);
        let (two, two_bytes) = payload_for_test(&[("bin/croft-sqlite", b"two")]);
        install(store.path(), &old, &one, &one_bytes)
            .unwrap()
            .keep();
        let placed = install(store.path(), &new, &two, &two_bytes).unwrap();
        let runs = |source| std::fs::read(program(store.path(), source).unwrap()).unwrap();
        assert_eq!((runs(&old), runs(&new)), (b"one".to_vec(), b"two".to_vec()));
        drop(placed);
        assert_eq!(runs(&old), b"one");
        assert!(program(store.path(), &new).is_err());
    }

    /// An upgrade deletes the old program's folder, unless it is running: then it
    /// goes with the first start after that.
    #[test]
    fn a_replaced_program_goes_once_it_no_longer_runs() {
        let store = tempfile::tempdir().unwrap();
        let (payload, bytes) = payload_for_test(&[("bin/croft-sqlite", b"one")]);
        let add = |version| {
            install(store.path(), &source(version), &payload, &bytes)
                .unwrap()
                .keep()
        };
        let run = |version| {
            let source = source(version);
            let manifest = crate::ext_manifest::parse(&source).unwrap();
            let sha256 = crate::net::sha256_hex(source.as_bytes());
            super::in_use(store.path(), &manifest, &sha256).unwrap()
        };
        let there = || names_in(&store.path().join("sqlite"));
        add("1.0.0");
        add("1.1.0");
        assert_eq!(there(), [folder("1.1.0")]);

        // Another folder is not croft's to judge while it is being unpacked.
        let unpacking = store.path().join("sqlite/.unpack-1-1");
        std::fs::create_dir(&unpacking).unwrap();
        let (one, two) = (run("1.1.0"), run("1.1.0"));
        add("1.2.0");
        assert!(unpacking.exists());
        std::fs::remove_dir(&unpacking).unwrap();
        assert_eq!(there(), [folder("1.1.0"), folder("1.2.0")]);
        assert!(program(store.path(), &source("1.1.0")).is_ok());
        drop(one);
        let new = run("1.2.0");
        assert_eq!(there().len(), 2, "another croft still runs it");
        drop(two);
        run("1.2.0");
        assert_eq!(there(), [folder("1.2.0")]);

        // A repair under a running program leaves it its files too.
        add("1.2.0");
        assert_eq!(there().len(), 2);
        drop(new);
        run("1.2.0");
        assert_eq!(there(), [folder("1.2.0")]);
    }

    #[test]
    fn payload_targets_are_the_release_targets() {
        assert_eq!(
            triple_for("linux", "x86_64"),
            Some("x86_64-unknown-linux-musl")
        );
        assert_eq!(triple_for("macos", "aarch64"), Some("aarch64-apple-darwin"));
        assert_eq!(
            triple_for("android", "aarch64"),
            Some("aarch64-linux-android")
        );
        assert_eq!(triple_for("linux", "riscv64"), None);
    }
}

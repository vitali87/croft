//! Install one pinned zoxide binary on request. Verify before reading
//! any archive entries and publish the file only after it is complete.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

use crate::{net, session_state};

// Update the release tag and the digests of the matching GitHub assets
// together: https://github.com/ajeetdsouza/zoxide/releases/tag/v0.11.0
const VERSION: &str = "0.11.0";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const TERMUX: &str = "pkg install -y zoxide";

#[derive(Clone, Copy, Debug)]
struct Release<'a> {
    target: &'static str,
    sha256: &'a str,
}

fn release(os: &str, arch: &str) -> Option<Release<'static>> {
    let (target, sha256) = match (os, arch) {
        ("macos", "aarch64") => (
            "aarch64-apple-darwin",
            "9839424d03dd917b1042f5a2382d23f8681d190542a3983c81a653265db3b1a8",
        ),
        ("linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            "e45793bd38b9ef8aedfda080180a8e34a34ff09a66b0c01f4c610d7ef0ee1bf5",
        ),
        ("linux", "arm") => (
            "arm-unknown-linux-musleabihf",
            "282d5f8cbd147b3b42a237d2fc9a744fe582e62cb00d25fea27447197cbfde19",
        ),
        ("linux", "x86") => (
            "i686-unknown-linux-musl",
            "cf1a00087b27bafe1f2bd9ff46082830b90d431a0324ad51adebce6ed1e0baf0",
        ),
        ("linux", "riscv64") => (
            "riscv64gc-unknown-linux-musl",
            "d09e9c173d1b022ca657ae2b7a8cb69abc5b075d4b0ceb8f208827c82c6da01f",
        ),
        ("macos", "x86_64") => (
            "x86_64-apple-darwin",
            "e14c3f17aa93ff5b4478c96ed46fe364b3723a342c8cb2d9255c94b02f75ed76",
        ),
        ("linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            "566b8401ac2bf1bb8e3c7f823fc7061624b86ad330862ba99bcebd478dce19b0",
        ),
        _ => return None,
    };
    Some(Release { target, sha256 })
}

fn host_release() -> Option<Release<'static>> {
    // The only published 32-bit Linux ARM asset we use requires hard float.
    if cfg!(all(target_arch = "arm", not(target_abi = "eabihf"))) {
        return None;
    }
    release(std::env::consts::OS, std::env::consts::ARCH)
}

pub(crate) fn available(termux: bool) -> bool {
    termux || host_release().is_some()
}

/// The offer is derived from the same target selection as the download.
pub(super) fn offer(termux: bool) -> Option<String> {
    if termux {
        return Some(format!("y runs: {TERMUX}"));
    }
    let target = host_release()?.target;
    Some(format!(
        "GitHub release v{VERSION} ({target})\nVerify SHA-256 and install to ~/.croft/bin/zoxide."
    ))
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    let mut response = net::builder(url)
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .get(url)
        .header("User-Agent", concat!("croft/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| anyhow::anyhow!("{}", net::describe(&e)))?;
    Ok(net::read_capped(
        response.body_mut().as_reader(),
        MAX_BYTES,
    )?)
}

fn install_release(
    home: &Path,
    release: Release<'_>,
    get: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    let destination = home.join(".croft/bin/zoxide");
    ensure!(
        !destination.try_exists()?,
        "~/.croft/bin/zoxide already exists"
    );
    let target = release.target;
    let url = format!(
        "https://github.com/ajeetdsouza/zoxide/releases/download/v{VERSION}/zoxide-{VERSION}-{target}.tar.gz"
    );
    let bytes = get(&url)?;
    ensure!(
        net::sha256_matches(&bytes, release.sha256),
        "zoxide {VERSION} for {target} failed SHA-256 verification"
    );

    // No path from the archive reaches the filesystem. Accept exactly
    // one regular file named zoxide. Ignore docs and shell completions.
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
    let mut binary = None;
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.path()?.as_ref() == Path::new("zoxide") {
            ensure!(
                entry.header().entry_type().is_file() && binary.is_none(),
                "invalid zoxide archive entry"
            );
            binary = Some(net::read_capped(entry, MAX_BYTES)?);
        }
    }
    let binary = binary
        .filter(|bytes| !bytes.is_empty())
        .context("no zoxide binary in the verified archive")?;
    session_state::create_executable_atomically(&destination, &binary)?;
    Ok(destination)
}

/// Termux packages live in its executable prefix. Android can forbid
/// running a downloaded file under HOME. Pass arguments directly to pkg.
pub(super) fn install(termux: bool, home: Option<&Path>) -> Result<()> {
    if termux {
        let out = Command::new("pkg")
            .args(["install", "-y", "zoxide"])
            .output()?;
        if !out.status.success() {
            bail!(
                "{}",
                super::failure_reason(
                    &String::from_utf8_lossy(&out.stderr),
                    &out.status.to_string()
                )
            );
        }
        ensure!(
            super::binary().is_some(),
            "pkg completed but zoxide is unavailable"
        );
    } else {
        let release = host_release().context("no pinned binary for this host")?;
        let path = install_release(home.context("HOME is unset")?, release, fetch)?;
        if !super::probe(&path) {
            let _ = std::fs::remove_file(&path);
            bail!(
                "zoxide {VERSION} for {} failed its version check",
                release.target
            );
        }
    }
    Ok(())
}

fn failure_path(home: &Path, termux: bool) -> Option<PathBuf> {
    let key = if termux {
        format!("pkg-{}", std::env::consts::ARCH)
    } else {
        format!("{VERSION}-{}", host_release()?.target)
    };
    Some(home.join(".croft").join(format!("zoxide-{key}.failure")))
}

pub(super) fn remember_failure(home: &Path, termux: bool, reason: Option<&str>) {
    let Some(path) = failure_path(home, termux) else {
        return;
    };
    if let Some(reason) = reason {
        let note: String = reason
            .chars()
            .filter(|c| !c.is_control())
            .take(180)
            .collect();
        let _ = session_state::write_private_atomically(&path, note.as_bytes());
    } else {
        let _ = std::fs::remove_file(path);
    }
}

pub(super) fn previous_failure(home: &Path, termux: bool) -> Option<String> {
    let path = failure_path(home, termux)?;
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let note = net::read_capped(std::fs::File::open(path).ok()?, 1024).ok()?;
    String::from_utf8(note).ok().filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(names: &[&str], entry_type: tar::EntryType) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        for &name in names {
            let bytes = if entry_type.is_file() {
                &b"fixture"[..]
            } else {
                &[]
            };
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(entry_type);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o777);
            if entry_type.is_symlink() {
                header.set_link_name("other").unwrap();
            }
            header.set_cksum();
            tar.append_data(&mut header, name, bytes).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn zoxide_release_selects_only_pinned_targets() {
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("linux", "arm"),
            ("linux", "riscv64"),
            ("linux", "x86"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
        ] {
            let r = release(os, arch).unwrap();
            assert_eq!(r.sha256.len(), 64);
            assert!(r.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(r.target.ends_with(if os == "macos" {
                "apple-darwin"
            } else if arch == "arm" {
                "linux-musleabihf"
            } else {
                "linux-musl"
            }));
        }
        assert!(release("linux", "sparc").is_none());
        assert!(release("other", "aarch64").is_none());
    }

    #[test]
    fn zoxide_archive_publishes_only_the_binary_and_preserves_existing_files() {
        let home = tempfile::tempdir().unwrap();
        let data = fixture(&["docs/readme", "zoxide"], tar::EntryType::Regular);
        let digest = net::sha256_hex(&data);
        let release = Release {
            target: "x86_64-unknown-linux-musl",
            sha256: &digest,
        };
        let file = install_release(home.path(), release, |url| {
            assert_eq!(url,format!("https://github.com/ajeetdsouza/zoxide/releases/download/v{VERSION}/zoxide-{VERSION}-x86_64-unknown-linux-musl.tar.gz"));
            Ok(data)
        }).unwrap();
        assert_eq!(file, home.path().join(".croft/bin/zoxide"));
        assert_eq!(std::fs::read(&file).unwrap(), b"fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1
        );
        assert!(
            install_release(home.path(), release, |_| panic!(
                "must not retry over a file"
            ))
            .is_err()
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"fixture");
    }

    #[test]
    fn zoxide_refuses_wrong_hash_before_unpack_and_rejects_ambiguous_archives() {
        let home = tempfile::tempdir().unwrap();
        let release = release("linux", "x86_64").unwrap();
        let error = install_release(home.path(), release, |_| Ok(b"not tar".to_vec())).unwrap_err();
        assert!(error.to_string().contains("SHA-256"));
        for data in [
            fixture(&["nested/zoxide"], tar::EntryType::Regular),
            fixture(&["zoxide", "zoxide"], tar::EntryType::Regular),
            fixture(&["zoxide"], tar::EntryType::Symlink),
        ] {
            let digest = net::sha256_hex(&data);
            assert!(
                install_release(
                    home.path(),
                    Release {
                        sha256: &digest,
                        ..release
                    },
                    |_| Ok(data)
                )
                .is_err()
            );
        }
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn zoxide_remembers_a_bounded_failure_for_this_install_only() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        assert_eq!(previous_failure(path, true), None);
        remember_failure(path, true, Some("offline\n"));
        assert_eq!(previous_failure(path, true).as_deref(), Some("offline"));
        assert_eq!(previous_failure(path, false), None);
        remember_failure(path, true, Some(&"x".repeat(2048)));
        assert_eq!(previous_failure(path, true).unwrap().len(), 180);
        remember_failure(path, true, None);
        assert_eq!(previous_failure(path, true), None);
    }

    #[cfg(unix)]
    #[test]
    fn zoxide_does_not_follow_a_destination_link_created_during_download() {
        let home = tempfile::tempdir().unwrap();
        let dest = home.path().join(".croft/bin/zoxide");
        let other = home.path().join("untouched");
        let data = fixture(&["zoxide"], tar::EntryType::Regular);
        let digest = net::sha256_hex(&data);
        let result = install_release(
            home.path(),
            Release {
                target: "test",
                sha256: &digest,
            },
            |_| {
                std::fs::create_dir_all(dest.parent().unwrap())?;
                std::os::unix::fs::symlink(&other, &dest)?;
                Ok(data)
            },
        );
        assert!(result.is_err());
        assert!(!other.exists());
        assert!(dest.is_symlink());
        assert_eq!(
            std::fs::read_dir(dest.parent().unwrap()).unwrap().count(),
            1
        );
    }
}

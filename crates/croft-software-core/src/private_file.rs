//! Writing the files that are the user's alone: owner-only, complete or not
//! there at all, never half-written.

use std::path::Path;

use anyhow::{Context, Result};

/// Write `bytes` to `path` owner-only and written aside, then renamed over:
/// the files that go through here (the relaunch handoff, the hot-exit
/// backup) carry unsaved text, and a crash mid-write must not leave half.
/// Creates `path`'s directory as needed.
pub fn write_private_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, true, 0o600, true)
}

/// Publish a complete private file only if nothing else won the name.
pub fn create_private_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, false, 0o600, true)
}

/// Publish a verified executable with owner-only access, without ever
/// replacing an existing file or following a destination symlink.
pub fn create_executable_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, false, 0o700, true)
}

/// [`write_private_atomically`] for what may be lost: it does not wait until
/// the disk has it, so after a power cut the file can be empty.
pub fn write_private_cache(path: &Path, bytes: &[u8]) -> Result<()> {
    publish_private(path, bytes, true, 0o600, false)
}

fn publish_private(path: &Path, bytes: &[u8], replace: bool, mode: u32, flush: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!(
        "json.{}.{:?}.tmp",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(mode);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        if flush {
            f.sync_all()?;
        }
        if replace {
            std::fs::rename(&tmp, path)
        } else {
            // A hard link to our sibling temporary cannot replace the
            // destination. No cross-device link to the legacy file is needed.
            std::fs::hard_link(&tmp, path)?;
            let _ = std::fs::remove_file(&tmp);
            Ok(())
        }
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("writing {}", path.display()))
    })
}

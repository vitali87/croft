//! A file's contents at HEAD, at a commit or at an index stage, a conflict's three stages
//! merged again in diff3 style, and the clean/smudge filter (Git LFS) a path goes through.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Maximum persistent `git cat-file --batch` workers kept warm across open
/// repositories; least-recently-used workers are reaped on eviction.
const MAX_CAT_FILE_WORKERS: usize = 4;

/// Idle duration after which a cached `git cat-file --batch` child is reaped
/// on the next pool access so long-closed repositories do not keep processes.
const CAT_FILE_IDLE_TTL: Duration = Duration::from_secs(30);

struct CatFileWorker {
    key: (PathBuf, std::ffi::OsString),
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    last_used: Instant,
    /// Stamp of `<git_dir>/index` when this worker first served a `:N:` stage
    /// query; `git cat-file --batch` caches the index in memory, so any change
    /// to `<git_dir>/index` respawns the worker before serving another `:N:`.
    index_stamp: Option<native::IndexStamp>,
}

impl Drop for CatFileWorker {
    fn drop(&mut self) {
        // Close stdin first so `git cat-file --batch` exits cleanly on EOF,
        // then reap it so no zombie process ever lingers.
        self.stdin.take();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

enum BatchOutcome {
    Blob(Vec<u8>),
    /// The caller must drop this worker. Its stdout still holds the blob.
    TooLarge,
    Missing,
    /// Non-blob object (tree/commit/tag), ambiguous spec, or protocol mismatch:
    /// fall back to `show_blob` (`git show`).
    Fallback,
}

impl CatFileWorker {
    fn spawn(root: &Path, key: (PathBuf, std::ffi::OsString)) -> Option<Self> {
        let cmd = Git::new()
            .at(root)
            .without_optional_locks()
            .args(["cat-file", "--batch"])
            .into_command();
        Self::start(cmd, key)
    }

    fn start(mut cmd: Command, key: (PathBuf, std::ffi::OsString)) -> Option<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        let stdin = child.stdin.take()?;
        let stdout = BufReader::new(child.stdout.take()?);
        Some(Self {
            key,
            child,
            stdin: Some(stdin),
            stdout,
            last_used: Instant::now(),
            index_stamp: None,
        })
    }

    fn query(&mut self, spec: &str, limit: usize) -> Result<BatchOutcome, ()> {
        let stdin = self.stdin.as_mut().ok_or(())?;
        stdin.write_all(spec.as_bytes()).map_err(|_| ())?;
        stdin.write_all(b"\n").map_err(|_| ())?;
        stdin.flush().map_err(|_| ())?;

        let mut header = String::new();
        let n = self.stdout.read_line(&mut header).map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        let line = header.trim_end_matches(['\r', '\n']);
        if line.ends_with(" missing") {
            self.last_used = Instant::now();
            return Ok(BatchOutcome::Missing);
        }
        if line.ends_with(" ambiguous") {
            self.last_used = Instant::now();
            return Ok(BatchOutcome::Fallback);
        }
        let mut parts = line.split_whitespace();
        let _oid = parts.next().ok_or(())?;
        let typ = parts.next().ok_or(())?;
        let size: usize = parts.next().ok_or(())?.parse().map_err(|_| ())?;
        if parts.next().is_some() {
            return Err(());
        }
        if size > limit {
            return Ok(BatchOutcome::TooLarge);
        }
        let mut data = vec![0u8; size];
        self.stdout.read_exact(&mut data).map_err(|_| ())?;
        let mut nl = [0u8; 1];
        self.stdout.read_exact(&mut nl).map_err(|_| ())?;
        if nl[0] != b'\n' {
            return Err(());
        }
        self.last_used = Instant::now();
        if typ == "blob" {
            Ok(BatchOutcome::Blob(data))
        } else {
            Ok(BatchOutcome::Fallback)
        }
    }
}

fn cat_file_pool() -> &'static Mutex<Vec<CatFileWorker>> {
    static POOL: OnceLock<Mutex<Vec<CatFileWorker>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

/// Query an unfiltered blob via a persistent per-directory `git cat-file
/// --batch` worker, avoiding a `git show` fork on every diff / gutter / history
/// / merge read. Falls back to `BatchOutcome::Fallback` on specs containing
/// newlines, non-blob objects, or when an index stage read cannot verify index
/// freshness.
fn query_cat_file_batch(root: &Path, spec: &str) -> BatchOutcome {
    if spec.contains('\n') || spec.contains('\r') {
        return BatchOutcome::Fallback;
    }
    let uses_index = spec.starts_with(':');
    let cur_index_stamp = if uses_index {
        match native::index_stamp(root) {
            Some(stamp) => Some(stamp),
            None => return BatchOutcome::Fallback,
        }
    } else {
        None
    };

    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let git_prog = Git::new().into_command().get_program().to_os_string();
    let key = (canon_root, git_prog);

    // Extract an existing matching worker under the pool lock, then release the
    // mutex before spawning or blocking on Git pipe I/O so slow partial-clone
    // fetches never stall unrelated local blob reads.
    let mut worker = {
        let mut pool = cat_file_pool().lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        pool.retain(|w| now.duration_since(w.last_used) < CAT_FILE_IDLE_TTL && w.key.0.exists());
        if let Some(pos) = pool.iter().position(|w| w.key == key) {
            let w = pool.remove(pos);
            let stale_index =
                uses_index && w.index_stamp.is_some() && w.index_stamp != cur_index_stamp;
            if stale_index {
                drop(w);
                None
            } else {
                Some(w)
            }
        } else {
            None
        }
    };

    for attempt in 0..2 {
        let mut w = match worker.take() {
            Some(existing) => existing,
            None => {
                if attempt == 1 {
                    return BatchOutcome::Fallback;
                }
                match CatFileWorker::spawn(root, key.clone()) {
                    Some(fresh) => fresh,
                    None => return BatchOutcome::Fallback,
                }
            }
        };
        if uses_index && w.index_stamp.is_none() {
            w.index_stamp = cur_index_stamp;
        }
        match w.query(spec, usize::MAX) {
            Ok(outcome) => {
                let mut pool = cat_file_pool().lock().unwrap_or_else(|e| e.into_inner());
                if pool.len() >= MAX_CAT_FILE_WORKERS {
                    pool.remove(0);
                }
                pool.push(w);
                return outcome;
            }
            Err(()) => {
                // Worker exited or pipe broke (e.g. repo GC or non-repo dir);
                // drop it and retry once if this was a reused worker.
                drop(w);
                if attempt == 1 {
                    return BatchOutcome::Fallback;
                }
            }
        }
    }
    BatchOutcome::Fallback
}

/// The clean/smudge filter `rel_path` goes through (`lfs` for a Git LFS
/// file), from `git check-attr filter`. `None` when no filter applies.
pub fn path_filter(root: &Path, rel_path: &str) -> Option<String> {
    if !native::may_have_filter_attr(root, rel_path) {
        return None;
    }
    let out = Git::new()
        .at(root)
        .args(["check-attr", "filter", "--", rel_path])
        .into_command()
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let value = text.trim_end().rsplit(": ").next()?;
    match value {
        "" => None,
        // check-attr prints these states and the same-named values alike
        // (`filter` and `filter=set` both read `set`): only a configured
        // driver makes one a filter.
        "unspecified" | "unset" | "set" if !filter_driver_configured(root, value) => None,
        name => Some(name.to_string()),
    }
}

/// Whether git config defines a `filter.<name>` driver.
pub(super) fn filter_driver_configured(root: &Path, name: &str) -> bool {
    if !native::config_may_contain(root, &[name.as_bytes(), b"include"]) {
        return false;
    }
    Git::new()
        .at(root)
        .args(["config", "--get-regexp"])
        .arg(format!(
            r"^filter\.{}\.(clean|smudge|process)$",
            regex::escape(name)
        ))
        .into_command()
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
}

/// Read the raw bytes of blob `spec` for `rel_path`. Unfiltered blobs go
/// through the persistent `git cat-file --batch` worker pool (0 forks on warm
/// repos); filtered blobs (Git LFS) and edge cases fall back to [`show_blob`].
fn read_blob_bytes(root: &Path, spec: &str, rel_path: &str) -> Result<Vec<u8>, String> {
    let filtered = path_filter(root, rel_path).is_some();
    if !filtered {
        match query_cat_file_batch(root, spec) {
            BatchOutcome::Blob(bytes) => return Ok(bytes),
            BatchOutcome::Missing => {
                return Err(format!("path '{rel_path}' does not exist in {spec}"));
            }
            BatchOutcome::TooLarge => return Err("Git blob exceeds size limit".into()),
            BatchOutcome::Fallback => {}
        }
    }
    let output = show_blob(root, spec, filtered)
        .output()
        .map_err(|e| format!("failed to spawn git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "git show {spec} failed with code {:?}",
                output.status.code()
            )
        } else {
            stderr
        });
    }
    Ok(output.stdout)
}

/// Result of an attempted commit. `Ok(summary)` carries git's stdout/stderr
/// summary (e.g. "[main 4a5b6c7] message"); `Err` carries git's error
/// Read the HEAD-committed contents of `rel_path` (workspace-relative)
/// via `git show HEAD:<rel_path>`. Used by the Source Control panel to
/// surface a side-by-side diff between the working tree and HEAD when
/// the user clicks a Modified entry. Returns the raw bytes as a String;
/// non-UTF8 content (binary file) is reported as an error so the caller
/// can fall back to opening the file directly.
pub fn read_file_at_head(root: &Path, rel_path: &str) -> Result<String, String> {
    let bytes = read_bytes_at_head(root, rel_path)?;
    String::from_utf8(bytes).map_err(|_| format!("{rel_path} at HEAD is not UTF-8"))
}

/// The raw bytes of `rel_path` at HEAD (`git show HEAD:<rel_path>`), for a
/// caller that decodes them itself, with the encoding the file's tab uses.
pub fn read_bytes_at_head(root: &Path, rel_path: &str) -> Result<Vec<u8>, String> {
    let path_str = root
        .to_str()
        .ok_or_else(|| "non-utf8 workspace path".to_string())?;
    let spec = format!("HEAD:{rel_path}");
    read_blob_bytes(Path::new(path_str), &spec, rel_path)
}

/// A stored Git version. Previewing it must never run a checkout filter.
#[derive(Clone, Copy)]
pub enum BlobRevision {
    Head,
    Index,
}

/// Read a single local blob for a binary preview. A private batch worker
/// checks the advertised size before allocating. Dropping it also discards
/// the unread bytes on an oversized reply. It never caches the index.
pub fn read_preview_blob(
    root: &Path,
    relative: &str,
    rev: BlobRevision,
    limit: usize,
) -> Result<Option<Vec<u8>>, String> {
    if relative.is_empty()
        || relative.contains(['\n', '\r', '\0'])
        || !Path::new(relative)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err("Invalid Git preview path".into());
    }
    let prefix = match rev {
        BlobRevision::Head => "HEAD",
        BlobRevision::Index => ":0",
    };
    let spec = format!("{prefix}:./{relative}");
    let mut cmd = Git::new()
        .at(root)
        .outside_inherited_repo()
        .without_optional_locks()
        .never_prompting()
        .args(["cat-file", "--batch"])
        .into_command();
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    let key = (root.to_path_buf(), cmd.get_program().to_owned());
    let mut reader =
        CatFileWorker::start(cmd, key).ok_or("Could not start Git to read the image")?;
    match reader
        .query(&spec, limit)
        .map_err(|()| "Unable to read the image from the local Git repository")?
    {
        BatchOutcome::Blob(data) => Ok(Some(data)),
        BatchOutcome::Missing => Ok(None),
        BatchOutcome::TooLarge => Err("Git image exceeds the preview size limit".into()),
        BatchOutcome::Fallback => Err("Expected a Git image blob".into()),
    }
}

/// The `git` command that prints the blob `spec` names.
///
/// A filtered file (Git LFS) is stored in its clean form, a pointer, while
/// the working tree holds the smudged content: such a blob is read through
/// the filter (`cat-file --filters`), so every view of a past version shows
/// the file and not the pointer (#1238, #1338). Anything else is read with
/// `git show`, byte for byte as git stores it.
pub(super) fn show_blob(root: &Path, spec: &str, filtered: bool) -> Command {
    let git = Git::new().at(root);
    let git = if filtered {
        git.args(["cat-file", "--filters"])
    } else {
        git.arg("show")
    };
    git.arg(spec).into_command()
}

/// The contents of `rel_path` (relative to `root`) at revision `rev`, via
/// `git show <rev>:./<rel_path>` (through the filter for a filtered file). The `./` makes the path relative to
/// `root` rather than to the repository top, so a workspace opened in a
/// subdirectory of a repo still reads the right file. `Err` when the file
/// did not exist at that revision or is not UTF-8.
pub fn read_file_at_rev(root: &Path, rev: &str, rel_path: &str) -> Result<String, String> {
    let spec = format!("{rev}:./{rel_path}");
    let bytes = read_blob_bytes(root, &spec, rel_path)?;
    String::from_utf8(bytes).map_err(|_| format!("{rel_path} at {rev} is not UTF-8"))
}

/// Read a path's index (staged) content via `git show :0:<rel_path>`.
/// Returns `Ok(Some(text))` when the path is in the index, `Ok(None)` when it
/// is not (intent-to-add or untracked), and `Err(...)` on git failure.
pub fn read_bytes_at_index(root: &Path, rel_path: &str) -> Result<Option<Vec<u8>>, String> {
    let path_str = root
        .to_str()
        .ok_or_else(|| "non-utf8 workspace path".to_string())?;
    let spec = format!(":0:{rel_path}");
    match read_blob_bytes(Path::new(path_str), &spec, rel_path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) => {
            // A new file can exist on disk while absent from the index.
            // Verify absence without relying on Git's localized diagnostics.
            if super::run_git(
                root,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    rel_path,
                ],
            )
            .is_ok_and(|rows| rows.is_empty())
            {
                return Ok(None);
            }
            Err(err)
        }
    }
}

/// Read one index stage of an unmerged path via `git show :N:<rel_path>`
/// — 1 = common ancestor (base), 2 = ours, 3 = theirs. The merge
/// editor's input source (#253). Errors when the stage does not exist
/// (e.g. no base for an added-by-both conflict, or the path is not
/// actually unmerged) or the blob is not UTF-8; the caller decides
/// whether that's fatal or means "empty side".
pub fn read_file_at_stage(root: &Path, rel_path: &str, stage: u8) -> Result<String, String> {
    let path_str = root
        .to_str()
        .ok_or_else(|| "non-utf8 workspace path".to_string())?;
    let spec = format!(":{stage}:{rel_path}");
    let bytes = read_blob_bytes(Path::new(path_str), &spec, rel_path)?;
    String::from_utf8(bytes).map_err(|_| format!("{rel_path} at stage {stage} is not UTF-8"))
}

/// The unmerged `rel_path`'s three index stages merged again by
/// `git merge-file --diff3`, whose conflicts keep each side whole where
/// git's default style trims what the sides share (the inline Accept
/// Both's source, see `merge::untrimmed_both`). Errors when a stage is
/// missing (not unmerged, or an add/add with no base) or git fails.
pub fn remerge_diff3(root: &Path, rel_path: &str) -> Result<String, String> {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let sides = [
        ("ours", read_file_at_stage(root, rel_path, 2)?),
        ("base", read_file_at_stage(root, rel_path, 1)?),
        ("theirs", read_file_at_stage(root, rel_path, 3)?),
    ];
    // A directory of our own, made fresh: `create_dir_all` would take one
    // another local user made first at this guessable name, and the writes
    // below would follow the symlinks they left in it.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!(
        "croft-remerge-{}-{}-{nanos}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).map_err(|e| e.to_string())?;
    let merged = (|| {
        for (name, text) in &sides {
            std::fs::write(dir.join(name), text).map_err(|e| e.to_string())?;
        }
        let output = Git::new()
            .at(root)
            .args(["merge-file", "-p", "-q", "--diff3"])
            .args(sides.iter().map(|(name, _)| dir.join(name)))
            .into_command()
            .output()
            .map_err(|e| format!("failed to spawn git: {e}"))?;
        // The exit code is the conflict count (at most 127); an error
        // exits negative, which reads as 255.
        match output.status.code() {
            Some(0..=127) => String::from_utf8(output.stdout)
                .map_err(|_| format!("{rel_path} merged is not UTF-8")),
            _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    merged
}

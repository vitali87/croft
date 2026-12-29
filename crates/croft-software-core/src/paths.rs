//! Where croft keeps its files on disk: the config directory (settings,
//! keybindings, user extensions), the state directory (data that is the
//! user's own and must outlive a cache clean) and the cache directory (what
//! can be rebuilt).
//!
//! These are leaf helpers with no dependency on the rest of croft, so any
//! module can find its files without reaching into `prefs` (and through it,
//! half the crate). See docs/EXTENSIONS.md, phase 1.

use std::path::{Path, PathBuf};

/// croft's config directory: `$XDG_CONFIG_HOME/croft` when that is set and
/// non-empty, otherwise `~/.config/croft`. Under a unit-test harness this uses
/// a fresh temporary directory per process (#2062) so the developer's own
/// macros, snippets, triggers, and agents never steer unit tests, while the
/// real `croft` binary (including `tests/cli.rs`) keeps reading `$XDG_CONFIG_HOME`.
pub fn config_dir() -> PathBuf {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        return DIR
            .get_or_init(|| {
                let base = std::env::temp_dir();
                for attempt in 0u64..1000 {
                    let nonce = crate::session::client_process_nonce();
                    let candidate = base.join(format!("croft-test-config-dir-{nonce}-{attempt}"));
                    match std::fs::create_dir(&candidate) {
                        Ok(()) => return candidate,
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => panic!("a fresh temp dir for the test build's config dir: {e}"),
                    }
                }
                panic!("could not allocate a fresh temp dir for the test build's config dir");
            })
            .clone();
    }
    config_dir_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// The config directory a release build would use in this environment: in a
/// test build, the developer's own. Tests check they never reach it.
#[cfg(any(test, feature = "test-hooks"))]
pub fn real_config_dir() -> PathBuf {
    config_dir_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// [`config_dir`] from the given `XDG_CONFIG_HOME` and `HOME`.
fn config_dir_from(
    xdg_config_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("croft");
    }
    home.map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("croft")
}

/// Where croft keeps data that is the user's own and must outlive a cache
/// clean (#1578): hot-exit backups of unsaved edits and sticky notes. XDG's
/// state directory, `$XDG_STATE_HOME/croft`, by default
/// `~/.local/state/croft`; the cache directory is for what can be rebuilt,
/// and cleaners and `rm -rf ~/.cache` delete it.
pub fn state_dir() -> PathBuf {
    state_dir_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

/// [`state_dir`] from the given `XDG_STATE_HOME` and `HOME`. The spec
/// counts a relative value (an empty one included) as invalid, so it falls
/// back to the default rather than landing under the working directory.
fn state_dir_from(
    xdg_state_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(xdg) = xdg_state_home
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return xdg.join("croft");
    }
    home.map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local")
        .join("state")
        .join("croft")
}

/// Test-only redirect for [`croft_cache_dir`], so the relay tests steer the
/// relay rendezvous without repointing the process-global `$HOME` (#37):
/// every concurrent test thread resolves `$HOME` at call time (the PDF
/// rasteriser's scratch dir, the session paths), and a substituted value
/// leaking across threads made unrelated tests fail inside the fake home.
#[cfg(any(test, feature = "test-hooks"))]
pub static CACHE_DIR_OVERRIDE_FOR_TEST: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

/// croft's cache directory, `~/.cache/croft`: downloads, scratch files and
/// anything else that can be rebuilt, so a cache clean costs nothing but time.
pub fn croft_cache_dir() -> PathBuf {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(dir) = CACHE_DIR_OVERRIDE_FOR_TEST.lock().unwrap().clone() {
        return dir;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache").join("croft")
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Where `dirs_cache_croft` points for the current test thread only.
    pub static CACHE_DIR_FOR_THIS_TEST_THREAD: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Points `dirs_cache_croft` at a dir on this test thread until dropped.
#[cfg(any(test, feature = "test-hooks"))]
pub struct CacheDirForThisTestThread;

#[cfg(any(test, feature = "test-hooks"))]
impl CacheDirForThisTestThread {
    pub fn set(dir: &Path) -> Self {
        CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| *d.borrow_mut() = Some(dir.to_path_buf()));
        Self
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for CacheDirForThisTestThread {
    fn drop(&mut self) {
        CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| *d.borrow_mut() = None);
    }
}

pub fn dirs_cache_croft() -> PathBuf {
    // A test that redirects croft's cache must not reach the real one. The
    // redirect is per thread so tests running alongside keep their own.
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(dir) = CACHE_DIR_FOR_THIS_TEST_THREAD.with(|d| d.borrow().clone()) {
        return dir;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache").join("croft")
}

/// Where croft keeps copies of the user's files and what it downloads: the
/// local history and the cache. A search or Quick Open over a folder they are
/// in, as the home folder, leaves them out, or an old version of a file would
/// be found as if it were one (#3322). Opened by themselves they are searched.
pub fn own_stores() -> [PathBuf; 2] {
    [config_dir().join("history"), dirs_cache_croft()]
}

pub fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The directory under `dir` holding the backups of the workspace at
/// `root`: named for a digest of its canonical path, so the name is the
/// same across runs and croft versions, and two workspaces never share one.
pub fn workspace_dir(dir: &Path, root: &Path) -> PathBuf {
    use sha2::Digest;
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(canonical(root).to_string_lossy().as_bytes())
    );
    dir.join(&digest[..16])
}

/// 128-bit CSPRNG hex nonce for unpredictable per-session scratch paths.
pub fn random_hex_nonce() -> String {
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut raw = [0u8; 16];
    let rng = SystemRandom::new();
    if rng.fill(&mut raw).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        raw.copy_from_slice(&nanos.to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Verify that `dir` is a real directory (not a symlink) owned by this user
/// and accessible only by the owner (`0o700` on unix).
pub fn verify_private_dir(dir: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is not a real directory",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(std::io::Error::other(format!(
                "{} is not owned by the current user",
                dir.display()
            )));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::other(format!(
                "{} is accessible to other users",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Ensure `dir` exists as a private (`0o700`), owner-owned, non-symlink
/// directory. Never adopts a symlink or another user's directory, and treats
/// any `set_permissions` failure as fatal.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::other(format!(
                    "{} is not a real directory",
                    dir.display()
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
                // SAFETY: geteuid has no preconditions and cannot fail.
                let euid = unsafe { libc::geteuid() };
                if meta.uid() != euid {
                    return Err(std::io::Error::other(format!(
                        "{} is not owned by the current user",
                        dir.display()
                    )));
                }
                if meta.permissions().mode() & 0o077 != 0 {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
            }
            verify_private_dir(dir)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                std::fs::DirBuilder::new().mode(0o700).create(dir)?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir(dir)?;
            verify_private_dir(dir)
        }
        Err(e) => Err(e),
    }
}

/// Whether this private scratch entry can be reused. The notebook renderer
/// can skip decoding a large plot only after the same checks as a write.
pub fn private_scratch_file_exists(scratch: &Path, path: &Path) -> std::io::Result<bool> {
    ensure_private_dir(scratch)?;
    if path.parent() != Some(scratch) {
        return Err(std::io::Error::other(format!(
            "{} is not a direct child of {}",
            path.display(),
            scratch.display()
        )));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(std::io::Error::other(format!(
            "refusing to follow symlink at {}",
            path.display()
        ))),
        Ok(m) if m.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                // SAFETY: geteuid has no preconditions and cannot fail.
                if m.uid() != unsafe { libc::geteuid() } {
                    return Err(std::io::Error::other(format!(
                        "{} is not owned by the current user",
                        path.display()
                    )));
                }
            }
            Ok(true)
        }
        Ok(_) => Err(std::io::Error::other(format!(
            "{} exists and is not a regular file",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Write `bytes` to `path` directly inside `scratch` with no-follow semantics:
/// verifies `scratch` is a private (`0o700`), owner-owned real directory,
/// refuses any symlink at `path`, reuses an existing owner-owned regular file,
/// and creates new files with `O_CREAT | O_EXCL` (`0o600` on unix).
pub fn write_private_no_follow(scratch: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if private_scratch_file_exists(scratch, path)? {
        return Ok(());
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    use std::io::Write as _;
    let mut file = opts.open(path)?;
    if let Err(e) = file.write_all(bytes) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Atomically replace `path` directly inside `scratch` with `bytes`, using
/// no-follow semantics: verifies `scratch` is a private (`0o700`), owner-owned
/// real directory, refuses symlinks or non-regular files at `path`, writes to a
/// fresh private (`0o600` on unix) temporary sibling, and renames it into place.
pub fn replace_private_no_follow(scratch: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    private_scratch_file_exists(scratch, path)?;
    let pid = std::process::id();
    let mut last_err = None;
    for _ in 0..8 {
        let tmp = scratch.join(format!(".tmp-{pid}-{}", random_hex_nonce()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&tmp) {
            Ok(mut file) => {
                use std::io::Write as _;
                if let Err(e) = file.write_all(bytes).and_then(|()| file.flush()) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                drop(file);
                // Re-check target right before rename so a symlink cannot be
                // swapped in place on platforms where rename may behave differently.
                if let Err(e) = private_scratch_file_exists(scratch, path) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                if let Err(e) = std::fs::rename(&tmp, path) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate temporary private file",
        )
    }))
}

/// Create a fresh, unpredictable, owner-only (`0o700`) scratch directory under
/// `std::env::temp_dir()`. Never adopts a pre-existing path.
pub(crate) fn create_fresh_private_scratch(prefix: &str) -> std::io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..8 {
        let candidate = base.join(format!("{prefix}-{pid}-{}", random_hex_nonce()));
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                std::fs::DirBuilder::new().mode(0o700).create(&candidate)
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir(&candidate)
            }
        };
        match created {
            Ok(()) => {
                verify_private_dir(&candidate)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "could not allocate a fresh private scratch directory for {prefix}"
    )))
}

/// Return a cached per-process private scratch directory, allocating a fresh
/// random `0o700` directory on first use or if the previous one was removed or
/// tampered with.
fn session_scratch_dir(
    slot: &std::sync::Mutex<Option<PathBuf>>,
    prefix: &str,
) -> std::io::Result<PathBuf> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref existing) = *guard
        && verify_private_dir(existing).is_ok()
    {
        return Ok(existing.clone());
    }
    let dir = create_fresh_private_scratch(prefix)?;
    *guard = Some(dir.clone());
    Ok(dir)
}

static DOC_IMAGES_SCRATCH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static MEDIA_SCRATCH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static NOTEBOOK_OUTPUTS_SCRATCH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static ARCHIVE_SCRATCH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Private per-session scratch directory for docx/odt embedded images.
pub fn doc_images_scratch_dir() -> std::io::Result<PathBuf> {
    session_scratch_dir(&DOC_IMAGES_SCRATCH, "croft-doc-images")
}

/// Private per-session scratch directory for media poster frames.
pub fn media_scratch_dir() -> std::io::Result<PathBuf> {
    session_scratch_dir(&MEDIA_SCRATCH, "croft-media")
}

/// Private per-session scratch directory for rendered notebook image outputs.
pub fn notebook_outputs_scratch_dir() -> std::io::Result<PathBuf> {
    session_scratch_dir(&NOTEBOOK_OUTPUTS_SCRATCH, "croft-notebook-outputs")
}

/// Private per-session scratch directory for extracted archive members.
pub fn archive_scratch_dir() -> std::io::Result<PathBuf> {
    session_scratch_dir(&ARCHIVE_SCRATCH, "croft-archive")
}

/// Remove any private per-session scratch directories created by this process.
///
/// Called on clean exit so repeated launches do not leave duplicate scratch
/// trees behind in the system temp directory.
pub fn cleanup_session_scratch_dirs() {
    for slot in [
        &DOC_IMAGES_SCRATCH,
        &MEDIA_SCRATCH,
        &NOTEBOOK_OUTPUTS_SCRATCH,
        &ARCHIVE_SCRATCH,
    ] {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = guard.take()
            && verify_private_dir(&dir).is_ok()
        {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// True when running under Termux on Android. Termux does not set
/// `TERM_PROGRAM`, so detection keys off `TERMUX_VERSION` (exported by the
/// Termux app) and the `com.termux` install `PREFIX`.
pub fn is_termux_env(termux_version: Option<&str>, prefix: Option<&str>) -> bool {
    termux_version.is_some_and(|v| !v.is_empty())
        || prefix.is_some_and(|p| p.contains("com.termux"))
}

/// Cached `is_termux_env` over the live environment. Termux-ness is fixed for
/// the lifetime of the process, so the env lookup runs once even on the
/// per-keystroke hot path that consults it. Used only by the keymap (Ctrl
/// stands in for the absent Cmd key on Android); it does NOT enable inline
/// images, since mainline Termux cannot render OSC 1337.
pub fn detect_termux() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        is_termux_env(
            std::env::var("TERMUX_VERSION").ok().as_deref(),
            std::env::var("PREFIX").ok().as_deref(),
        )
    })
}

/// `path` as a person reads it: `~` for the home directory.
pub fn abbreviate_home(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute()
            && let Ok(rest) = path.strip_prefix(&home)
        {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    /// #2062: a test build never reads or writes the developer's own config
    /// directory, the one croft itself would use with this environment.
    #[test]
    fn a_test_build_has_a_config_dir_of_its_own() {
        let dir = super::config_dir();
        assert!(!dir.starts_with(super::real_config_dir()), "{dir:?}");
        // Made fresh for this run, not named from the process id alone,
        // which a later run can be given again (review on #2547).
        assert!(dir.is_dir(), "{dir:?}");
        assert_ne!(
            dir.file_name().unwrap(),
            format!("croft-test-config-dir-{}", std::process::id()).as_str()
        );
        assert!(dir.starts_with(std::env::temp_dir()), "{dir:?}");
        assert_eq!(dir, super::config_dir(), "one directory for the whole run");
    }

    /// The config directory is `$XDG_CONFIG_HOME/croft`, or `~/.config/croft`
    /// when that is unset or empty.
    #[test]
    fn the_config_dir_follows_xdg_config_home_then_home() {
        use std::path::PathBuf;
        assert_eq!(
            super::config_dir_from(Some("/x/config".into()), Some("/home/u".into())),
            PathBuf::from("/x/config/croft")
        );
        for unset in [None, Some("".into())] {
            assert_eq!(
                super::config_dir_from(unset, Some("/home/u".into())),
                PathBuf::from("/home/u/.config/croft")
            );
        }
    }

    /// #1578: hot-exit backups and sticky notes are the user's own text, so
    /// they live in XDG's state directory, not the cache that cleaners and
    /// `rm -rf ~/.cache` are free to delete.
    #[test]
    fn user_data_lives_in_the_xdg_state_directory() {
        use std::path::PathBuf;
        assert_eq!(
            super::state_dir_from(Some("/x/state".into()), Some("/home/u".into())),
            PathBuf::from("/x/state/croft")
        );
        assert_eq!(
            super::state_dir_from(None, Some("/home/u".into())),
            PathBuf::from("/home/u/.local/state/croft")
        );
    }

    /// Negative: an empty or relative `XDG_STATE_HOME` is invalid under the
    /// XDG spec and is ignored, never joined onto the working directory.
    #[test]
    fn an_empty_or_relative_xdg_state_home_is_ignored() {
        use std::path::PathBuf;
        for bad in ["", "rel/state"] {
            assert_eq!(
                super::state_dir_from(Some(bad.into()), Some("/home/u".into())),
                PathBuf::from("/home/u/.local/state/croft"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn session_scratch_dirs_are_random_private_and_never_fixed_names() {
        let doc = super::doc_images_scratch_dir().unwrap();
        let media = super::media_scratch_dir().unwrap();
        let nb = super::notebook_outputs_scratch_dir().unwrap();
        let arch = super::archive_scratch_dir().unwrap();
        let pid = std::process::id();
        assert_ne!(doc.file_name().unwrap(), "croft-doc-images");
        assert_ne!(
            media.file_name().unwrap(),
            format!("croft-media-{pid}").as_str()
        );
        assert_ne!(nb.file_name().unwrap(), "croft-notebook-outputs");
        assert_ne!(
            arch.file_name().unwrap(),
            format!("croft-archive-{pid}").as_str()
        );
        for d in [&doc, &media, &nb, &arch] {
            super::verify_private_dir(d).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_private_no_follow_refuses_symlinks_and_tightens_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let scratch = tmp.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).unwrap();

        let target = scratch.join("ok.bin");
        super::write_private_no_follow(&scratch, &target, b"hello").unwrap();
        assert_eq!(
            std::fs::symlink_metadata(&scratch)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(&target)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let victim = tmp.path().join("victim.txt");
        let link = scratch.join("evil.bin");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(super::write_private_no_follow(&scratch, &link, b"pwn").is_err());
        assert!(!victim.exists());

        let sym_dir = tmp.path().join("sym-dir");
        std::os::unix::fs::symlink(&scratch, &sym_dir).unwrap();
        assert!(super::write_private_no_follow(&sym_dir, &sym_dir.join("x.bin"), b"pwn").is_err());
    }
}

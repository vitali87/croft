//! Server-initiated edits and code actions (#1001). Validate the whole
//! workspace edit before changing anything, including resources that an
//! earlier operation in the same edit creates. A command runs last.

use super::*;
use crate::lsp::manager::{CodeActionCommand, WorkspaceEditOp};
use crate::widgets::editor::{TextSpanEdit, read_regular_text_file};
use anyhow::{bail, ensure};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::sync::Arc;
use tokio::sync::oneshot;

pub(in crate::app) enum EditOrigin {
    Request(oneshot::Sender<Result<(), String>>),
    Action {
        path: Option<PathBuf>,
        command: Option<CodeActionCommand>,
    },
    Rename {
        baseline: Vec<(PathBuf, u64)>,
    },
}

/// The same FIFO as showMessageRequest keeps two prompts from displacing
/// each other. Dismissing an edit drops its reply and the client reports false.
pub(in crate::app) enum LspAnswer {
    Message(oneshot::Sender<Option<lsp_types::MessageActionItem>>),
    Edit(Box<PendingEdit>),
}

pub(in crate::app) struct PendingEdit {
    server: String,
    title: String,
    origin: EditOrigin,
    plan: Plan,
}

#[derive(Clone, PartialEq)]
struct Contents {
    bytes: Arc<Vec<u8>>,
    /// Preserve the source's Unix permissions, group, and extended attributes
    /// (such as POSIX ACLs) across edits, moves, and rollbacks.
    /// A brand-new file inherits the normal umask.
    #[cfg(unix)]
    mode: Option<u32>,
    #[cfg(unix)]
    gid: Option<u32>,
    #[cfg(unix)]
    xattrs: Vec<(std::ffi::CString, Vec<u8>)>,
}

type Image = Option<Contents>;

#[derive(Default)]
struct Plan {
    /// Validated workspace root directory descriptors pinned before filesystem
    /// operations so a concurrent swap of a root or ancestor cannot redirect
    /// traversal outside the workspace (#1001).
    pinned_roots: PinnedRoots,
    /// Before and after images also provide a guarded rollback on I/O failure.
    disk: BTreeMap<PathBuf, (Image, Image)>,
    buffers: Vec<(PathBuf, Vec<TextSpanEdit>)>,
    baseline: Vec<(PathBuf, u64)>,
    confirm: Vec<String>,
    moved: Vec<(PathBuf, PathBuf)>,
    occurrences: usize,
}

/// Resolve the deepest existing ancestor. Reject dangling links, directory
/// operations, and targets outside all session roots, including through a
/// symlink. Re-run this at commit, since a confirmation can sit in a picker.
fn checked_path(roots: &[PathBuf], path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "invalid workspace path: {}",
        path.display()
    );
    let mut current = path;
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(current) {
            Ok(meta) => {
                if missing.is_empty() {
                    ensure!(
                        meta.is_file(),
                        "expected a regular file: {}",
                        path.display()
                    );
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        ensure!(
                            meta.nlink() == 1,
                            "refusing a hard-linked file: {}",
                            path.display()
                        );
                    }
                } else {
                    ensure!(current.is_dir(), "invalid parent: {}", current.display());
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(current.file_name().context("missing file name")?);
                current = current.parent().context("missing parent")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut resolved = current.canonicalize()?;
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    ensure!(
        roots.iter().any(|root| resolved
            .strip_prefix(root)
            .is_ok_and(|rel| !rel.as_os_str().is_empty()
                && !rel.iter().any(|part| part.eq_ignore_ascii_case(".git")))),
        "refused edit outside workspace or inside .git: {}",
        path.display()
    );
    Ok(resolved)
}

#[cfg(unix)]
mod unix_fs {
    use super::*;
    use std::ffi::{CStr, CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn os_to_cstr(s: &OsStr) -> Result<CString> {
        CString::new(s.as_bytes()).map_err(|_| anyhow::anyhow!("path contains NUL byte"))
    }

    fn open_dir_at(dirfd: RawFd, name: &CStr) -> std::io::Result<OwnedFd> {
        let fd = unsafe {
            libc::openat(
                dirfd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    /// Validated workspace root directory descriptors pinned before filesystem
    /// operations by walking each canonical root component-by-component from `/`
    /// with `O_DIRECTORY | O_NOFOLLOW`, so a subsequent swap of a root or any
    /// ancestor cannot redirect `open_parent_dir` outside the workspace (#1001).
    #[derive(Default)]
    pub(super) struct PinnedRoots(Vec<(PathBuf, OwnedFd)>);

    impl PinnedRoots {
        pub(super) fn open(roots: &[PathBuf]) -> Result<Self> {
            let mut pinned = Vec::with_capacity(roots.len());
            for root in roots {
                ensure!(
                    root.is_absolute(),
                    "workspace root is not absolute: {}",
                    root.display()
                );
                let slash = unsafe {
                    libc::open(
                        c"/".as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    )
                };
                if slash < 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                let mut cur = unsafe { OwnedFd::from_raw_fd(slash) };
                for comp in root.components() {
                    match comp {
                        std::path::Component::RootDir => {}
                        std::path::Component::Normal(part) => {
                            let part_c = os_to_cstr(part)?;
                            cur = open_dir_at(cur.as_raw_fd(), &part_c).with_context(|| {
                                format!("pinning workspace root {}", root.display())
                            })?;
                        }
                        _ => bail!("non-canonical workspace root: {}", root.display()),
                    }
                }
                pinned.push((root.clone(), cur));
            }
            Ok(Self(pinned))
        }
    }

    /// Walk `path` from a pinned canonical workspace root descriptor using
    /// `O_DIRECTORY | O_NOFOLLOW` at every component so a concurrent symlink
    /// swap on the root, any ancestor, or any parent directory cannot redirect
    /// creation, replacement, deletion, or rollback outside the workspace (#1001).
    fn open_parent_dir(
        roots: &PinnedRoots,
        path: &Path,
        create_parents: bool,
    ) -> Result<Option<(OwnedFd, CString)>> {
        let (root_fd, rel) = roots
            .0
            .iter()
            .find_map(|(root, fd)| {
                let rel = path.strip_prefix(root).ok()?;
                (!rel.as_os_str().is_empty()).then_some((fd, rel))
            })
            .with_context(|| format!("refused edit outside workspace: {}", path.display()))?;
        let mut parts = Vec::new();
        for comp in rel.components() {
            let std::path::Component::Normal(part) = comp else {
                bail!("invalid workspace path: {}", path.display());
            };
            ensure!(
                !part.eq_ignore_ascii_case(".git"),
                "refused edit inside .git: {}",
                path.display()
            );
            parts.push(part);
        }
        let Some((leaf, parents)) = parts.split_last() else {
            bail!("invalid workspace path: {}", path.display());
        };
        let mut cur = root_fd.try_clone()?;
        for parent in parents {
            let part_c = os_to_cstr(parent)?;
            cur = match open_dir_at(cur.as_raw_fd(), &part_c) {
                Ok(next) => next,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !create_parents {
                        return Ok(None);
                    }
                    let rc = unsafe { libc::mkdirat(cur.as_raw_fd(), part_c.as_ptr(), 0o777) };
                    if rc != 0 {
                        let mk_err = std::io::Error::last_os_error();
                        if mk_err.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(mk_err.into());
                        }
                    }
                    open_dir_at(cur.as_raw_fd(), &part_c)?
                }
                Err(e) => return Err(e.into()),
            };
        }
        Ok(Some((cur, os_to_cstr(leaf)?)))
    }

    #[cfg(target_os = "linux")]
    fn read_xattrs(fd: RawFd) -> std::io::Result<Vec<(CString, Vec<u8>)>> {
        let len = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOTSUP) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut names = vec![0u8; len as usize];
        let len = unsafe { libc::flistxattr(fd, names.as_mut_ptr().cast(), names.len()) };
        if len < 0 {
            return Err(std::io::Error::last_os_error());
        }
        names.truncate(len as usize);
        let mut out = Vec::new();
        for raw_name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
            let name =
                CString::new(raw_name).map_err(|_| std::io::Error::other("invalid xattr name"))?;
            let size = unsafe { libc::fgetxattr(fd, name.as_ptr(), std::ptr::null_mut(), 0) };
            if size < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut value = vec![0u8; size as usize];
            let size = unsafe {
                libc::fgetxattr(fd, name.as_ptr(), value.as_mut_ptr().cast(), value.len())
            };
            if size < 0 {
                return Err(std::io::Error::last_os_error());
            }
            value.truncate(size as usize);
            out.push((name, value));
        }
        Ok(out)
    }

    #[cfg(target_os = "macos")]
    fn read_xattrs(fd: RawFd) -> std::io::Result<Vec<(CString, Vec<u8>)>> {
        let len = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0, 0) };
        if len < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOTSUP) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut names = vec![0u8; len as usize];
        let len = unsafe { libc::flistxattr(fd, names.as_mut_ptr().cast(), names.len(), 0) };
        if len < 0 {
            return Err(std::io::Error::last_os_error());
        }
        names.truncate(len as usize);
        let mut out = Vec::new();
        for raw_name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
            let name =
                CString::new(raw_name).map_err(|_| std::io::Error::other("invalid xattr name"))?;
            let size = unsafe { libc::fgetxattr(fd, name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
            if size < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut value = vec![0u8; size as usize];
            let size = unsafe {
                libc::fgetxattr(
                    fd,
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            };
            if size < 0 {
                return Err(std::io::Error::last_os_error());
            }
            value.truncate(size as usize);
            out.push((name, value));
        }
        Ok(out)
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    fn read_xattrs(_fd: RawFd) -> std::io::Result<Vec<(CString, Vec<u8>)>> {
        Ok(Vec::new())
    }

    #[cfg(target_os = "linux")]
    fn apply_xattrs(fd: RawFd, xattrs: &[(CString, Vec<u8>)]) -> std::io::Result<()> {
        for (name, value) in xattrs {
            if unsafe { libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0) }
                != 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn apply_xattrs(fd: RawFd, xattrs: &[(CString, Vec<u8>)]) -> std::io::Result<()> {
        for (name, value) in xattrs {
            if unsafe {
                libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0)
            } != 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    fn apply_xattrs(_fd: RawFd, _xattrs: &[(CString, Vec<u8>)]) -> std::io::Result<()> {
        Ok(())
    }

    /// Apply group, mode, and extended attributes (including POSIX ACLs) onto
    /// `file` via its open descriptor. Order matters on Linux: `fchmod` updates
    /// the POSIX ACL mask, so xattrs are restored last.
    fn apply_unix_metadata(
        file: &fs::File,
        mode: Option<u32>,
        gid: Option<u32>,
        xattrs: &[(CString, Vec<u8>)],
    ) -> std::io::Result<()> {
        let fd = file.as_raw_fd();
        if let Some(gid) = gid
            && file.metadata()?.gid() != gid
            && unsafe { libc::fchown(fd, u32::MAX, gid) } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if let Some(mode) = mode
            && unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        apply_xattrs(fd, xattrs)
    }

    fn read_image_at(dirfd: RawFd, leaf: &CStr, path: &Path) -> Result<Image> {
        let fd = unsafe {
            libc::openat(
                dirfd,
                leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(err.into());
        }
        let file = unsafe { fs::File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && !meta.permissions().readonly(),
            "not a writable regular file: {}",
            path.display()
        );
        let mode = meta.permissions().mode() & 0o777;
        let gid = meta.gid();
        let xattrs = read_xattrs(file.as_raw_fd())?;
        let bytes = read_regular_text_file(file)?;
        Ok(Some(Contents {
            bytes: Arc::new(bytes),
            mode: Some(mode),
            gid: Some(gid),
            xattrs,
        }))
    }

    pub(super) fn image_in(roots: &PinnedRoots, path: &Path) -> Result<Image> {
        let Some((dirfd, leaf)) = open_parent_dir(roots, path, false)? else {
            return Ok(None);
        };
        read_image_at(dirfd.as_raw_fd(), &leaf, path)
    }

    /// Verify the opened staging directory descriptor is a directory owned by
    /// the current effective UID with no group/other permissions (`0o700`,
    /// ignoring inherited `S_ISGID`), preventing a swap race in a writable
    /// non-sticky parent directory between `mkdirat` and `openat`.
    fn validate_stage_dir(dir_fd: RawFd) -> std::io::Result<()> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(dir_fd, &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let owner_ok = st.st_uid == unsafe { libc::geteuid() };
        let mode_ok = (st.st_mode & 0o777) == 0o700;
        if !is_dir || !owner_ok || !mode_ok {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "staging directory owner or permissions changed",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn validate_stage_dir_rejects_non_private_modes() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = std::fs::File::open(&stage).unwrap();
        assert_eq!(
            validate_stage_dir(f.as_raw_fd()).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(validate_stage_dir(f.as_raw_fd()).is_ok());
    }

    struct PrivateStage {
        parent_fd: RawFd,
        dir_name: CString,
        dir_fd: OwnedFd,
        payload_linked: bool,
    }

    const STAGE_PAYLOAD: &CStr = c"payload";

    impl PrivateStage {
        fn create(parent_fd: RawFd) -> std::io::Result<(Self, fs::File)> {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            for _ in 0..16 {
                let nonce = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos());
                let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                let dir_name = CString::new(format!(
                    ".croft-lsp-{}-{seq}-{nonce:08x}",
                    std::process::id()
                ))
                .expect("ASCII temp name has no NUL");
                if unsafe { libc::mkdirat(parent_fd, dir_name.as_ptr(), 0o700) } != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(err);
                }
                let raw_dir = unsafe {
                    libc::openat(
                        parent_fd,
                        dir_name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if raw_dir < 0 {
                    let err = std::io::Error::last_os_error();
                    unsafe { libc::unlinkat(parent_fd, dir_name.as_ptr(), libc::AT_REMOVEDIR) };
                    return Err(err);
                }
                let dir_fd = unsafe { OwnedFd::from_raw_fd(raw_dir) };
                validate_stage_dir(dir_fd.as_raw_fd())?;
                let file_fd = unsafe {
                    libc::openat(
                        dir_fd.as_raw_fd(),
                        STAGE_PAYLOAD.as_ptr(),
                        libc::O_WRONLY
                            | libc::O_CREAT
                            | libc::O_EXCL
                            | libc::O_NOFOLLOW
                            | libc::O_CLOEXEC,
                        0o600 as libc::c_uint,
                    )
                };
                if file_fd < 0 {
                    let err = std::io::Error::last_os_error();
                    drop(dir_fd);
                    unsafe { libc::unlinkat(parent_fd, dir_name.as_ptr(), libc::AT_REMOVEDIR) };
                    return Err(err);
                }
                let stage = Self {
                    parent_fd,
                    dir_name,
                    dir_fd,
                    payload_linked: true,
                };
                return Ok((stage, unsafe { fs::File::from_raw_fd(file_fd) }));
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate temporary staging directory",
            ))
        }

        fn publish_replace(&mut self, leaf: &CStr) -> std::io::Result<()> {
            if unsafe {
                libc::renameat(
                    self.dir_fd.as_raw_fd(),
                    STAGE_PAYLOAD.as_ptr(),
                    self.parent_fd,
                    leaf.as_ptr(),
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            self.payload_linked = false;
            Ok(())
        }

        fn publish_create_exclusive(&mut self, leaf: &CStr) -> std::io::Result<()> {
            if unsafe {
                libc::linkat(
                    self.dir_fd.as_raw_fd(),
                    STAGE_PAYLOAD.as_ptr(),
                    self.parent_fd,
                    leaf.as_ptr(),
                    0,
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for PrivateStage {
        fn drop(&mut self) {
            if self.payload_linked {
                unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), STAGE_PAYLOAD.as_ptr(), 0) };
            }
            unsafe { libc::unlinkat(self.parent_fd, self.dir_name.as_ptr(), libc::AT_REMOVEDIR) };
        }
    }

    /// Perform create, replace, delete, or rollback strictly relative to the
    /// validated parent directory descriptor. Replacements and metadata-bearing
    /// creates stage inside a private `0700` directory with final group, mode,
    /// and xattrs/ACLs applied BEFORE atomic publication (`renameat` /
    /// `linkat`), so neither partial writes nor pre-ACL permissions are ever
    /// reachable by other users.
    pub(super) fn write_image_in(
        roots: &PinnedRoots,
        path: &Path,
        from: &Image,
        to: &Image,
    ) -> Result<()> {
        if from.is_none() && to.is_none() {
            return Ok(());
        }
        let create_parents = from.is_none() && to.is_some();
        let Some((dirfd, leaf)) = open_parent_dir(roots, path, create_parents)? else {
            bail!("missing parent directory for {}", path.display());
        };
        let fd = dirfd.as_raw_fd();
        let current = read_image_at(fd, &leaf, path)?;
        ensure!(
            current.as_ref().map(|c| &c.bytes) == from.as_ref().map(|c| &c.bytes),
            "{} changed on disk",
            path.display()
        );
        match (from, to) {
            (None, Some(content)) => {
                let has_explicit_meta =
                    content.mode.is_some() || content.gid.is_some() || !content.xattrs.is_empty();
                if has_explicit_meta {
                    let (mut stage, mut tmp_file) = PrivateStage::create(fd)?;
                    tmp_file.write_all(&content.bytes)?;
                    tmp_file.flush()?;
                    apply_unix_metadata(&tmp_file, content.mode, content.gid, &content.xattrs)?;
                    drop(tmp_file);
                    stage.publish_create_exclusive(&leaf)?;
                } else {
                    let new_fd = unsafe {
                        libc::openat(
                            fd,
                            leaf.as_ptr(),
                            libc::O_WRONLY
                                | libc::O_CREAT
                                | libc::O_EXCL
                                | libc::O_NOFOLLOW
                                | libc::O_CLOEXEC,
                            0o666 as libc::c_uint,
                        )
                    };
                    if new_fd < 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                    let mut file = unsafe { fs::File::from_raw_fd(new_fd) };
                    let write = (|| -> std::io::Result<()> {
                        file.write_all(&content.bytes)?;
                        file.flush()?;
                        Ok(())
                    })();
                    if let Err(e) = write {
                        drop(file);
                        unsafe { libc::unlinkat(fd, leaf.as_ptr(), 0) };
                        return Err(e.into());
                    }
                }
            }
            (Some(existing), Some(content)) => {
                let target_mode = content
                    .mode
                    .or(existing.mode)
                    .or_else(|| current.as_ref().and_then(|c| c.mode))
                    .unwrap_or(0o644);
                let target_gid = content
                    .gid
                    .or(existing.gid)
                    .or_else(|| current.as_ref().and_then(|c| c.gid));
                let (mut stage, mut tmp_file) = PrivateStage::create(fd)?;
                tmp_file.write_all(&content.bytes)?;
                tmp_file.flush()?;
                apply_unix_metadata(&tmp_file, Some(target_mode), target_gid, &content.xattrs)?;
                drop(tmp_file);
                stage.publish_replace(&leaf)?;
            }
            (Some(_), None) => {
                if unsafe { libc::unlinkat(fd, leaf.as_ptr(), 0) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            (None, None) => {}
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn pinned_roots_prevent_redirect_when_root_directory_is_swapped_for_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let workspace = base.join("ws");
        let moved = base.join("ws-moved");
        let outside = base.join("outside");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&outside).unwrap();

        let pinned = PinnedRoots::open(std::slice::from_ref(&workspace)).unwrap();

        // Swap the workspace root pathname to a symlink pointing outside.
        fs::rename(&workspace, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &workspace).unwrap();

        let content = Some(Contents {
            bytes: Arc::new(b"pinned\n".to_vec()),
            mode: None,
            gid: None,
            xattrs: Vec::new(),
        });
        write_image_in(&pinned, &workspace.join("sub/file.txt"), &None, &content).unwrap();

        assert!(
            !outside.join("sub/file.txt").exists(),
            "pinned root fd must never follow a swapped root symlink"
        );
        assert_eq!(
            fs::read_to_string(moved.join("sub/file.txt")).unwrap(),
            "pinned\n"
        );
    }
}

#[cfg(unix)]
use unix_fs::{PinnedRoots, image_in, write_image_in};

#[cfg(not(unix))]
#[derive(Default)]
struct PinnedRoots;

#[cfg(not(unix))]
impl PinnedRoots {
    fn open(_roots: &[PathBuf]) -> Result<Self> {
        Ok(Self)
    }
}

#[cfg(not(unix))]
fn image_in(_roots: &PinnedRoots, path: &Path) -> Result<Image> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file() && !meta.permissions().readonly(),
                "not a writable file: {}",
                path.display()
            );
            Ok(Some(Contents {
                bytes: Arc::new(crate::widgets::editor::read_regular_text_bytes(path)?),
            }))
        }
    }
}

#[cfg(not(unix))]
fn write_image_in(roots: &PinnedRoots, path: &Path, from: &Image, to: &Image) -> Result<()> {
    ensure!(
        image_in(roots, path)?.as_ref().map(|c| &c.bytes) == from.as_ref().map(|c| &c.bytes),
        "{} changed on disk",
        path.display()
    );
    match (from, to) {
        (None, Some(content)) => {
            fs::create_dir_all(path.parent().context("missing parent")?)?;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)?;
            if let Err(e) = file.write_all(&content.bytes) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(e.into());
            }
        }
        (Some(old), Some(content)) => {
            if let Err(err) = crate::prefs::replace_file_contents(path, &content.bytes) {
                if err.touched
                    && let Err(recovery_err) = crate::prefs::replace_file_contents(path, &old.bytes)
                {
                    bail!(
                        "failed to update {}: {}; recovery also failed: {}",
                        path.display(),
                        err.error,
                        recovery_err.error
                    );
                }
                return Err(err.error.into());
            }
        }
        (Some(_), None) => fs::remove_file(path)?,
        (None, None) => {}
    }
    Ok(())
}

/// Reject malformed positions before the normal span editor can clamp or
/// skip one and leave the rest of a refactoring applied.
pub(super) fn validate(
    lines: &[String],
    trailing_newline_row: bool,
    edits: &[TextSpanEdit],
) -> Result<()> {
    let mut ranges = Vec::with_capacity(edits.len());
    for e in edits {
        ensure!(e.start <= e.end, "backwards edit range");
        for (row, col) in [e.start, e.end] {
            let line = match lines.get(row) {
                Some(line) => line.as_str(),
                None if trailing_newline_row && row == lines.len() => "",
                None => bail!("edit line out of range"),
            };
            let mut offset = 0;
            for c in line.chars() {
                if offset >= col {
                    break;
                }
                offset += if e.utf16 { c.len_utf16() } else { 1 };
            }
            ensure!(
                offset == col,
                "edit column out of range or inside a character"
            );
        }
        ranges.push((e.start, e.end));
    }
    ranges.sort_unstable();
    ensure!(
        !ranges.windows(2).any(|w| w[0].1 > w[1].0),
        "overlapping edits"
    );
    Ok(())
}

impl Plan {
    /// The staged contents after all operations seen so far. File operations
    /// on an open document need the Explorer's save/close flow.
    fn stage(&mut self, app: &App, path: &Path) -> Result<&mut Image> {
        ensure!(
            app.buffer_group(path).is_none(),
            "close {} before changing it on disk",
            app.status_path(path)
        );
        ensure!(
            !app.is_collab_guest(),
            "only the session owner can change files on disk"
        );
        let entry = match self.disk.entry(path.to_path_buf()) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let before = image_in(&self.pinned_roots, path)?;
                e.insert((before.clone(), before))
            }
        };
        Ok(&mut entry.1)
    }

    fn prepare(
        app: &App,
        ops: Vec<WorkspaceEditOp>,
        request_baseline: Option<&[(PathBuf, u64)]>,
    ) -> Result<Self> {
        if ops.is_empty() {
            return Ok(Self::default());
        }
        let roots = app.edit_roots();
        let pinned_roots = PinnedRoots::open(&roots)?;
        let mut plan = Self {
            pinned_roots,
            baseline: app.edit_seqs_in_every_group(),
            ..Self::default()
        };
        for op in ops {
            match op {
                WorkspaceEditOp::TextEdits {
                    path,
                    version,
                    edits,
                } => {
                    if edits.is_empty() {
                        continue;
                    }
                    let path = checked_path(&roots, &path)?;
                    plan.occurrences += edits.len();
                    if let Some(group) = app.buffer_group(&path) {
                        let ed = &group.editors[group.find_buffer_tab(&path).unwrap()];
                        let path = ed.path.clone().context("missing document path")?;
                        ensure!(!ed.has_non_text_view(), "cannot edit a preview");
                        if let Some(baseline) = request_baseline
                            && group.edited_since(baseline, &path)
                        {
                            bail!(
                                "{} changed while the server was working; try it again",
                                app.status_path(&path)
                            );
                        }
                        ensure!(
                            app.lsp
                                .last_seen
                                .get(&path)
                                .is_none_or(|seq| *seq == ed.edit_seq),
                            "{} has unreported changes",
                            app.status_path(&path)
                        );
                        if let Some(v) = version {
                            ensure!(
                                app.lsp.manager.as_ref().is_some_and(|lsp| {
                                    lsp.document_version_matches(&path, v, ed.edit_seq)
                                }),
                                "{} has a different version",
                                app.status_path(&path)
                            );
                        } else if let Some(lsp) = app.lsp.manager.as_ref() {
                            ensure!(
                                !lsp.has_pending_doc_sync(&path, ed.edit_seq),
                                "{} has unreported changes",
                                app.status_path(&path)
                            );
                        }
                        ensure!(
                            !plan.buffers.iter().any(|(p, _)| p == &path),
                            "multiple changes for one open document"
                        );
                        validate(&ed.lines, ed.sends_final_newline(), &edits)?;
                        plan.buffers.push((path, edits));
                    } else {
                        let target = plan.stage(app, &path)?;
                        let content = target.as_mut().context("file to edit does not exist")?;
                        let bytes = &content.bytes;
                        ensure!(
                            version.is_none() || (version == Some(0) && bytes.is_empty()),
                            "cannot verify a version for a closed document"
                        );
                        let text = std::str::from_utf8(bytes)?;
                        ensure!(!text.contains('\0'), "binary file in text edit");
                        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
                        validate(&lines, false, &edits)?;
                        crate::text_edit::apply_span_edits_to_lines(&mut lines, &edits);
                        content.bytes = Arc::new(lines.join("\n").into_bytes());
                    }
                }
                WorkspaceEditOp::CreateFile {
                    path,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let path = checked_path(&roots, &path)?;
                    // vtsls prefixes a refactor with ignoreIfExists creates
                    // for every target, including the active, dirty document.
                    // An existing file here needs no disk write at all.
                    if ignore_if_exists
                        && !overwrite
                        && !plan.disk.contains_key(&path)
                        && path.try_exists()?
                    {
                        continue;
                    }
                    let exists = plan.stage(app, &path)?.is_some();
                    if exists && !overwrite {
                        if ignore_if_exists {
                            continue;
                        }
                        bail!("{} already exists", app.status_path(&path));
                    }
                    if exists {
                        plan.confirm
                            .push(format!("overwrite {}", app.status_path(&path)));
                    }
                    let staged = plan.stage(app, &path)?;
                    let empty = Contents {
                        bytes: Arc::new(Vec::new()),
                        #[cfg(unix)]
                        mode: staged.as_ref().and_then(|c| c.mode),
                        #[cfg(unix)]
                        gid: staged.as_ref().and_then(|c| c.gid),
                        #[cfg(unix)]
                        xattrs: staged
                            .as_ref()
                            .map(|c| c.xattrs.clone())
                            .unwrap_or_default(),
                    };
                    *staged = Some(empty);
                }
                WorkspaceEditOp::RenameFile {
                    old_path,
                    new_path,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let old = checked_path(&roots, &old_path)?;
                    let new = checked_path(&roots, &new_path)?;
                    if old == new {
                        continue;
                    }
                    let source = plan
                        .stage(app, &old)?
                        .clone()
                        .context("file to rename does not exist")?;
                    let exists = plan.stage(app, &new)?.is_some();
                    if exists && !overwrite {
                        if ignore_if_exists {
                            continue;
                        }
                        bail!("{} already exists", app.status_path(&new));
                    }
                    plan.confirm.push(format!(
                        "rename {} to {}{}",
                        app.status_path(&old),
                        app.status_path(&new),
                        if exists { " (overwrite)" } else { "" }
                    ));
                    *plan.stage(app, &old)? = None;
                    *plan.stage(app, &new)? = Some(source);
                    plan.moved.push((old, new));
                }
                WorkspaceEditOp::DeleteFile {
                    path,
                    ignore_if_not_exists,
                    ..
                } => {
                    let path = checked_path(&roots, &path)?;
                    if plan.stage(app, &path)?.take().is_none() {
                        if ignore_if_not_exists {
                            continue;
                        }
                        bail!("{} does not exist", app.status_path(&path));
                    }
                    plan.confirm
                        .push(format!("delete {}", app.status_path(&path)));
                }
            }
        }
        plan.disk.retain(|_, (a, b)| a != b);
        Ok(plan)
    }

    fn commit(&self, app: &mut App) -> Result<()> {
        if self.buffers.is_empty() && self.disk.is_empty() {
            return Ok(());
        }
        let roots = app.edit_roots();
        for (path, _) in &self.buffers {
            checked_path(&roots, path)?;
            ensure!(
                app.buffer_group(path)
                    .is_some_and(|group| !group.edited_since(&self.baseline, path)),
                "{} changed while waiting",
                app.status_path(path)
            );
        }
        for (path, (before, _)) in &self.disk {
            ensure!(
                !app.is_collab_guest()
                    && checked_path(&roots, path)? == *path
                    && app.buffer_group(path).is_none()
                    && &image_in(&self.pinned_roots, path)? == before,
                "file changed while waiting: {}",
                app.status_path(path)
            );
        }
        // Publish all new contents before removing any sources. Roll back
        // earlier writes only while they still contain the bytes we put there.
        let mut writes: Vec<_> = self.disk.iter().collect();
        writes.sort_by_key(|(_, (_, after))| after.is_none());
        let mut drain = fs_watch::FsDrain::default();
        for (i, (path, (before, after))) in writes.iter().copied().enumerate() {
            let result = (|| -> Result<()> {
                ensure!(checked_path(&roots, path)? == *path, "redirected file");
                write_image_in(&self.pinned_roots, path, before, after)
            })();
            if let Err(e) = result {
                let mut rollback = Vec::new();
                for (p, (old, new)) in writes[..i].iter().copied().rev() {
                    if write_image_in(&self.pinned_roots, p, new, old).is_err() {
                        rollback.push(app.status_path(p));
                    }
                }
                if !rollback.is_empty() {
                    bail!("{e}, could not restore {}", rollback.join(", "));
                }
                return Err(e);
            }
            if after.is_none() {
                drain.vanished.insert(path.clone());
            } else if before.is_none() {
                drain.created_files.insert(path.clone());
            } else {
                drain.changed_files.insert(path.clone());
            }
        }
        let all_text_replacements = self.moved.is_empty()
            && self
                .disk
                .values()
                .all(|(before, after)| before.is_some() && after.is_some());
        let disk_changes: Vec<_> = if all_text_replacements {
            self.disk
                .iter()
                .filter_map(|(path, (before, after))| {
                    let (Some(before), Some(after)) = (before, after) else {
                        return None;
                    };
                    (before.bytes != after.bytes).then(|| {
                        workspace_edits::disk_change(
                            path.clone(),
                            before.bytes.to_vec(),
                            after.bytes.to_vec(),
                        )
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        if !self.buffers.is_empty() || !disk_changes.is_empty() {
            app.apply_plan_edits(&self.buffers, disk_changes, all_text_replacements)?;
        }
        for (old, new) in &self.moved {
            crate::history::move_path(&app.history_root, old, new);
        }
        if !self.disk.is_empty() {
            app.forward_disk_changes_to_lsp(&drain);
            let parents: BTreeSet<_> = self.disk.keys().filter_map(|p| p.parent()).collect();
            for parent in parents {
                if let Some(idx) = app
                    .tree
                    .nodes
                    .iter()
                    .position(|n| n.is_dir && n.path == parent)
                {
                    app.tree.refresh_children(idx);
                }
            }
            app.refresh_git_status_debounced();
        }
        Ok(())
    }
}

impl App {
    fn edit_roots(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter_map(|r| r.canonicalize().ok())
            .collect()
    }

    pub(in crate::app) fn submit_server_edit(
        &mut self,
        server: String,
        label: Option<String>,
        ops: Result<Vec<WorkspaceEditOp>, String>,
        origin: EditOrigin,
    ) {
        let title = label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| server.clone());
        let request_baseline = match &origin {
            EditOrigin::Action { .. } => Some(self.code_action_baseline.as_slice()),
            EditOrigin::Rename { baseline } => Some(baseline.as_slice()),
            EditOrigin::Request(_) => None,
        };
        let plan = ops
            .map_err(anyhow::Error::msg)
            .and_then(|ops| Plan::prepare(self, ops, request_baseline));
        let plan = match plan {
            Ok(p) => p,
            Err(e) => {
                self.server_edit_failed(origin, &server, e);
                return;
            }
        };
        let edit = PendingEdit {
            server,
            title,
            origin,
            plan,
        };
        if edit.plan.confirm.is_empty() {
            self.commit_server_edit(edit);
        } else {
            let actions = ["Cancel", "Apply file changes"]
                .into_iter()
                .map(|label| lsp_types::MessageActionItem {
                    title: label.to_owned(),
                    properties: Default::default(),
                })
                .collect();
            self.lsp.questions.push_back(LspQuestion {
                server: edit.server.clone(),
                text: format!("{}?", edit.plan.confirm.join(", ")),
                actions,
                reply: LspAnswer::Edit(Box::new(edit)),
            });
            self.ask_next_lsp_question();
        }
    }

    fn server_edit_failed(&mut self, origin: EditOrigin, server: &str, error: anyhow::Error) {
        self.status = match origin {
            EditOrigin::Request(reply) => {
                let _ = reply.send(Err(error.to_string()));
                format!("{server}: edit refused: {error}")
            }
            EditOrigin::Action { .. } => format!("Quick fix cancelled: {error}"),
            EditOrigin::Rename { .. } => format!("Rename failed: {error}"),
        };
    }

    pub(in crate::app) fn commit_server_edit(&mut self, edit: PendingEdit) {
        let PendingEdit {
            server,
            title,
            origin,
            plan,
        } = edit;
        if let EditOrigin::Request(reply) = &origin
            && reply.is_closed()
        {
            return;
        }
        if let Err(error) = plan.commit(self) {
            self.server_edit_failed(origin, &server, error);
            return;
        }
        let files = plan.buffers.len() + plan.disk.len();
        self.status = match origin {
            EditOrigin::Request(reply) => {
                let _ = reply.send(Ok(()));
                format!("{title}: updated {files} file(s)")
            }
            EditOrigin::Action { path, command } => {
                let mut ran = false;
                if let (Some(path), Some(cmd), Some(lsp)) =
                    (path, command, self.lsp.manager.as_mut())
                {
                    lsp.execute_command(path, Some(server), cmd.command, cmd.arguments);
                    ran = true;
                }
                if files > 0 {
                    format!(
                        "{title}: changed {} edit(s) across {files} file(s)",
                        plan.occurrences
                    )
                } else if ran {
                    format!("Ran {title}")
                } else {
                    format!("Quick fix had no effect: {title}")
                }
            }
            EditOrigin::Rename { .. } => {
                format!(
                    "Renamed {} occurrence(s) across {files} file(s)",
                    plan.occurrences
                )
            }
        };
    }
}

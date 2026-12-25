//! Delete: which rows may be deleted, and moving one or many paths to the system's
//! trash, recoverably.

use super::*;

/// Decide whether a given node may be deleted via the explorer's right-click
/// menu, returning the path to delete. Refuses for the workspace root and
/// returns `None` if `node` is None (i.e. right-click on empty tree space).
pub fn delete_target_for(node: Option<&Node>, root: &Path) -> Option<PathBuf> {
    let n = node?;
    // Depth 0 is the root-row marker: with multiple workspace roots
    // (#145) every section row is protected, not just the primary.
    if n.depth == 0 || n.path == root {
        return None;
    }
    let canon_root = root.canonicalize().ok();
    let canon_target = n.path.canonicalize().ok();
    if canon_root.is_some() && canon_target == canon_root {
        return None;
    }
    Some(n.path.clone())
}

/// A particular deletion. Never guess a Trash filename or reconstruct a
/// lost copy from a source that could have changed since it was copied.
#[derive(Debug)]
pub enum TrashReceipt {
    #[cfg(any(
        test,
        feature = "test-hooks",
        target_os = "macos",
        target_os = "android"
    ))]
    Path {
        path: PathBuf,
        info: Option<PathBuf>,
        identity: (u64, u64),
    },
    #[cfg(any(
        windows,
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    System(trash::TrashItem),
    Unavailable,
}

impl TrashReceipt {
    #[cfg(any(
        test,
        feature = "test-hooks",
        target_os = "macos",
        target_os = "android"
    ))]
    fn identity(path: &Path) -> Option<(u64, u64)> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        }
        #[cfg(not(unix))]
        {
            Some((
                meta.len(),
                meta.modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_secs(),
            ))
        }
    }

    #[cfg(any(
        test,
        feature = "test-hooks",
        target_os = "macos",
        target_os = "android"
    ))]
    pub fn at(path: PathBuf, info: Option<PathBuf>) -> Self {
        match Self::identity(&path) {
            Some(identity) => Self::Path {
                path,
                info,
                identity,
            },
            None => Self::Unavailable,
        }
    }

    /// Validate a group against one snapshot of the system Trash.
    pub fn check_all<'a>(receipts: impl Iterator<Item = &'a Self>) -> std::io::Result<()> {
        #[cfg(any(
            windows,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        ))]
        let mut snapshot = None;
        for receipt in receipts {
            let present = match receipt {
                #[cfg(any(
                    test,
                    feature = "test-hooks",
                    target_os = "macos",
                    target_os = "android"
                ))]
                Self::Path { path, identity, .. } => Self::identity(path) == Some(*identity),
                #[cfg(any(
                    windows,
                    all(
                        unix,
                        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
                    )
                ))]
                Self::System(item) => {
                    if snapshot.is_none() {
                        let items = trash::os_limited::list()
                            .map_err(|e| std::io::Error::other(e.to_string()))?;
                        snapshot = Some(
                            items
                                .into_iter()
                                .map(|i| (i.id.clone(), i))
                                .collect::<HashMap<_, _>>(),
                        );
                    }
                    snapshot
                        .as_ref()
                        .and_then(|items| items.get(&item.id))
                        .is_some_and(|i| {
                            i.time_deleted == item.time_deleted
                                && i.original_path() == item.original_path()
                        })
                }
                Self::Unavailable => {
                    return Err(std::io::Error::other(
                        "the system did not return a recoverable Trash location",
                    ));
                }
            };
            if !present {
                return Err(std::io::Error::other("item no longer in Trash"));
            }
        }
        Ok(())
    }

    pub fn restore(&self, dest: &Path) -> std::io::Result<()> {
        use std::io::Error;
        match self {
            #[cfg(any(
                test,
                feature = "test-hooks",
                target_os = "macos",
                target_os = "android"
            ))]
            Self::Path { path, info, .. } => {
                let _ = move_exact(path, dest)?;
                if let Some(info) = info {
                    let _ = std::fs::remove_file(info);
                }
                Ok(())
            }
            #[cfg(any(
                windows,
                all(
                    unix,
                    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
                )
            ))]
            Self::System(item) => {
                let canonical = dest
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .zip(dest.file_name())
                    .map(|(p, name)| p.join(name));
                if item.original_path() != dest
                    && canonical.as_deref() != Some(item.original_path().as_path())
                {
                    return Err(Error::other("Trash destination changed"));
                }
                #[cfg(windows)]
                {
                    trash::os_limited::restore_all([item.clone()])
                        .map_err(|e| Error::other(e.to_string()))
                }
                #[cfg(not(windows))]
                {
                    restore_exclusively(item, dest)
                }
            }
            Self::Unavailable => Err(Error::other(
                "the system did not return a recoverable Trash location",
            )),
        }
    }
}

/// Move `item` out of a freedesktop.org Trash to `dest`, which must be free.
/// The `trash` crate claims the name with an empty file and then renames over
/// it, which would replace anything written to that file in between.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
fn restore_exclusively(item: &trash::TrashItem, dest: &Path) -> std::io::Result<()> {
    // `<trash>/info/<name>.trashinfo` describes `<trash>/files/<name>`.
    let info = Path::new(&item.id);
    let trashed = info
        .parent()
        .and_then(Path::parent)
        .zip(info.file_stem())
        .map(|(trash, name)| trash.join("files").join(name))
        .ok_or_else(|| std::io::Error::other("the Trash entry has no location"))?;
    let _ = move_exact(&trashed, dest)?;
    let _ = std::fs::remove_file(info);
    Ok(())
}

/// Move a single entry to Trash and retain its exact restore location.
pub fn move_to_trash(path: &Path) -> std::io::Result<TrashReceipt> {
    #[cfg(target_os = "macos")]
    {
        // The trash crate's Finder backend discards the resulting URL.
        // Foundation supplies it without listing the user's entire Trash.
        use objc2_foundation::{NSFileManager, NSURL};
        let url =
            NSURL::from_file_path(path).ok_or_else(|| std::io::Error::other("invalid file URL"))?;
        let mut result = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut result))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(result
            .and_then(|url| url.to_file_path())
            .map_or(TrashReceipt::Unavailable, |path| {
                TrashReceipt::at(path, None)
            }))
    }
    #[cfg(target_os = "android")]
    {
        let (path, info) = freedesktop_trash::trash_one(path)?;
        Ok(TrashReceipt::at(path, Some(info)))
    }
    #[cfg(target_os = "ios")]
    {
        trash::delete(path).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(TrashReceipt::Unavailable)
    }
    #[cfg(any(
        windows,
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    {
        move_to_trash_bulk(&[path.to_path_buf()])
            .pop()
            .expect("one path")
    }
}

/// Keep the deletion result for each item, including a partial failure.
/// Where the OS exposes a Trash listing, take only two snapshots per batch.
pub fn move_to_trash_bulk(paths: &[PathBuf]) -> Vec<std::io::Result<TrashReceipt>> {
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    {
        paths.iter().map(|p| move_to_trash(p)).collect()
    }
    #[cfg(any(
        windows,
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    {
        let before = trash::os_limited::list()
            .map(|items| items.into_iter().map(|i| i.id).collect::<HashSet<_>>());
        // One at a time, so each path has its own answer: a group's failure
        // doesn't say which of its items croft moved, and one that is gone
        // may have been taken by another program.
        let results: Vec<_> = paths.iter().map(trash::delete).collect();
        let added = before.and_then(|old| {
            let mut added = HashMap::new();
            for item in trash::os_limited::list()? {
                if !old.contains(&item.id) {
                    // Two new items for one original path are ambiguous.
                    added
                        .entry(item.original_path())
                        .and_modify(|i| *i = None)
                        .or_insert(Some(item));
                }
            }
            Ok(added)
        });
        let mut added = added.unwrap_or_default();
        paths
            .iter()
            .zip(results)
            .map(|(path, result)| {
                result.map_err(|e| std::io::Error::other(e.to_string()))?;
                let canonical = path
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .zip(path.file_name())
                    .map(|(p, name)| p.join(name));
                Ok(added
                    .remove(path)
                    .or_else(|| canonical.and_then(|p| added.remove(&p)))
                    .flatten()
                    .map_or(TrashReceipt::Unavailable, TrashReceipt::System))
            })
            .collect()
    }
}

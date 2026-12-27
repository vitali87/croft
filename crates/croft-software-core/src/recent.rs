//! Most-recently-used workspace folders and files, persisted under
//! `<config_dir>/recent.json` for **File: Open Recent…** (#1498).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Maximum number of recent entries retained in each list (folders / files).
pub const MAX_RECENT: usize = 25;

/// Persisted MRU history of workspace folders and opened files, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentList {
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

impl RecentList {
    /// Load `recent.json` from `path`, returning an empty list when the file
    /// does not exist or cannot be parsed.
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Record a workspace folder at the front of the MRU list. Returns true
    /// when the list changed.
    pub fn record_folder(&mut self, path: &Path) -> bool {
        let Some(clean) = normalize_absolute(path) else {
            return false;
        };
        record_mru(&mut self.folders, clean)
    }

    /// Record an opened file at the front of the MRU list. Non-absolute paths
    /// (scratch tabs such as `Search Editor` or `untitled`) are ignored.
    /// Returns true when the list changed.
    pub fn record_file(&mut self, path: &Path) -> bool {
        let Some(clean) = normalize_absolute(path) else {
            return false;
        };
        record_mru(&mut self.files, clean)
    }

    /// Merge `older` entries behind `self`'s entries, preserving order and
    /// deduplicating up to [`MAX_RECENT`] per list.
    pub fn merge_older(&mut self, older: RecentList) {
        merge_mru(&mut self.folders, older.folders);
        merge_mru(&mut self.files, older.files);
    }
}

/// Only promote the one new entry under the shared store lock. Other
/// windows' changes survive, and a corrupt store keeps its original bytes.
pub fn remember(store: &Path, path: &Path, folder: bool) -> Result<(), String> {
    let Some(path) = normalize_absolute(path) else {
        return Ok(());
    };
    let key = if folder { "folders" } else { "files" };
    crate::workspace::update_json_store::<Vec<PathBuf>, _>(store, |map| {
        record_mru(map.entry(key.to_owned()).or_default(), path);
    })
}

fn record_mru(list: &mut Vec<PathBuf>, path: PathBuf) -> bool {
    if list.first() == Some(&path) {
        return false;
    }
    list.retain(|existing| existing != &path);
    list.insert(0, path);
    list.truncate(MAX_RECENT);
    true
}

fn merge_mru(dest: &mut Vec<PathBuf>, older: Vec<PathBuf>) {
    for path in older {
        if dest.len() >= MAX_RECENT {
            break;
        }
        if !dest.contains(&path) {
            dest.push(path);
        }
    }
    dest.truncate(MAX_RECENT);
}

/// Clean an absolute path lexically (stripping `.` and trailing slashes while
/// keeping symlinks intact). Returns `None` for empty or relative paths.
fn normalize_absolute(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    // Do not collapse parent segments across a symlink.
    Some(path.components().collect())
}

/// Format `path` for display in the Open Recent picker, collapsing a leading
/// `$HOME` prefix to `~` when `$HOME` is set and absolute.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() {
            if path == home {
                return String::from("~");
            }
            if let Ok(rest) = path.strip_prefix(&home) {
                return format!("~/{}", rest.display());
            }
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_folder_and_file_maintain_deduped_mru_order_and_cap() {
        let mut recent = RecentList::default();
        assert!(recent.record_folder(Path::new("/tmp/a")));
        assert!(!recent.record_folder(Path::new("/tmp/a")));
        assert!(recent.record_folder(Path::new("/tmp/b/")));
        assert!(recent.record_folder(Path::new("/tmp/a")));
        assert_eq!(
            recent.folders,
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );

        // Relative / scratch paths are ignored.
        assert!(!recent.record_file(Path::new("Search Editor")));
        assert!(!recent.record_file(Path::new("relative/a.rs")));
        assert!(recent.record_file(Path::new("/tmp/a/one.rs")));
        assert_eq!(recent.files, vec![PathBuf::from("/tmp/a/one.rs")]);

        for i in 0..(MAX_RECENT + 5) {
            recent.record_folder(Path::new(&format!("/tmp/dir-{i}")));
        }
        assert_eq!(recent.folders.len(), MAX_RECENT);
        assert_eq!(
            recent.folders[0],
            PathBuf::from(format!("/tmp/dir-{}", MAX_RECENT + 4))
        );
    }

    #[test]
    fn save_and_load_round_trip_and_handle_missing_or_corrupt_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("nested").join("recent.json");

        assert_eq!(RecentList::load(&file), RecentList::default());

        let mut list = RecentList::default();
        list.record_folder(Path::new("/tmp/proj-a"));
        list.record_file(Path::new("/tmp/proj-a/main.rs"));
        remember(&file, Path::new("/tmp/proj-a"), true).unwrap();
        remember(&file, Path::new("/tmp/proj-a/main.rs"), false).unwrap();

        let loaded = RecentList::load(&file);
        assert_eq!(loaded, list);

        std::fs::write(&file, "{ not json").unwrap();
        assert!(remember(&file, Path::new("/tmp/another"), true).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
        assert_eq!(RecentList::load(&file), RecentList::default());
    }

    #[test]
    fn shared_recent_store_keeps_both_windows_and_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("recent.json");
        std::thread::scope(|scope| {
            for name in ["/tmp/one", "/tmp/two"] {
                let store = &store;
                scope.spawn(move || remember(store, Path::new(name), true).unwrap());
            }
        });
        let mut folders = RecentList::load(&store).folders;
        folders.sort();
        assert_eq!(
            folders,
            [PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn merge_older_keeps_newer_order_and_deduplicates() {
        let mut newer = RecentList::default();
        newer.record_folder(Path::new("/tmp/one"));
        newer.record_folder(Path::new("/tmp/two"));

        let mut older = RecentList::default();
        older.record_folder(Path::new("/tmp/three"));
        older.record_folder(Path::new("/tmp/one"));

        newer.merge_older(older);
        assert_eq!(
            newer.folders,
            vec![
                PathBuf::from("/tmp/two"),
                PathBuf::from("/tmp/one"),
                PathBuf::from("/tmp/three"),
            ]
        );
    }
}

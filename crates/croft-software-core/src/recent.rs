//! Most-recently-used workspace folders and files, persisted under
//! `<config_dir>/recent.json` for **File: Open Recent…** (#1498).

use crate::idle_wait::SendToUi;
use crate::jobs::{Start, Worker, WorkerPoll};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

/// One entry to promote in the shared store.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    path: PathBuf,
    folder: bool,
}

/// Promote only the new entries, oldest first, under the shared store lock.
/// Other windows' changes survive, and a corrupt store keeps its original
/// bytes. A store that already has them on top is not written again.
fn remember(store: &Path, entries: &[Entry]) -> Result<(), String> {
    let promote = |list: &mut Vec<PathBuf>, folder: bool| {
        for entry in entries.iter().filter(|entry| entry.folder == folder) {
            record_mru(list, entry.path.clone());
        }
    };
    let saved = RecentList::load(store);
    let mut wanted = saved.clone();
    promote(&mut wanted.folders, true);
    promote(&mut wanted.files, false);
    if wanted == saved {
        return Ok(());
    }
    crate::workspace::update_json_store::<Vec<PathBuf>, _>(store, |map| {
        for (key, folder) in [("folders", true), ("files", false)] {
            if entries.iter().any(|entry| entry.folder == folder) {
                promote(map.entry(key.to_owned()).or_default(), folder);
            }
        }
    })
}

/// What a [`Saver`]'s thread is asked to write: every entry the store has
/// not confirmed, and the number of the newest.
struct Save {
    store: PathBuf,
    entries: Vec<Entry>,
    newest: u64,
}

/// The number of the newest entry of a write, and how it went.
type Saved = (u64, Result<(), String>);

/// Writes the history off the UI thread, in the order it was made, and not
/// before the first frame: another window may hold the store's lock while
/// its disk stalls. An entry stays here until the store has it, so a write
/// that failed is made again with the next one.
#[derive(Default)]
pub struct Saver {
    worker: Option<Worker<Save, Saved>>,
    unsaved: Vec<(u64, Entry)>,
    store: PathBuf,
    /// The number of the newest entry.
    newest: u64,
    /// Something was recorded that the writer has not been asked to write.
    held: bool,
    /// The newest entry an answer is still to come for.
    waiting: Option<u64>,
}

impl Saver {
    /// Queue `path` to go on top of the store's folders or files. Relative
    /// paths (scratch tabs) are ignored.
    pub fn record(&mut self, store: PathBuf, path: &Path, folder: bool) -> Result<(), String> {
        let Some(path) = normalize_absolute(path) else {
            return Ok(());
        };
        let entry = Entry { path, folder };
        self.store = store;
        self.unsaved.retain(|(_, older)| *older != entry);
        self.newest += 1;
        self.unsaved.push((self.newest, entry));
        // More than the store keeps would only be dropped again.
        let extra = self.unsaved.len().saturating_sub(2 * MAX_RECENT);
        self.unsaved.drain(..extra);
        self.held = true;
        self.release(crate::startup_gate::first_frame_pending())
    }

    /// Send what was recorded, but never while the first frame is pending,
    /// however long that takes: the next [`Self::poll`] tries again. The
    /// gate's own wait gives up after a while, so it cannot promise this.
    fn release(&mut self, first_frame_pending: bool) -> Result<(), String> {
        if self.held && !first_frame_pending {
            return self.send();
        }
        Ok(())
    }

    fn send(&mut self) -> Result<(), String> {
        self.held = false;
        let started = match self.worker.as_mut() {
            Some(worker) => worker.restart_if_down().map(drop),
            None => Worker::spawn("open-recent", Start::Now, |requests, answers| {
                while let Ok(mut save) = requests.recv() {
                    // The newest request carries every entry still unsaved.
                    while let Ok(newer) = requests.try_recv() {
                        save = newer;
                    }
                    let Save {
                        store,
                        entries,
                        newest,
                    } = save;
                    if answers
                        .send_to_ui((newest, remember(&store, &entries)))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map(|worker| self.worker = Some(worker)),
        };
        if let Err(error) = started {
            self.waiting = None;
            return Err(format!("start the Open Recent writer: {error}"));
        }
        if let Some(worker) = &self.worker {
            worker.send(Save {
                store: self.store.clone(),
                entries: self.unsaved.iter().map(|(_, e)| e.clone()).collect(),
                newest: self.newest,
            });
            self.waiting = Some(self.newest);
        }
        Ok(())
    }

    /// Take in the writer's answers. `Err` says why the newest write failed;
    /// its entries wait for the next one.
    pub fn poll(&mut self) -> Result<(), String> {
        let mut outcome = self.release(crate::startup_gate::first_frame_pending());
        while let Some(worker) = self.worker.as_mut() {
            match worker.poll() {
                WorkerPoll::Answer((newest, result)) => {
                    if self.waiting == Some(newest) {
                        self.waiting = None;
                    }
                    if result.is_ok() {
                        self.unsaved.retain(|(number, _)| *number > newest);
                    }
                    outcome = result;
                }
                WorkerPoll::Idle => break,
                WorkerPoll::Restarted if self.waiting.is_some() => outcome = self.send(),
                WorkerPoll::Restarted => {}
                WorkerPoll::Stopped => {
                    self.waiting = None;
                    outcome = Err(String::from("the Open Recent writer stopped"));
                }
            }
        }
        outcome
    }

    /// Give a write still going up to `limit` to finish, for a croft about
    /// to exit. A stalled disk does not hold the exit up for longer.
    pub fn finish(&mut self, limit: Duration) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        self.release(false)?;
        loop {
            let outcome = self.poll();
            if self.waiting.is_none() {
                return outcome;
            }
            if Instant::now() >= deadline {
                return Err(String::from("the disk did not answer in time"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Put the entries the store does not have yet on top of `list`, which
    /// was read from it.
    pub fn add_unsaved(&self, list: &mut RecentList) {
        for (_, entry) in &self.unsaved {
            let kind = if entry.folder {
                &mut list.folders
            } else {
                &mut list.files
            };
            record_mru(kind, entry.path.clone());
        }
    }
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

    fn remember_one(store: &Path, path: &str, folder: bool) -> Result<(), String> {
        let path = PathBuf::from(path);
        remember(store, &[Entry { path, folder }])
    }

    const LONG: Duration = Duration::from_secs(20);

    /// A window whose disk is held up by another one goes on at once, and
    /// what it recorded meanwhile lands in order once the lock is free.
    #[test]
    fn a_held_store_lock_never_blocks_recording() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("recent.json");
        let lock = std::fs::File::create(store.with_extension("lock")).unwrap();
        lock.lock().unwrap();

        let mut saver = Saver::default();
        for name in ["/tmp/one", "/tmp/two", "/tmp/one"] {
            saver.record(store.clone(), Path::new(name), true).unwrap();
        }
        assert!(saver.finish(Duration::from_millis(50)).is_err());
        assert!(!store.exists());
        let mut shown = RecentList::load(&store);
        saver.add_unsaved(&mut shown);
        let both = [PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")];
        assert_eq!(shown.folders, both, "the picker still lists them");

        lock.unlock().unwrap();
        saver.finish(LONG).unwrap();
        assert_eq!(RecentList::load(&store).folders, both);
        assert!(saver.unsaved.is_empty());
    }

    /// Nothing is written before the first frame, also when that takes longer
    /// than background jobs wait for it.
    #[test]
    fn a_late_first_frame_still_comes_before_the_first_write() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("recent.json");
        let mut saver = Saver::default();
        let entry = Entry {
            path: PathBuf::from("/tmp/one"),
            folder: true,
        };
        saver.store.clone_from(&store);
        saver.newest = 1;
        saver.unsaved.push((1, entry));
        saver.held = true;
        saver.release(true).unwrap();
        std::thread::sleep(Duration::from_millis(1_200));
        saver.release(true).unwrap();
        assert!(saver.worker.is_none() && !store.exists());
        saver.release(false).unwrap();
        saver.finish(LONG).unwrap();
        assert_eq!(RecentList::load(&store).folders.len(), 1);
    }

    /// Opening the same item again writes it again, whether the first write
    /// failed or another window has moved something else on top since.
    #[test]
    fn reopening_the_same_item_reaches_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("recent.json");
        std::fs::write(&store, "{ not json").unwrap();
        let mut saver = Saver::default();
        let (one, two) = (Path::new("/tmp/one"), Path::new("/tmp/two"));
        saver.record(store.clone(), one, true).unwrap();
        assert!(saver.finish(LONG).is_err());

        std::fs::remove_file(&store).unwrap();
        saver.record(store.clone(), two, false).unwrap();
        saver.finish(LONG).unwrap();
        let list = RecentList::load(&store);
        assert_eq!(
            (&*list.folders, &*list.files),
            (&[one.into()][..], &[two.into()][..])
        );

        remember_one(&store, "/tmp/three", true).unwrap();
        saver.record(store.clone(), one, true).unwrap();
        saver.finish(LONG).unwrap();
        assert_eq!(
            RecentList::load(&store).folders,
            [one.to_path_buf(), PathBuf::from("/tmp/three")]
        );
    }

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
        remember_one(&file, "/tmp/proj-a", true).unwrap();
        remember_one(&file, "/tmp/proj-a/main.rs", false).unwrap();

        let loaded = RecentList::load(&file);
        assert_eq!(loaded, list);

        std::fs::write(&file, "{ not json").unwrap();
        assert!(remember_one(&file, "/tmp/another", true).is_err());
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
                scope.spawn(move || remember_one(store, name, true).unwrap());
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

//! Several crofts share a workspace's session file, and one may leave before
//! it has read it. Each writes only what it changed itself since it last read
//! or wrote the file, so none takes back another's marks (#1049).

use super::{SavedBreakpoint, SessionState};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

impl SessionState {
    /// Put what changed from `base` to `mine` into this session, just read
    /// from its file. Both hold marks on the lines of the files on disk;
    /// `base` is what the writer last read or wrote, `None` if it did neither.
    pub fn merge_marks(&mut self, base: Option<&SessionState>, mine: &SessionState) {
        let mut base = base.cloned().unwrap_or_else(|| mine.without_marks());
        // A path the writer left alone stays as saved, even if its file can't
        // be read now. For the others, all three must agree on the lines.
        let changed: BTreeSet<PathBuf> = [&base, mine]
            .iter()
            .flat_map(|state| state.bookmarks.keys().chain(state.breakpoints.keys()))
            .filter(|path| !same_marks(&base, mine, path))
            .cloned()
            .collect();
        let mut theirs = self.clone();
        for state in [&mut base, &mut theirs] {
            state.bookmarks.retain(|path, _| changed.contains(path));
            state.bookmark_text.retain(|path, _| changed.contains(path));
            state.breakpoints.retain(|path, _| changed.contains(path));
            state.relocate_marks_on_disk();
        }
        for path in changed {
            let marks = merged(
                &base.bookmark_lines(&path),
                mine.bookmark_lines(&path),
                theirs.bookmark_lines(&path),
            );
            self.bookmarks
                .insert(path.clone(), marks.keys().copied().collect());
            self.bookmark_text.insert(
                path.clone(),
                marks
                    .into_iter()
                    .filter_map(|(line, text)| Some((line, text?)))
                    .collect(),
            );
            let bps = merged(
                &base.breakpoint_lines(&path),
                mine.breakpoint_lines(&path),
                theirs.breakpoint_lines(&path),
            );
            self.breakpoints.insert(path, bps.into_values().collect());
        }
        self.drop_empty_marks();
        merge_list(
            &mut self.function_breakpoints,
            &base.function_breakpoints,
            &mine.function_breakpoints,
        );
        merge_list(
            &mut self.watch_expressions,
            &base.watch_expressions,
            &mine.watch_expressions,
        );
        self.exception_prefs
            .merge(&base.exception_prefs, &mine.exception_prefs);
    }

    /// This session with none of its marks.
    pub fn without_marks(&self) -> Self {
        Self {
            bookmarks: HashMap::new(),
            bookmark_text: HashMap::new(),
            breakpoints: HashMap::new(),
            function_breakpoints: Vec::new(),
            watch_expressions: Vec::new(),
            exception_prefs: Default::default(),
            ..self.clone()
        }
    }

    /// Take `other`'s marks for this session's own.
    pub fn take_marks(&mut self, other: SessionState) {
        self.bookmarks = other.bookmarks;
        self.bookmark_text = other.bookmark_text;
        self.breakpoints = other.breakpoints;
        self.function_breakpoints = other.function_breakpoints;
        self.watch_expressions = other.watch_expressions;
        self.exception_prefs = other.exception_prefs;
    }

    /// Hold `path`'s marks as `known` has them: this croft can't tell now
    /// where its own are, and must not pass that for a change.
    pub fn leave_marks_of(&mut self, path: &Path, known: Option<&SessionState>) {
        fn as_known<T: Clone>(
            own: &mut HashMap<PathBuf, T>,
            known: Option<&HashMap<PathBuf, T>>,
            path: &Path,
        ) {
            own.remove(path);
            own.extend(known.and_then(|k| Some((path.to_path_buf(), k.get(path)?.clone()))));
        }
        as_known(&mut self.bookmarks, known.map(|k| &k.bookmarks), path);
        as_known(
            &mut self.bookmark_text,
            known.map(|k| &k.bookmark_text),
            path,
        );
        as_known(&mut self.breakpoints, known.map(|k| &k.breakpoints), path);
    }

    /// Forget the files whose last mark is gone.
    pub fn drop_empty_marks(&mut self) {
        self.bookmarks.retain(|_, set| !set.is_empty());
        self.bookmark_text
            .retain(|path, _| self.bookmarks.contains_key(path));
        self.breakpoints.retain(|_, bps| !bps.is_empty());
    }

    fn bookmark_lines(&self, path: &PathBuf) -> BTreeMap<usize, Option<String>> {
        let text = self.bookmark_text.get(path);
        self.bookmarks
            .get(path)
            .into_iter()
            .flatten()
            .map(|line| (*line, text.and_then(|t| t.get(line)).cloned()))
            .collect()
    }

    fn breakpoint_lines(&self, path: &PathBuf) -> BTreeMap<usize, SavedBreakpoint> {
        self.breakpoints
            .get(path)
            .into_iter()
            .flatten()
            .map(|bp| (bp.line, bp.clone()))
            .collect()
    }
}

fn same_marks(a: &SessionState, b: &SessionState, path: &PathBuf) -> bool {
    a.bookmark_lines(path) == b.bookmark_lines(path)
        && a.breakpoint_lines(path) == b.breakpoint_lines(path)
}

/// `theirs` with every line that changed from `base` to `mine` as in `mine`.
fn merged<T: PartialEq>(
    base: &BTreeMap<usize, T>,
    mine: BTreeMap<usize, T>,
    mut theirs: BTreeMap<usize, T>,
) -> BTreeMap<usize, T> {
    theirs.retain(|line, _| base.get(line) == mine.get(line));
    for (line, mark) in mine {
        if base.get(&line) != Some(&mark) {
            theirs.insert(line, mark);
        }
    }
    theirs
}

/// The same for a list of names, in `mine`'s order where only that changed.
fn merge_list(theirs: &mut Vec<String>, base: &[String], mine: &[String]) {
    if theirs == base {
        *theirs = mine.to_vec();
        return;
    }
    theirs.retain(|name| mine.contains(name) || !base.contains(name));
    for name in mine {
        if !base.contains(name) && !theirs.contains(name) {
            theirs.push(name.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(root: &std::path::Path, marks: serde_json::Value) -> SessionState {
        let mut state = serde_json::json!({
            "workspace_root": root, "tabs": [], "active_tab": 0, "sidebar_view": "Explorer",
            "sidebar_width": 30, "terminal_height": null, "focus_editor": false,
        });
        state
            .as_object_mut()
            .unwrap()
            .extend(marks.as_object().unwrap().clone());
        serde_json::from_value(state).unwrap()
    }

    #[test]
    fn a_writer_changes_only_what_it_changed_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.py");
        let gone = tmp.path().join("gone.py");
        std::fs::write(&file, "new\none\ntwo\nthree\nfour\n").unwrap();
        let bp = |line: usize, text: &str| serde_json::json!({"line": line, "line_text": text});
        // Lines as they were before "new" went in at the top.
        let base = session(
            tmp.path(),
            serde_json::json!({
                "breakpoints": {&*file.to_string_lossy(): [bp(1, "one"), bp(2, "two")],
                                &*gone.to_string_lossy(): [bp(7, "away")]},
                "bookmarks": {&*file.to_string_lossy(): [3]},
                "bookmark_text": {&*file.to_string_lossy(): {"3": "three"}},
                "watch_expressions": ["old", "kept"],
                "function_breakpoints": ["f"],
            }),
        );
        // The other croft dropped "one", marked "three" and watches "other".
        let mut theirs = base.clone();
        theirs.breakpoints.insert(
            file.clone(),
            serde_json::from_value(serde_json::json!([bp(2, "two"), bp(3, "three")])).unwrap(),
        );
        theirs.watch_expressions.push("other".into());
        // This one dropped "two" and "old", marked "four" and watches "mine".
        let mine = session(
            tmp.path(),
            serde_json::json!({
                "breakpoints": {&*file.to_string_lossy(): [bp(2, "one"), bp(5, "four")],
                                &*gone.to_string_lossy(): [bp(7, "away")]},
                "bookmarks": {&*file.to_string_lossy(): [4]},
                "bookmark_text": {&*file.to_string_lossy(): {"4": "three"}},
                "watch_expressions": ["kept", "mine"],
            }),
        );
        let mut both = theirs.clone();
        both.merge_marks(Some(&base), &mine);
        let texts: Vec<_> = both.breakpoints[&file]
            .iter()
            .map(|bp| (bp.line, bp.line_text.clone().unwrap()))
            .collect();
        assert_eq!(texts, [(4, "three".into()), (5, "four".into())]);
        assert_eq!(both.breakpoints[&gone][0].line, 7, "unreadable, unchanged");
        assert_eq!(both.bookmarks[&file], BTreeSet::from([4]));
        assert_eq!(both.watch_expressions, ["kept", "other", "mine"]);
        assert!(both.function_breakpoints.is_empty());

        // A bookmark the other one took away stays away, though its line moved.
        let mut without = theirs.clone();
        without.bookmarks.clear();
        without.bookmark_text.clear();
        let mut shifted = mine.clone();
        shifted.breakpoints.clear();
        without.merge_marks(Some(&base), &shifted);
        assert!(without.bookmarks.is_empty());

        // With nothing read yet, there is nothing to take away.
        let mut unread = theirs;
        unread.merge_marks(None, &mine);
        assert_eq!(unread.breakpoints[&file].len(), 4);
        assert_eq!(unread.watch_expressions, ["old", "kept", "other", "mine"]);
        assert_eq!(unread.function_breakpoints, ["f"]);
    }
}

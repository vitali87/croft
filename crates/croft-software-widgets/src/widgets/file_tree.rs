use crate::icons;
use crate::widgets::drawn_rows::DrawnRows;
use crate::widgets::scrollbar;
use crate::widgets::view_cx::ViewCx;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::Widget,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod decorations;
mod deletion;
mod drawing;
mod filter;
mod listing;
mod move_and_copy;
mod navigation;
mod new_and_rename;
mod roots;
mod selection;
mod session;
mod sticky;
pub use deletion::TrashReceipt;
pub use deletion::delete_target_for;
pub use deletion::move_to_trash;
pub use deletion::move_to_trash_bulk;
#[cfg(test)]
use drawing::*;
pub use filter::subsequence_match;
pub use listing::affected_dir_for_event;
#[cfg(test)]
use listing::*;
pub use move_and_copy::copy_into;
pub use move_and_copy::is_descendant_or_same;
pub use move_and_copy::is_directly_in;
pub use move_and_copy::move_into;
pub use move_and_copy::unique_destination_in;
#[cfg(any(test, feature = "test-hooks"))]
pub use move_and_copy::{
    AFTER_CROSS_DEVICE_COPY, FORCE_CROSS_DEVICE_MOVE, RETIRE_FAILS, TRASH_COPIES, TRASH_FAILS,
    WRITERS_UNKNOWN, move_exact_cross_device,
};
pub use move_and_copy::{MoveKind, move_exact};
pub use new_and_rename::create_file_in;
pub use new_and_rename::create_folder_in;
pub use new_and_rename::create_target_dir_for;
pub use new_and_rename::is_case_only_respelling;
pub use new_and_rename::rename_in;
pub use new_and_rename::rename_target;
#[cfg(test)]
use new_and_rename::*;
pub use roots::RootListing;
pub use session::RestoredFolders;
use sticky::*;

/// Link state captured while listing a folder, so redraw has no disk I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkState {
    /// Target metadata is still being resolved off the UI thread (#985).
    Pending,
    Linked,
    Broken,
}

#[derive(Clone)]
pub struct Node {
    pub path: PathBuf,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    pub loaded: bool,
    /// Compact folders (#1486), VS Code's `explorer.compactFolders`: how
    /// many folders above `path` this row folds in, each the only entry of
    /// the one above it. 0 for an ordinary row. The row
    /// `src/main/java/com/acme` folds 4, and its `path` is the deepest
    /// folder, `acme`, so New File, paste and drop land there.
    pub folded: usize,
    pub symlink: Option<LinkState>,
}

impl Node {
    /// Every folder the row shows, deepest first: `path` and the `folded`
    /// folders above it.
    pub fn shown_paths(&self) -> impl Iterator<Item = &Path> {
        self.path.ancestors().take(self.folded + 1)
    }

    /// Whether this row shows `path`, as its own or as a folded-in folder.
    pub fn shows(&self, path: &Path) -> bool {
        self.shown_paths().any(|p| p == path)
    }

    /// The row's name: the entry's own, or a compact row's folder names
    /// joined by `/`, as VS Code labels one on every platform.
    pub fn label(&self) -> String {
        self.label_cow().into_owned()
    }

    /// Borrowed form of [`Self::label`]: avoids allocating when the row is not
    /// compacted and its file name is valid UTF-8 (#2062).
    pub(super) fn label_cow(&self) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        fn name(p: &Path) -> Cow<'_, str> {
            p.file_name().map_or_else(
                || Cow::Owned(p.display().to_string()),
                |n| n.to_string_lossy(),
            )
        }
        if self.folded == 0 {
            return name(&self.path);
        }
        let mut shown = [Path::new(""); 16];
        let mut len = 0;
        let mut overflow: Vec<&Path> = Vec::new();
        for p in self.shown_paths() {
            if len < shown.len() {
                shown[len] = p;
                len += 1;
            } else {
                overflow.push(p);
            }
        }
        let mut label = String::new();
        for p in overflow
            .into_iter()
            .rev()
            .chain(shown[..len].iter().rev().copied())
        {
            if !label.is_empty() {
                label.push('/');
            }
            label.push_str(&name(p));
        }
        Cow::Owned(label)
    }
}

pub struct FileTree {
    pub root: PathBuf,
    pub nodes: Vec<Node>,
    /// Cached workspace root paths (depth-0 rows in display order). Kept in
    /// sync by `new`, `set_root`, `add_root`, and `remove_root` so
    /// `root_paths()` / `is_root_path()` are O(#roots) instead of O(#nodes).
    root_paths_cache: Vec<PathBuf>,
    /// Lazily populated cache of canonicalized paths for workspace roots
    /// (`depth == 0`). Stays empty at startup (zero blocking `canonicalize()`
    /// before the first frame) and fills on the first `resolve_dir_with` miss
    /// so subsequent lookups and bulk refreshes bridge `/tmp` vs `/private/tmp`
    /// without calling `realpath()` per folder node (#1015).
    canon_roots: std::cell::RefCell<HashMap<PathBuf, PathBuf>>,
    pub selected: usize,
    pub scroll: usize,
    /// Git-ignored paths (absolute; fully-ignored dirs collapsed to one
    /// entry), fed from the git worker's status refresh. Rows whose path is
    /// in the set — or under a dir in the set — render their name in the
    /// theme's dimmed foreground, VS Code's ignored-resource decoration.
    pub ignored: Arc<HashSet<PathBuf>>,
    /// Git status decorations (#1513), fed from the same status refresh as
    /// `ignored`: each changed file and each folder above one, absolute,
    /// with the status it wears. Rows colour their name by it and show its
    /// letter (files) or a dot (folders) at the right edge, as VS Code does.
    pub git_decorations: Arc<HashMap<PathBuf, crate::git::GitDecoration>>,
    /// While the history scrubber sits on a commit (#371): the directory
    /// the listing covers and every path in that commit's tree under it,
    /// absolute, folders included. A row under that directory and absent
    /// from it (submodule contents count as present) did not exist there,
    /// and its name takes the same dimmed foreground as an ignored one.
    /// `None` everywhere else, including at the working tree.
    pub scrub_tree: Option<(PathBuf, Arc<crate::git::CommitTree>)>,
    /// Workspace files an agent changed and the user has not reviewed
    /// (#345), absolute. Rows in this set take a TRAILING dot in the theme's
    /// yellow; it clears when the file is marked reviewed.
    ///
    /// One colour, not one per agent: `AgentLane` carries no colour today,
    /// and inventing one here would put the mapping in the wrong place.
    ///
    /// Membership is EXACT, unlike `ignored`, which covers a directory's
    /// descendants. A directory is not something an agent wrote and not
    /// something "mark reviewed" can clear, so a dot on one would be a mark
    /// no gesture removes. A collapsed folder's dimmer rollup dot is derived
    /// from this set at paint time instead (see
    /// [`Self::hides_agent_touched`]). Fed from `AgentLedger` on the app's
    /// sync.
    pub agent_touched: Arc<HashSet<PathBuf>>,
    /// The project's `files_exclude` globs (#1345): matching entries are
    /// not listed, like VS Code's `files.exclude`.
    pub exclude: crate::search::PathFilter,
    /// Fold a folder whose only entry is a folder into one row with it
    /// (#1486). On by default; the `disable_compact_folders` setting clears
    /// it through [`Self::set_compact_folders`].
    pub compact_folders: bool,
    /// Text painted after a ROOT row's name (#348): a worktree lane's
    /// branch and the badge of the agent seated in its pane, keyed by the
    /// root path. Swapped in by the app whenever a lane or a seat changes;
    /// a root with no entry paints as before.
    pub root_badges: Arc<HashMap<PathBuf, String>>,
    /// Unresolved sticky notes per file (#367), painted as a count after
    /// the name.
    pub note_counts: Arc<HashMap<PathBuf, usize>>,
    pub last_inner: Rect,
    /// The rows the last frame drew, by path (#2751). A click is matched
    /// against them: the screen shows them until the next frame, while a
    /// wheel step, or a key or click that opened or closed a folder, read in
    /// the same burst has already moved the rows under it.
    drawn: DrawnRows<PathBuf>,
    /// Paths whose name the last frame cut short with `…`; their hover
    /// shows the full name.
    clipped: Vec<PathBuf>,
    pub last_area: Rect,
    pub last_scrollbar: Rect,
    /// The sticky band painted this frame, one pinned ancestor per line from
    /// the top, by path like the rows below it. Cleared at render start so
    /// the hit test always describes the painted frame (#103's invariant).
    sticky: DrawnRows<PathBuf>,
    pub anchor: usize,
    pub marked: BTreeSet<PathBuf>,
    /// While the user is mid-drag, the index of the directory row currently
    /// under the pointer (or the parent dir of a hovered file). Drawn with
    /// a highlighted bg so the drop target is unambiguous. Cleared on drop
    /// or cancel.
    pub drag_target: Option<usize>,
    /// Hit-test rects for the Explorer header toolbar buttons, captured each
    /// render on the panel's top border row: VS Code's New File / New Folder /
    /// Refresh / Collapse Folders affordances. `Rect::default()` (zero width)
    /// when the panel is too narrow to paint them.
    pub header_new_file_btn: Rect,
    pub header_new_folder_btn: Rect,
    pub header_refresh_btn: Rect,
    pub header_collapse_btn: Rect,
    /// Hit-test rect for the "Views and More Actions" (⋯) button on the
    /// EXPLORER title line, which opens the menu that toggles the Explorer's
    /// stacked sub-views (Open Editors / Folders / Outline / Timeline / Rust
    /// Dependencies). `Rect::default()` (zero width) when the panel is too
    /// narrow to paint it.
    pub header_views_btn: Rect,
    /// When true, `read_entries` never blocks on `std::fs::metadata` for
    /// symlinks; instead it queues their paths for a background probe so a
    /// link to a slow or hung mount cannot stall startup or the UI thread
    /// (#985).
    defer_symlinks: bool,
    pending_symlinks: std::cell::RefCell<BTreeSet<PathBuf>>,
    symlink_cache: HashMap<PathBuf, (bool, LinkState)>,
}

impl FileTree {
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn new(root: PathBuf) -> Self {
        Self::new_inner(root, false)
    }

    /// Construct an Explorer tree whose symlink target checks are deferred off
    /// the UI thread (#985). Callers drain queued links with
    /// [`Self::take_pending_symlinks`] and apply results via
    /// [`Self::apply_symlink_targets`].
    pub fn new_deferred_symlinks(root: PathBuf) -> Self {
        Self::new_inner(root, true)
    }

    fn new_inner(root: PathBuf, defer_symlinks: bool) -> Self {
        let mut tree = Self::unloaded(root, defer_symlinks);
        tree.load_children(0);
        tree
    }

    fn unloaded(root: PathBuf, defer_symlinks: bool) -> Self {
        Self {
            root: root.clone(),
            root_paths_cache: vec![root.clone()],
            nodes: vec![Node {
                path: root,
                depth: 0,
                is_dir: true,
                expanded: true,
                loaded: false,
                folded: 0,
                symlink: None,
            }],
            canon_roots: std::cell::RefCell::new(HashMap::new()),
            selected: 0,
            scroll: 0,
            ignored: Arc::default(),
            git_decorations: Arc::default(),
            scrub_tree: None,
            agent_touched: Arc::default(),
            exclude: Default::default(),
            compact_folders: true,
            note_counts: Arc::default(),
            root_badges: Arc::default(),
            last_inner: Rect::default(),
            drawn: DrawnRows::default(),
            clipped: Vec::new(),
            last_area: Rect::default(),
            last_scrollbar: Rect::default(),
            sticky: DrawnRows::default(),
            anchor: 0,
            marked: BTreeSet::new(),
            drag_target: None,
            header_new_file_btn: Rect::default(),
            header_new_folder_btn: Rect::default(),
            header_refresh_btn: Rect::default(),
            header_collapse_btn: Rect::default(),
            header_views_btn: Rect::default(),
            defer_symlinks,
            pending_symlinks: std::cell::RefCell::new(BTreeSet::new()),
            symlink_cache: HashMap::new(),
        }
    }
}

/// Freedesktop.org home-trash implementation for android, where the `trash`
/// crate has no backend (its freedesktop backend is gated out with
/// `not(target_os = "android")`). Moving an entry into
/// `$XDG_DATA_HOME/Trash/files/<name>` plus an `info/<name>.trashinfo` record
/// preserves the same recoverable semantics croft has on macOS/Linux instead
/// of permanently unlinking the file. See the freedesktop Trash spec v1.0.
/// The same folder takes what must not be copied on its way there (#984).
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
mod freedesktop_trash;

#[cfg(test)]
mod tests;

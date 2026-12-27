//! The Explorer's file tree's own tests, moved out of file_tree.rs (#2062).

use super::*;
use std::fs;
use tempfile::TempDir;

/// The plain name ink on the default theme (Croft Loch's body text):
/// what an unchanged, unignored row's name wears.
fn plain_ink() -> Color {
    crate::theme::tones(crate::theme::Theme::default()).map_or(Color::White, |t| t.text())
}

fn fixture() -> (TempDir, FileTree) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("README.md"), "# hi\n").unwrap();
    fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
    let tree = FileTree::new(root.to_path_buf());
    (tmp, tree)
}

#[test]
fn saved_folders_stamp_the_entire_compact_chain_before_installing_without_rereading() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let metrics = src.join("metrics");
    let file = metrics.join("report.txt");
    fs::create_dir_all(&metrics).unwrap();
    fs::write(&file, "").unwrap();
    let mut tree = FileTree::new(tmp.path().to_path_buf());
    let saved = crate::session_state::ExplorerState {
        expanded: BTreeSet::from([src.clone(), metrics.clone()]),
        ..Default::default()
    };
    let ready = tree.prepare_folders(saved).unwrap().wait().unwrap();
    let modified = |path: &Path| Some(fs::metadata(path).unwrap().modified().unwrap());
    let before = [modified(&src), modified(&metrics)];
    fs::rename(&src, tmp.path().join("moved")).unwrap();
    let stamps = tree.install_folders(ready).unwrap();
    assert_eq!([stamps[&src], stamps[&metrics]], before);
    assert_eq!(tree.nodes[1].path, metrics);
    assert_eq!(tree.nodes[2].path, file);
}

/// A folder that cannot be listed stays closed, so opening it later reads it
/// (#1115).
#[test]
fn a_saved_folder_that_cannot_be_read_stays_closed() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let inner = src.join("inner");
    let gone = tmp.path().join("gone");
    for dir in [&inner, &gone] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(src.join("file"), "").unwrap();
    let mut tree = FileTree::new(tmp.path().to_path_buf());
    let row = |path: &Path| tree.nodes.iter().find(|n| n.path == path).unwrap().clone();
    let open = BTreeSet::from([src.clone(), inner.clone()]);
    let mut list = |dir: &Path| match dir == inner {
        true => Err(std::io::Error::other("not now")),
        false => Ok(tree.read_entries(dir)),
    };
    let branch = tree.restored_branch(row(&src), &open, &mut list).unwrap();
    assert!(branch[0].expanded);
    let closed = branch.iter().find(|n| n.path == inner).unwrap();
    assert!(!closed.expanded && !closed.loaded);
    // A listing that breaks off is no listing.
    let broken = fs::read_dir(&src)
        .unwrap()
        .chain([Err(std::io::Error::other("not now"))]);
    assert!(listing::whole_listing(broken, tmp.path(), &tree.exclude).is_err());

    fs::remove_dir(&gone).unwrap();
    let saved = crate::session_state::ExplorerState {
        expanded: BTreeSet::from([gone.clone()]),
        ..Default::default()
    };
    let ready = tree.prepare_folders(saved).unwrap().wait().unwrap();
    tree.install_folders(ready);
    let closed = tree.nodes.iter().find(|n| n.path == gone).unwrap();
    assert!(!closed.expanded && !closed.loaded);
}

#[cfg(unix)]
#[test]
fn restore_waits_for_pending_folder_links_without_following_files() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    let dir = tmp.path().join("target");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("file"), "text").unwrap();
    let link = root.join("linked");
    let file = root.join("file-link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    std::os::unix::fs::symlink(dir.join("file"), &file).unwrap();
    let mut tree = FileTree::new_deferred_symlinks(root);
    let saved = crate::session_state::ExplorerState {
        expanded: BTreeSet::from([link.clone(), file.clone()]),
        ..Default::default()
    };
    let ready = tree.prepare_folders(saved).unwrap().wait().unwrap();
    let stamps = tree.install_folders(ready).unwrap();
    assert!(stamps.contains_key(&link));
    assert!(!stamps.contains_key(&file));
    assert!(tree.nodes.iter().any(|n| n.path == link.join("file")));
    assert!(tree.nodes.iter().any(|n| n.path == file && !n.expanded));
}

/// A link folder deep in a restored branch stays open when its parent is
/// listed again, as after a file appears beside it (#1115).
#[cfg(unix)]
#[test]
fn a_restored_nested_link_stays_open_when_its_parent_is_listed_again() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("root/src");
    let target = tmp.path().join("target");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("file"), "text").unwrap();
    let link = src.join("linked");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mut tree = FileTree::new_deferred_symlinks(tmp.path().join("root"));
    let saved = crate::session_state::ExplorerState {
        expanded: BTreeSet::from([src.clone(), link.clone()]),
        ..Default::default()
    };
    let ready = tree.prepare_folders(saved).unwrap().wait().unwrap();
    tree.install_folders(ready).unwrap();
    fs::write(src.join("beside"), "").unwrap();
    tree.refresh_dirs(std::slice::from_ref(&src));
    for path in [src.join("beside"), link.join("file")] {
        assert!(tree.nodes.iter().any(|n| n.path == path), "{path:?}");
    }
}

#[test]
fn prepared_root_sections_are_sorted_filtered_and_installed_without_reading_again() {
    let (_, mut tree) = fixture();
    let tmp = TempDir::new().unwrap();
    let new = tmp.path().join("new");
    fs::create_dir_all(new.join("dir/only")).unwrap();
    for name in ["z", "a", "skip"] {
        fs::write(new.join(name), "").unwrap();
    }
    let filter = crate::search::PathFilter::excluding(&[String::from("skip")]);
    let root = RootListing::read(new.clone(), None, &filter).unwrap();
    let extra = RootListing::read(new.clone(), Some(&tree.root), &filter).unwrap();
    fs::rename(&new, tmp.path().join("gone")).unwrap();
    let extra_root = extra.path.clone();
    tree.add_root_listing(extra);
    assert_eq!(tree.root_paths().nth(1), Some(extra_root.as_path()));
    assert_eq!(tree.nodes.last().unwrap().path.file_name().unwrap(), "z");
    tree.set_root(root);
    assert_eq!(tree.root_paths().collect::<Vec<_>>(), [new.as_path()]);
    assert!(tree.nodes[0].loaded && tree.nodes[0].expanded);
    assert_eq!(tree.nodes.len(), 4);
    for (node, name) in tree.nodes[1..].iter().zip(["dir", "a", "z"]) {
        assert_eq!(node.path, new.join(name));
        assert!(!node.loaded && !node.expanded);
    }
}

#[cfg(unix)]
#[test]
fn prepared_root_preserves_link_metadata_after_a_target_disappears() {
    let (tmp, mut tree) = fixture();
    let folder = tmp.path().join("links");
    let target = tmp.path().join("target");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, folder.join("mounted")).unwrap();
    std::os::unix::fs::symlink("absent", folder.join("broken")).unwrap();
    let root = RootListing::read(folder, None, &tree.exclude).unwrap();
    fs::remove_dir(&target).unwrap();
    tree.set_root(root);
    assert_eq!(tree.nodes[1].symlink, Some(LinkState::Linked));
    assert!(tree.nodes[1].is_dir);
    assert_eq!(tree.nodes[2].symlink, Some(LinkState::Broken));
    assert!(!tree.nodes[2].is_dir);
}

#[cfg(unix)]
#[test]
fn prepared_root_replaces_deferred_link_queue_and_root_cache() {
    let tmp = TempDir::new().unwrap();
    let old = tmp.path().join("old");
    let new = tmp.path().join("new");
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    std::os::unix::fs::symlink(&old, old.join("old-link")).unwrap();
    std::os::unix::fs::symlink(&old, new.join("link")).unwrap();
    let mut tree = FileTree::new_deferred_symlinks(old);
    assert!(tree.has_pending_symlinks());
    let listing = RootListing::read(new.clone(), None, &tree.exclude).unwrap();
    tree.set_root(listing);
    assert_eq!(tree.root_paths().collect::<Vec<_>>(), [new.as_path()]);
    assert!(!tree.has_pending_symlinks());
    assert_eq!(tree.nodes[1].symlink, Some(LinkState::Linked));
    let entries = tree.read_entries(&new);
    assert_eq!(entries[0].symlink, Some(LinkState::Linked));
    assert_eq!(tree.take_pending_symlinks(), [new.join("link")]);
}

/// Two-root fixture: the primary from `fixture()` plus a second root
/// holding `lib/util.rs`, appended via `add_root`.
fn two_root_fixture() -> (TempDir, TempDir, FileTree) {
    let (tmp, mut tree) = fixture();
    let second = TempDir::new().unwrap();
    fs::create_dir(second.path().join("lib")).unwrap();
    fs::write(second.path().join("lib/util.rs"), "pub fn u() {}\n").unwrap();
    fs::write(second.path().join("Cargo.toml"), "[package]\n").unwrap();
    tree.add_root(second.path().to_path_buf());
    (tmp, second, tree)
}

fn buf_rows(buf: &Buffer, area: Rect) -> Vec<String> {
    (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

/// Find the first cell of `needle` inside `buf`, walking cells so multi-byte
/// icon glyphs still map to the right screen column.
fn find_needle_cell(buf: &Buffer, area: Rect, needle: &str) -> (u16, u16) {
    for y in area.y..area.bottom() {
        let cells: Vec<&str> = (area.x..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect();
        let joined = cells.concat();
        let Some(target) = joined.find(needle) else {
            continue;
        };
        let mut acc = 0usize;
        for (idx, s) in cells.iter().enumerate() {
            if acc == target {
                return (area.x + idx as u16, y);
            }
            acc += s.len();
        }
    }
    panic!("{needle} not on screen");
}

/// Render `tree` into a 40x10 buffer and find `needle`'s row: the foreground
/// colour of its first cell, and the symbol and colour at the badge column
/// (the border takes the last column and one blank column sits before it).
fn row_with_badge(tree: &mut FileTree, needle: &str) -> (Color, String, Color) {
    let area = Rect::new(0, 0, 40, 10);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let (x, y) = find_needle_cell(&buf, area, needle);
    let badge = &buf[(area.width - 3, y)];
    (buf[(x, y)].fg, badge.symbol().to_string(), badge.fg)
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    v.sort_by(|a, b| natural_cmp(a, b));
    v
}

/// The Maven layout of #1486: `src/main/java/com/acme/App.java` beside a
/// README, so the root itself lists two entries.
fn maven_fixture() -> (TempDir, FileTree) {
    let tmp = TempDir::new().unwrap();
    let acme = tmp.path().join("src/main/java/com/acme");
    fs::create_dir_all(&acme).unwrap();
    fs::write(acme.join("App.java"), "class App {}\n").unwrap();
    fs::write(tmp.path().join("README.md"), "# hi\n").unwrap();
    let tree = FileTree::new(tmp.path().to_path_buf());
    (tmp, tree)
}

/// Each row as `depth label`, the root's left out.
fn rows(tree: &FileTree) -> String {
    let label = |n: &Node| format!("{} {}", n.depth, n.label());
    tree.nodes[1..]
        .iter()
        .map(label)
        .collect::<Vec<_>>()
        .join(", ")
}

fn expand(tree: &mut FileTree, path: &Path) {
    tree.select(tree.row_of(path).unwrap());
    tree.expand_selected();
}

const FOLDED: &str = "1 src/main/java/com/acme, 2 App.java, 1 README.md";

fn deep_fixture() -> (TempDir, FileTree) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("outer/inner")).unwrap();
    for i in 0..12 {
        fs::write(root.join(format!("outer/inner/f{i:02}.rs")), "x\n").unwrap();
    }
    let mut tree = FileTree::new(root.to_path_buf());
    // Three levels of rows, not the compact row `outer/inner` (#1486).
    tree.set_compact_folders(false);
    for dir in ["outer", "inner"] {
        let idx = tree
            .nodes
            .iter()
            .position(|n| n.path.ends_with(dir))
            .unwrap();
        tree.selected = idx;
        tree.expand_selected();
    }
    (tmp, tree)
}

/// Multi-root operations (#145): `add_root` appends an expanded depth-0 section
/// idempotently, `delete_target_for` refuses every root row, `is_ignored` stops
/// at the owning root, `reveal_path` resolves through the owning root, and
/// `collapse_all` keeps every root section expanded while closing subfolders.
#[test]
fn multi_root_add_reveal_collapse_delete_guard_and_ignored_boundary() {
    let (tmp, second, mut tree) = two_root_fixture();
    assert_eq!(tree.root, tmp.path(), "the primary root is unchanged");
    assert_eq!(
        tree.root_paths().collect::<Vec<_>>(),
        [tmp.path(), second.path()]
    );
    let second_idx = tree
        .nodes
        .iter()
        .position(|n| n.path == second.path())
        .expect("the second root is a row");
    assert_eq!(tree.nodes[second_idx].depth, 0);
    assert!(tree.nodes[second_idx].expanded);
    assert!(
        tree.nodes[second_idx + 1..]
            .iter()
            .any(|n| n.path.ends_with("lib")),
        "the second root's children load beneath it"
    );
    // Idempotent: adding an existing root is a no-op, not a duplicate.
    let count = tree.nodes.len();
    tree.add_root(second.path().to_path_buf());
    assert_eq!(tree.nodes.len(), count);

    // Every workspace root row is refused as a delete target.
    let second_node = tree.nodes.iter().find(|n| n.path == second.path());
    assert_eq!(
        delete_target_for(second_node, &tree.root),
        None,
        "a workspace root row is never a delete target, whichever root it is"
    );

    // Ignored ancestor walk stops at the owning root, never escaping outside it.
    tree.ignored = Arc::new(HashSet::from([second
        .path()
        .parent()
        .unwrap()
        .to_path_buf()]));
    assert!(
        !tree.is_ignored(&second.path().join("lib/util.rs")),
        "the ancestor walk must stop at the owning root"
    );

    // Reveal resolves a file under the second root (and expands `lib`).
    let target = second.path().join("lib/util.rs");
    assert!(
        tree.reveal_path(&target),
        "a file under the SECOND root must be revealable"
    );
    assert_eq!(tree.nodes[tree.selected].path, target);

    // Expand a subfolder in the primary root too, then Collapse All.
    let src_idx = tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("src"))
        .unwrap();
    tree.selected = src_idx;
    tree.expand_selected();
    tree.collapse_all();

    let second_root = tree
        .nodes
        .iter()
        .find(|n| n.path == second.path())
        .expect("the second root row survives Collapse All");
    assert!(
        second_root.expanded,
        "every ROOT section stays expanded, exactly like the primary"
    );
    assert!(
        tree.nodes
            .iter()
            .filter(|n| n.depth > 0)
            .all(|n| !(n.is_dir && n.expanded)),
        "all non-root folders collapse"
    );
}

/// Multi-root removal (#148): refuses the primary root, preserves marks in a
/// surviving nested root when its ancestor root is removed, drops the section
/// and its subtree cleanly, clamps selection, and treats repeat removal as a
/// no-op.
#[test]
fn multi_root_remove_root_refuses_primary_drops_subtree_and_preserves_nested_root_marks() {
    let (tmp, second, mut tree) = two_root_fixture();
    assert!(
        !tree.remove_root(tmp.path()),
        "the primary root is never removable through remove_root"
    );

    let nested = second.path().join("lib");
    tree.add_root(nested.clone());
    let util_idx = tree
        .nodes
        .iter()
        .rposition(|n| n.path.ends_with("util.rs"))
        .expect("the nested section lists its file");
    tree.toggle_mark(util_idx);
    let marked_path = tree.nodes[util_idx].path.clone();

    assert!(tree.remove_root(second.path()));
    assert!(
        tree.root_paths().any(|r| r == nested),
        "the nested root's own section survives"
    );
    assert!(
        tree.marked.contains(&marked_path),
        "the surviving section's marks survive with it"
    );
    assert!(
        !tree.remove_root(second.path()),
        "removing again is a no-op"
    );
    assert!(tree.selected < tree.nodes.len(), "selection clamps");

    let before = tree.nodes.len();
    assert!(tree.remove_root(&nested));
    assert!(
        tree.nodes.len() < before,
        "the section row and its subtree leave the list"
    );
    assert!(
        !tree.nodes.iter().any(|n| n.path.starts_with(second.path())),
        "no row under the removed root survives"
    );
    assert_eq!(
        tree.root_paths().collect::<Vec<_>>(),
        [tmp.path()],
        "back to a single-root tree"
    );
    assert!(tree.selected < tree.nodes.len(), "selection clamps");
}

/// Focus borders across themes (Black rounded gradient preserving title,
/// Croft Dark solid blue) and hover-vs-selection precedence across Croft Dark
/// and Croft Loch.
#[test]
fn focus_borders_and_hover_precedence_across_boxed_and_loch_themes() {
    use crate::gradient::{GRAD_TL, rgb_color};
    let (_tmp, mut tree) = fixture();
    let area = Rect::new(0, 0, 30, 8);

    // Theme::BLACK focused: rounded gradient corner and intact EXPLORER title.
    let black_cx = ViewCx {
        theme: crate::theme::Theme::BLACK,
        focused: true,
        pointer: None,
    };
    let mut buf = Buffer::empty(area);
    tree.draw(&black_cx, area, &mut buf);
    assert_eq!(buf[(0, 0)].symbol(), "\u{256d}");
    assert_eq!(buf[(0, 0)].fg, rgb_color(GRAD_TL));
    let top: String = (0..area.width).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        top.contains("EXPLORER"),
        "title clobbered by gradient: {top:?}"
    );

    // Theme::DARK_BLUE focused: square blue corner; hovering an unselected child
    // lifts it without touching the selected row.
    tree.selected = 0;
    let inner_y = area.y + 1;
    let dark_hover_child = ViewCx {
        theme: crate::theme::Theme::DARK_BLUE,
        focused: true,
        pointer: Some((area.x + 1, inner_y + 1)),
    };
    let mut buf = Buffer::empty(area);
    tree.draw(&dark_hover_child, area, &mut buf);
    assert_eq!(buf[(0, 0)].symbol(), "\u{250c}");
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x4e, 0x9a, 0xff));
    assert_eq!(
        buf[(area.x + 1, inner_y + 1)].bg,
        Color::Rgb(0x2b, 0x31, 0x42),
        "hovered child row wears the Croft Dark hover lift"
    );
    assert_eq!(
        buf[(area.x + 1, inner_y)].bg,
        Color::Rgb(0x09, 0x4d, 0x77),
        "selected row keeps its selection bg"
    );

    // Hovering the selected row itself never overrides selection in Dark or Loch.
    let dark_hover_sel = ViewCx {
        pointer: Some((area.x + 1, inner_y)),
        ..dark_hover_child
    };
    let mut buf = Buffer::empty(area);
    tree.draw(&dark_hover_sel, area, &mut buf);
    assert_eq!(
        buf[(area.x + 1, inner_y)].bg,
        dark_hover_sel.theme.ui(Color::Rgb(0x09, 0x4d, 0x77)),
        "selection outranks hover"
    );

    let loch = crate::theme::Theme::LOCH;
    let t = crate::theme::tones(loch).unwrap();
    let loch_hover_sel = ViewCx {
        theme: loch,
        focused: true,
        pointer: Some((area.x + 1, inner_y)),
    };
    let mut buf = Buffer::empty(area);
    tree.draw(&loch_hover_sel, area, &mut buf);
    assert_eq!(buf[(area.x + 1, inner_y)].bg, t.band_on(t.chrome));
}

/// The Explorer header toolbar paints the 4 action pills on the root row and
/// the `⋯` views pill on the title border when focused and wide enough, and
/// withholds the root-row pills when narrow or unfocused.
#[test]
fn explorer_header_toolbar_pills_hit_rects_and_withholding() {
    let (_tmp, mut tree) = fixture();
    let focused_cx = ViewCx {
        focused: true,
        ..ViewCx::default()
    };
    let area = Rect::new(0, 0, 44, 8);
    let mut buf = Buffer::empty(area);
    tree.draw(&focused_cx, area, &mut buf);

    let root_y = tree.last_inner.y;
    let root_row: String = (0..area.width).map(|x| buf[(x, root_y)].symbol()).collect();
    for glyph in [
        crate::widgets::header_pill::NEW_FILE_GLYPH,
        crate::widgets::header_pill::NEW_FOLDER_GLYPH,
        crate::widgets::header_pill::REFRESH_GLYPH,
        crate::widgets::header_pill::COLLAPSE_ALL_GLYPH,
    ] {
        assert!(
            root_row.contains(glyph),
            "root row missing glyph {glyph:?}: {root_row:?}"
        );
    }

    for btn in [
        tree.header_new_file_btn,
        tree.header_new_folder_btn,
        tree.header_refresh_btn,
        tree.header_collapse_btn,
    ] {
        assert!(btn.width > 0, "button rect was not captured");
        assert_eq!(btn.y, root_y, "button sits on the root folder row");
    }
    assert!(tree.header_new_file_btn.x < tree.header_new_folder_btn.x);
    assert!(tree.header_new_folder_btn.x < tree.header_refresh_btn.x);
    assert!(tree.header_refresh_btn.x < tree.header_collapse_btn.x);
    assert!(tree.header_collapse_btn.x + tree.header_collapse_btn.width < area.x + area.width);

    assert!(
        tree.header_views_btn.width > 0,
        "views (⋯) button rect was not captured"
    );
    assert_eq!(
        tree.header_views_btn.y, area.y,
        "the ⋯ button sits on the EXPLORER title line"
    );
    let title_row: String = (0..area.width).map(|x| buf[(x, area.y)].symbol()).collect();
    assert!(
        title_row.contains(crate::widgets::header_pill::MORE_LABEL.trim()),
        "title row missing the ⋯ glyph: {title_row:?}"
    );

    // Narrow focused panel withholds the root-row toolbar.
    let narrow = Rect::new(0, 0, 14, 6);
    tree.draw(&focused_cx, narrow, &mut Buffer::empty(narrow));
    assert_eq!(tree.header_new_file_btn.width, 0);
    assert_eq!(tree.header_collapse_btn.width, 0);

    // Unfocused wide panel also withholds the root-row toolbar.
    let wide = Rect::new(0, 0, 40, 8);
    tree.draw(&ViewCx::default(), wide, &mut Buffer::empty(wide));
    assert_eq!(tree.header_new_file_btn.width, 0);
    assert_eq!(tree.header_collapse_btn.width, 0);
}

/// The `⋯` views pill never paints over a longer translated EXPLORER title
/// across narrow widths and still renders once enough width is available.
#[test]
fn views_pill_stays_clear_of_a_translated_explorer_title() {
    let (_tmp, mut tree) = fixture();
    let cx = ViewCx {
        theme: crate::theme::Theme::BLACK,
        ..ViewCx::default()
    };
    for width in 14..30u16 {
        let area = Rect::new(0, 0, width, 8);
        let mut buf = Buffer::empty(area);
        crate::i18n::with_test_catalog(r#"{"EXPLORER": "EXPLORADOR"}"#, || {
            tree.draw(&cx, area, &mut buf);
        });
        let title_row: String = (0..area.width).map(|x| buf[(x, area.y)].symbol()).collect();
        assert!(
            title_row.contains(" EXPLORADOR "),
            "width {width}: the ⋯ pill painted over the title: {title_row:?}"
        );
        let btn = tree.header_views_btn;
        assert!(
            btn.width == 0 || btn.x >= area.x + 1 + 12,
            "width {width}: ⋯ pill {btn:?} overlaps the title"
        );
    }
    let area = Rect::new(0, 0, 17, 8);
    let mut buf = Buffer::empty(area);
    crate::i18n::with_test_catalog(r#"{"EXPLORER": "EXPLORADOR"}"#, || {
        tree.draw(&cx, area, &mut buf);
    });
    assert!(
        tree.header_views_btn.width > 0,
        "the ⋯ pill must render once the translated title fits"
    );
}

/// Croft Loch: unboxed chrome surface with boxed inset, focus-aware selection
/// band/bar/lip, and type ramp (strong focused vs muted unfocused title, bold
/// weight kept for the workspace root alone, non-bold folders with muted
/// codicon chevrons).
#[test]
fn croft_loch_unboxed_surface_type_ramp_and_focus_selection() {
    use crate::theme::tones;
    use crate::widgets::surface::{CHEVRON_UNFOLDED, ROW_BAR};
    let loch = crate::theme::Theme::from_id("loch");
    let s = loch.surfaces().unwrap();
    let t = tones(loch).unwrap();
    let area = Rect::new(0, 0, 30, 8);
    let (_tmp, mut tree) = fixture();

    // Unfocused: chrome edge, grey selection band without bar/lip, muted title.
    tree.selected = 0;
    let unfocused_cx = ViewCx {
        theme: loch,
        focused: false,
        pointer: None,
    };
    let mut unfocused = Buffer::empty(area);
    tree.draw(&unfocused_cx, area, &mut unfocused);
    assert_eq!(tree.last_inner, Rect::new(1, 1, 28, 6), "boxed inset kept");
    assert_eq!(unfocused[(0, 3)].symbol(), " ", "no box on the left edge");
    assert_eq!(unfocused[(0, 3)].bg, s.chrome());
    assert_ne!(
        unfocused[(1, 1)].bg,
        s.chrome(),
        "grey band while unfocused"
    );
    assert_ne!(unfocused[(1, 1)].bg, t.band_on(t.chrome));
    assert_eq!(unfocused[(0, 1)].symbol(), " ", "no bar while unfocused");
    assert_eq!(unfocused[(0, 0)].symbol(), " ", "no lip while unfocused");
    assert_eq!(
        unfocused[find_needle_cell(&unfocused, area, "EXPLORER")].fg,
        t.muted(),
        "unfocused title"
    );

    // Focused on root: selection band + accent bar + focus lip beside title.
    let focused_cx = ViewCx {
        focused: true,
        ..unfocused_cx
    };
    let mut focused = Buffer::empty(area);
    tree.draw(&focused_cx, area, &mut focused);
    assert_eq!(
        focused[(1, 1)].bg,
        t.band_on(t.chrome),
        "band while focused"
    );
    assert_eq!(focused[(0, 1)].symbol(), ROW_BAR, "bar in the padding");
    assert_eq!(focused[(0, 1)].fg, t.accent());
    let top: String = (0..area.width).map(|x| focused[(x, 0)].symbol()).collect();
    assert!(
        top.starts_with("  EXPLORER \u{2594}"),
        "the lip starts a cell past the title: {top:?}"
    );
    assert_eq!(focused[(11, 0)].fg, t.accent(), "accent end by the title");

    // Focused type ramp with selection on a file row (not root or src).
    tree.selected = 2;
    let mut ramp = Buffer::empty(area);
    tree.draw(&focused_cx, area, &mut ramp);
    let title = find_needle_cell(&ramp, area, "EXPLORER");
    assert_eq!(ramp[title].fg, t.strong(), "focused title");
    assert!(!ramp[title].modifier.contains(Modifier::BOLD));
    let src = find_needle_cell(&ramp, area, "src");
    assert_eq!(ramp[src].fg, t.text());
    assert!(
        !ramp[src].modifier.contains(Modifier::BOLD),
        "folders are not bold"
    );
    assert_eq!(ramp[(src.0 - 4, src.1)].fg, t.muted(), "muted chevron");
    let root = tree.last_inner;
    assert!(
        ramp[(root.x + 4, root.y)].modifier.contains(Modifier::BOLD),
        "the workspace root keeps its weight"
    );
    assert_eq!(
        ramp[(root.x, root.y)].symbol(),
        CHEVRON_UNFOLDED.to_string()
    );
}

/// Croft Loch draws a thin guide under each ancestor folder (never a
/// box glyph, which the side bar's seam test counts), brighter down the
/// selected row's parent; the root's level has none.
#[test]
fn croft_loch_draws_thin_indent_guides_and_brightens_the_active_one() {
    use crate::theme::tones;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/b/deep.rs"), "//\n").unwrap();
    fs::write(root.join("a/side.rs"), "//\n").unwrap();
    let mut tree = FileTree::new(root.to_path_buf());
    let cx = ViewCx {
        theme: crate::theme::Theme::LOCH,
        ..ViewCx::default()
    };
    let t = tones(cx.theme).unwrap();
    assert!(tree.reveal_path(&root.join("a/b/deep.rs")));
    let deep = tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("deep.rs"))
        .unwrap();
    tree.selected = deep;
    let area = Rect::new(0, 0, 40, 10);
    let mut buf = Buffer::empty(area);
    tree.draw(&cx, area, &mut buf);
    let inner = tree.last_inner;
    let deep_y = find_needle_cell(&buf, area, "deep.rs").1;
    let side_y = find_needle_cell(&buf, area, "side.rs").1;
    let b_y = find_needle_cell(&buf, area, " b").1;
    // `deep.rs` sits at depth 3: guides for `a` (column 2) and `b`
    // (column 4); `b` is its parent, so that guide is the active one.
    assert_eq!(buf[(inner.x + 2, deep_y)].symbol(), "\u{258f}");
    assert_eq!(buf[(inner.x + 2, deep_y)].fg, t.hairline());
    assert_eq!(buf[(inner.x + 4, deep_y)].fg, t.faint(), "the active guide");
    assert_eq!(buf[(inner.x + 2, side_y)].fg, t.hairline());
    assert_eq!(buf[(inner.x + 2, b_y)].symbol(), "\u{258f}");
    assert_eq!(buf[(inner.x, b_y)].symbol(), " ", "no guide at root level");
    for y in 0..area.height {
        for x in 0..area.width {
            assert!(
                !"\u{2502}\u{250c}\u{2510}\u{2500}".contains(buf[(x, y)].symbol()),
                "a box glyph at ({x},{y})"
            );
        }
    }
}

/// Croft Loch: a hovered row lifts by the chrome's neutral step, a
/// marked row wears a soft tint of the band, the sticky ancestor band
/// sits on the raised tone so it reads against the rows, and the
/// scrollbar lane keeps the chrome.
#[test]
fn croft_loch_hover_marks_and_sticky_band_use_the_tones() {
    use crate::theme::tones;
    let loch = crate::theme::Theme::LOCH;
    let t = tones(loch).unwrap();
    let (_tmp, mut tree) = fixture();
    tree.toggle_mark(2);
    tree.selected = 0;
    let area = Rect::new(0, 0, 30, 8);
    let cx = ViewCx {
        theme: loch,
        focused: true,
        pointer: Some((2, 2)),
    };
    let mut buf = Buffer::empty(area);
    tree.draw(&cx, area, &mut buf);
    assert_eq!(buf[(2, 2)].bg, t.hover_on(t.chrome), "hover lift");
    let marked = buf[(2, 3)].bg;
    assert_ne!(marked, t.chrome());
    assert_ne!(marked, t.band_on(t.chrome), "softer than the band");

    // A tall tree scrolled into a folder pins that folder on top.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("dir")).unwrap();
    for i in 0..20 {
        fs::write(root.join(format!("dir/f{i:02}.rs")), "//\n").unwrap();
    }
    let mut tree = FileTree::new(root.to_path_buf());
    assert!(tree.reveal_path(&root.join("dir/f19.rs")));
    tree.selected = tree.nodes.len() - 1;
    let mut buf = Buffer::empty(area);
    tree.draw(&cx, area, &mut buf);
    let &(y, _) = tree.sticky_rows_for_test().first().expect("a sticky row");
    assert_eq!(buf[(tree.last_inner.x + 3, y)].bg, t.raised());
    let bar = tree.last_scrollbar;
    assert!(bar.width > 0);
    let lane: Vec<_> = (bar.y..bar.bottom()).map(|y| buf[(bar.x, y)].bg).collect();
    assert!(lane.contains(&t.chrome()), "no canvas stripe: {lane:?}");
    assert!(!lane.contains(&loch.editor_bg()));
}

/// #345: unreviewed agent writes match exact file paths (never directories or
/// siblings), paint `AGENT_DOT` on the file row and clear it when reviewed,
/// and roll up onto collapsed ancestor folders until expanded or reviewed.
#[test]
fn agent_lane_dot_predicate_painting_and_collapsed_folder_rollup() {
    let (_tmp, mut tree) = fixture();
    let root = tree.root.clone();
    let src = root.join("src");
    let area = Rect::new(0, 0, 40, 12);

    let row = |tree: &mut FileTree, needle: &str| -> String {
        let mut buf = Buffer::empty(area);
        tree.draw(&ViewCx::default(), area, &mut buf);
        buf_rows(&buf, area)
            .into_iter()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not on screen"))
    };

    // Control: nothing touched => no dot anywhere.
    let clean = row(&mut tree, "main.rs");
    assert!(!clean.contains(AGENT_DOT), "unexpected dot: {clean:?}");

    // Predicate is exact file membership (not parent dirs, root, or siblings).
    tree.agent_touched = Arc::new(HashSet::from([root.join("main.rs")]));
    assert!(tree.is_agent_touched(&root.join("main.rs")));
    assert!(!tree.is_agent_touched(&src));
    assert!(!tree.is_agent_touched(&root));
    assert!(!tree.is_agent_touched(&root.join("README.md")));

    // Painting: touched file takes the dot; untouched sibling does not.
    let marked = row(&mut tree, "main.rs");
    assert!(marked.contains(AGENT_DOT), "missing dot: {marked:?}");
    assert!(!row(&mut tree, "README.md").contains(AGENT_DOT));

    // Reviewed: dot clears and row restores cleanly.
    tree.agent_touched = Arc::default();
    assert!(!tree.is_agent_touched(&root.join("main.rs")));
    assert_eq!(row(&mut tree, "main.rs"), clean);

    // Collapsed folder rollup: hidden file rolls up to `src` and `root`.
    tree.agent_touched = Arc::new(HashSet::from([src.join("lib.rs")]));
    assert!(tree.hides_agent_touched(&src));
    assert!(tree.hides_agent_touched(&root), "any depth rolls up");
    assert!(
        !tree.hides_agent_touched(&src.join("lib.rs")),
        "not the file"
    );
    let dir_idx = tree.nodes.iter().position(|n| n.path == src).unwrap();
    assert!(!tree.nodes[dir_idx].expanded);
    assert!(row(&mut tree, "src").contains(AGENT_DOT));

    // Expanding moves the dot from the folder to the revealed file.
    tree.selected = dir_idx;
    tree.expand_selected();
    assert!(!row(&mut tree, "src").contains(AGENT_DOT));
    assert!(row(&mut tree, "lib.rs").contains(AGENT_DOT));

    tree.agent_touched = Arc::default();
    assert!(!tree.hides_agent_touched(&src));
}

/// #348: a worktree lane badge paints after its depth-0 root name alone, clears
/// with the map, and never paints where a nested root appears as a child row.
#[test]
fn root_badge_paints_only_on_depth_zero_root_rows() {
    let (_tmp, second, mut tree) = two_root_fixture();
    let lane = tree.root_paths().nth(1).unwrap().to_path_buf();
    let area = Rect::new(0, 0, 60, 14);

    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    assert!(
        !buf_rows(&buf, area).iter().any(|r| r.contains("agent/")),
        "no badge before one is set"
    );

    tree.root_badges = Arc::new(HashMap::from([(
        lane.clone(),
        String::from("agent/fix-login \u{b7} \u{25c6} claude \u{25cf}"),
    )]));
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let lane_name = lane.file_name().unwrap().to_string_lossy().into_owned();
    let rows_now = buf_rows(&buf, area);
    let lane_row = rows_now
        .iter()
        .find(|r| r.contains(&lane_name))
        .expect("the lane root row is on screen");
    assert!(
        lane_row.contains(&format!(
            "{lane_name}  agent/fix-login \u{b7} \u{25c6} claude \u{25cf}"
        )),
        "the badge follows the root name: {lane_row:?}"
    );
    assert_eq!(
        rows_now.iter().filter(|r| r.contains("agent/")).count(),
        1,
        "badge appears on that row alone: {rows_now:?}"
    );

    tree.root_badges = Arc::default();
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    assert!(
        !buf_rows(&buf, area).iter().any(|r| r.contains("agent/")),
        "cleared with the map"
    );

    // Nested root appears both as depth-0 section and depth-1 child: badge paints once.
    let nested = second.path().join("lib");
    tree.add_root(nested.clone());
    tree.root_badges = Arc::new(HashMap::from([(nested, String::from("agent/nested"))]));
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let rows_nested = buf_rows(&buf, area);
    assert!(
        rows_nested.iter().filter(|r| r.contains("lib")).count() >= 2,
        "lib is on screen twice, as section and child: {rows_nested:?}"
    );
    assert_eq!(
        rows_nested
            .iter()
            .filter(|r| r.contains("agent/nested"))
            .count(),
        1,
        "badge paints on the section row alone: {rows_nested:?}"
    );
}

/// #1513: gitignored predicates cover members and descendants, ignored rows
/// render dimmed, changed files/folders wear status colour and letter/dot,
/// and unchanged/ignored/root/scrubbed rows carry no git status badge.
#[test]
fn git_decorations_and_ignored_dimming_rules() {
    use crate::git::GitDecoration as D;
    let (_tmp, mut tree) = fixture();
    let root = tree.root.clone();
    let root_name = root.file_name().unwrap().to_string_lossy().into_owned();
    let theme = crate::theme::Theme::default();

    // `is_ignored` covers files, folders, and descendants (not non-ignored or root).
    tree.ignored = Arc::new(HashSet::from([
        root.join("target"),
        root.join("debug.log"),
        root.join("README.md"),
    ]));
    assert!(tree.is_ignored(&root.join("debug.log")));
    assert!(tree.is_ignored(&root.join("target")));
    assert!(tree.is_ignored(&root.join("target/debug/deps/foo.rlib")));
    assert!(!tree.is_ignored(&root.join("main.rs")));
    assert!(!tree.is_ignored(&root));

    // Ignored row dims even with no git decorations; normal file keeps plain ink.
    let (fg, badge, _) = row_with_badge(&mut tree, "README.md");
    assert_eq!((fg, badge.as_str()), (theme.ignored_fg(), " "));
    let (fg, badge, _) = row_with_badge(&mut tree, "main.rs");
    assert_eq!((fg, badge.as_str()), (plain_ink(), " "));

    // Changed files wear status fg + letter; changed folder wears status fg + dot.
    tree.ignored = Arc::default();
    tree.git_decorations = Arc::new(HashMap::from([
        (root.join("main.rs"), D::Modified),
        (root.join("README.md"), D::Added),
        (root.join("src"), D::Untracked),
        (root.join("src/lib.rs"), D::Untracked),
    ]));
    let (fg, badge, badge_fg) = row_with_badge(&mut tree, "main.rs");
    assert_eq!(fg, theme.git_decoration_fg(D::Modified));
    assert_eq!(badge, "M");
    assert_eq!(badge_fg, theme.git_decoration_fg(D::Modified));
    let (fg, badge, _) = row_with_badge(&mut tree, "README.md");
    assert_eq!(fg, theme.git_decoration_fg(D::Added));
    assert_eq!(badge, "A");
    let (fg, badge, badge_fg) = row_with_badge(&mut tree, "src");
    assert_eq!(fg, theme.git_decoration_fg(D::Untracked));
    assert_eq!(badge, "\u{25cf}");
    assert_eq!(badge_fg, theme.git_decoration_fg(D::Untracked));

    // Negatives: unchanged, ignored, root, and scrubbed rows show no git status.
    tree.git_decorations = Arc::new(HashMap::from([
        (root.clone(), D::Modified),
        (root.join("README.md"), D::Untracked),
        (root.join("src/lib.rs"), D::Modified),
    ]));
    tree.ignored = Arc::new(HashSet::from([root.join("README.md")]));
    let (fg, badge, _) = row_with_badge(&mut tree, "main.rs");
    assert_eq!((fg, badge.as_str()), (plain_ink(), " "), "unchanged");
    let (fg, badge, _) = row_with_badge(&mut tree, "README.md");
    assert_eq!(
        (fg, badge.as_str()),
        (theme.ignored_fg(), " "),
        "ignored stays dimmed and unbadged"
    );
    let (_, badge, _) = row_with_badge(&mut tree, &root_name);
    assert_eq!(badge, " ", "workspace root wears no badge");
    assert_eq!(tree.git_decoration(&root), None);
    tree.ignored = Arc::default();
    tree.scrub_tree = Some((root.clone(), Arc::default()));
    assert_eq!(
        tree.git_decoration(&root.join("README.md")),
        None,
        "working-tree changes are suppressed while scrubbing"
    );
}

/// A name too long for the pane ends in `…` and reports its full name for
/// the hover popup; a name that fits does neither.
#[test]
fn a_clipped_name_ends_in_an_ellipsis_and_reports_its_full_name() {
    let (_tmp, _second, mut tree) = two_root_fixture();
    let area = Rect::new(0, 0, 8, 14);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let row_text = |y: u16| {
        (0..area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };
    let y = tree.last_inner.y
        + (0..area.height)
            .find(|&y| row_text(y).contains("Cargo.\u{2026}") || row_text(y).contains('\u{2026}'))
            .expect("a clipped row")
        - tree.last_inner.y;
    assert!(row_text(y).trim_end().ends_with('\u{2026}'));
    let full = tree.clipped_name_at_y(y).expect("the full name");
    assert!(full.len() > 4, "{full}");
    let wide = Rect::new(0, 0, 60, 14);
    let mut buf = Buffer::empty(wide);
    tree.draw(&ViewCx::default(), wide, &mut buf);
    assert!((0..14).all(|y| tree.clipped_name_at_y(y).is_none()));
}

/// A symlink whose name is clipped keeps its `\u{21aa}` badge after the `…`.
#[cfg(unix)]
#[test]
fn a_clipped_symlink_name_keeps_its_badge() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("target.txt"), "x\n").unwrap();
    std::os::unix::fs::symlink("target.txt", root.join("a_very_long_link_name.txt")).unwrap();
    let mut tree = FileTree::new(root.to_path_buf());
    let area = Rect::new(0, 0, 14, 6);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    assert!(
        rows.iter()
            .any(|r| r.trim_end().ends_with("\u{2026} \u{21aa}")),
        "{rows:#?}"
    );
}

/// #371: while scrubbing, a row absent from the commit's tree dims its
/// name; present files and folders, the root row, and another root the
/// listing never covered keep the normal foreground.
#[test]
fn rows_missing_from_the_scrubbed_commit_render_dimmed() {
    let (_tmp, second, mut tree) = two_root_fixture();
    let root = tree.root.clone();
    tree.scrub_tree = Some((
        root.clone(),
        Arc::new(crate::git::CommitTree {
            paths: HashSet::from([
                root.join("src"),
                root.join("src/lib.rs"),
                root.join("README.md"),
            ]),
            submodules: Vec::new(),
        }),
    ));
    assert!(tree.is_absent_at_scrub(&root.join("main.rs")));
    assert!(!tree.is_absent_at_scrub(&root.join("README.md")));
    assert!(!tree.is_absent_at_scrub(&root), "the root row stays");
    assert!(!tree.is_absent_at_scrub(&second.path().join("Cargo.toml")));
    let area = Rect::new(0, 0, 40, 14);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let dim = crate::theme::Theme::default().ignored_fg();
    let row_fg = |needle: &str| buf[find_needle_cell(&buf, area, needle)].fg;
    assert_eq!(row_fg("main.rs"), dim, "absent at the commit: dimmed");
    assert_eq!(row_fg("README.md"), plain_ink(), "present: normal");
    assert_eq!(row_fg("src"), plain_ink(), "a present folder: normal");
    assert_eq!(
        row_fg("Cargo.toml"),
        plain_ink(),
        "another root is outside the listing"
    );
    tree.scrub_tree = None;
    assert!(!tree.is_absent_at_scrub(&root.join("main.rs")));
}

/// #1365: natural ordering sorts numbers by value, ignores case with a fixed
/// byte tie-breaker, orders leading zeros consistently, and handles huge
/// numbers without overflow.
#[test]
fn natural_order_sorts_numbers_case_ties_zeros_and_huge_values() {
    use std::cmp::Ordering;
    assert_eq!(
        sorted(&["chapter10", "chapter2", "chapter1"]),
        ["chapter1", "chapter2", "chapter10"]
    );
    assert_eq!(
        sorted(&["step10.sql", "step2.sql", "step11.sql", "step1.sql"]),
        ["step1.sql", "step2.sql", "step10.sql", "step11.sql"]
    );
    assert_eq!(
        sorted(&["Zeta.py", "apple.py", "README.md", "Makefile", "banana.py"]),
        ["apple.py", "banana.py", "Makefile", "README.md", "Zeta.py"]
    );
    assert_eq!(
        sorted(&["img12.png", "img1.png", "img3.png"])[2],
        "img12.png"
    );

    let huge = "x123456789012345678901234567890";
    let huger = "x1234567890123456789012345678901";
    for (a, b, ord) in [
        ("A.txt", "a.txt", Ordering::Less),
        ("a.txt", "A.txt", Ordering::Greater),
        ("v1", "v01", Ordering::Less),
        ("v01", "v1", Ordering::Greater),
        ("v01", "v001", Ordering::Less),
        ("v1", "v002", Ordering::Less),
        (huge, huger, Ordering::Less),
        (huge, huge, Ordering::Equal),
        ("", "a", Ordering::Less),
        ("a1", "a", Ordering::Greater),
        ("_init.py", "apple.py", Ordering::Less),
    ] {
        assert_eq!(natural_cmp(a, b), ord, "natural_cmp({a:?}, {b:?})");
    }
}

/// Non-UTF8 filenames with identical lossy rendering still keep a fixed order.
#[cfg(unix)]
#[test]
fn non_utf8_names_with_the_same_lossy_rendering_keep_a_fixed_order() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let fe = Path::new("/d").join(OsStr::from_bytes(&[0xFE]));
    let ff = Path::new("/d").join(OsStr::from_bytes(&[0xFF]));
    assert_eq!(explorer_name_cmp(&fe, &ff), std::cmp::Ordering::Less);
    assert_eq!(explorer_name_cmp(&ff, &fe), std::cmp::Ordering::Greater);
}

/// #1365: `FileTree::new` expands the root, lists disk reality including
/// gitignored files, and sorts folders before files in natural order.
#[test]
fn explorer_lists_directories_before_files_in_natural_order_including_gitignored() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    fs::write(tmp.path().join(".gitignore"), "*.txt\n").unwrap();
    for d in ["chapter1", "chapter10", "chapter2", "assets"] {
        fs::create_dir(tmp.path().join(d)).unwrap();
    }
    for f in [
        "README.md",
        "Makefile",
        "apple.py",
        "step10.sql",
        "step2.sql",
        "dummy2.txt",
    ] {
        fs::write(tmp.path().join(f), "").unwrap();
    }
    let tree = FileTree::new(tmp.path().to_path_buf());
    assert!(tree.nodes[0].is_dir && tree.nodes[0].expanded);
    let names: Vec<String> = tree.nodes[1..]
        .iter()
        .map(|n| n.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.contains(&String::from("dummy2.txt")),
        "Explorer must show disk reality, including gitignored files: {names:?}"
    );
    let non_dot: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| !n.starts_with('.'))
        .collect();
    assert_eq!(
        non_dot,
        [
            "assets",
            "chapter1",
            "chapter2",
            "chapter10",
            "apple.py",
            "dummy2.txt",
            "Makefile",
            "README.md",
            "step2.sql",
            "step10.sql",
        ],
        "folders first, each group in natural order"
    );
}

/// Cursor navigation (`move_up`, `move_down`, `home`, `end`, `page_up`,
/// `page_down`, `select`) clamps at bounds and ignores out-of-range indices.
#[test]
fn navigation_clamping_paging_and_select_bounds() {
    let (_tmp, mut tree) = fixture();
    let last = tree.nodes.len() - 1;

    tree.selected = 0;
    tree.move_up();
    assert_eq!(tree.selected, 0, "move_up clamps at 0");

    tree.move_down();
    assert_eq!(tree.selected, 1);
    tree.move_down();
    assert_eq!(tree.selected, 2);
    tree.move_up();
    assert_eq!(tree.selected, 1);

    tree.end();
    assert_eq!(tree.selected, last);
    tree.move_down();
    assert_eq!(tree.selected, last, "move_down clamps at last");

    tree.home();
    assert_eq!(tree.selected, 0);

    tree.page_down(100);
    assert_eq!(tree.selected, last);
    tree.page_up(100);
    assert_eq!(tree.selected, 0);

    tree.select(last);
    assert_eq!(tree.selected, last);
    tree.select(9999);
    assert_eq!(tree.selected, last, "out-of-range select is a no-op");
}

/// Activating files vs directories, idempotent `expand_selected` /
/// `collapse_selected`, selection clamping on collapse, and `collapse_all`
/// on deeply nested folders.
#[test]
fn activate_expand_collapse_and_collapse_all() {
    let (_tmp, mut tree) = fixture();
    let file_idx = tree.nodes.iter().position(|n| !n.is_dir).unwrap();
    tree.selected = file_idx;
    let opened = tree.activate();
    assert!(opened.is_some_and(|p| p.is_file()));

    // src/ sits at index 1.
    tree.selected = 1;
    let base_len = tree.nodes.len();
    tree.collapse_selected();
    assert!(!tree.nodes[1].expanded && tree.nodes.len() == base_len);

    assert!(tree.activate().is_none());
    assert!(tree.nodes[1].expanded && tree.nodes.len() > base_len);
    let expanded_len = tree.nodes.len();
    tree.expand_selected();
    assert!(tree.nodes[1].expanded && tree.nodes.len() == expanded_len);

    // Collapsing while selected/anchor sit at the shrunk tail clamps both.
    tree.selected = tree.nodes.len() - 1;
    tree.anchor = tree.selected;
    tree.collapse(1);
    assert!(!tree.nodes[1].expanded && tree.nodes.len() == base_len);
    assert!(tree.selected < tree.nodes.len() && tree.anchor < tree.nodes.len());

    // Deep 3-level tree: collapse_all keeps root expanded and resets cursor/scroll.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/inner")).unwrap();
    fs::write(root.join("src/inner/deep.rs"), "//\n").unwrap();
    let mut deep_tree = FileTree::new(root.to_path_buf());
    assert!(deep_tree.reveal_path(&root.join("src/inner/deep.rs")));
    assert!(deep_tree.nodes.iter().any(|n| n.path.ends_with("deep.rs")));

    deep_tree.collapse_all();
    assert!(deep_tree.nodes[0].expanded && deep_tree.nodes[0].depth == 0);
    assert!(
        deep_tree
            .nodes
            .iter()
            .skip(1)
            .all(|n| !(n.is_dir && n.expanded))
    );
    assert!(!deep_tree.nodes.iter().any(|n| n.path.ends_with("deep.rs")));
    assert_eq!((deep_tree.selected, deep_tree.scroll), (0, 0));
}

/// Multi-selection marks: fallback `action_paths`, `toggle_mark`,
/// `select_replace`, forward/reverse/shrinking `extend_to`, `move_down_extend`,
/// tree-ordered `action_paths`, and clearing marks on plain arrow movement.
#[test]
fn multi_selection_marks_ranges_and_action_paths() {
    let (_tmp, mut tree) = fixture();

    // Without marks, action_paths falls back to the selected row.
    tree.selected = 2;
    assert_eq!(tree.action_paths(), [tree.nodes[2].path.clone()]);

    // toggle_mark adds then removes.
    tree.toggle_mark(1);
    assert!(tree.is_marked(1));
    tree.toggle_mark(1);
    assert!(!tree.is_marked(1));

    // select_replace clears marks and updates anchor + selected.
    tree.marked.insert(tree.nodes[1].path.clone());
    tree.select_replace(2);
    assert_eq!((tree.selected, tree.anchor), (2, 2));
    assert!(tree.marked.is_empty());

    // extend_to works forward, backward, and replaces prior range.
    tree.select_replace(1);
    tree.extend_to(3);
    assert_eq!(tree.selected, 3);
    assert!(tree.is_marked(1) && tree.is_marked(2) && tree.is_marked(3));

    tree.select_replace(3);
    tree.extend_to(1);
    assert_eq!(tree.selected, 1);
    assert!(tree.is_marked(1) && tree.is_marked(2) && tree.is_marked(3));

    tree.select_replace(0);
    tree.extend_to(2);
    tree.extend_to(1);
    assert!(tree.is_marked(0) && tree.is_marked(1) && !tree.is_marked(2));

    // move_down_extend grows range from anchor; move_down clears marks.
    tree.select_replace(1);
    tree.move_down_extend();
    assert!(tree.is_marked(1) && tree.is_marked(2));
    tree.move_down();
    assert!(tree.marked.is_empty() && tree.anchor == tree.selected);

    // action_paths returns marked rows in tree order.
    tree.select_replace(1);
    tree.toggle_mark(2);
    assert_eq!(
        tree.action_paths(),
        [tree.nodes[1].path.clone(), tree.nodes[2].path.clone()]
    );
}

/// Name validation (`validate_new_name`), `create_target_dir_for`, and
/// `delete_target_for` rules across files, folders, root, and empty space.
#[test]
fn validate_new_name_and_target_resolution_rules() {
    for (name, ok) in [
        ("hello.rs", true),
        ("My Folder", true),
        ("a", true),
        ("", false),
        ("   ", false),
        (".", false),
        ("..", false),
        ("a/b", false),
        ("a\\b", false),
        ("../escape", false),
        ("evil\0name", false),
    ] {
        assert_eq!(
            validate_new_name(name).is_ok(),
            ok,
            "validate_new_name({name:?})"
        );
    }

    let make_node = |path: PathBuf, depth: usize, is_dir: bool| Node {
        path,
        depth,
        is_dir,
        expanded: depth == 0,
        loaded: depth == 0,
        folded: 0,
        symlink: None,
    };

    let dir_node = make_node(PathBuf::from("/r/a"), 1, true);
    let file_node = make_node(PathBuf::from("/r/a/b.txt"), 2, false);
    assert_eq!(
        create_target_dir_for(Some(&dir_node), Path::new("/r")),
        PathBuf::from("/r/a")
    );
    assert_eq!(
        create_target_dir_for(Some(&file_node), Path::new("/r")),
        PathBuf::from("/r/a")
    );
    assert_eq!(
        create_target_dir_for(None, Path::new("/r")),
        PathBuf::from("/r")
    );

    let tmp = TempDir::new().unwrap();
    let f = tmp.path().join("doomed.txt");
    let sub = tmp.path().join("sub");
    fs::write(&f, "").unwrap();
    fs::create_dir(&sub).unwrap();
    let root_node = make_node(tmp.path().to_path_buf(), 0, true);
    let doomed_file = make_node(f.clone(), 1, false);
    let doomed_dir = make_node(sub.clone(), 1, true);
    assert_eq!(delete_target_for(Some(&root_node), tmp.path()), None);
    assert_eq!(delete_target_for(None, tmp.path()), None);
    assert_eq!(delete_target_for(Some(&doomed_file), tmp.path()), Some(f));
    assert_eq!(delete_target_for(Some(&doomed_dir), tmp.path()), Some(sub));
}

/// Creating empty files and folders rejects collisions with `AlreadyExists`,
/// and `move_to_trash` removes both files and non-empty folders.
#[test]
fn create_file_folder_and_move_to_trash_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let file = create_file_in(tmp.path(), tmp.path(), "new.txt").unwrap();
    assert!(file.is_file() && fs::metadata(&file).unwrap().len() == 0);
    assert_eq!(
        create_file_in(tmp.path(), tmp.path(), "new.txt")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );

    let dir = create_folder_in(tmp.path(), tmp.path(), "newdir").unwrap();
    assert!(dir.is_dir());
    assert_eq!(
        create_folder_in(tmp.path(), tmp.path(), "newdir")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    fs::write(dir.join("inner.txt"), "x").unwrap();

    let a = move_to_trash(&file).unwrap();
    assert!(!file.exists(), "trashed file must be gone");
    let b = move_to_trash(&dir).unwrap();
    assert!(!dir.exists(), "trashed folder must be gone");

    // Where the OS grants Trash access, exercise the real restore API
    // and let the temporary directory clean up the restored fixtures.
    for (item, path) in [(&a, &file), (&b, &dir)] {
        if !matches!(item, TrashReceipt::Unavailable) {
            TrashReceipt::check_all(std::iter::once(item)).unwrap();
            item.restore(path).unwrap();
            assert!(path.exists());
            assert!(TrashReceipt::check_all(std::iter::once(item)).is_err());
        }
    }
    if dir.exists() {
        assert_eq!(fs::read_to_string(dir.join("inner.txt")).unwrap(), "x");
    }
}

/// #984: a file that was already gone when croft came to trash it is not one
/// croft trashed, whatever became of the others with it.
#[test]
fn a_group_deletion_answers_for_each_item() {
    let tmp = TempDir::new().unwrap();
    let paths = ["here", "gone", "too"].map(|name| tmp.path().join(name));
    fs::write(&paths[0], "x").unwrap();
    fs::write(&paths[2], "x").unwrap();
    let results = move_to_trash_bulk(&paths);
    assert_eq!(
        results.iter().map(Result::is_ok).collect::<Vec<_>>(),
        [true, false, true]
    );
    assert!(paths.iter().all(|path| !path.exists()));
}

/// #969: parent directories are created only after validation and LSP
/// preflight. Creating a leaf never overwrites another entry.
#[test]
fn nested_paths_create_parents_and_keep_renames_in_their_root() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let path = create_file_in(root, root, "pkg/src/app.rs").unwrap();
    fs::write(&path, "keep").unwrap();
    assert!(create_file_in(root, root, "pkg/src/app.rs").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    let folder = create_folder_in(root, root, "test/api/v2").unwrap();
    assert!(folder.is_dir());
    assert!(create_folder_in(root, root, "test/api/v2").is_err());
    let dest = rename_target(root, &path, "../lib/mod.rs").unwrap();
    assert_eq!(dest, root.join("pkg/lib/mod.rs"));
    assert!(!root.join("pkg/lib").exists(), "preflight only");
    assert_eq!(rename_in(root, &path, "../lib/mod.rs").unwrap(), dest);
    assert_eq!(fs::read_to_string(&dest).unwrap(), "keep");
    assert!(rename_in(&root.join("pkg"), &dest, "../../escape.rs").is_err());
    assert!(rename_in(root, &folder, "v2/missing/new").is_err());
    assert!(!folder.join("missing").exists());
    for bad in [
        "../a",
        "new/../a",
        "new/./a",
        "new//a",
        "new/",
        "/abs",
        r"a\b",
        "C:/x",
        "bad\0name",
    ] {
        assert!(create_file_in(root, root, bad).is_err(), "{bad:?}");
        assert!(create_folder_in(root, root, bad).is_err(), "{bad:?}");
    }
    assert!(!root.join("new").exists());
    assert!(create_file_in(root, root, "pkg/lib/mod.rs/x").is_err());
}

#[cfg(unix)]
#[test]
fn nested_paths_refuse_outside_symlinks_and_existing_dangling_destinations() {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let other = TempDir::new().unwrap();
    symlink(other.path(), root.join("outside")).unwrap();
    symlink(root.join("missing"), root.join("dangling")).unwrap();
    let old = create_file_in(root, root, "old").unwrap();
    assert!(create_file_in(root, root, "outside/sub/new").is_err());
    assert!(create_folder_in(root, root, "outside/sub").is_err());
    assert!(rename_in(root, &old, "outside/sub/new").is_err());
    assert!(!other.path().join("sub").exists());
    assert!(rename_in(root, &old, "dangling").is_err());
    assert!(root.join("dangling").is_symlink());
    assert!(old.is_file());
}

/// #969: the final move step must refuse to overwrite an existing destination
/// atomically even if another writer creates the destination after preflight.
#[test]
fn rename_noreplace_refuses_to_overwrite_existing_entries() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let src = root.join("src.txt");
    let dst_dir = root.join("pkg");
    fs::create_dir(&dst_dir).unwrap();
    let dst = dst_dir.join("new.txt");
    fs::write(&src, "from-croft").unwrap();
    fs::write(&dst, "from-other-process").unwrap();

    let err = rename_noreplace(&src, &dst).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&src).unwrap(), "from-croft");
    assert_eq!(fs::read_to_string(&dst).unwrap(), "from-other-process");

    let moved = dst_dir.join("moved.txt");
    rename_noreplace(&src, &moved).unwrap();
    assert!(!src.exists());
    assert_eq!(fs::read_to_string(&moved).unwrap(), "from-croft");

    let src_dir = root.join("dir_a");
    let existing_dir = root.join("dir_b");
    fs::create_dir(&src_dir).unwrap();
    fs::create_dir(&existing_dir).unwrap();
    fs::write(src_dir.join("a.txt"), "a").unwrap();
    fs::write(existing_dir.join("b.txt"), "b").unwrap();

    let err = rename_noreplace(&src_dir, &existing_dir).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(src_dir.join("a.txt")).unwrap(), "a");
    assert_eq!(fs::read_to_string(existing_dir.join("b.txt")).unwrap(), "b");
}

/// `rename_in` renames files and folders, treats same-name as a no-op, rejects
/// clashes with existing files or hard links (`AlreadyExists`), and rejects
/// invalid names before touching disk.
#[test]
fn rename_in_handles_files_folders_noop_clashes_and_invalid_names() {
    let tmp = TempDir::new().unwrap();

    // File rename and same-name no-op.
    let old_file = tmp.path().join("old.txt");
    fs::write(&old_file, "hello").unwrap();
    let new_file = rename_in(tmp.path(), &old_file, "new.txt").unwrap();
    assert_eq!(new_file, tmp.path().join("new.txt"));
    assert!(!old_file.exists() && fs::read_to_string(&new_file).unwrap() == "hello");
    assert_eq!(
        rename_in(tmp.path(), &new_file, "new.txt").unwrap(),
        new_file
    );

    // Folder rename preserves contents.
    let old_dir = tmp.path().join("olddir");
    fs::create_dir(&old_dir).unwrap();
    fs::write(old_dir.join("inner.txt"), "x").unwrap();
    let new_dir = rename_in(tmp.path(), &old_dir, "newdir").unwrap();
    assert!(new_dir.is_dir());
    assert_eq!(fs::read_to_string(new_dir.join("inner.txt")).unwrap(), "x");

    // Clash with existing file keeps both intact.
    let other = tmp.path().join("other.txt");
    fs::write(&other, "b").unwrap();
    assert_eq!(
        rename_in(tmp.path(), &new_file, "other.txt")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert!(new_file.exists() && other.exists());

    // Hard link under the new name is still a clash; missing spelling is not a respelling.
    let linked = tmp.path().join("readme.md");
    fs::write(&linked, "x").unwrap();
    let insensitive = tmp.path().join("README.md").exists();
    // A case-insensitive disk cannot hold two spellings of the same name.
    // Still exercise the hard-link collision and the case-only exception.
    let alias = if insensitive { "alias.md" } else { "README.md" };
    fs::hard_link(&linked, tmp.path().join(alias)).unwrap();
    for err in [
        rename_target(tmp.path(), &linked, alias).unwrap_err(),
        rename_in(tmp.path(), &linked, alias).unwrap_err(),
    ] {
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    }
    assert!(linked.exists());
    assert_eq!(
        is_case_only_respelling(tmp.path(), &linked, "Readme.md"),
        insensitive
    );

    // Invalid names fail before syscall, leaving source intact.
    for bad in ["sub//x.txt", "", ".", ".."] {
        assert!(rename_in(tmp.path(), &new_file, bad).is_err(), "{bad:?}");
    }
    assert!(new_file.exists());
}

#[test]
fn move_exact_refuses_an_occupied_path_or_dangling_link() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    std::fs::write(&src, "one").unwrap();
    std::fs::write(&dest, "two").unwrap();
    assert!(move_exact(&src, &dest).is_err());
    assert_eq!(std::fs::read_to_string(&src).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "two");
    #[cfg(unix)]
    {
        std::fs::remove_file(&dest).unwrap();
        std::os::unix::fs::symlink("missing", &dest).unwrap();
        assert!(move_exact(&src, &dest).is_err());
        assert!(dest.is_symlink() && src.exists());
    }

    // Cross-device staged move must refuse an occupied destination without
    // truncating it or leaving staging files behind, and must succeed cleanly
    // once the destination is free.
    std::fs::remove_file(&dest).unwrap();
    std::fs::write(&dest, "keep-me").unwrap();
    assert!(move_exact_cross_device(&src, &dest).is_err());
    assert_eq!(std::fs::read_to_string(&src).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "keep-me");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".croft-"))
        .collect();
    assert!(leftovers.is_empty(), "leftover stage files: {leftovers:?}");

    std::fs::remove_file(&dest).unwrap();
    move_exact_cross_device(&src, &dest).unwrap();
    assert!(!src.exists());
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one");
}

/// #984: a source saved to while a cross-device move copies it, or still open
/// for writing, goes back with that save, and the move leaves nothing behind.
#[cfg(target_os = "linux")]
#[test]
fn a_cross_device_move_keeps_a_save_made_during_the_copy() {
    use std::io::Write as _;

    let tmp = TempDir::new().unwrap();
    let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
    fs::create_dir_all(src.join("inner")).unwrap();
    let file = src.join("inner/f");
    fs::write(&file, "one").unwrap();
    AFTER_CROSS_DEVICE_COPY.set(Some(|source| {
        // Same length: only the contents tell.
        fs::write(source.join("inner/f"), "two").unwrap();
    }));
    assert!(move_exact_cross_device(&src, &dest).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "two");

    let mut writer = fs::OpenOptions::new().append(true).open(&file).unwrap();
    assert!(move_exact_cross_device(&src, &dest).is_err());
    writer.write_all(b" more").unwrap();
    drop(writer);
    assert_eq!(fs::read_to_string(&file).unwrap(), "two more");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "only src");

    move_exact_cross_device(&src, &dest).unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("inner/f")).unwrap(),
        "two more"
    );
    assert!(!src.exists());
}

/// A handle that is let go of at once does not stop a cross-device move: a
/// child being started has its parent's until it runs its program.
#[test]
fn a_cross_device_move_waits_for_a_handle_about_to_close() {
    let tmp = TempDir::new().unwrap();
    let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
    fs::write(&src, "one").unwrap();
    let writer = fs::OpenOptions::new().append(true).open(&src).unwrap();
    let closing = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(writer);
    });
    let moved = move_exact_cross_device(&src, &dest);
    closing.join().unwrap();
    moved.unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "one");
    assert!(!src.exists());
}

/// #984: where nothing says who has a file open, the source of a cross-device
/// move goes to the Trash, not away: a save through a handle opened earlier is
/// still found there.
#[test]
fn a_cross_device_move_trashes_the_source_when_writers_cant_be_told() {
    use std::io::Write as _;

    let tmp = TempDir::new().unwrap();
    let name = tmp.path().file_name().unwrap().to_owned();
    let src = tmp.path().join(name.clone());
    let dest = tmp.path().join("dest");
    fs::write(&src, "one").unwrap();
    let mut writer = fs::OpenOptions::new().append(true).open(&src).unwrap();
    WRITERS_UNKNOWN.set(true);
    let moved = move_exact_cross_device(&src, &dest);
    WRITERS_UNKNOWN.set(false);
    moved.unwrap();
    writer.write_all(b" more").unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "one");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "only dest");
    let trashed = std::env::temp_dir()
        .join(format!("croft-test-trash-{}", std::process::id()))
        .join(name);
    assert_eq!(fs::read_to_string(&trashed).unwrap(), "one more");
    fs::remove_file(trashed).unwrap();
}

/// #984: a folder with more files than can be held shut goes to the Trash whole,
/// as any of them could have been opened again.
#[test]
fn a_cross_device_move_trashes_a_source_with_many_files() {
    let tmp = TempDir::new().unwrap();
    let name = tmp.path().file_name().unwrap().to_owned();
    let (src, dest) = (tmp.path().join(&name), tmp.path().join("dest"));
    fs::create_dir(&src).unwrap();
    for i in 0..300 {
        fs::write(src.join(i.to_string()), "one").unwrap();
    }
    move_exact_cross_device(&src, &dest).unwrap();
    assert!(!src.exists());
    let trashed = std::env::temp_dir()
        .join(format!("croft-test-trash-{}", std::process::id()))
        .join(name);
    for place in [&dest, &trashed] {
        assert_eq!(fs::read_dir(place).unwrap().count(), 300);
    }
    fs::remove_dir_all(trashed).unwrap();
}

/// #984: a copy whose source can't be retired is taken back, but not with work
/// done on it since it was published.
#[test]
fn a_cross_device_move_taken_back_keeps_work_on_the_copy() {
    let tmp = TempDir::new().unwrap();
    let name = tmp.path().file_name().unwrap().to_owned();
    let mut copy = name.clone();
    copy.push(".copy");
    let (src, dest) = (tmp.path().join(&name), tmp.path().join(&copy));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("f"), "one").unwrap();
    TRASH_FAILS.set(Some(|source| {
        let mut copy = source.as_os_str().to_owned();
        copy.push(".copy");
        fs::write(Path::new(&copy).join("f"), "edited").unwrap();
    }));
    let err = move_exact_cross_device(&src, &dest).unwrap_err();
    assert!(err.to_string().contains("no Trash"), "{err}");
    assert_eq!(fs::read_to_string(src.join("f")).unwrap(), "one");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "only src");
    let trashed = std::env::temp_dir()
        .join(format!("croft-test-trash-{}", std::process::id()))
        .join(copy);
    assert_eq!(fs::read_to_string(trashed.join("f")).unwrap(), "edited");
    fs::remove_dir_all(trashed).unwrap();
}

/// #984: when a source can be neither deleted nor given its name back, the error
/// says where it is, and what has replaced the copy meanwhile is in the Trash.
#[cfg(target_os = "linux")]
#[test]
fn a_cross_device_move_that_cant_be_taken_back_names_the_original() {
    let tmp = TempDir::new().unwrap();
    let name = tmp.path().file_name().unwrap().to_owned();
    let mut copy = name.clone();
    copy.push(".copy");
    let (src, dest) = (tmp.path().join(&name), tmp.path().join(&copy));
    fs::write(&src, "one").unwrap();
    RETIRE_FAILS.set(Some(|parked| {
        // Both names get another file.
        let src = parked.with_file_name(parked.parent().unwrap().file_name().unwrap());
        let mut dest = src.clone().into_os_string();
        dest.push(".copy");
        fs::write(&src, "new at the source").unwrap();
        fs::remove_file(&dest).unwrap();
        fs::write(&dest, "new at the copy").unwrap();
    }));
    let err = move_exact_cross_device(&src, &dest)
        .unwrap_err()
        .to_string();
    let parked = err.split("the original is in ").nth(1).expect(&err);
    assert_eq!(fs::read_to_string(parked).unwrap(), "one");
    assert_eq!(fs::read_to_string(&src).unwrap(), "new at the source");
    let trashed = std::env::temp_dir()
        .join(format!("croft-test-trash-{}", std::process::id()))
        .join(copy);
    assert_eq!(fs::read_to_string(&trashed).unwrap(), "new at the copy");
    fs::remove_file(trashed).unwrap();
}

/// #984: a copy is no more open than what it is of.
#[cfg(unix)]
#[test]
fn a_copied_folder_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("f"), "one").unwrap();
    let modes = [(src.clone(), 0o750), (src.join("f"), 0o640)];
    for (path, mode) in &modes {
        fs::set_permissions(path, fs::Permissions::from_mode(*mode)).unwrap();
    }
    fs::create_dir(&dest).unwrap();
    copy_into(&dest, &src).unwrap();
    for (path, mode) in &modes {
        let copied = dest.join(path.strip_prefix(tmp.path()).unwrap());
        let got = fs::metadata(copied).unwrap().permissions().mode();
        assert_eq!(got & 0o777, *mode);
    }
}

/// #984: with no Trash that keeps the very file a program has open, the move
/// fails and the source stays, so a save made after the copy is not lost.
#[test]
fn a_cross_device_move_keeps_the_source_when_the_trash_would_copy_it() {
    use std::io::Write as _;

    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    fs::write(&src, "one").unwrap();
    let mut writer = fs::OpenOptions::new().append(true).open(&src).unwrap();
    WRITERS_UNKNOWN.set(true);
    TRASH_COPIES.set(true);
    let moved = move_exact_cross_device(&src, &tmp.path().join("dest"));
    WRITERS_UNKNOWN.set(false);
    TRASH_COPIES.set(false);
    let err = moved.unwrap_err().to_string();
    assert!(err.contains("can't tell"), "{err}");
    writer.write_all(b" more").unwrap();
    assert_eq!(fs::read_to_string(&src).unwrap(), "one more");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "only src");
}

/// #984: copying a folder with a named pipe in it fails instead of waiting
/// for the pipe's other end.
#[cfg(unix)]
#[test]
fn copying_a_named_pipe_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;

    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::create_dir(tmp.path().join("to")).unwrap();
    let pipe = std::ffi::CString::new(src.join("pipe").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let err = copy_into(&tmp.path().join("to"), &src).unwrap_err();
    assert!(err.to_string().contains("not a regular file"), "{err}");
}

/// #984: restoring from a freedesktop.org Trash never replaces a file that has
/// taken the name, and removes the Trash entry only with its file.
#[cfg(target_os = "linux")]
#[test]
fn a_restore_from_trash_leaves_an_occupied_name_alone() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (info, trashed) = (root.join("t/info/f.trashinfo"), root.join("t/files/f"));
    for (path, text) in [(&info, "[Trash Info]"), (&trashed, "trashed")] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let dest = root.join("f");
    let receipt = TrashReceipt::System(trash::TrashItem {
        id: info.clone().into_os_string(),
        name: "f".into(),
        original_parent: root.clone(),
        time_deleted: 0,
    });
    fs::write(&dest, "theirs").unwrap();
    assert!(receipt.restore(&dest).is_err());
    assert_eq!(fs::read_to_string(&dest).unwrap(), "theirs");
    assert!(info.exists() && trashed.exists());

    fs::remove_file(&dest).unwrap();
    receipt.restore(&dest).unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "trashed");
    assert!(!info.exists() && !trashed.exists());
}

/// #1174: `unique_destination_in` and `move_into` handle clean moves, collision
/// deduping (`"a copy.txt"`), same-folder no-op, missing source errors (while
/// recognizing dangling symlinks), and self-containment guards.
#[test]
fn move_into_handles_clean_move_dedup_same_folder_and_guards() {
    let tmp = TempDir::new().unwrap();
    let dst_dir = tmp.path().join("dest");
    fs::create_dir(&dst_dir).unwrap();

    // unique_destination_in avoids collisions.
    let probe = tmp.path().join("a.txt");
    fs::write(&probe, "src").unwrap();
    let first = unique_destination_in(&dst_dir, &probe);
    assert_eq!(first, dst_dir.join("a.txt"));

    // Clean move when no collision.
    let moved = move_into(&dst_dir, &probe).unwrap();
    assert_eq!(moved, dst_dir.join("a.txt"));
    assert!(!probe.exists() && moved.exists());
    assert_eq!(
        unique_destination_in(&dst_dir, &probe),
        dst_dir.join("a copy.txt")
    );

    // Collision dedupes without overwriting preexisting file.
    fs::write(&moved, "preexisting").unwrap();
    let probe2 = tmp.path().join("a.txt");
    fs::write(&probe2, "src2").unwrap();
    let deduped = move_into(&dst_dir, &probe2).unwrap();
    assert_eq!(deduped.file_name().unwrap(), "a copy.txt");
    assert_eq!(fs::read_to_string(&deduped).unwrap(), "src2");
    assert_eq!(fs::read_to_string(&moved).unwrap(), "preexisting");

    // Moving an item into its own folder leaves it where it is (no "<name> copy").
    let stay_dir = TempDir::new().unwrap();
    let stay_file = stay_dir.path().join("a.txt");
    let stay_sub = stay_dir.path().join("src");
    fs::write(&stay_file, "x").unwrap();
    fs::create_dir(&stay_sub).unwrap();
    assert_eq!(move_into(stay_dir.path(), &stay_file).unwrap(), stay_file);
    assert_eq!(move_into(stay_dir.path(), &stay_sub).unwrap(), stay_sub);
    let mut names: Vec<_> = fs::read_dir(stay_dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "src"]);
    assert_eq!(fs::read_to_string(&stay_file).unwrap(), "x");

    // Negative (#1174): missing file fails; dangling symlink still counts as present.
    let gone = stay_dir.path().join("gone.txt");
    assert!(!is_directly_in(stay_dir.path(), &gone));
    assert!(move_into(stay_dir.path(), &gone).is_err());
    #[cfg(unix)]
    {
        let link = stay_dir.path().join("dangling");
        std::os::unix::fs::symlink(stay_dir.path().join("nowhere"), &link).unwrap();
        assert!(
            is_directly_in(stay_dir.path(), &link),
            "the link itself exists"
        );
    }

    // Refuses moving a directory into its own descendant.
    let outer = tmp.path().join("d");
    let inner = outer.join("inner");
    fs::create_dir_all(&inner).unwrap();
    assert!(move_into(&inner, &outer).is_err());
}

/// `copy_into` copies folders recursively while leaving the source intact.
#[test]
fn copy_into_recurses_into_subfolders() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("d");
    let inner = src.join("inner");
    fs::create_dir_all(&inner).unwrap();
    fs::write(src.join("a.txt"), "hi").unwrap();
    fs::write(inner.join("b.txt"), "deep").unwrap();
    let dst_dir = tmp.path().join("dest");
    fs::create_dir(&dst_dir).unwrap();
    let placed = copy_into(&dst_dir, &src).unwrap();
    assert_eq!(placed, dst_dir.join("d"));
    assert_eq!(fs::read_to_string(placed.join("a.txt")).unwrap(), "hi");
    assert_eq!(
        fs::read_to_string(placed.join("inner/b.txt")).unwrap(),
        "deep"
    );
    assert!(src.exists(), "copy must leave source intact");
}

/// `affected_dir_for_event` maps nested and top-level files to their canonical
/// parent directory across both raw and canonical root fast paths, and returns
/// `None` for the root itself and outside paths.
#[test]
fn affected_dir_for_event_resolves_parents_and_rejects_root_or_outsiders() {
    let tmp = TempDir::new().unwrap();
    let canon = tmp.path().canonicalize().unwrap();
    let sub = tmp.path().join("a/b");
    fs::create_dir_all(&sub).unwrap();
    let nested = sub.join("f.rs");
    let top = tmp.path().join("top.txt");
    fs::write(&nested, "x").unwrap();
    fs::write(&top, "").unwrap();

    let other = TempDir::new().unwrap();
    let outside = other.path().canonicalize().unwrap().join("x.rs");
    fs::write(&outside, "x").unwrap();

    let canon_sub = sub.canonicalize().unwrap();
    for (label, root) in [
        ("raw root", tmp.path()),
        ("canonical fast path", canon.as_path()),
    ] {
        assert_eq!(
            affected_dir_for_event(&nested, root, &canon),
            Some(canon_sub.clone()),
            "{label}: nested file"
        );
        assert_eq!(
            affected_dir_for_event(&top, root, &canon),
            Some(canon.clone()),
            "{label}: top-level file"
        );
        assert_eq!(
            affected_dir_for_event(root, root, &canon),
            None,
            "{label}: root itself"
        );
        assert_eq!(
            affected_dir_for_event(&outside, root, &canon),
            None,
            "{label}: outside file"
        );
    }
}

/// A non-canonical symlinked root resolves events to the canonical parent.
#[cfg(unix)]
#[test]
fn affected_dir_for_event_resolves_a_root_reached_through_a_symlink() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let real = base.join("real");
    fs::create_dir_all(real.join("sub")).unwrap();
    let f = real.join("sub/f.rs");
    fs::write(&f, "x").unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let canon_link = link.canonicalize().unwrap();
    assert_ne!(link, canon_link, "the symlink must not be its own canon");
    assert_eq!(
        affected_dir_for_event(&f, &link, &canon_link),
        Some(real.join("sub"))
    );
}

/// `refresh_children` picks up newly created files via watcher event paths,
/// preserves expanded descendants on parent refresh, and never re-expands a
/// folder the user collapsed.
#[test]
fn refresh_children_picks_up_external_changes_and_preserves_expand_state() {
    let (tmp, mut tree) = fixture();
    let canon = tmp.path().canonicalize().unwrap();

    // Expand src/ so its child is loaded.
    tree.selected = 1;
    tree.activate();
    let src_path = tree.nodes[1].path.clone();
    assert!(tree.nodes[1].expanded);
    assert!(tree.nodes.iter().any(|n| n.path.ends_with("src/lib.rs")));

    // New top-level file appears on root refresh while expanded src/ stays open.
    fs::write(tmp.path().join("brand-new.txt"), "").unwrap();
    let root_idx = tree.index_of_dir(tmp.path()).unwrap();
    tree.refresh_children(root_idx);
    assert!(tree.nodes.iter().any(|n| n.path.ends_with("brand-new.txt")));
    let src_idx = tree.nodes.iter().position(|n| n.path == src_path).unwrap();
    assert!(tree.nodes[src_idx].expanded);
    assert!(tree.nodes.iter().any(|n| n.path.ends_with("src/lib.rs")));

    // Watcher event for a file created inside expanded src/ refreshes src/.
    let created = src_path.join("y.txt");
    fs::write(&created, "external").unwrap();
    let affected = affected_dir_for_event(&created, tmp.path(), &canon).expect("inside root");
    let target_idx = tree.index_of_dir(&affected).unwrap();
    tree.refresh_children(target_idx);
    assert!(tree.nodes.iter().any(|n| n.path.ends_with("y.txt")));

    // Collapsing src/ then receiving an external write must keep src/ collapsed.
    tree.selected = target_idx;
    tree.activate();
    assert!(!tree.nodes[target_idx].expanded);
    fs::write(src_path.join("z.txt"), "").unwrap();
    tree.refresh_children(target_idx);
    assert!(
        !tree.nodes[target_idx].expanded,
        "refresh_children must not re-expand a collapsed folder"
    );
}

/// #1015: bulk changes across many folders must not scan the tree
/// quadratically or call `canonicalize()` on every folder node, while still
/// resolving canonicalized/symlinked root aliases and refreshing expanded
/// folders.
#[test]
fn bulk_refresh_and_index_of_dir_scale_across_many_folders_and_symlink_root() {
    let tmp = TempDir::new().unwrap();
    let real_root = tmp.path().join("real");
    fs::create_dir(&real_root).unwrap();
    let mut dirs = Vec::with_capacity(500);
    for i in 0..500 {
        let d = real_root.join(format!("d{i:04}"));
        fs::create_dir(&d).unwrap();
        dirs.push(d);
    }
    #[cfg(unix)]
    let root = {
        let link = tmp.path().join("link_root");
        std::os::unix::fs::symlink(&real_root, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let root = real_root.clone();

    let mut tree = FileTree::new(root.clone());
    assert!(
        tree.canon_roots.borrow().is_empty(),
        "canon_roots cache must stay lazy at startup"
    );

    let first_dir = root.join("d0000");
    let first_idx = tree.index_of_dir(&first_dir).expect("d0000 listed");
    tree.selected = first_idx;
    tree.activate();
    fs::write(first_dir.join("first_added.py"), "y = 2\n").unwrap();

    let last_dir = root.join("d0499");
    let last_canon = real_root.canonicalize().unwrap().join("d0499");
    let last_idx = tree
        .index_of_dir(&last_canon)
        .expect("canonical path under symlinked root must resolve");
    assert_eq!(tree.nodes[last_idx].path, last_dir);
    tree.selected = last_idx;
    tree.activate();
    fs::write(last_dir.join("added.py"), "x = 1\n").unwrap();

    #[cfg(unix)]
    {
        let alias = real_root.join("alias_last");
        std::os::unix::fs::symlink(&last_dir, &alias).unwrap();
        assert_eq!(
            tree.index_of_dir(&root.join("alias_last")),
            Some(last_idx),
            "symlinked alias inside workspace root must resolve"
        );
    }
    assert_eq!(
        tree.index_of_dir(&root.join("d0000/../d0499")),
        Some(last_idx),
        "`..` path beneath workspace root must resolve"
    );

    let canon_root = real_root.canonicalize().unwrap();
    let batch: Vec<PathBuf> = (0..500)
        .map(|i| canon_root.join(format!("d{i:04}")))
        .collect();
    tree.refresh_dirs(&batch);
    assert!(
        tree.nodes
            .iter()
            .any(|n| n.path.ends_with("d0000/first_added.py")),
        "first expanded sibling must refresh during bulk refresh_dirs"
    );
    assert!(
        tree.nodes
            .iter()
            .any(|n| n.path.ends_with("d0499/added.py")),
        "last expanded sibling must refresh during bulk refresh_dirs"
    );
    let collapsed = tree
        .nodes
        .iter()
        .find(|n| n.path.ends_with("d0001"))
        .expect("d0001 listed");
    assert!(
        !collapsed.expanded && !collapsed.loaded,
        "collapsed sibling stays collapsed and unloaded"
    );
    assert_eq!(tree.index_of_dir(&canon_root.join("d0000/missing")), None);
}

/// #1486: compact folders fold single-child folder chains into one painted row,
/// respect `set_compact_folders` toggles in both directions, and never fold
/// folders with multiple entries or a single file.
#[test]
fn compact_folders_fold_toggle_and_skip_multi_entry_or_single_file() {
    let (tmp, mut tree) = maven_fixture();
    assert_eq!(rows(&tree), "1 src, 1 README.md", "unlisted, src is src");
    expand(&mut tree, &tmp.path().join("src"));
    assert_eq!(rows(&tree), FOLDED, "one expansion, App.java one level in");
    let row = &tree.nodes[1];
    assert_eq!(row.path, tmp.path().join("src/main/java/com/acme"));
    assert!(row.expanded && row.folded == 4);
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    let painted: String = (0..40).map(|x| buf[(x, 2)].symbol()).collect();
    assert!(painted.contains("src/main/java/com/acme"), "{painted:?}");

    // Toggling compact folders off expands every level; starting off lists one level at a time.
    let (tmp2, mut tree2) = maven_fixture();
    tree2.set_compact_folders(false);
    expand(&mut tree2, &tmp2.path().join("src"));
    assert_eq!(rows(&tree2), "1 src, 2 main, 1 README.md");
    tree2.set_compact_folders(true);
    assert_eq!(rows(&tree2), FOLDED, "turned on, the open src folds");
    tree2.set_compact_folders(false);
    assert_eq!(
        rows(&tree2),
        "1 src, 2 main, 3 java, 4 com, 5 acme, 6 App.java, 1 README.md",
        "every folder the row showed stays open"
    );

    // Folders with two entries or a single file do not fold.
    let tmp3 = TempDir::new().unwrap();
    fs::create_dir_all(tmp3.path().join("src/main")).unwrap();
    fs::create_dir_all(tmp3.path().join("src/test")).unwrap();
    fs::create_dir_all(tmp3.path().join("docs")).unwrap();
    fs::write(tmp3.path().join("docs/a.md"), "").unwrap();
    let mut tree3 = FileTree::new(tmp3.path().to_path_buf());
    expand(&mut tree3, &tmp3.path().join("src"));
    expand(&mut tree3, &tmp3.path().join("docs"));
    assert_eq!(rows(&tree3), "1 docs, 2 a.md, 1 src, 2 main, 2 test");
}

/// #1486: adding/removing an entry mid-chain splits and re-folds on refresh
/// while preserving selection, and a collapsed chain survives parent refresh
/// and opens via `reveal_path`.
#[test]
fn compact_folders_split_on_refresh_and_survive_collapsed_refresh_and_reveal() {
    let (tmp, mut tree) = maven_fixture();
    let main = tmp.path().join("src/main");
    let app = main.join("java/com/acme/App.java");
    expand(&mut tree, &tmp.path().join("src"));
    tree.select(tree.row_of(&app).unwrap());

    fs::write(main.join("Other.java"), "").unwrap();
    tree.refresh_children(tree.index_of_dir(&main).unwrap());
    assert_eq!(
        rows(&tree),
        "1 src/main, 2 java/com/acme, 3 App.java, 2 Other.java, 1 README.md"
    );
    assert_eq!(tree.selected_path(), Some(app.as_path()));

    fs::remove_file(main.join("Other.java")).unwrap();
    tree.refresh_children(tree.index_of_dir(&main).unwrap());
    assert_eq!(rows(&tree), FOLDED, "the chain folds back");

    // Collapsing then refreshing root keeps the folded label; reveal opens it.
    tree.select(tree.row_of(&tmp.path().join("src")).unwrap());
    tree.collapse_selected();
    tree.refresh_children(0);
    assert_eq!(rows(&tree), "1 src/main/java/com/acme, 1 README.md");
    assert!(tree.reveal_path(&app));
    assert_eq!(tree.selected_path(), Some(app.as_path()));
    assert_eq!(tree.nodes[tree.selected].depth, 2);
}

/// A folder whose only entry is a symlink back to itself does not fold
/// into a loop: a symlink is listed as itself, never as a folder, so
/// the chain stops there.
#[cfg(unix)]
#[test]
fn a_symlink_back_to_its_folder_does_not_fold() {
    let tmp = TempDir::new().unwrap();
    let a = tmp.path().join("a");
    fs::create_dir(&a).unwrap();
    std::os::unix::fs::symlink(&a, a.join("again")).unwrap();
    fs::write(tmp.path().join("README.md"), "").unwrap();
    let mut tree = FileTree::new(tmp.path().to_path_buf());
    expand(&mut tree, &a);
    assert_eq!(rows(&tree), "1 a, 2 again, 1 README.md");
}

/// `find_prefix` matches visible nodes case-insensitively, wraps around from
/// the end of the tree, and returns `None` for empty or unmatched prefixes.
#[test]
fn find_prefix_matches_case_insensitively_wraps_and_handles_misses() {
    let (_tmp, tree) = fixture();
    let idx_of = |name: &str| {
        tree.nodes
            .iter()
            .position(|n| n.path.file_name().is_some_and(|s| s == name))
            .unwrap()
    };
    let (idx_src, idx_readme, idx_main) = (idx_of("src"), idx_of("README.md"), idx_of("main.rs"));
    let last = tree.nodes.len() - 1;

    for (prefix, start, want) in [
        ("s", 0, Some(idx_src)),
        ("r", 0, Some(idx_readme)),
        ("m", 0, Some(idx_main)),
        ("README", 0, Some(idx_readme)),
        ("readme", 0, Some(idx_readme)),
        ("ReAdMe", 0, Some(idx_readme)),
        ("r", last, Some(idx_readme)),
        ("zzzz", 0, None),
        ("", 0, None),
    ] {
        assert_eq!(
            tree.find_prefix(prefix, start),
            want,
            "find_prefix({prefix:?}, {start})"
        );
    }
}

/// #27: `subsequence_match` matches case-insensitively and fuzzily with exact
/// byte offsets, and `visible_indices` returns every row when unfiltered.
#[test]
fn subsequence_match_and_unfiltered_visible_indices() {
    let check = |hay: &str, query: &str, want: Option<&[usize]>| {
        assert_eq!(
            subsequence_match(hay, query).as_deref(),
            want,
            "subsequence_match({hay:?}, {query:?})"
        );
    };
    check("lib.rs", "lib", Some(&[0, 1, 2]));
    check("anything", "", Some(&[]));
    check("main", "mn", Some(&[0, 3]));
    check("README.md", "read", Some(&[0, 1, 2, 3]));
    check("README.md", "READ", Some(&[0, 1, 2, 3]));
    check("README.md", "rEaD", Some(&[0, 1, 2, 3]));
    check("README.md", "rdme", Some(&[0, 3, 4, 5]));
    check("README.md", "dRr", None);
    check("main.rs", "xyz", None);

    let (_tmp, tree) = fixture();
    let all: Vec<usize> = (0..tree.nodes.len()).collect();
    assert_eq!(tree.visible_indices(), all);
}

/// Sticky scroll orders ancestors outermost-first, caps by keeping the deepest
/// levels, renders pinned directories and maps clicks via `sticky_row_at`, and
/// yields entirely when selection is on the top visible row.
#[test]
fn sticky_ancestors_cap_pinning_and_selection_yield() {
    let (_tmp, mut tree) = deep_fixture();
    let deep = tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("f09.rs"))
        .unwrap();

    let chain = sticky_ancestors(&tree.nodes, deep, 3);
    assert_eq!(chain.len(), 3, "root, outer, inner");
    assert!(tree.nodes[chain[0]].depth < tree.nodes[chain[1]].depth);
    assert!(tree.nodes[chain[2]].path.ends_with("inner"));

    let capped = sticky_ancestors(&tree.nodes, deep, 2);
    assert_eq!(capped.len(), 2);
    assert!(
        tree.nodes[capped[0]].path.ends_with("outer")
            && tree.nodes[capped[1]].path.ends_with("inner"),
        "cap drops outermost level, keeping closest context"
    );
    assert!(
        sticky_ancestors(&tree.nodes, 0, 3).is_empty(),
        "root row has no ancestors"
    );

    tree.selected = deep;
    tree.scroll = deep.saturating_sub(3);
    let area = Rect::new(0, 0, 34, 8);
    let mut buf = Buffer::empty(area);
    tree.draw(&ViewCx::default(), area, &mut buf);
    assert!(!tree.sticky_rows_for_test().is_empty());
    let (y, idx) = tree.sticky_rows_for_test()[0];
    assert!(tree.nodes[idx].is_dir, "only directories pin");
    assert_eq!(tree.sticky_row_at(y), Some(idx));
    let row: String = (area.x..area.right())
        .map(|x| buf[(x, y)].symbol())
        .collect();
    let name = tree.nodes[idx]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(row.contains(&name), "pinned row shows dir name: {row:?}");

    tree.selected = tree.scroll;
    tree.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
    assert!(
        tree.sticky_rows_for_test().is_empty(),
        "the band never covers the selected row"
    );
}

/// #2751: clicks read in the same burst as a wheel step or a folder collapse
/// above still hit the rows drawn on the last frame (at their current index)
/// and return `None` for collapsed-away rows.
#[test]
fn drawn_row_hit_testing_survives_wheel_scroll_and_folder_collapse() {
    // Wheel step in the same burst: click meets the row drawn at y.
    let tmp = TempDir::new().unwrap();
    for i in 0..40 {
        fs::write(tmp.path().join(format!("f{i:02}.txt")), "").unwrap();
    }
    let mut tree = FileTree::new(tmp.path().to_path_buf());
    let area = Rect::new(0, 0, 30, 10);
    tree.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
    let y = tree.last_inner.y + 1;
    let drawn = tree.node_at_y(y).expect("a row is drawn there");
    let before = tree.scroll;
    tree.scroll_down(3);
    assert!(tree.scroll > before, "the wheel scrolled the rows");
    assert_eq!(
        tree.node_at_y(y),
        Some(drawn),
        "the row drawn there, not the one scrolled there"
    );

    // Folder collapsed above in the same burst: surviving row resolves to its
    // new index and collapsed children hit nothing.
    let tmp2 = TempDir::new().unwrap();
    fs::create_dir(tmp2.path().join("a")).unwrap();
    for name in [
        "a/a1.txt", "a/a2.txt", "a/a3.txt", "b1.txt", "b2.txt", "b3.txt", "b4.txt",
    ] {
        fs::write(tmp2.path().join(name), "").unwrap();
    }
    let mut tree2 = FileTree::new(tmp2.path().to_path_buf());
    let index_of = |t: &FileTree, name: &str| {
        let path = tmp2.path().join(name);
        t.nodes.iter().position(|n| n.path == path)
    };
    let folder = index_of(&tree2, "a").expect("folder a is listed");
    tree2.select(folder);
    tree2.expand_selected();
    let area2 = Rect::new(0, 0, 30, 12);
    tree2.draw(&ViewCx::default(), area2, &mut Buffer::empty(area2));
    let line_of = |t: &FileTree, name: &str| {
        let at = index_of(t, name).expect("drawn");
        (t.last_inner.y..t.last_inner.bottom())
            .find(|&line| t.node_at_y(line) == Some(at))
            .expect("on screen")
    };
    let (b1_y, a2_y) = (line_of(&tree2, "b1.txt"), line_of(&tree2, "a/a2.txt"));
    tree2.select(folder);
    tree2.collapse_selected();
    assert_eq!(
        tree2.node_at_y(b1_y),
        index_of(&tree2, "b1.txt"),
        "the file drawn there, where it is now, not b4.txt"
    );
    assert_eq!(tree2.node_at_y(a2_y), None, "a2.txt left with its folder");
}

/// #2751: a line the sticky band covers shows its pinned folder, never the
/// row under it. Once a key or click in the same burst closes the folder
/// away, a click there meets nothing, not the file the band hid.
#[test]
fn a_click_on_the_pinned_band_never_meets_the_row_under_it() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("outer/inner")).unwrap();
    for name in [
        "outer/inner/a.rs",
        "outer/inner/b.rs",
        "z1.txt",
        "z2.txt",
        "z3.txt",
        "z4.txt",
    ] {
        fs::write(root.join(name), "").unwrap();
    }
    let mut tree = FileTree::new(root.to_path_buf());
    tree.set_compact_folders(false);
    let index_of = |tree: &FileTree, name: &str| {
        let path = root.join(name);
        tree.nodes.iter().position(|n| n.path == path)
    };
    for dir in ["outer", "outer/inner"] {
        tree.selected = index_of(&tree, dir).expect("listed");
        tree.expand_selected();
    }
    tree.scroll = index_of(&tree, "outer/inner/a.rs").expect("listed");
    tree.selected = index_of(&tree, "z3.txt").expect("listed");
    let area = Rect::new(0, 0, 34, 8);
    tree.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
    let band = tree.sticky_rows_for_test();
    let inner = index_of(&tree, "outer/inner").expect("listed");
    let &(inner_y, _) = band
        .iter()
        .find(|&&(_, i)| i == inner)
        .expect("inner is pinned");
    for &(y, idx) in &band {
        assert_eq!(tree.sticky_row_at(y), Some(idx), "the pinned folder");
        assert_eq!(tree.node_at_y(y), None, "never the row under the band");
    }
    tree.selected = index_of(&tree, "outer").expect("listed");
    tree.collapse_selected();
    assert_eq!(tree.sticky_row_at(inner_y), None, "inner left with outer");
    assert_eq!(
        tree.node_at_y(inner_y),
        None,
        "not z1.txt, which the band hid on that line"
    );
}

/// Steady-state redraws of the Explorer allocate nothing (#2062): rows are
/// painted straight into the buffer and `DrawnRows` updates in place.
#[test]
fn redrawing_the_file_tree_makes_no_heap_allocations() {
    let (_tmp, mut tree) = deep_fixture();
    let area = Rect::new(0, 0, 32, 16);
    let mut buf = Buffer::empty(area);
    let cx = ViewCx {
        theme: crate::theme::Theme::default(),
        focused: true,
        pointer: None,
    };
    tree.draw(&cx, area, &mut buf);
    let ((), made) = crate::alloc_count::allocations_in(|| {
        buf.reset();
        tree.draw(&cx, area, &mut buf);
    });
    assert_eq!(
        made, 0,
        "steady-state FileTree::draw should make 0 heap allocations, made {made}"
    );
    let row_text = |buf: &Buffer, y: u16| -> String {
        (area.x..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    };
    assert!(
        (tree.last_inner.y..tree.last_inner.bottom()).any(|y| row_text(&buf, y).contains("f00.rs")),
        "expanded child files still render into the buffer"
    );
    let outer = tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("outer"))
        .unwrap();
    tree.select(outer);
    tree.collapse_selected();
    buf.reset();
    tree.draw(&cx, area, &mut buf);
    assert!(
        !(tree.last_inner.y..tree.last_inner.bottom())
            .any(|y| row_text(&buf, y).contains("f00.rs")),
        "collapsed children must not remain painted"
    );
}

#[cfg(unix)]
#[test]
fn explorer_lists_symlinked_dirs_as_expandable_marks_links_and_survives_cycles() {
    use std::os::unix::fs::symlink;
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("ws");
    let shared = outer.path().join("shared_lib");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("helpers.py"), "SHARED_MARKER = 1\n").unwrap();
    std::fs::write(root.join("target.txt"), "hello\n").unwrap();

    symlink(&shared, root.join("shared")).unwrap();
    symlink(root.join("target.txt"), root.join("link.txt")).unwrap();
    symlink(outer.path().join("nowhere"), root.join("broken.txt")).unwrap();
    // Single-child folder containing a symlink back to the root tests compact-folder cycle guard.
    std::fs::create_dir_all(root.join("nested")).unwrap();
    symlink(&root, root.join("nested").join("loop_back")).unwrap();

    let mut tree = FileTree::new(root.clone());
    let shared_idx = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("shared"))
        .expect("symlinked folder listed");
    assert!(
        tree.nodes[shared_idx].is_dir,
        "symlink to directory must be listed as a directory"
    );
    tree.select(shared_idx);
    tree.activate();
    assert!(tree.nodes[shared_idx].expanded);
    assert!(
        tree.nodes
            .iter()
            .any(|n| n.path == root.join("shared").join("helpers.py")),
        "expanding a symlinked folder lists its children"
    );

    let link_idx = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("link.txt"))
        .expect("symlinked file listed");
    assert!(!tree.nodes[link_idx].is_dir);

    let broken_idx = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("broken.txt"))
        .expect("dangling symlink listed");
    assert!(!tree.nodes[broken_idx].is_dir);
    assert_eq!(tree.nodes[broken_idx].symlink, Some(LinkState::Broken));

    // Expanding `nested` (whose sole child is a symlink loop) terminates cleanly.
    let nested_idx = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("nested"))
        .expect("nested listed");
    tree.select(nested_idx);
    tree.activate();
    assert!(tree.nodes[nested_idx].expanded);

    // Draw shows the link indicator glyph on symlink rows.
    let cx = ViewCx {
        theme: crate::theme::Theme::default(),
        focused: true,
        pointer: None,
    };
    let area = Rect::new(0, 0, 40, 20);
    let mut buf = Buffer::empty(area);
    tree.draw(&cx, area, &mut buf);
    let rendered: String = (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("shared \u{21aa}"),
        "symlinked folder row must show link indicator: {rendered}"
    );
    assert!(
        rendered.contains("broken.txt \u{21aa}"),
        "broken symlink row must show link indicator: {rendered}"
    );
}

#[cfg(unix)]
#[test]
fn deferred_symlinks_resolve_off_startup_and_resort_promoted_dirs() {
    use std::os::unix::fs::symlink;
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("ws");
    let shared = outer.path().join("shared_lib");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(root.join("alpha.txt"), "a\n").unwrap();
    symlink(&shared, root.join("z_shared")).unwrap();
    symlink(root.join("alpha.txt"), root.join("b_link.txt")).unwrap();
    symlink(outer.path().join("missing"), root.join("c_broken.txt")).unwrap();

    let mut tree = FileTree::new_deferred_symlinks(root.clone());
    let pending = tree.take_pending_symlinks();
    assert_eq!(pending.len(), 3);
    assert!(!tree.has_pending_symlinks());

    // Before background results land, symlink rows are marked Pending and not dirs.
    let shared_pos = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("z_shared"))
        .unwrap();
    assert!(!tree.nodes[shared_pos].is_dir);
    assert_eq!(tree.nodes[shared_pos].symlink, Some(LinkState::Pending));

    // Keep selection on `alpha.txt` across the promotion re-sort.
    let alpha_pos = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("alpha.txt"))
        .unwrap();
    tree.select(alpha_pos);

    let resolved: Vec<(PathBuf, Option<bool>)> = pending
        .into_iter()
        .map(|p| (p.clone(), std::fs::metadata(&p).ok().map(|m| m.is_dir())))
        .collect();
    assert!(tree.apply_symlink_targets(&resolved));

    // `z_shared` is promoted to a directory and sorted ahead of `alpha.txt`,
    // while selection follows `alpha.txt`.
    let new_shared_pos = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("z_shared"))
        .unwrap();
    let new_alpha_pos = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("alpha.txt"))
        .unwrap();
    assert!(tree.nodes[new_shared_pos].is_dir);
    assert_eq!(tree.nodes[new_shared_pos].symlink, Some(LinkState::Linked));
    assert!(new_shared_pos < new_alpha_pos);
    assert_eq!(tree.selected_path(), Some(root.join("alpha.txt").as_path()));

    let broken_pos = tree
        .nodes
        .iter()
        .position(|n| n.path == root.join("c_broken.txt"))
        .unwrap();
    assert!(!tree.nodes[broken_pos].is_dir);
    assert_eq!(tree.nodes[broken_pos].symlink, Some(LinkState::Broken));
}

//! The tree an extension's program shows of a file (#3095): which branches are
//! open, which row is selected, and what is on screen.

use std::collections::HashMap;

use crate::ext_proto::{Node, Tree};
use crate::markdown::ViewProgram;

/// The most nodes croft keeps: each move and each fold walks them.
const MAX_NODES: usize = 200_000;

/// A tree with no more nodes than this is shown whole at first; the branches of
/// a larger one start closed.
const OPEN_AT_FIRST: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeView {
    pub program: ViewProgram,
    nodes: Vec<Node>,
    /// Beside `nodes`: whether what is under it is hidden.
    closed: Vec<bool>,
    /// The nodes no closed branch hides, by their place in `nodes`.
    shown: Vec<usize>,
    /// The selected one and the first on screen, as places in `shown`.
    selected: usize,
    scroll: usize,
    /// The selection moved, so the next frame brings it on screen.
    follow: bool,
    /// Where the last frame put the rows: the first one's screen y, and how
    /// many there was room for.
    rows_top: u16,
    rows_visible: u16,
}

/// A row to draw.
pub struct Row<'a> {
    pub node: &'a Node,
    pub selected: bool,
    /// For a branch, whether it is open.
    pub open: Option<bool>,
}

impl TreeView {
    /// `tree` as `program` answered it, or why croft does not show it.
    pub fn new(program: ViewProgram, tree: Tree) -> Result<Self, String> {
        let mut nodes = tree.nodes;
        if nodes.len() > MAX_NODES {
            return Err(format!(
                "it answered with {} items, more than the {MAX_NODES} croft shows",
                nodes.len()
            ));
        }
        // A node can only be one deeper than the one before it.
        let mut deepest = 0;
        for node in &mut nodes {
            node.depth = node.depth.min(deepest);
            deepest = node.depth + 1;
        }
        let closed = vec![nodes.len() > OPEN_AT_FIRST; nodes.len()];
        let mut view = Self {
            program,
            nodes,
            closed,
            follow: true,
            ..Self::default()
        };
        view.show_open();
        Ok(view)
    }

    /// Keep the reader where they were in `before`, an earlier reading of the
    /// same file: the same branches open, the same node selected.
    pub fn stay_at(&mut self, before: &Self) {
        let known: HashMap<&str, bool> = (before.nodes.iter())
            .map(|n| n.id.as_str())
            .zip(before.closed.iter().copied())
            .collect();
        for (node, closed) in self.nodes.iter().zip(&mut self.closed) {
            if let Some(was) = known.get(node.id.as_str()) {
                *closed = *was;
            }
        }
        self.show_open();
        let there = before.selected_node().map(|n| n.id.as_str());
        self.selected = (self.shown.iter())
            .position(|&i| Some(self.nodes[i].id.as_str()) == there)
            .unwrap_or(before.selected)
            .min(self.shown.len().saturating_sub(1));
        self.scroll = before.scroll;
        // A reader who scrolled away from the selection stays there.
        let on_screen = before.scroll..before.scroll + usize::from(before.rows_visible);
        self.follow = before.follow || on_screen.contains(&before.selected);
        (self.rows_top, self.rows_visible) = (before.rows_top, before.rows_visible);
    }

    /// How many nodes there are, hidden ones too.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn has_files(&self) -> bool {
        self.nodes.iter().any(|n| n.file)
    }

    pub fn selected_node(&self) -> Option<&Node> {
        self.nodes.get(*self.shown.get(self.selected)?)
    }

    fn is_branch(&self, node: usize) -> bool {
        (self.nodes.get(node + 1)).is_some_and(|next| next.depth > self.nodes[node].depth)
    }

    /// Work out what is shown after a branch opened or closed.
    fn show_open(&mut self) {
        self.shown.clear();
        // Nodes deeper than this are under a closed branch.
        let mut limit = usize::MAX;
        for (i, node) in self.nodes.iter().enumerate() {
            if node.depth > limit {
                continue;
            }
            self.shown.push(i);
            limit = if self.closed[i] {
                node.depth
            } else {
                usize::MAX
            };
        }
    }

    /// Move the selection by `rows`.
    pub fn step(&mut self, rows: isize) {
        self.select(self.selected.saturating_add_signed(rows));
    }

    /// Select the row at `row`, or the last one.
    pub fn select(&mut self, row: usize) {
        self.selected = row.min(self.shown.len().saturating_sub(1));
        self.follow = true;
    }

    /// The rows a page has.
    pub fn page(&self) -> isize {
        self.rows_visible.max(1) as isize
    }

    /// Open or close the selected branch. False when it is not one.
    pub fn toggle(&mut self) -> bool {
        let Some(&node) = self.shown.get(self.selected) else {
            return false;
        };
        let branch = self.is_branch(node);
        if branch {
            self.set_closed(node, !self.closed[node]);
        }
        branch
    }

    fn set_closed(&mut self, node: usize, closed: bool) {
        self.closed[node] = closed;
        // Rows before this one stay, so the selection does too.
        self.show_open();
        self.follow = true;
    }

    /// Close the selected branch, or go to the one it is under.
    pub fn left(&mut self) {
        let Some(&node) = self.shown.get(self.selected) else {
            return;
        };
        if self.is_branch(node) && !self.closed[node] {
            self.set_closed(node, true);
            return;
        }
        let depth = self.nodes[node].depth;
        let above = &self.shown[..self.selected];
        if let Some(parent) = above.iter().rposition(|&i| self.nodes[i].depth < depth) {
            self.select(parent);
        }
    }

    /// Open the selected branch, or go to the first node under it.
    pub fn right(&mut self) {
        let Some(&node) = self.shown.get(self.selected) else {
            return;
        };
        if self.is_branch(node) {
            if self.closed[node] {
                self.set_closed(node, false);
            } else {
                self.step(1);
            }
        }
    }

    /// Scroll by `rows`, the selection staying where it is.
    pub fn scroll_by(&mut self, rows: isize) {
        let last = (self.shown.len()).saturating_sub(usize::from(self.rows_visible));
        self.scroll = self.scroll.saturating_add_signed(rows).min(last);
        self.follow = false;
    }

    /// Take the place the frame has for the rows: `rows` of them from `top`.
    pub fn lay_out(&mut self, top: u16, rows: u16) {
        (self.rows_top, self.rows_visible) = (top, rows);
        let rows = usize::from(rows);
        if rows == 0 {
            return;
        }
        if std::mem::take(&mut self.follow) {
            let first = (self.selected + 1).saturating_sub(rows);
            self.scroll = self.scroll.clamp(first, self.selected);
        }
        self.scroll = self.scroll.min(self.shown.len().saturating_sub(rows));
    }

    pub fn rows_on_screen(&self) -> impl Iterator<Item = Row<'_>> {
        let rows = usize::from(self.rows_visible);
        let shown = self.shown.iter().enumerate().skip(self.scroll).take(rows);
        shown.map(|(row, &i)| Row {
            node: &self.nodes[i],
            selected: row == self.selected,
            open: self.is_branch(i).then(|| !self.closed[i]),
        })
    }

    /// The row at the screen row `y`.
    pub fn row_at(&self, y: u16) -> Option<usize> {
        let below = y.checked_sub(self.rows_top)?;
        let row = self.scroll + usize::from(below);
        (below < self.rows_visible && row < self.shown.len()).then_some(row)
    }

    pub fn is_selected(&self, row: usize) -> bool {
        self.selected == row
    }
}

/// The name a node's file is given on disk: the last part of its label.
/// The program wrote the label, so it must not lead anywhere else.
pub fn file_name(label: &str) -> String {
    let last = label.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter(|c| !c.is_control()).collect();
    // Room for the 255 bytes a file name may have on every system.
    let mut end = name.len().min(200);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    match name[..end].trim() {
        "" | "." | ".." => String::from("file"),
        name => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(nodes: &[(&str, usize)]) -> Tree {
        let node = |&(id, depth): &(&str, usize)| Node {
            id: id.into(),
            label: id.into(),
            depth,
            ..Node::default()
        };
        let nodes = nodes.iter().map(node).collect();
        Tree { nodes }
    }

    fn view(nodes: &[(&str, usize)]) -> TreeView {
        let mut view = TreeView::new(ViewProgram::default(), tree(nodes)).unwrap();
        view.lay_out(5, 3);
        view
    }

    /// The rows on screen, the selected one in brackets.
    fn seen(view: &mut TreeView) -> String {
        view.lay_out(5, 3);
        let row = |r: Row| match r.selected {
            true => format!("[{}]", r.node.id),
            false => r.node.id.clone(),
        };
        view.rows_on_screen().map(row).collect::<Vec<_>>().join(" ")
    }

    const NODES: &[(&str, usize)] = &[("a", 0), ("a1", 1), ("a2", 1), ("a2x", 2), ("b", 0)];

    #[test]
    fn branches_open_and_close_around_the_selection() {
        let mut v = view(NODES);
        assert_eq!(seen(&mut v), "[a] a1 a2");
        v.step(3);
        assert_eq!(seen(&mut v), "a1 a2 [a2x]");
        assert!(!v.toggle(), "a leaf");
        v.left();
        v.left();
        assert_eq!(seen(&mut v), "a1 [a2] b", "closed");
        v.left();
        assert_eq!(seen(&mut v), "[a] a1 a2");
        v.right();
        assert_eq!(seen(&mut v), "a [a1] a2");
        v.left();
        assert!(v.toggle());
        assert_eq!(seen(&mut v), "[a] b");
        v.right();
        assert_eq!(seen(&mut v), "[a] a1 a2", "a2 is still closed under it");
        v.select(usize::MAX);
        assert_eq!(seen(&mut v), "a1 a2 [b]");
        assert_eq!((v.row_at(5), v.row_at(7)), (Some(1), Some(3)));
        assert_eq!((v.row_at(4), v.row_at(8)), (None, None));

        v.scroll_by(-9);
        assert_eq!(seen(&mut v), "a a1 a2", "the selection is left behind");
        v.scroll_by(9);
        assert_eq!(seen(&mut v), "a1 a2 [b]");
    }

    #[test]
    fn a_new_reading_keeps_the_place() {
        let mut v = view(NODES);
        v.step(2);
        v.toggle();
        let mut new = view(&[("0", 0), ("a", 0), ("a1", 1), ("a2", 1), ("a2x", 2)]);
        new.stay_at(&v);
        new.select(new.selected);
        assert_eq!(seen(&mut new), "a a1 [a2]", "a2x is hidden");

        let mut away = view(NODES);
        away.scroll_by(9);
        assert_eq!(seen(&mut away), "a2 a2x b", "the selection is above");
        let mut again = view(NODES);
        again.stay_at(&away);
        assert_eq!(seen(&mut again), "a2 a2x b");

        let mut gone = view(&[("z", 0)]);
        gone.stay_at(&v);
        assert_eq!(seen(&mut gone), "[z]");
        let mut none = view(&[]);
        none.stay_at(&v);
        none.right();
        none.step(1);
        assert!(!none.toggle() && none.selected_node().is_none());
        assert_eq!(seen(&mut none), "");
    }

    #[test]
    fn a_large_tree_starts_closed_and_a_huge_one_is_refused() {
        let many: Vec<_> = (0..300).map(|i| ("n", i)).collect();
        assert_eq!(seen(&mut view(&many)), "[n]");
        // Depths that skip a level are made to follow on.
        assert_eq!(view(&[("a", 3), ("b", 9)]).nodes[1].depth, 1);
        let huge = tree(&vec![("n", 0); MAX_NODES + 1]);
        assert!(TreeView::new(ViewProgram::default(), huge).is_err());
    }

    #[test]
    fn a_label_never_names_another_folder() {
        for (label, name) in [
            ("docs/a.txt", "a.txt"),
            ("..\\..\\a", "a"),
            ("/etc/passwd", "passwd"),
            ("..", "file"),
            ("a/", "file"),
            ("a\0\nb", "ab"),
        ] {
            assert_eq!(file_name(label), name);
        }
        assert!(file_name(&"é".repeat(300)).len() <= 200);
    }
}

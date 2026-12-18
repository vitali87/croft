//! The BREAKPOINTS list in the Run and Debug view: its rows, keeping it current, a click
//! on one, and removing a breakpoint from it.

use super::*;

/// The BREAKPOINTS section of the debug tree (#250): a header and one row per
/// breakpoint, or nothing when there are none.
pub(in crate::app) fn breakpoint_section_rows(
    items: &[crate::widgets::run_debug::BreakpointItem],
) -> Vec<crate::widgets::run_debug::DebugRow> {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    if items.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![DebugRow {
        indent: 0,
        kind: DebugRowKind::Header {
            title: String::from("BREAKPOINTS"),
        },
    }];
    rows.extend(items.iter().enumerate().map(|(index, item)| DebugRow {
        indent: 1,
        kind: DebugRowKind::Breakpoint {
            index,
            path: item.path.clone(),
            line: item.line,
        },
    }));
    rows
}

impl App {
    /// Every breakpoint for the BREAKPOINTS list (#250, #1049), by file then
    /// line, across open and closed tabs, with its condition or log message.
    pub(in crate::app) fn breakpoint_items(
        &self,
    ) -> Vec<crate::widgets::run_debug::BreakpointItem> {
        let all = self.all_breakpoints();
        let mut paths: Vec<&PathBuf> = all.keys().collect();
        paths.sort();
        let mut items = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            for bp in &all[path] {
                let detail = match (&bp.log_message, &bp.condition) {
                    (Some(msg), _) => Some(format!("log {msg}")),
                    (None, Some(cond)) => Some(format!("if {cond}")),
                    (None, None) => None,
                };
                items.push(crate::widgets::run_debug::BreakpointItem {
                    path: path.clone(),
                    line: bp.line,
                    label: format!("{name}:{}", bp.line),
                    detail,
                });
            }
        }
        items
    }

    /// Bring the panel's BREAKPOINTS list up to date, and the tree's section
    /// with it while a session is shown. A no-op when nothing changed.
    pub(in crate::app) fn sync_breakpoint_list(&mut self) {
        use crate::widgets::run_debug::DebugRowKind;
        let items = self.breakpoint_items();
        if items == self.run_debug.breakpoints {
            return;
        }
        let section = breakpoint_section_rows(&items);
        self.run_debug.breakpoints = items;
        if self.run_debug.debug_active {
            // Through `replace_rows`, so the keyboard's row stays on its own
            // breakpoint when one above it goes (#2748).
            let mut rows = self.run_debug.debug_rows.clone();
            if let Some(pos) = rows.iter().position(
                |r| matches!(&r.kind, DebugRowKind::Header { title } if title == "BREAKPOINTS"),
            ) {
                rows.truncate(pos);
            }
            rows.extend(section);
            self.run_debug.replace_rows(rows);
        }
    }

    /// A click in the BREAKPOINTS list: jump to the breakpoint, or remove it
    /// when the click landed on its `✕`.
    pub(in crate::app) fn breakpoint_list_click(&mut self, index: usize, remove: bool) {
        let Some(bp) = self.run_debug.breakpoints.get(index).cloned() else {
            return;
        };
        if remove {
            self.remove_breakpoint_at(&bp.path, bp.line);
        } else if let Err(e) = self.open_at(&bp.path, bp.line.saturating_sub(1), 0) {
            self.status = format!("Could not open {}: {e}", bp.path.display());
        }
        self.sync_breakpoint_list();
    }

    /// Remove the breakpoint at `path:line` (1-based) with its condition, hit
    /// count, or log message across every tab and closed storage, and push the
    /// file's breakpoints to every live session so it stops binding mid-run
    /// too, as F9 does (#1049).
    pub(in crate::app) fn remove_breakpoint_at(&mut self, path: &Path, line: usize) {
        self.settle_bookmarks();
        self.forget_line_breakpoint(path, line);
        if self
            .debug
            .temp_breakpoint
            .as_ref()
            .is_some_and(|(file, at)| file == path && *at == line)
        {
            self.debug.temp_breakpoint = None;
        }
        self.schedule_marks_save();
        self.resend_breakpoints(path);
        self.status = format!(
            "Breakpoint removed from {}:{line}",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
    }

    /// Remove every copy, including a temporary failure breakpoint that
    /// the user opened in a second tab while debugging.
    pub(super) fn forget_line_breakpoint(&mut self, path: &Path, line: usize) {
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            ed.remove_line_breakpoint(path, line);
        }
        if let Some(bps) = self.closed_breakpoints.get_mut(path) {
            bps.retain(|bp| bp.line != line);
            if bps.is_empty() {
                self.closed_breakpoints.remove(path);
            }
        }
    }
}

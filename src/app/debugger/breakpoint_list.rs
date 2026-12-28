//! The BREAKPOINTS list in the Run and Debug view: its rows, keeping it current, a click
//! on one, and removing a breakpoint from it.

use super::*;

/// The BREAKPOINTS section of the debug tree (#250, #975): a header, any
/// checkable exception-breakpoint filters, and one row per line breakpoint,
/// or nothing when both are empty.
pub(in crate::app) fn breakpoint_section_rows(
    exception_filters: &[crate::widgets::run_debug::ExceptionFilterItem],
    items: &[crate::widgets::run_debug::BreakpointItem],
) -> Vec<crate::widgets::run_debug::DebugRow> {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    if exception_filters.is_empty() && items.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![DebugRow {
        indent: 0,
        kind: DebugRowKind::Header {
            title: String::from("BREAKPOINTS"),
        },
    }];
    rows.extend(exception_filters.iter().map(|f| DebugRow {
        indent: 1,
        kind: DebugRowKind::ExceptionFilter {
            id: f.id.clone(),
            label: f.label.clone(),
            enabled: f.enabled,
        },
    }));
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
    /// Checkable exception-breakpoint filters for the BREAKPOINTS list (#975):
    /// the focused adapter's `exceptionBreakpointFilters` when a session has
    /// initialized, or the workspace's Raised/Uncaught preferences when idle.
    pub(in crate::app) fn exception_filter_items(
        &self,
    ) -> Vec<crate::widgets::run_debug::ExceptionFilterItem> {
        use crate::widgets::run_debug::ExceptionFilterItem;
        if let Some(session) = self.debug.sessions.focused()
            && session.belongs_to(self.roots.primary())
            && !session.capabilities.is_null()
        {
            return session
                .exception_filter_labels()
                .map(|(id, label)| ExceptionFilterItem {
                    enabled: session.has_exception_filter(id),
                    id: id.to_owned(),
                    label: label.to_owned(),
                })
                .collect();
        }
        // Only an idle view or a launch awaiting capabilities shows
        // workspace choices. A detached tree has no adapter to configure.
        if self.run_debug.debug_active && self.debug.sessions.is_empty() {
            return Vec::new();
        }
        vec![
            ExceptionFilterItem {
                id: String::from("raised"),
                label: String::from("Raised Exceptions"),
                enabled: self.debug.exception_prefs.raised.unwrap_or(false),
            },
            ExceptionFilterItem {
                id: String::from("uncaught"),
                label: String::from("Uncaught Exceptions"),
                enabled: self.debug.exception_prefs.uncaught.unwrap_or(true),
            },
        ]
    }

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
        let exc_items = self.exception_filter_items();
        let bp_changed = items != self.run_debug.breakpoints;
        let exc_changed = exc_items != self.run_debug.exception_filters;
        if !bp_changed && !exc_changed {
            return;
        }
        let section = breakpoint_section_rows(&exc_items, &items);
        self.run_debug.breakpoints = items;
        self.run_debug.exception_filters = exc_items;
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

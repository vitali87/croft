//! Files that only an extension's program can show (#3095): asking it as such a
//! file is opened, and offering the extension to someone who does not have it.
//!
//! The tab shows the file's bytes until the program has answered.

use std::path::Path;

use crate::app::App;
use crate::mcp::registry::{ContributedViewer, TABLE_VIEWER};
use crate::widgets::editor::{Editor, WantedState, WantedViewer};
use crate::widgets::input_prompt::{InputPrompt, InputPurpose};

impl App {
    /// See to the active tab when its file needs an extension. True when that
    /// changed something on screen.
    pub(super) fn see_to_wanted_viewer(&mut self) -> bool {
        let wanted = |tab: &Editor| (tab.wanted_viewer).filter(|w| w.state == WantedState::New);
        let Some(WantedViewer { ext_id, .. }) = wanted(&self.editor) else {
            return false;
        };
        // Another question is on screen, or the list of extensions is on its way.
        if self.input_prompt.is_some() {
            return false;
        }
        let Some(path) = self.editor.path.clone() else {
            return false;
        };
        let viewer = self.table_program_for(ext_id, &path);
        let installed = self.installed_extensions.contains(ext_id);
        let listed = installed || crate::mcp::registry_index::is_index_entry(ext_id);
        if viewer.is_none() && !listed && self.ext_index_refresh.is_some() {
            return false;
        }
        self.set_wanted_state(ext_id, &path, WantedState::Told);
        let name = self.status_path(&path);
        if let Some(viewer) = viewer {
            self.open_in_viewer(&viewer, &path);
        } else if installed {
            self.status = format!("{name}: turn on '{ext_id}' in the Extensions view to read it");
        } else if self.ext_adds.iter().any(|add| add.id == ext_id) {
            // It is asked once it is here.
        } else if !listed {
            self.status = format!(
                "{name} needs the extension '{ext_id}', which is not on offer here; showing its bytes"
            );
        } else if self.offered_viewers.insert(ext_id) {
            self.open_input_prompt(InputPrompt::confirm(
                InputPurpose::AddViewer {
                    id: ext_id.to_string(),
                },
                format!("{name} needs the extension '{ext_id}' to show what is in it. Add it?"),
                "Enter or Y to add · Esc or N to see its bytes",
            ));
        } else {
            self.status =
                format!("{name}: add '{ext_id}' in the Extensions view to see what is in it");
        }
        true
    }

    /// The program that shows `path` as tables: the extension `ext_id`'s, or that
    /// of another one that names such files.
    fn table_program_for(&self, ext_id: &str, path: &Path) -> Option<ContributedViewer> {
        let (dir, disabled) = (&self.config_dir, &self.disabled_extensions);
        let key = format!("{ext_id}/{TABLE_VIEWER}");
        crate::mcp::registry::viewer_by_id_in_dir(dir, disabled, &key)
            .or_else(|| crate::mcp::registry::viewer_for_path_in_dir(dir, disabled, path))
            .filter(|v| v.program.is_some() && v.id == TABLE_VIEWER)
    }

    fn set_wanted_state(&mut self, ext_id: &str, path: &Path, state: WantedState) {
        if self.editor.path.as_deref() == Some(path)
            && let Some(wanted) = &mut self.editor.wanted_viewer
            && wanted.ext_id == ext_id
        {
            wanted.state = state;
        }
    }

    /// The extension `id` was added or turned on: the tabs that need it ask it.
    pub(super) fn ask_wanted_viewer_again(&mut self, id: &str) {
        for tab in self.every_tab() {
            if let Some(wanted) = &mut tab.wanted_viewer
                && wanted.ext_id == id
            {
                wanted.state = WantedState::New;
            }
        }
    }

    /// Have the active tab wait for the answer to question `id` about `path`, if
    /// it shows that file's bytes for want of it. False when it does not.
    pub(super) fn wait_in_tab(&mut self, path: &Path, id: u64) -> bool {
        let waits = self.editor.path.as_deref() == Some(path);
        match &mut self.editor.wanted_viewer {
            Some(wanted) if waits => {
                wanted.state = WantedState::Asked(id);
                true
            }
            _ => false,
        }
    }

    /// The tabs that wait for the answer to question `id`, which was about `path`.
    pub(super) fn tabs_waiting_to_show(&mut self, id: u64, path: &Path) -> Vec<&mut Editor> {
        let waits = |tab: &&mut Editor| {
            tab.path.as_deref() == Some(path)
                && (tab.wanted_viewer).is_some_and(|w| w.state == WantedState::Asked(id))
        };
        self.every_tab().filter(waits).collect()
    }

    fn every_tab(&mut self) -> impl Iterator<Item = &mut Editor> {
        (self.editor_layout.all_groups_mut(&mut self.editor)).flat_map(|g| g.editors.iter_mut())
    }
}

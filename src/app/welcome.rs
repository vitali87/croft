use crate::release_notes::{Inline, ReleaseNote, release_notes};
use ratatui::layout::Rect;

/// One cached release note's wrapped lines for a given card inner width: each
/// wrapped line holds `(text, inline_kind)` runs, so steady-state welcome
/// frames neither re-parse Markdown nor re-wrap (#2062).
pub(super) struct CachedWelcomeNote {
    pub lines: Vec<Vec<(String, Inline)>>,
}

/// An action on the welcome screen's Start list (Croft Loch): a palette
/// command run as if picked from the palette, or the palette itself, which
/// is a key rather than a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartAction {
    Command(crate::widgets::command_palette::Command),
    CommandPalette,
    /// The keyboard help (F1), from the note under the list (#3302).
    Shortcuts,
}

/// Backing state for the welcome screen's "IN THIS RELEASE" panel. The
/// highlights are hand-curated data baked into the binary
/// ([`crate::release_notes::release_notes`]) - no network, no git log, no
/// background thread. The list is an accurate property of the build, so every
/// launch is free and the panel reflects exactly what this version ships.
pub struct WelcomeState {
    notes: Vec<ReleaseNote>,
    /// The Start list's rows painted on the last welcome frame, with the
    /// action each runs. Cleared at the start of every welcome render, so a
    /// click resolves against what is on screen (#103's invariant).
    start_rows: Vec<(Rect, StartAction)>,
    /// Cached wrapped + inline-styled note lines for the last card inner width.
    wrapped_cache: Option<(u16, Vec<CachedWelcomeNote>)>,
    /// Whether a terminal may take a shortcut first: not in croft's own window.
    pub(super) in_a_terminal: bool,
}

impl WelcomeState {
    pub fn new() -> Self {
        Self {
            notes: release_notes().to_vec(),
            start_rows: Vec::new(),
            wrapped_cache: None,
            in_a_terminal: !super::editor_tabs::in_own_window(),
        }
    }

    pub fn notes(&self) -> &[ReleaseNote] {
        &self.notes
    }

    pub fn has_recent_panel(&self) -> bool {
        !self.notes.is_empty()
    }

    /// Cached wrapped and inline-parsed note lines for `block_w`, built once
    /// per card width and reused without heap allocations on steady-state
    /// redraws (#2062).
    pub(super) fn wrapped_notes(
        &mut self,
        block_w: u16,
        build: impl Fn(&ReleaseNote, u16) -> Vec<Vec<(String, Inline)>>,
    ) -> &[CachedWelcomeNote] {
        let hit = self
            .wrapped_cache
            .as_ref()
            .is_some_and(|(w, _)| *w == block_w);
        if !hit {
            let built = self
                .notes
                .iter()
                .map(|note| CachedWelcomeNote {
                    lines: build(note, block_w),
                })
                .collect();
            self.wrapped_cache = Some((block_w, built));
        }
        &self.wrapped_cache.as_ref().unwrap().1
    }

    /// Forget the Start rows, before a frame paints them again.
    pub fn clear_start_rows(&mut self) {
        self.start_rows.clear();
    }

    /// Record a painted Start row and the action a click on it runs.
    pub fn push_start_row(&mut self, rect: Rect, action: StartAction) {
        self.start_rows.push((rect, action));
    }

    /// The Start rows painted on the last frame, top to bottom.
    #[cfg(test)]
    pub fn start_rows(&self) -> &[(Rect, StartAction)] {
        &self.start_rows
    }

    /// The Start action under the cell `(x, y)`, if a row is painted there.
    pub fn start_action_at(&self, x: u16, y: u16) -> Option<StartAction> {
        self.start_rows
            .iter()
            .find(|(r, _)| x >= r.x && x < r.x.saturating_add(r.width) && y == r.y)
            .map(|&(_, action)| action)
    }

    #[cfg(test)]
    pub fn set_test_notes(&mut self, notes: Vec<ReleaseNote>) {
        self.notes = notes;
        self.wrapped_cache = None;
    }
}

//! What a seated pilot tells the app.

/// What the pilot surfaces to the App, drained by `poll` once per tick.
#[derive(Debug)]
pub enum PairEvent {
    /// An anchored note landed: `row` is 0-based, computed against the
    /// replica at land time (later edits move it; re-read via
    /// [`PairHost::notes_snapshot`]).
    NoteAdded {
        file: String,
        row: usize,
        body: String,
    },
    /// A turn finished. `failed` carries claude's error text when the turn
    /// errored for a reason other than a cancel.
    TurnDone {
        cancelled: bool,
        failed: Option<String>,
    },
    /// Model prose outside fences, plus pilot and claude diagnostics.
    Commentary(String),
    /// The turn's reasoning (`reasoning_content` / thinking blocks), sent
    /// once when its stream ends; shown by **Navigator: Show Thinking**.
    Thinking(String),
    /// The claude child hung up: the conversation is gone and the host is
    /// unusable (the App surfaces this and drops the host; no auto-respawn,
    /// matching the LSP precedent).
    Died(String),
}

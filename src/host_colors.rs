//! Giving the host terminal its own colours back. The app does it on exit,
//! and `croft remote` when its connection drops.

/// Revert the iTerm2 session bg to the user's profile default. Emitted on
/// exit so the user's shell doesn't inherit croft's forced bg colour.
pub(crate) fn reset_session_bg_seq() -> String {
    String::from("\x1b]1337;SetColors=bg=default\x07")
}

/// Reset the host terminal's default foreground and background to its own
/// configuration (OSC 110/111), undoing the app's `host_colors_seq` on exit.
pub(crate) fn reset_host_colors_seq() -> &'static str {
    "\x1b]110\x07\x1b]111\x07"
}

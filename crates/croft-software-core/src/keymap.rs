//! User-defined key bindings, loaded from `~/.config/croft/keybindings.json`.
//!
//! croft's default chords are hand-wired in the app key router; this layer sits
//! *in front* of them so a VS Code refugee can carry their muscle memory over.
//! Each binding maps a chord or sequence (`"ctrl+shift+p"`, `"mod+k mod+x"`) to a
//! palette [`Command`] id (the stable snake_case name from
//! [`Command::id`](crate::command_registry::Command::id)). A bound chord
//! wins over the built-in handler for the same chord; an unbound chord falls
//! through untouched.
//!
//! JSON shape mirrors VS Code's `keybindings.json`:
//! ```json
//! [
//!   { "key": "cmd+,",        "command": "open_settings" },
//!   { "key": "ctrl+shift+p", "command": "quick_open" }
//! ]
//! ```
//!
//! The app only consults the keymap when the terminal pane is not focused and
//! the chord carries a real modifier (or is a function key), which keeps plain
//! typing and raw terminal control keys untouched. A chord row may add
//! `"when": "editor"` or `"when": "file_tree"` (#1436), VS Code's
//! `editorTextFocus` and `filesExplorerFocus`: it then fires only while that
//! pane has focus, and wins there over an unscoped row for the same chord.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::command_registry::Command;

/// A normalized key chord: a base key plus the four modifier flags. Both the
/// parsed config side and the live-event side run through [`Chord::normalize`]
/// so the two always compare on the same footing (letter case folded into an
/// explicit `SHIFT`, only the four real modifiers retained).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Chord {
    /// Fold a raw `(code, mods)` into the canonical form used for comparison:
    /// lower-case letters (with the uppercasing re-expressed as `SHIFT`) and
    /// only the CONTROL/ALT/SHIFT/SUPER bits kept.
    fn normalize(code: KeyCode, mods: KeyModifiers) -> Self {
        let mut m = mods
            & (KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SHIFT
                | KeyModifiers::SUPER);
        let code = match code {
            KeyCode::Char(c) if c.is_ascii_uppercase() => {
                m |= KeyModifiers::SHIFT;
                KeyCode::Char(c.to_ascii_lowercase())
            }
            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
            other => other,
        };
        Self { code, mods: m }
    }

    /// Build the chord an incoming event represents.
    pub fn from_event(key: KeyEvent) -> Self {
        Self::normalize(key.code, key.modifiers)
    }

    /// The built-in sequence prefix. Ctrl+K remains a single editing
    /// shortcut on macOS, where Cmd+K starts a sequence.
    pub fn is_leader(self) -> bool {
        self.code == KeyCode::Char('k')
            && (self.mods == KeyModifiers::SUPER
                || (!cfg!(target_os = "macos") && self.mods == KeyModifiers::CONTROL))
    }

    /// The iTerm2 `GlobalKeyMap` forwarder for this chord as `(key, csi_u_hex)`,
    /// or `None` when no forwarding is needed or the chord can't be encoded.
    ///
    /// macOS reserves Cmd for its menus, so only Super chords are swallowed
    /// before reaching croft; Ctrl/Alt/function chords already arrive, so those
    /// return `None`. Forwarding re-emits the chord as the same CSI-u sequence
    /// the built-in chords use, which crossterm decodes straight back into the
    /// `KeyEvent` the keymap matches. The encoding reproduces the hand-written
    /// forwarders in `iterm2.rs` byte-for-byte (asserted by a round-trip test).
    ///
    /// ponytail: only `Char` keys, and shift only with letters — a shifted
    /// non-letter's glyph (Shift+/ = ?) is keyboard-layout dependent. Cmd chords
    /// on named/function keys are niche; add them if a user needs one.
    pub fn iterm2_forwarder(self) -> Option<(String, String)> {
        if !self.mods.contains(KeyModifiers::SUPER) {
            return None;
        }
        let KeyCode::Char(c) = self.code else {
            return None;
        };
        let shift = self.mods.contains(KeyModifiers::SHIFT);
        if shift && !c.is_ascii_alphabetic() {
            return None;
        }
        let vk = mac_ansi_keycode(c)?;
        let codepoint = if shift {
            c.to_ascii_uppercase() as u32
        } else {
            c as u32
        };
        let mut mask = 0x10_0000u32; // Cmd
        let mut modbyte = 1u32 + 8; // CSI-u base (1) + Super (8)
        if shift {
            mask |= 0x2_0000;
            modbyte += 1;
        }
        if self.mods.contains(KeyModifiers::ALT) {
            mask |= 0x8_0000;
            modbyte += 2;
        }
        if self.mods.contains(KeyModifiers::CONTROL) {
            mask |= 0x4_0000;
            modbyte += 4;
        }
        Some((
            format!("0x{codepoint:x}-0x{mask:x}-0x{vk:x}"),
            csi_u_hex(codepoint, modbyte),
        ))
    }

    /// The Ghostty keybind trigger string for this chord (e.g. `"cmd+shift+p"`),
    /// or `None` under the same conditions as [`Self::iterm2_forwarder`]. Ghostty
    /// re-emits the chord via its `csi:` action using that forwarder's payload,
    /// so the two must gate identically.
    pub fn ghostty_trigger(self) -> Option<String> {
        if !self.mods.contains(KeyModifiers::SUPER) {
            return None;
        }
        let KeyCode::Char(c) = self.code else {
            return None;
        };
        if self.mods.contains(KeyModifiers::SHIFT) && !c.is_ascii_alphabetic() {
            return None;
        }
        let mut t = String::from("cmd");
        if self.mods.contains(KeyModifiers::CONTROL) {
            t.push_str("+ctrl");
        }
        if self.mods.contains(KeyModifiers::ALT) {
            t.push_str("+alt");
        }
        if self.mods.contains(KeyModifiers::SHIFT) {
            t.push_str("+shift");
        }
        t.push('+');
        t.push(c.to_ascii_lowercase());
        Some(t)
    }

    /// The config spelling [`Chord::parse`] reads back (#612): modifiers in a
    /// fixed order, then the key, e.g. `ctrl+alt+j`, `cmd+shift+p`, `f6`.
    pub fn to_config_string(self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.mods.contains(KeyModifiers::CONTROL) {
            parts.push(String::from("ctrl"));
        }
        if self.mods.contains(KeyModifiers::ALT) {
            parts.push(String::from("alt"));
        }
        if self.mods.contains(KeyModifiers::SHIFT) {
            parts.push(String::from("shift"));
        }
        if self.mods.contains(KeyModifiers::SUPER) {
            parts.push(String::from("cmd"));
        }
        parts.push(match self.code {
            KeyCode::F(n) => format!("f{n}"),
            KeyCode::Char(' ') => String::from("space"),
            KeyCode::Char(c) => c.to_ascii_lowercase().to_string(),
            KeyCode::Enter => String::from("enter"),
            KeyCode::Tab => String::from("tab"),
            KeyCode::Esc => String::from("esc"),
            KeyCode::Up => String::from("up"),
            KeyCode::Down => String::from("down"),
            KeyCode::Left => String::from("left"),
            KeyCode::Right => String::from("right"),
            KeyCode::Backspace => String::from("backspace"),
            KeyCode::Delete => String::from("delete"),
            KeyCode::Home => String::from("home"),
            KeyCode::End => String::from("end"),
            KeyCode::PageUp => String::from("pageup"),
            KeyCode::PageDown => String::from("pagedown"),
            KeyCode::Insert => String::from("insert"),
            other => format!("{other:?}").to_ascii_lowercase(),
        });
        parts.join("+")
    }

    /// Parse a config string like `"cmd+shift+p"`, `"ctrl+/"`, `"f2"`. Returns
    /// `None` on an unrecognized token so one bad line is skipped, not fatal.
    pub fn parse(s: &str) -> Option<Chord> {
        if s.trim().is_empty() {
            return None;
        }
        let mut mods = KeyModifiers::empty();
        let mut code: Option<KeyCode> = None;
        for raw in s.split('+') {
            let tok = raw.trim().to_ascii_lowercase();
            if tok.is_empty() {
                // A literal "+" key: the split produced an empty token because
                // the key itself is '+'. Treat it as the base key.
                code = Some(KeyCode::Char('+'));
                continue;
            }
            match tok.as_str() {
                "ctrl" | "control" => mods |= KeyModifiers::CONTROL,
                "alt" | "opt" | "option" => mods |= KeyModifiers::ALT,
                "shift" => mods |= KeyModifiers::SHIFT,
                "cmd" | "command" | "super" | "meta" | "win" => mods |= KeyModifiers::SUPER,
                // "mod" is the portable modifier: Cmd on macOS, Ctrl elsewhere,
                // so one config drives both the local Mac and remote Linux
                // builds (the golden rule: identical behavior on both).
                "mod" => {
                    if cfg!(target_os = "macos") {
                        mods |= KeyModifiers::SUPER;
                    } else {
                        mods |= KeyModifiers::CONTROL;
                    }
                }
                other => code = Some(parse_key(other)?),
            }
        }
        code.map(|c| Chord::normalize(c, mods))
    }
}

/// A single chord or a second key after the platform's Cmd+K leader.
/// Store the prefix separately so a sequence never captures plain typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub leader: Option<Chord>,
    pub key: Chord,
}

impl Shortcut {
    pub fn single(key: Chord) -> Self {
        Self { leader: None, key }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some((first, second)) = text.split_once(char::is_whitespace)
            && let Some(leader) = Chord::parse(first).filter(|c| c.is_leader())
        {
            return Some(Self {
                leader: Some(leader),
                key: Chord::parse(second)?,
            });
        }
        Chord::parse(text).map(Self::single)
    }

    fn hint(text: &str) -> Option<Self> {
        let text = crate::command_registry::platform_hint(text);
        let text = text.as_ref();
        if let Some((first, second)) = text.split_once(' ') {
            let leader = hint_chord(first).filter(|c| c.is_leader())?;
            return Some(Self {
                leader: Some(leader),
                key: hint_chord(second)?,
            });
        }
        hint_chord(text).map(Self::single)
    }

    pub fn to_config_string(self) -> String {
        let key = self.key.to_config_string();
        match self.leader {
            Some(first) => format!("{} {key}", first.to_config_string()),
            None => key,
        }
    }
}

/// The chord a built-in command's keybinding hint names (#1482), as this
/// platform spells it (`Cmd+/` is `Ctrl+/` off macOS). None for no hint, a
/// two-step chord (`Cmd+K A`) or a hint that only holds in one view
/// (`R in diff`).
pub fn hint_chord(hint: &str) -> Option<Chord> {
    let hint = crate::command_registry::platform_hint(hint);
    if hint.is_empty() || hint.contains(' ') {
        return None;
    }
    let spelled = hint
        .replace('\u{2191}', "up")
        .replace('\u{2193}', "down")
        .replace('\u{2190}', "left")
        .replace('\u{2192}', "right");
    Chord::parse(&spelled)
}

/// A config chord (`ctrl+alt+j`) as the palette spells shortcuts
/// (`Ctrl+Alt+J`, #1482).
pub fn display_chord(config: &str) -> String {
    if let Some((first, second)) = config.split_once(' ') {
        return format!("{} {}", display_chord(first), display_chord(second));
    }
    let mut tokens: Vec<&str> = config.split('+').collect();
    // `ctrl++`: the key itself is `+`.
    if config.ends_with("++") {
        tokens.truncate(tokens.len() - 2);
        tokens.push("+");
    }
    tokens
        .into_iter()
        .map(|t| match t {
            "ctrl" => String::from("Ctrl"),
            "alt" => String::from(if cfg!(target_os = "macos") {
                "Opt"
            } else {
                "Alt"
            }),
            "shift" => String::from("Shift"),
            "cmd" => String::from("Cmd"),
            "up" => String::from("\u{2191}"),
            "down" => String::from("\u{2193}"),
            "left" => String::from("\u{2190}"),
            "right" => String::from("\u{2192}"),
            other => {
                let mut chars = other.chars();
                chars
                    .next()
                    .map(|c| c.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Built-in commands routed by `App::handle_cmd_k_chord` for a `Cmd+K` /
/// `Ctrl+K` leader sequence (#938). Keeps conflict confirmation aligned with
/// the aliases the router actually accepts (for example `Cmd+K T` and
/// `Cmd+K Cmd+T` both open Color Theme, and `Cmd+K 0` / `Cmd+K Cmd+0` both
/// run Fold All).
fn builtin_cmd_k_owners(key: Chord) -> Vec<Command> {
    let plain = !key.mods.contains(KeyModifiers::ALT);
    let shifted = key.mods.contains(KeyModifiers::SHIFT);
    let cmd_held = key.mods.contains(KeyModifiers::SUPER)
        || (!cfg!(target_os = "macos") && key.mods.contains(KeyModifiers::CONTROL));
    let ctrl_or_super = key
        .mods
        .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL);
    match key.code {
        // Function-key sequences have no second-key aliases. Both accepted
        // leaders own the same unmodified function keys in the router.
        KeyCode::F(_) if key.mods.is_empty() => crate::command_registry::ALL_COMMANDS
            .iter()
            .copied()
            .filter(|cmd| {
                Shortcut::hint(cmd.keybinding_hint())
                    .is_some_and(|s| s.leader.is_some_and(Chord::is_leader) && s.key == key)
            })
            .collect(),
        KeyCode::Char('n') if plain && !shifted => vec![Command::NoteAdd],
        KeyCode::Char('c') if shifted && plain => vec![Command::GitShowCommitActions],
        KeyCode::Char('s') if shifted && plain => Vec::new(),
        KeyCode::Char('s') if cmd_held && !shifted => vec![Command::OpenKeyboardShortcuts],
        KeyCode::Char('f') if shifted && plain => vec![Command::OpenSearchEditor],
        KeyCode::Char('r') if shifted && plain => vec![Command::RerunSearchEditor],
        KeyCode::Char('g') if shifted && plain => vec![Command::ToggleInlineSuggestions],
        KeyCode::Char('e') if shifted && plain => vec![Command::RunCodeLens],
        KeyCode::Char('j') if shifted && plain && !cmd_held => vec![Command::OpenUserMenu],
        KeyCode::Char('u') if shifted && plain => vec![Command::ShowSupertypes],
        KeyCode::Char('d') if shifted && plain => vec![Command::ShowSubtypes],
        KeyCode::Char('t') if shifted && plain => Vec::new(),
        KeyCode::Char('m') if plain && cmd_held => vec![Command::ViewBookmarks],
        KeyCode::Char('b') if shifted && plain => vec![Command::ViewAllBookmarks],
        KeyCode::Char('w') if shifted && plain => vec![Command::ReopenClosedEditor],
        KeyCode::Char('n') if shifted && plain => Vec::new(),
        KeyCode::Char('t') if plain => vec![Command::ColorTheme],
        KeyCode::Char('a') if shifted && plain => vec![Command::GitShowSourceControlActions],
        KeyCode::Char('a') if plain => vec![Command::SessionParticipants],
        KeyCode::Char('l') if plain && !shifted && !cmd_held => vec![Command::DropToLocal],
        KeyCode::Char('x') if shifted && plain && cmd_held => vec![Command::UpdateExtensions],
        KeyCode::Char('x') if shifted && plain => vec![Command::CloseOtherEditors],
        KeyCode::Char('x') if plain => vec![Command::CollabCancelStream],
        KeyCode::Char('q') if cmd_held => vec![Command::GoToLastEditLocation],
        KeyCode::Char('q') if shifted && plain => vec![Command::SessionDetach],
        KeyCode::Char('q') if plain => vec![Command::AskNavigator],
        KeyCode::Char('y') if shifted && plain => vec![Command::CodeqlRunVariantPack],
        KeyCode::Char('y') if plain => vec![Command::YieldToNavigator],
        KeyCode::Char('\\' | '|') if shifted => vec![Command::SplitEditorInGroup],
        KeyCode::Char('\\') if plain => vec![Command::SplitEditorUp],
        KeyCode::Left if shifted && plain && !cmd_held => vec![Command::MoveEditorToLeftGroup],
        KeyCode::Right if shifted && plain && !cmd_held => vec![Command::MoveEditorToRightGroup],
        KeyCode::Up if shifted && plain && !cmd_held => vec![Command::MoveEditorToAboveGroup],
        KeyCode::Down if shifted && plain && !cmd_held => vec![Command::MoveEditorToBelowGroup],
        KeyCode::Up if !plain && !shifted => vec![Command::SplitEditorUp],
        KeyCode::Down if !plain && !shifted => vec![Command::SplitEditorDown],
        KeyCode::Left if !plain && !shifted => vec![Command::SplitEditorLeft],
        KeyCode::Right if !plain && !shifted => vec![Command::SplitEditor],
        KeyCode::Right if plain => vec![Command::CloseEditorsToTheRight],
        KeyCode::Char('s') if plain => Vec::new(),
        KeyCode::Char('c') if plain && cmd_held && !shifted => {
            vec![Command::CompareActiveFileWithClipboard]
        }
        KeyCode::Char('c') if plain => Vec::new(),
        KeyCode::Char('w') if plain => vec![Command::CloseAllEditors],
        KeyCode::Char('u') if plain && cmd_held && !shifted => {
            vec![Command::UndoLastRefactoring]
        }
        KeyCode::Char('u') if plain => vec![Command::CloseSavedEditors],
        KeyCode::Char('e') if plain => vec![Command::RevealActiveFileInExplorer],
        KeyCode::Char('h') if shifted && plain => vec![Command::ShowOutgoingCalls],
        KeyCode::Char('g') if plain => Vec::new(),
        KeyCode::Char('h') if plain => vec![Command::ShowIncomingCalls],
        KeyCode::Char('v') if shifted && plain => vec![Command::OpenAsSymbolTab],
        KeyCode::Char('p') if plain && shifted && cmd_held => {
            vec![Command::SelectPythonInterpreter]
        }
        KeyCode::Char('p') if shifted && plain => vec![Command::KeepEditor],
        KeyCode::Char('p') if plain => vec![Command::PinEditor, Command::UnpinEditor],
        KeyCode::Char('o') if plain && cmd_held && shifted => vec![Command::OpenFolder],
        KeyCode::Char('o') if plain && cmd_held => vec![Command::OpenFile],
        KeyCode::Char('o') if shifted => vec![Command::MoveEditorToNewWindow],
        KeyCode::Char('o') if plain => vec![Command::CopyEditorToNewWindow],
        KeyCode::Char('z') if plain && cmd_held && !shifted => {
            vec![Command::SearchUndoReplaceAll]
        }
        KeyCode::Char('z') if plain => vec![Command::ToggleZenMode],
        KeyCode::Char('v') if plain => {
            vec![Command::ToggleLiveRun, Command::OpenMarkdownPreviewToSide]
        }
        KeyCode::Char('f') if plain && ctrl_or_super => vec![Command::FormatSelection],
        KeyCode::Char('f') if plain => vec![Command::ToggleFormatOnSave],
        KeyCode::Char('k') if shifted && plain && !cmd_held => {
            vec![Command::ToggleMultiCursorPersist]
        }
        KeyCode::Char('k') if plain => vec![Command::TerminalClear],
        KeyCode::Char('r') if plain => vec![Command::TerminalRename],
        KeyCode::Char('m') if shifted && plain && !cmd_held => vec![Command::ToggleMinimapSide],
        KeyCode::Char('m') if plain => Vec::new(),
        KeyCode::Char('[') if plain => vec![Command::CollapseTerminalPane],
        KeyCode::Char(']') if plain => vec![Command::RestoreTerminalPanes],
        KeyCode::Char('d') if plain && cmd_held && !shifted => {
            vec![Command::CompareActiveFileWithSaved]
        }
        KeyCode::Char('d') if plain => vec![Command::TerminalOpenScrollback],
        KeyCode::Char('b') if plain => vec![Command::ShowTesting],
        KeyCode::Char('i') if plain && cmd_held && !shifted => vec![Command::ShowHover],
        KeyCode::Char('i') if shifted && plain => Vec::new(),
        KeyCode::Char('i') if plain => Vec::new(),
        KeyCode::Enter if shifted => vec![Command::DebugTestAtCursor],
        KeyCode::Enter => vec![Command::RunTestAtCursor],
        KeyCode::Char('0') if plain => vec![Command::FoldAll],
        KeyCode::Char('j') if plain => vec![Command::UnfoldAll],
        KeyCode::Char('l') if shifted && plain => vec![Command::NewWorktreeLane],
        KeyCode::Char('l') if plain => vec![Command::ToggleFold],
        KeyCode::Char('/') if plain => vec![Command::FoldAllComments],
        KeyCode::Char('8') if plain => vec![Command::FoldAllRegions],
        KeyCode::Char('9') if plain => vec![Command::UnfoldAllRegions],
        KeyCode::Char('1') if plain => vec![Command::FoldLevel1],
        KeyCode::Char('2') if plain => vec![Command::FoldLevel2],
        KeyCode::Char('3') if plain => vec![Command::FoldLevel3],
        KeyCode::Char('4') if plain => vec![Command::FoldLevel4],
        KeyCode::Char('5') if plain => vec![Command::FoldLevel5],
        KeyCode::Char('6') if plain => vec![Command::FoldLevel6],
        KeyCode::Char('7') if plain => vec![Command::FoldLevel7],
        _ => Vec::new(),
    }
}

/// The built-in commands whose own shortcut is `chord` (#1482).
pub fn builtin_commands_on(chord: Shortcut) -> Vec<Command> {
    if chord.leader.is_some_and(Chord::is_leader) {
        return builtin_cmd_k_owners(chord.key);
    }
    // Aliases that the editor accepts in addition to the command's
    // primary palette hint also need a warning when reassigned.
    let alias = if chord.leader.is_some() {
        None
    } else {
        let ctrl = KeyModifiers::CONTROL;
        let cmd = KeyModifiers::SUPER;
        let other = !cfg!(target_os = "macos");
        match (chord.key.code, chord.key.mods) {
            (KeyCode::Char('s'), m) if m == ctrl || m == cmd => Some(Command::SaveFile),
            (KeyCode::Char('a'), m) if m == cmd => Some(Command::SelectAll),
            (KeyCode::Char('e'), m) if other && m == ctrl => Some(Command::QuickOpen),
            (KeyCode::Char('y'), m) if other && m == ctrl => Some(Command::Redo),
            (KeyCode::Char('f'), m) if m == (ctrl | KeyModifiers::ALT) => {
                Some(Command::ReplaceInFile)
            }
            _ => None,
        }
    };
    crate::command_registry::ALL_COMMANDS
        .iter()
        .copied()
        .filter(|cmd| Some(*cmd) == alias || Shortcut::hint(cmd.keybinding_hint()) == Some(chord))
        .collect()
}

/// What prose calls the portable `mod` modifier [`Chord::parse`] resolves:
/// `Cmd` on macOS, `Ctrl` elsewhere. Text that tells a user which chord to
/// press (the `croft demo` captions, #863) names the key they actually
/// hold, not the Mac's everywhere.
pub fn mod_key_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

/// The CSI-u escape `ESC [ <codepoint> ; <modbyte> u` as the space-separated
/// hex-byte string iTerm2's "Send Hex Code" action wants (each decimal digit
/// becomes its ASCII byte).
fn csi_u_hex(codepoint: u32, modbyte: u32) -> String {
    let mut parts = vec![String::from("0x1b"), String::from("0x5b")];
    parts.extend(codepoint.to_string().bytes().map(|b| format!("0x{b:x}")));
    parts.push(String::from("0x3b"));
    parts.extend(modbyte.to_string().bytes().map(|b| format!("0x{b:x}")));
    parts.push(String::from("0x75"));
    parts.join(" ")
}

/// The macOS ANSI virtual key code (`kVK_ANSI_*` from Carbon HIToolbox) for a
/// US-layout character. iTerm2's `GlobalKeyMap` key is `codepoint-mask-vkcode`,
/// so a forwarder can't be built without this. `None` for a key not on the
/// table (skip its forwarder rather than emit a wrong one).
fn mac_ansi_keycode(c: char) -> Option<u32> {
    Some(match c.to_ascii_lowercase() {
        'a' => 0x00,
        'b' => 0x0b,
        'c' => 0x08,
        'd' => 0x02,
        'e' => 0x0e,
        'f' => 0x03,
        'g' => 0x05,
        'h' => 0x04,
        'i' => 0x22,
        'j' => 0x26,
        'k' => 0x28,
        'l' => 0x25,
        'm' => 0x2e,
        'n' => 0x2d,
        'o' => 0x1f,
        'p' => 0x23,
        'q' => 0x0c,
        'r' => 0x0f,
        's' => 0x01,
        't' => 0x11,
        'u' => 0x20,
        'v' => 0x09,
        'w' => 0x0d,
        'x' => 0x07,
        'y' => 0x10,
        'z' => 0x06,
        '0' => 0x1d,
        '1' => 0x12,
        '2' => 0x13,
        '3' => 0x14,
        '4' => 0x15,
        '5' => 0x17,
        '6' => 0x16,
        '7' => 0x1a,
        '8' => 0x1c,
        '9' => 0x19,
        '-' => 0x1b,
        '=' => 0x18,
        '[' => 0x21,
        ']' => 0x1e,
        '\\' => 0x2a,
        ';' => 0x29,
        '\'' => 0x27,
        ',' => 0x2b,
        '.' => 0x2f,
        '/' => 0x2c,
        '`' => 0x32,
        ' ' => 0x31,
        _ => return None,
    })
}

fn parse_key(tok: &str) -> Option<KeyCode> {
    if let Some(n) = tok.strip_prefix('f')
        && let Ok(num) = n.parse::<u8>()
        && (1..=24).contains(&num)
    {
        return Some(KeyCode::F(num));
    }
    Some(match tok {
        "enter" | "return" | "cr" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "esc" | "escape" => KeyCode::Esc,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "backspace" | "bs" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "insert" | "ins" => KeyCode::Insert,
        s => {
            let mut chars = s.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None; // multi-char token that is not a named key
            }
            KeyCode::Char(c)
        }
    })
}

/// A mouse gesture bindable in `keybindings.json` (#259).
///
/// Deliberately NOT expressed as a [`Chord`]: a chord is a `KeyCode` plus
/// modifiers, and a gesture has no key code. Keeping the two apart also keeps
/// gestures out of [`Keymap::chords`], which drives the iTerm2/Ghostty
/// forwarder pass — a terminal forwarder for a mouse gesture is meaningless.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureKind {
    Click,
    DoubleClick,
    MiddleClick,
    RightClick,
    WheelUp,
    WheelDown,
}

/// A gesture plus the modifiers held with it.
///
/// `cmd`/`super` parses but can never match: SGR mouse reporting carries no
/// Super bit, which is why croft's own go-to-definition rides Ctrl rather than
/// Cmd. Binding it produces a load warning instead of a binding that silently
/// never fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Gesture {
    pub kind: GestureKind,
    pub mods: KeyModifiers,
}

impl Gesture {
    /// Parse `"ctrl+click"`, `"middle_click"`, `"alt+wheel_up"`. Returns the
    /// gesture and, when the spelling parses but cannot ever match, a warning
    /// for the OUTPUT channel.
    /// `None` — not a gesture spelling; the caller should try it as a key
    /// chord. `Some((None, Some(reason)))` — a gesture croft understands but
    /// refuses to bind, with the reason. `Some((Some(g), warn))` — bind it.
    pub fn parse(s: &str) -> Option<(Option<Gesture>, Option<String>)> {
        let mut mods = KeyModifiers::NONE;
        let mut kind: Option<GestureKind> = None;
        let mut warn = None;
        let mut refused = false;
        for part in s.split('+') {
            let p = part.trim().to_ascii_lowercase();
            match p.as_str() {
                "ctrl" | "control" => mods |= KeyModifiers::CONTROL,
                "alt" | "opt" | "option" => mods |= KeyModifiers::ALT,
                "shift" => mods |= KeyModifiers::SHIFT,
                "cmd" | "command" | "super" | "meta" | "win" => {
                    // Warned AND refused: `gesture_for` masks Super off, so a
                    // bound entry could never be looked up, yet it would make
                    // `has_mouse_bindings()` true and let `cmd+click` dodge
                    // the reserved bare-click check by being a different key.
                    refused = true;
                    warn = Some(format!(
                        "{s}: terminals do not report Cmd/Super for mouse events, so this \
                         binding can never fire - use ctrl or alt instead"
                    ));
                }
                // `mod` is Cmd for KEYS on macOS, but no terminal reports Cmd
                // for mouse, so it resolves to Ctrl on every platform here
                // rather than becoming an unfirable binding.
                "mod" => mods |= KeyModifiers::CONTROL,
                other => {
                    let k = match other {
                        "click" => GestureKind::Click,
                        "double_click" => GestureKind::DoubleClick,
                        // Refused with its own reason. A bare `None` would
                        // fall through to `Chord::parse` and report "not a
                        // key chord or mouse gesture", which reads like a
                        // typo rather than a deliberate refusal.
                        "triple_click" => {
                            return Some((
                                None,
                                Some(String::from(
                                    "triple_click: croft's click tracker counts single and \
                                     double only, so a triple binding would fire on the second \
                                     click — refused",
                                )),
                            ));
                        }
                        "middle_click" => GestureKind::MiddleClick,
                        "right_click" => GestureKind::RightClick,
                        "wheel_up" => GestureKind::WheelUp,
                        "wheel_down" => GestureKind::WheelDown,
                        // An unknown token after a Cmd refusal keeps the
                        // refusal's reason ONLY if a gesture token has
                        // already been seen — `"cmd+double_click+bogus"` is
                        // a mouse row and deserves the Cmd explanation.
                        //
                        // `"cmd+j"` must NOT: Cmd is a real modifier for
                        // KEYS and only meaningless for mouse, so the row
                        // has to fall through to `Chord::parse` and bind as
                        // a chord. Refusing it here silently unbinds every
                        // user Cmd chord and breaks the iTerm2/Ghostty
                        // forwarders that read them back.
                        _ => {
                            return if refused && kind.is_some() {
                                Some((None, warn))
                            } else {
                                None
                            };
                        }
                    };
                    if kind.replace(k).is_some() {
                        return None;
                    }
                }
            }
        }
        // Checked BEFORE `kind?`: `"cmd"` or `"cmd+bogus"` has no gesture
        // token, so returning early here would drop the Cmd-is-unreportable
        // reason and fall through to a generic "not a key chord or mouse
        // gesture" — losing exactly the explanation this path exists for.
        if refused {
            return Some((None, warn));
        }
        let kind = kind?;
        Some((Some(Gesture { kind, mods }), warn))
    }

    /// True when this gesture would shadow primary selection. Binding these
    /// is refused at load: rebinding a bare click or drag in the editor or
    /// terminal leaves no way to place the caret or select text.
    pub fn is_reserved_in(&self, ctx: MouseContext) -> bool {
        self.mods.is_empty()
            // Click places the caret; DoubleClick selects a word. The
            // justification for reserving these names BOTH halves, and
            // `select_word_at` has exactly two production call sites (the
            // editor and terminal Down(Left) arms), both below the matched
            // dispatch's early return -- so a bound bare double-click removes
            // word-selection outright, with no way to get it back.
            && matches!(self.kind, GestureKind::Click | GestureKind::DoubleClick)
            && matches!(ctx, MouseContext::Editor | MouseContext::Terminal)
    }
}

/// Where a mouse binding applies. Omitted means the editor, which is where
/// nearly every gesture is wanted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MouseContext {
    #[default]
    Editor,
    Terminal,
    FileTree,
    TabStrip,
}

impl MouseContext {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "editor" => Self::Editor,
            "terminal" => Self::Terminal,
            "file_tree" | "filetree" => Self::FileTree,
            "tab_strip" | "tabstrip" => Self::TabStrip,
            _ => return None,
        })
    }
}

/// One `{ "key": ..., "command": ... }` row as written on disk. `when` scopes
/// a mouse binding to a region, and a key chord to the focused pane (#1436).
#[derive(Debug, Deserialize)]
struct Binding {
    key: String,
    command: String,
    #[serde(default)]
    when: Option<String>,
}

/// The resolved user keymap: a chord table into [`Command`], plus a separate
/// mouse-gesture table keyed by gesture AND context, since one gesture can be
/// bound differently per region.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    bindings: HashMap<Shortcut, Command>,
    /// Chords with a `when`: they fire only while that pane has focus.
    scoped: HashMap<(Shortcut, MouseContext), Command>,
    mouse: HashMap<(Gesture, MouseContext), Command>,
}

impl Keymap {
    /// Load and resolve `keybindings.json`, ignoring unparsable chords and
    /// unknown command ids (a typo skips that one line, never blocks startup).
    /// A missing file yields an empty keymap.
    /// [`load`](Self::load) without the reporting, for the one caller that
    /// needs the warnings itself: the reload path summarises them in the
    /// status line as well as the OUTPUT channel, and reporting here too
    /// would print each one twice.
    pub fn load_with_warnings(path: &Path) -> (Self, Vec<String>) {
        let Ok(json) = std::fs::read_to_string(path) else {
            return (Self::default(), Vec::new());
        };
        Self::resolve(&json)
    }

    /// Load and resolve `keybindings.json`, reporting every row that binds
    /// nothing to OUTPUT · Keybindings (a typo skips that one row, never
    /// blocks startup). A missing file yields an empty keymap.
    pub fn load(path: &Path) -> Self {
        let Ok(json) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let (map, warnings) = Self::resolve(&json);
        // Reported where every other refusal is reported, so a keybinding that
        // silently did nothing is findable in the same place the user already
        // looks (#315). Only on the real load path: `from_json` is also the
        // test and reload entry point, and neither should write to a global.
        for warning in warnings {
            crate::output::push(
                "Keybindings",
                crate::output::OutputLevel::Warn,
                &format!("{}: {warning}", path.display()),
            );
        }
        map
    }

    /// The keymap alone, discarding what [`resolve`](Self::resolve) had to say
    /// about the file. Test-only: the real load path reports those warnings
    /// rather than dropping them.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn from_json(json: &str) -> Self {
        let (map, _) = Self::resolve(json);
        map
    }

    /// [`from_json`](Self::from_json), also returning what it had to say about
    /// the file. Split so the reporting can be tested without reading a global
    /// output buffer, and so the loaders stay one-liners.
    ///
    /// A row that does not do what it says must say so (#315). The ways a row
    /// can fail to bind, all of them once silent: the file does not parse at
    /// all, the command id is not one croft has, the key spelling is neither
    /// chord nor gesture, the gesture is reserved in that context, or an
    /// earlier row already bound it. That last one keeps VS Code's semantics -
    /// a later row deliberately overrides an earlier one - so it reports the
    /// override rather than refusing it, on the mouse surface as well as the
    /// key one.
    pub fn resolve(json: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        // A malformed file is the worst of the silent cases and the likeliest:
        // this is hand-edited JSON with no schema. It is read as JSONC, as VS
        // Code reads it, so comments and trailing commas are fine (#1191);
        // anything else costs the user EVERY binding, so it is reported
        // rather than swallowed - an empty file legitimately means no
        // bindings, but a broken one means bindings the user wrote that
        // vanished, and the two must not look alike.
        let rows: Vec<Binding> = match serde_json::from_str(&crate::jsonc::strip_jsonc(json)) {
            Ok(rows) => rows,
            Err(e) => {
                warnings.push(format!(
                    "the file does not parse ({e}); NO keybindings were loaded from it"
                ));
                Vec::new()
            }
        };
        let mut bindings: HashMap<Shortcut, Command> = HashMap::new();
        let mut mouse: HashMap<(Gesture, MouseContext), Command> = HashMap::new();
        // What each binding was last claimed by, so an override can name the
        // row that lost as well as the one that won (#315). Kept per surface:
        // a chord and a gesture cannot collide with each other.
        let mut key_sources: HashMap<(Shortcut, Option<MouseContext>), String> = HashMap::new();
        let mut scoped: HashMap<(Shortcut, MouseContext), Command> = HashMap::new();
        let mut mouse_sources: HashMap<(Gesture, MouseContext), String> = HashMap::new();
        for row in rows {
            let Some(cmd) = Command::from_id(&row.command) else {
                warnings.push(format!(
                    "{}: unknown command id \"{}\"",
                    row.key, row.command
                ));
                continue;
            };
            // A gesture spelling wins over a chord spelling: `Gesture::parse`
            // only accepts the seven gesture names, so nothing a chord could
            // legitimately spell is captured here.
            if let Some((gesture, warn)) = Gesture::parse(&row.key) {
                if let Some(w) = warn {
                    warnings.push(w);
                }
                let Some(gesture) = gesture else {
                    continue;
                };
                let ctx = match row.when.as_deref() {
                    None => MouseContext::default(),
                    Some(w) => match MouseContext::parse(w) {
                        Some(c) => c,
                        None => {
                            warnings.push(format!("{}: unknown \"when\" context \"{w}\"", row.key));
                            continue;
                        }
                    },
                };
                if gesture.is_reserved_in(ctx) {
                    warnings.push(format!(
                        // Name the gesture that was actually refused and the
                        // one thing it does: saying "click ... caret or select
                        // text" for a refused double-click is the same
                        // prose-wider-than-predicate slip that let bare
                        // double-click through in the first place.
                        "{}: a bare {} is reserved in the {} - rebinding it would leave no \
                         way to {}",
                        row.key,
                        match gesture.kind {
                            GestureKind::DoubleClick => "double-click",
                            _ => "click",
                        },
                        match ctx {
                            MouseContext::Terminal => "terminal",
                            _ => "editor",
                        },
                        match gesture.kind {
                            GestureKind::DoubleClick => "select a word",
                            _ => "place the caret",
                        }
                    ));
                    continue;
                }
                // Same convention as the key path: the later row wins, and the
                // discarded one is named rather than vanishing.
                if let Some(previous) = mouse_sources.insert((gesture, ctx), row.command.clone()) {
                    warnings.push(format!(
                        "`{}` is bound more than once; the later row (`{}`) wins and the earlier one (`{}`) was discarded",
                        row.key, row.command, previous
                    ));
                }
                mouse.insert((gesture, ctx), cmd);
                continue;
            }
            match Shortcut::parse(&row.key) {
                Some(chord) if chord.leader.is_none() && chord.key.is_leader() => {
                    warnings.push(format!(
                        "{} starts a shortcut sequence. Supply its second key to bind {}.",
                        row.key, row.command
                    ));
                }
                Some(chord) => {
                    // A chord's `when` is a focused pane (#1436). Once
                    // ignored, so a row scoped to the editor fired from the
                    // Explorer too. The terminal and the tab strip are
                    // refused rather than accepted: the terminal's keys pass
                    // through raw to the shell, and the tab strip never
                    // holds focus, so either scope would bind nothing.
                    let ctx = match row.when.as_deref() {
                        None => None,
                        Some(w) => match MouseContext::parse(w) {
                            Some(c @ (MouseContext::Editor | MouseContext::FileTree)) => Some(c),
                            Some(_) => {
                                warnings.push(format!(
                                    "{}: \"when\": \"{w}\" never applies to a key chord (only \"editor\" and \"file_tree\" do); the row binding \"{}\" was skipped",
                                    row.key, row.command
                                ));
                                continue;
                            }
                            None => {
                                warnings
                                    .push(format!("{}: unknown \"when\" context \"{w}\"", row.key));
                                continue;
                            }
                        },
                    };
                    if let Some(previous) = key_sources.insert((chord, ctx), row.command.clone()) {
                        warnings.push(format!(
                            "`{}` is bound more than once; the later row (`{}`) wins and the earlier one (`{}`) was discarded",
                            row.key, row.command, previous
                        ));
                    }
                    match ctx {
                        None => {
                            bindings.insert(chord, cmd);
                        }
                        Some(ctx) => {
                            scoped.insert((chord, ctx), cmd);
                        }
                    }
                }
                None => warnings.push(format!(
                    "{}: not a key chord or mouse gesture; the row binding \"{}\" was skipped",
                    row.key, row.command
                )),
            }
        }
        (
            Self {
                bindings,
                scoped,
                mouse,
            },
            warnings,
        )
    }

    /// The command a mouse gesture is bound to in `ctx`, if any.
    pub fn command_for_mouse(&self, gesture: Gesture, ctx: MouseContext) -> Option<Command> {
        self.mouse.get(&(gesture, ctx)).copied()
    }

    /// True when no mouse gesture is bound, so `handle_mouse` can skip the
    /// lookup entirely on the common path.
    pub fn has_mouse_bindings(&self) -> bool {
        !self.mouse.is_empty()
    }

    /// Whether this single click is the FIRST HALF of a bound double-click in
    /// `ctx` — i.e. the user bound `ctrl+double_click` but not `ctrl+click`.
    ///
    /// Such a click matches nothing by construction, so it used to fall
    /// straight through to the built-in that owns the same modifier: the first
    /// half of every `ctrl+double_click` in the editor fired go-to-definition,
    /// and the binding was unusable for the one gesture it was written for.
    /// The dispatch consults this to swallow the prefix click instead.
    ///
    /// Deliberately narrow. It answers only for a `Click` whose double IS
    /// bound, so an ordinary Ctrl+click with no double bound anywhere still
    /// reaches the built-in exactly as before.
    pub fn is_double_click_prefix(&self, gesture: Gesture, ctx: MouseContext) -> bool {
        if !matches!(gesture.kind, GestureKind::Click) {
            return false;
        }
        let double = Gesture {
            kind: GestureKind::DoubleClick,
            mods: gesture.mods,
        };
        // A click with its OWN binding is not the first half of anything:
        // it has a command, and swallowing it would eat that command. The
        // sole caller cannot reach this case, but the doc above promises it
        // to every future one.
        self.mouse.contains_key(&(double, ctx)) && !self.mouse.contains_key(&(gesture, ctx))
    }

    /// No KEY chords bound. Mouse gestures are asked about separately via
    /// [`Self::has_mouse_bindings`], because the key path's caller uses this
    /// to skip its lookup and must not be affected by mouse rows.
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.scoped.is_empty()
    }

    /// Every bound chord, for the terminal-setup pass that installs forwarders.
    pub fn chords(&self) -> Vec<Chord> {
        let mut chords = Vec::new();
        for shortcut in self
            .bindings
            .keys()
            .chain(self.scoped.keys().map(|(shortcut, _)| shortcut))
        {
            for chord in shortcut.leader.into_iter().chain([shortcut.key]) {
                if !chords.contains(&chord) {
                    chords.push(chord);
                }
            }
        }
        chords
    }

    /// The command a live key event is bound to by an unscoped row, if any.
    /// Bare keys and modifier-less letters are never matched here (see the
    /// module note): the caller only asks for chords that carry a modifier or
    /// are function keys.
    pub fn command_for(&self, key: KeyEvent) -> Option<Command> {
        self.shortcut_command(Shortcut::single(Chord::from_event(key)), None)
    }

    /// The command a live key event is bound to while `ctx` has focus: a row
    /// scoped to `ctx` first, then an unscoped one (#1436). A row scoped to
    /// another pane never answers here.
    pub fn command_in(&self, key: KeyEvent, ctx: MouseContext) -> Option<Command> {
        self.shortcut_command(Shortcut::single(Chord::from_event(key)), Some(ctx))
    }

    /// Apply the same scope precedence to single keys and sequences.
    pub fn shortcut_command(&self, chord: Shortcut, ctx: Option<MouseContext>) -> Option<Command> {
        ctx.and_then(|ctx| self.scoped.get(&(chord, ctx)))
            .or_else(|| self.bindings.get(&chord))
            .copied()
    }

    /// All commands a global shortcut would displace. A scoped override
    /// stays in effect and is shown separately in the recorder.
    pub fn displaced(&self, shortcut: Shortcut, cmd: Command) -> Vec<Command> {
        let owners = match self.bindings.get(&shortcut) {
            Some(bound) => vec![*bound],
            None => builtin_commands_on(shortcut),
        };
        owners.into_iter().filter(|c| *c != cmd).collect()
    }

    pub fn scoped_owner(&self, shortcut: Shortcut, ctx: MouseContext) -> Option<Command> {
        self.scoped.get(&(shortcut, ctx)).copied()
    }

    /// Whether a user binding gives `cmd`'s built-in chord to another
    /// command (#1482): that chord no longer reaches `cmd`, so its hint
    /// must not be shown next to it.
    pub fn shadows_builtin(&self, cmd: Command) -> bool {
        if self.bindings.is_empty() {
            return false;
        }
        Shortcut::hint(cmd.keybinding_hint())
            .and_then(|chord| self.bindings.get(&chord))
            .is_some_and(|bound| *bound != cmd)
    }

    /// The user's chord for `cmd`, when `keybindings.json` binds one (#612).
    /// Several chords can name one command; the lowest-sorting spelling is
    /// returned so the display does not flicker between them.
    /// A chord scoped to one pane (#1436) is shown only when no unscoped
    /// chord names the command.
    pub fn chord_for(&self, cmd: Command) -> Option<String> {
        self.binding_for(cmd)
            .map(|(shortcut, _)| shortcut.to_config_string())
    }

    /// The exact entry shown in the picker, including its scope for reset.
    pub fn binding_for(&self, cmd: Command) -> Option<(Shortcut, Option<MouseContext>)> {
        self.bindings
            .iter()
            .filter(|(_, c)| **c == cmd)
            .map(|(&shortcut, _)| (shortcut, None))
            .chain(
                self.scoped
                    .iter()
                    .filter(|(_, c)| **c == cmd)
                    .map(|(&(shortcut, ctx), _)| (shortcut, Some(ctx))),
            )
            .min_by_key(|(shortcut, scope)| {
                (
                    scope.is_some(),
                    shortcut.to_config_string(),
                    *scope == Some(MouseContext::FileTree),
                )
            })
    }
}

/// Replace a global shortcut while preserving unrelated rows, including
/// mouse gestures and editor or file-tree overrides.
pub fn rebind_text(src: Option<&str>, command: &str, chord: &str) -> Option<String> {
    let shortcut = Shortcut::parse(chord)?;
    if shortcut.leader.is_none() && shortcut.key.is_leader() {
        return None;
    }
    let entry = serde_json::json!({"key":chord,"command":command});
    let Some(src) = src.filter(|s| !s.trim().is_empty()) else {
        return Some(serde_json::to_string_pretty(&[entry]).ok()? + "\n");
    };
    edit_bindings(
        src,
        |key, owner, scope| scope.is_none() && (owner == command || key == shortcut),
        Some(entry),
    )
}

/// Drop only the displayed user entry, letting the built-in command work
/// again. Other bindings of the same command remain available.
pub fn reset_text(
    src: &str,
    command: &str,
    shortcut: Shortcut,
    ctx: Option<MouseContext>,
) -> Option<String> {
    edit_bindings(
        src,
        |key, owner, scope| key == shortcut && owner == command && scope == ctx,
        None,
    )
}

fn edit_bindings(
    src: &str,
    remove: impl Fn(Shortcut, &str, Option<MouseContext>) -> bool,
    add: Option<serde_json::Value>,
) -> Option<String> {
    let mut rows: Vec<serde_json::Value> =
        serde_json::from_str(&crate::jsonc::strip_jsonc(src)).ok()?;
    let len = rows.len();
    rows.retain(|row| {
        let Some(key) = row
            .get("key")
            .and_then(|v| v.as_str())
            .and_then(Shortcut::parse)
        else {
            return true;
        };
        let Some(owner) = row.get("command").and_then(|v| v.as_str()) else {
            return true;
        };
        let scope = match row.get("when") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => match v.as_str().and_then(MouseContext::parse) {
                Some(c @ (MouseContext::Editor | MouseContext::FileTree)) => Some(c),
                _ => return true,
            },
        };
        !remove(key, owner, scope)
    });
    if let Some(new) = add {
        rows.push(new);
    } else if rows.len() == len {
        return None;
    }
    crate::jsonc_edit::update_array(src, &rows)
}

pub fn keybindings_path() -> PathBuf {
    crate::profiles::file("keybindings.json")
}

/// The starter file written on first "Open Keyboard Shortcuts (JSON)" so the
/// user lands on a working example rather than a blank buffer. Uses `mod` so the
/// same file behaves the same on macOS and Linux.
pub const TEMPLATE: &str = r#"// croft keyboard shortcuts. Rebind any palette command by its id.
// "mod" is Cmd on macOS, Ctrl on Linux. Modifiers: ctrl, alt/opt, shift, cmd/super, mod.
// Run "Preferences: Open Settings" to see command ids, or the command palette.
//
// In iTerm2, reserved Cmd chords must be forwarded first: run `croft setup-iterm2`.
// Ctrl / Alt / function-key bindings always reach croft.
[
  { "key": "mod+,", "command": "open_settings" }
]
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// keybindings.json the way VS Code users write it (#1191): a block
    /// comment and trailing commas.
    const JSONC_BINDINGS: &str = "/* mine */\n[\n  { \"key\": \"ctrl+alt+q\", \"command\": \"quick_open\" },\n  { \"key\": \"f7\", \"command\": \"toggle_word_wrap\", /* wrap */ },\n]\n";

    fn ev(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn chord_event(spec: &str) -> KeyEvent {
        let c = Chord::parse(spec).unwrap();
        KeyEvent::new(c.code, c.mods)
    }

    /// #612, #863: chords parse modifiers, named/function/literal-plus keys,
    /// platform `mod` (matching `mod_key_name`), fold uppercase events to
    /// Shift, reject junk tokens, and round-trip through `to_config_string`.
    #[test]
    fn chord_parsing_normalization_and_round_trip() {
        let mod_expected = if cfg!(target_os = "macos") {
            KeyModifiers::SUPER
        } else {
            KeyModifiers::CONTROL
        };
        let cases = [
            (
                "modifier stack",
                "ctrl+shift+p",
                ev(
                    KeyCode::Char('p'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                ),
            ),
            (
                "uppercase event folds to shift",
                "cmd+shift+p",
                ev(KeyCode::Char('P'), KeyModifiers::SUPER),
            ),
            (
                "function key",
                "f2",
                ev(KeyCode::F(2), KeyModifiers::empty()),
            ),
            (
                "named key",
                "cmd+enter",
                ev(KeyCode::Enter, KeyModifiers::SUPER),
            ),
            (
                "literal plus key",
                "ctrl++",
                ev(KeyCode::Char('+'), KeyModifiers::CONTROL),
            ),
            (
                "portable mod",
                "mod+s",
                ev(KeyCode::Char('s'), mod_expected),
            ),
        ];
        for (label, spec, event) in cases {
            assert_eq!(
                Chord::parse(spec),
                Some(Chord::from_event(event)),
                "{label}: {spec}"
            );
        }
        assert_eq!(
            Chord::parse(&format!("{}+s", mod_key_name())),
            Chord::parse("mod+s"),
            "mod_key_name must parse back to the same chord as `mod`"
        );
        for junk in ["ctrl+notakey", ""] {
            assert_eq!(Chord::parse(junk), None, "invalid chord: {junk:?}");
        }
        for spec in ["ctrl+alt+j", "cmd+shift+p", "f6", "alt+space", "ctrl+/"] {
            let chord = Chord::parse(spec).unwrap();
            assert_eq!(
                Chord::parse(&chord.to_config_string()),
                Some(chord),
                "round-trip: {spec}"
            );
        }
    }

    /// Generated iTerm2 forwarders match the hand-written `iterm2.rs` constants
    /// byte-for-byte and skip chords that need no forwarding or cannot encode.
    #[test]
    fn iterm2_forwarder_encodes_cmd_chords_and_skips_others() {
        let encoded = [
            (
                "cmd+f",
                "0x66-0x100000-0x3",
                Some("0x1b 0x5b 0x31 0x30 0x32 0x3b 0x39 0x75"),
            ),
            (
                "cmd+shift+p",
                "0x50-0x120000-0x23",
                Some("0x1b 0x5b 0x38 0x30 0x3b 0x31 0x30 0x75"),
            ),
            (
                "cmd+.",
                "0x2e-0x100000-0x2f",
                Some("0x1b 0x5b 0x34 0x36 0x3b 0x39 0x75"),
            ),
            (
                "cmd+shift+z",
                "0x5a-0x120000-0x6",
                Some("0x1b 0x5b 0x39 0x30 0x3b 0x31 0x30 0x75"),
            ),
            ("cmd+0", "0x30-0x100000-0x1d", None),
        ];
        for (spec, want_key, want_hex) in encoded {
            let (k, h) = Chord::parse(spec)
                .unwrap()
                .iterm2_forwarder()
                .unwrap_or_else(|| panic!("{spec} should encode"));
            assert_eq!(k, want_key, "{spec} key");
            if let Some(hex) = want_hex {
                assert_eq!(h, hex, "{spec} hex");
            }
        }
        for skipped in ["ctrl+alt+g", "f2", "cmd+shift+/", "cmd+enter"] {
            assert_eq!(
                Chord::parse(skipped).unwrap().iterm2_forwarder(),
                None,
                "{skipped} should not forward"
            );
        }
    }

    /// #1482: built-in hints parse into platform chords, leader/view hints
    /// yield `None`, and `display_chord` renders palette shortcut spelling.
    #[test]
    fn hint_chord_builtin_lookup_and_display_chord() {
        let m = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        let a = if cfg!(target_os = "macos") {
            "opt"
        } else {
            "alt"
        };
        let alt_display = if cfg!(target_os = "macos") {
            "Opt"
        } else {
            "Alt"
        };

        assert_eq!(hint_chord("Cmd+/"), Chord::parse(&format!("{m}+/")));
        assert_eq!(hint_chord("Alt+\u{2191}"), Chord::parse("alt+up"));
        assert_eq!(
            hint_chord("Cmd+Opt+Shift+U"),
            Chord::parse(&format!("{m}+{a}+shift+u"))
        );
        assert_eq!(hint_chord("F12"), Chord::parse("f12"));
        for none_hint in ["Cmd+K A", "R in diff", ""] {
            assert_eq!(hint_chord(none_hint), None, "hint: {none_hint:?}");
        }

        let slash = Chord::parse(&format!("{m}+/")).unwrap();
        assert_eq!(
            builtin_commands_on(Shortcut::single(slash)),
            vec![Command::ToggleLineComment]
        );
        assert!(
            builtin_commands_on(Shortcut::single(Chord::parse("ctrl+alt+j").unwrap())).is_empty()
        );

        for (config, expected) in [
            ("ctrl+alt+j", format!("Ctrl+{alt_display}+J")),
            ("cmd+shift+p", String::from("Cmd+Shift+P")),
            ("ctrl++", String::from("Ctrl++")),
            ("f8", String::from("F8")),
            ("alt+up", format!("{alt_display}+\u{2191}")),
        ] {
            assert_eq!(display_chord(config), expected, "display: {config}");
        }
    }

    /// #259: mouse gestures parse modifiers (`mod` always resolves to Ctrl),
    /// reject non-gestures, and refuse `triple_click` / `cmd+click` with reasons.
    #[test]
    fn gesture_parsing_modifiers_and_refusals() {
        let valid = [
            ("ctrl+click", GestureKind::Click, KeyModifiers::CONTROL),
            ("middle_click", GestureKind::MiddleClick, KeyModifiers::NONE),
            (
                "alt+shift+wheel_up",
                GestureKind::WheelUp,
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            ),
            ("mod+click", GestureKind::Click, KeyModifiers::CONTROL),
        ];
        for (spec, kind, mods) in valid {
            let (g, warn) = Gesture::parse(spec).unwrap_or_else(|| panic!("{spec} should parse"));
            let g = g.unwrap_or_else(|| panic!("{spec} should bind"));
            assert_eq!(g, Gesture { kind, mods }, "{spec}");
            assert!(warn.is_none(), "{spec}: unexpected warning {warn:?}");
        }

        for non_gesture in ["ctrl+f", "click+wheel_up"] {
            assert!(
                Gesture::parse(non_gesture).is_none(),
                "{non_gesture} is not a valid gesture"
            );
        }

        for (spec, expected_reason) in [
            ("triple_click", "second click"),
            ("cmd+click", "can never fire"),
        ] {
            let (g, warn) = Gesture::parse(spec).unwrap_or_else(|| panic!("{spec} is recognised"));
            assert!(g.is_none(), "{spec} must be refused, not bound");
            let warn = warn.unwrap_or_else(|| panic!("{spec} must include a reason"));
            assert!(
                warn.contains(expected_reason),
                "{spec}: expected {expected_reason:?} in {warn:?}"
            );
        }
    }

    /// #259: bare clicks and double-clicks are reserved in editor/terminal
    /// (but allowed modified or in `file_tree`), one gesture binds per context,
    /// and mouse-only rows leave the keymap `is_empty`.
    #[test]
    fn mouse_reserved_gestures_and_context_dispatch() {
        for ctx in [MouseContext::Editor, MouseContext::Terminal] {
            for kind in [GestureKind::Click, GestureKind::DoubleClick] {
                let bare = Gesture {
                    kind,
                    mods: KeyModifiers::NONE,
                };
                assert!(
                    bare.is_reserved_in(ctx),
                    "bare {kind:?} must be reserved in {ctx:?}"
                );
            }
        }
        let modified_double = Gesture {
            kind: GestureKind::DoubleClick,
            mods: KeyModifiers::CONTROL,
        };
        assert!(
            !modified_double.is_reserved_in(MouseContext::Editor),
            "only the bare double-click is reserved"
        );

        let (km, warnings) = Keymap::resolve(
            r#"[{"key": "click", "command": "save_file"},
                {"key": "click", "command": "save_file", "when": "terminal"},
                {"key": "double_click", "command": "toggle_word_wrap", "when": "editor"},
                {"key": "click", "command": "save_file", "when": "file_tree"}]"#,
        );
        assert_eq!(
            warnings.len(),
            3,
            "all three reserved rows warn: {warnings:?}"
        );
        assert!(
            warnings.iter().all(|w| w.contains("reserved")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("double_click")),
            "{warnings:?}"
        );
        let bare_double = Gesture {
            kind: GestureKind::DoubleClick,
            mods: KeyModifiers::NONE,
        };
        assert!(
            km.command_for_mouse(bare_double, MouseContext::Editor)
                .is_none()
        );
        let bare_click = Gesture::parse("click").unwrap().0.unwrap();
        assert!(
            km.command_for_mouse(bare_click, MouseContext::FileTree)
                .is_some(),
            "file-tree bare click survives"
        );

        let (ctx_km, ctx_warnings) = Keymap::resolve(
            r#"[{"key": "ctrl+click", "command": "save_file", "when": "editor"},
                {"key": "ctrl+click", "command": "quick_open", "when": "file_tree"}]"#,
        );
        assert!(ctx_warnings.is_empty(), "{ctx_warnings:?}");
        assert!(
            ctx_km.is_empty(),
            "mouse rows do not make key map non-empty"
        );
        assert!(ctx_km.has_mouse_bindings());
        let g = Gesture::parse("ctrl+click").unwrap().0.unwrap();
        assert_eq!(
            ctx_km
                .command_for_mouse(g, MouseContext::Editor)
                .map(Command::id),
            Some("save_file")
        );
        assert_eq!(
            ctx_km
                .command_for_mouse(g, MouseContext::FileTree)
                .map(Command::id),
            Some("quick_open")
        );
        assert!(
            ctx_km
                .command_for_mouse(g, MouseContext::Terminal)
                .is_none()
        );
    }

    /// #259: a single click is a double-click prefix only when the double is
    /// bound and the single click itself is not.
    #[test]
    fn a_bound_single_click_is_not_a_double_click_prefix() {
        let both = Keymap::from_json(
            r#"[{"key": "ctrl+click", "command": "quick_open", "when": "editor"},
                 {"key": "ctrl+double_click", "command": "toggle_word_wrap", "when": "editor"}]"#,
        );
        let click = Gesture {
            kind: GestureKind::Click,
            mods: KeyModifiers::CONTROL,
        };
        assert!(
            both.command_for_mouse(click, MouseContext::Editor)
                .is_some()
        );
        assert!(
            !both.is_double_click_prefix(click, MouseContext::Editor),
            "bound single click must not be swallowed as a prefix"
        );

        let double_only = Keymap::from_json(
            r#"[{"key": "ctrl+double_click", "command": "toggle_word_wrap", "when": "editor"}]"#,
        );
        assert!(
            double_only
                .command_for_mouse(click, MouseContext::Editor)
                .is_none()
        );
        assert!(
            double_only.is_double_click_prefix(click, MouseContext::Editor),
            "unbound single click with bound double IS a prefix"
        );
    }

    /// #1191: JSONC comments/trailing commas and `TEMPLATE` load cleanly;
    /// missing or empty files stay silent while malformed JSON warns once.
    #[test]
    fn keymap_loading_jsonc_template_and_malformed_files() {
        let (map, warnings) = Keymap::resolve(JSONC_BINDINGS);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            map.command_for(chord_event("ctrl+alt+q")),
            Some(Command::QuickOpen)
        );
        assert_eq!(
            map.command_for(chord_event("f7")),
            Some(Command::ToggleWordWrap)
        );

        let stripped = crate::jsonc::strip_jsonc(
            "// lead\n[{ \"key\": \"a//b\", \"command\": \"x\" }] // trailing",
        );
        assert!(!stripped.contains("lead") && !stripped.contains("trailing"));
        assert!(stripped.contains("a//b"), "// inside a string must survive");

        let (tpl, tpl_warnings) = Keymap::resolve(TEMPLATE);
        assert!(tpl_warnings.is_empty(), "{tpl_warnings:?}");
        let mod_bit = if cfg!(target_os = "macos") {
            KeyModifiers::SUPER
        } else {
            KeyModifiers::CONTROL
        };
        assert_eq!(
            tpl.command_for(ev(KeyCode::Char(','), mod_bit)),
            Some(Command::OpenSettings)
        );

        assert!(Keymap::from_json("").is_empty());
        assert!(Keymap::from_json("not json").is_empty());
        assert!(Keymap::load(Path::new("/no/such/keybindings.json")).is_empty());

        let (empty, empty_warnings) = Keymap::resolve("[]");
        assert!(empty.is_empty());
        assert!(empty_warnings.is_empty(), "{empty_warnings:?}");

        let broken = r#"[
            { "key": "cmd+1", "command": "save_file" }
            { "key": "cmd+2", "command": "save_file" }
        ]"#;
        let (bad_map, bad_warnings) = Keymap::resolve(broken);
        assert!(bad_map.is_empty());
        assert_eq!(bad_warnings.len(), 1, "{bad_warnings:?}");
        assert!(
            bad_warnings[0].contains("does not parse")
                && bad_warnings[0].contains("NO keybindings"),
            "{bad_warnings:?}"
        );
    }

    /// #315: valid rows bind while bad rows (unknown command, invalid `when`,
    /// unparseable chord) and duplicate overrides each report clear warnings.
    #[test]
    fn keymap_resolve_warnings_for_bad_rows_and_duplicates() {
        let json = r#"[
            { "key": "cmd+,", "command": "open_settings" },
            { "key": "ctrl+shift+p", "command": "quick_open" },
            { "key": "cmd+shift+not-a-key", "command": "save_file" },
            { "key": "cmd+2", "command": "definitely_not_a_command" },
            { "key": "ctrl+click", "command": "no_such_command" },
            { "key": "ctrl+click", "command": "save_file", "when": "nowhere" },
            { "key": "not-a-thing", "command": "save_file" }
        ]"#;
        let (km, warnings) = Keymap::resolve(json);
        assert_eq!(
            km.command_for(ev(KeyCode::Char(','), KeyModifiers::SUPER)),
            Some(Command::OpenSettings)
        );
        assert_eq!(
            km.command_for(ev(
                KeyCode::Char('p'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )),
            Some(Command::QuickOpen)
        );
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        assert!(
            warnings[0].contains("cmd+shift+not-a-key") && warnings[0].contains("save_file"),
            "{warnings:?}"
        );
        assert!(
            warnings[1].contains("definitely_not_a_command") && warnings[1].contains("cmd+2"),
            "{warnings:?}"
        );
        assert!(warnings[2].contains("unknown command id"), "{warnings:?}");
        assert!(warnings[3].contains("when"), "{warnings:?}");
        assert!(
            warnings[4].contains("not a key chord or mouse gesture"),
            "{warnings:?}"
        );

        let dup_json = r#"[
            { "key": "cmd+1", "command": "save_file" },
            { "key": "cmd+1", "command": "close_editor" }
        ]"#;
        let (dup_map, dup_warnings) = Keymap::resolve(dup_json);
        assert_eq!(
            dup_map.command_for(ev(KeyCode::Char('1'), KeyModifiers::SUPER)),
            Some(Command::CloseEditor),
            "later row wins"
        );
        assert_eq!(dup_warnings.len(), 1, "{dup_warnings:?}");
        let w = &dup_warnings[0];
        assert!(
            w.contains("cmd+1") && w.contains("close_editor") && w.contains("save_file"),
            "duplicate warning must name chord, winner, and discarded command: {w}"
        );
    }

    /// #1436: chord `when` scopes apply per pane without override warnings,
    /// deduplicate forwarder chords, and refuse `terminal`/`tab_strip`/unknown.
    #[test]
    fn scoped_chord_when_contexts_and_refusals() {
        let (bad, warnings) = Keymap::resolve(
            r#"[{"key": "ctrl+n", "command": "new_terminal", "when": "terminal"},
                {"key": "ctrl+alt+n", "command": "new_terminal", "when": "tab_strip"},
                {"key": "ctrl+alt+m", "command": "new_terminal", "when": "nowhere"}]"#,
        );
        assert!(bad.is_empty(), "none of the refused rows should bind");
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings[0].contains("ctrl+n") && warnings[0].contains("never applies to a key chord"),
            "{warnings:?}"
        );
        assert!(
            warnings[1].contains("never applies to a key chord"),
            "{warnings:?}"
        );
        assert!(
            warnings[2].contains("unknown \"when\" context"),
            "{warnings:?}"
        );

        let (km, ok_warnings) = Keymap::resolve(
            r#"[{"key": "ctrl+alt+j", "command": "quick_open"},
                {"key": "ctrl+alt+j", "command": "join_lines", "when": "editor"},
                {"key": "ctrl+alt+j", "command": "save_file", "when": "file_tree"}]"#,
        );
        assert!(ok_warnings.is_empty(), "{ok_warnings:?}");
        assert_eq!(km.chords().len(), 1);
        assert!(!km.is_empty());
        let key = chord_event("ctrl+alt+j");
        assert_eq!(
            km.command_in(key, MouseContext::Editor),
            Some(Command::JoinLines)
        );
        assert_eq!(
            km.command_in(key, MouseContext::FileTree),
            Some(Command::SaveFile)
        );
        assert_eq!(
            km.command_in(key, MouseContext::TabStrip),
            Some(Command::QuickOpen)
        );
    }

    #[test]
    fn editor_aliases_are_named_when_reassigned() {
        if cfg!(target_os = "macos") {
            assert_eq!(
                builtin_commands_on(Shortcut::parse("ctrl+t").unwrap()),
                [Command::TransposeCharacters]
            );
            return;
        }
        for (key, cmd) in [
            ("ctrl+a", Command::SelectAll),
            ("ctrl+y", Command::Redo),
            ("ctrl+e", Command::QuickOpen),
            ("ctrl+h", Command::ReplaceInFile),
            ("ctrl+alt+f", Command::ReplaceInFile),
            ("ctrl+t", Command::GoToWorkspaceSymbol),
            ("alt+t", Command::TransposeCharacters),
        ] {
            assert_eq!(
                builtin_commands_on(Shortcut::parse(key).unwrap()),
                [cmd],
                "{key}"
            );
        }
    }

    #[test]
    fn browser_function_keys_require_an_unmodified_second_key() {
        for (number, expected) in [
            (2, Command::PreviewDoctor),
            (3, Command::GitCompareImage),
            (6, Command::BrowserOpen),
            (8, Command::SheetChart),
            (10, Command::BrowserSnapshot),
            (12, Command::BrowserConsole),
        ] {
            for leader in ["cmd", "ctrl"] {
                if leader == "ctrl" && cfg!(target_os = "macos") {
                    continue;
                }
                let resolve = |modifier: &str| {
                    builtin_commands_on(
                        Shortcut::parse(&format!("{leader}+k {modifier}f{number}")).unwrap(),
                    )
                };
                assert_eq!(resolve(""), [expected]);
                for extra in ["shift+", "cmd+", "ctrl+", "alt+"] {
                    assert!(resolve(extra).is_empty(), "{leader}+k {extra}f{number}");
                }
            }
        }
    }

    /// Single-key overrides, scoped sequences, built-ins and gestures
    /// can coexist in one JSONC file without swallowing the leader.
    #[test]
    fn sequence_scope_conflicts_and_reset_preserve_unrelated_rows() {
        let prefix = mod_key_name().to_lowercase();
        let chord = Shortcut::parse(&format!("{prefix}+k {prefix}+s")).unwrap();
        assert_eq!(builtin_commands_on(chord), [Command::OpenKeyboardShortcuts]);
        for save in ["cmd+s", "ctrl+s"] {
            assert!(
                builtin_commands_on(Shortcut::parse(save).unwrap()).contains(&Command::SaveFile)
            );
        }
        // Every advertised Cmd+K / Ctrl+K built-in hint must be recognized,
        // along with router-accepted aliases like `mod+k t` for Color Theme.
        for &cmd in crate::command_registry::ALL_COMMANDS {
            if let Some(hint) = Shortcut::hint(cmd.keybinding_hint())
                && hint.leader.is_some()
            {
                assert!(
                    builtin_commands_on(hint).contains(&cmd),
                    "{cmd:?} ({}) must match builtin_commands_on({hint:?})",
                    cmd.keybinding_hint()
                );
            }
        }
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k t")).unwrap()),
            [Command::ColorTheme]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k {prefix}+t")).unwrap()),
            [Command::ColorTheme]
        );
        assert!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k shift+t")).unwrap())
                .is_empty()
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k 0")).unwrap()),
            [Command::FoldAll]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k \\")).unwrap()),
            [Command::SplitEditorUp]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k j")).unwrap()),
            [Command::UnfoldAll]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k shift+j")).unwrap()),
            [Command::OpenUserMenu]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k l")).unwrap()),
            [Command::DropToLocal]
        );
        assert_eq!(
            builtin_commands_on(Shortcut::parse(&format!("{prefix}+k {prefix}+l")).unwrap()),
            [Command::ToggleFold]
        );
        assert!(builtin_commands_on(Shortcut::parse(&format!("{prefix}+k s")).unwrap()).is_empty());
        assert!(Shortcut::parse("ctrl+j ctrl+q").is_none());
        let source = r#"// [my shortcuts]
[
    // keep my editor override
    {"key":"mod+k mod+s","command":"toggle_word_wrap","when":"editor"},
    {"key":"alt+click","command":"save_file","when":"editor"},
    {"key":"ctrl+alt+l","command":"save_file"},
]"#;
        let out = rebind_text(Some(source), "save_file", &chord.to_config_string()).unwrap();
        let map = Keymap::from_json(&out);
        assert_eq!(
            map.shortcut_command(chord, Some(MouseContext::Editor)),
            Some(Command::ToggleWordWrap)
        );
        assert_eq!(
            map.shortcut_command(chord, Some(MouseContext::FileTree)),
            Some(Command::SaveFile)
        );
        assert!(map.shadows_builtin(Command::OpenKeyboardShortcuts));
        assert!(!out.contains("ctrl+alt+l"));
        assert!(
            out.contains("alt+click") && out.contains("// keep my editor override"),
            "{out}"
        );
        assert_eq!(
            display_chord(&chord.to_config_string()),
            format!("{0}+K {0}+S", mod_key_name())
        );
        let reset = reset_text(&out, "save_file", chord, None).unwrap();
        let map = Keymap::from_json(&reset);
        assert!(!map.shadows_builtin(Command::OpenKeyboardShortcuts));
        assert_eq!(map.shortcut_command(chord, None), None);
        assert_eq!(
            map.shortcut_command(chord, Some(MouseContext::Editor)),
            Some(Command::ToggleWordWrap)
        );
        assert!(reset.contains("alt+click") && reset.contains("// keep my editor override"));
        let (map, warnings) = Keymap::resolve(r#"[{"key":"mod+k","command":"save_file"}]"#);
        assert!(map.is_empty());
        assert!(warnings.iter().any(|s| s.contains("second key")));
        assert!(rebind_text(None, "save_file", "mod+k").is_none());
    }

    /// #612, #1191: `rebind_text` preserves comments across plain and JSONC
    /// files, starts new/empty files, and returns `None` on unparseable JSON.
    #[test]
    fn rebind_text_preserves_comments_handles_jsonc_empty_and_invalid() {
        let src = "// my bindings\n[\n  {\"key\": \"alt+j\", \"command\": \"toggle_live_run\"},\n  // keep me\n  {\"key\": \"f7\", \"command\": \"toggle_word_wrap\"}\n]\n";
        let out = rebind_text(Some(src), "toggle_live_run", "ctrl+alt+l").unwrap();
        assert!(
            out.contains("// my bindings") && out.contains("// keep me"),
            "{out}"
        );
        assert!(!out.contains("alt+j"), "old chord removed: {out}");
        let map = Keymap::from_json(&out);
        assert_eq!(
            map.command_for(chord_event("ctrl+alt+l")),
            Some(Command::ToggleLiveRun)
        );
        assert_eq!(
            map.command_for(chord_event("f7")),
            Some(Command::ToggleWordWrap)
        );

        let jsonc_out = rebind_text(Some(JSONC_BINDINGS), "toggle_live_run", "f8").unwrap();
        assert!(jsonc_out.contains("/* mine */"), "{jsonc_out}");
        let (jsonc_map, jsonc_warnings) = Keymap::resolve(&jsonc_out);
        assert!(jsonc_warnings.is_empty(), "{jsonc_warnings:?}\n{jsonc_out}");
        assert_eq!(
            jsonc_map.chord_for(Command::ToggleLiveRun).as_deref(),
            Some("f8")
        );
        assert_eq!(
            jsonc_map.chord_for(Command::QuickOpen).as_deref(),
            Some("ctrl+alt+q")
        );

        for initial in [None, Some("[]\n")] {
            let fresh = rebind_text(initial, "toggle_live_run", "f8").unwrap();
            assert_eq!(
                Keymap::from_json(&fresh)
                    .chord_for(Command::ToggleLiveRun)
                    .as_deref(),
                Some("f8"),
                "initial={initial:?}"
            );
        }

        let broken = "[{\"key\":\"ctrl+a\" \"command\":\"save_file\"}]\n";
        assert_eq!(rebind_text(Some(broken), "close_tab", "ctrl+w"), None);
    }
}

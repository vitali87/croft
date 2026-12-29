//! Keys and the pointer, in the bytes a terminal program reads: the kitty
//! keyboard protocol once croft asks for it, which it does as it starts, and
//! the plain old codes for a program that does not.

use alacritty_terminal::term::TermMode;
use winit::event::{ElementState, MouseButton};
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// What a key press was, as the window system tells it.
pub struct Press<'a> {
    /// With the modifiers applied: `A` for Shift and `a`.
    pub key: &'a Key,
    /// Without them: `a`.
    pub base: &'a Key,
    /// The text it types, if any.
    pub text: Option<&'a str>,
    pub mods: ModifiersState,
    /// The `Option` key held is the one that types, so it makes no shortcut.
    pub option_types: bool,
    pub state: ElementState,
    pub repeat: bool,
}

fn mod_bits(mods: ModifiersState) -> u8 {
    u8::from(mods.shift_key())
        | u8::from(mods.alt_key()) << 1
        | u8::from(mods.control_key()) << 2
        | u8::from(mods.super_key()) << 3
}

/// How a key without text is written: `CSI number ; mods final`.
struct Code {
    number: u32,
    end: char,
}

/// The bytes for `press`, none when the program is told nothing of it.
pub fn encode(press: &Press, mode: TermMode) -> Vec<u8> {
    let kitty = mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL);
    let released = press.state == ElementState::Released;
    if released && !(kitty && mode.contains(TermMode::REPORT_EVENT_TYPES)) {
        return Vec::new();
    }
    let bits = mod_bits(press.mods);
    let all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let plain = |bytes: &[u8]| {
        if released { Vec::new() } else { bytes.to_vec() }
    };

    // Text goes as it is, unless a modifier makes a shortcut of it.
    let named = match press.key {
        Key::Named(NamedKey::Space) => None,
        Key::Named(named) => Some(*named),
        _ => None,
    };
    let Some(named) = named else {
        let text = press.text.unwrap_or_default();
        // Together with Ctrl or Cmd it is a shortcut all the same.
        let bits = if press.option_types && bits & !0b11 == 0 {
            bits & 1
        } else {
            bits
        };
        let shortcut = bits & !1 != 0;
        if !shortcut && !all {
            return plain(text.as_bytes());
        }
        let base = match press.base {
            Key::Character(c) => c.chars().next(),
            Key::Named(NamedKey::Space) => Some(' '),
            _ => text.chars().next(),
        };
        let Some(base) = base else {
            return Vec::new();
        };
        let base = base.to_lowercase().next().unwrap_or(base);
        if kitty {
            let shifted = match press.key {
                Key::Character(c) if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) => {
                    c.chars().next().filter(|c| *c != base)
                }
                _ => None,
            };
            let code = match shifted {
                Some(shifted) => format!("{}:{}", base as u32, shifted as u32),
                None => (base as u32).to_string(),
            };
            return escape(&code, 'u', bits, event(press, mode));
        }
        return legacy_shortcut(press, base, text);
    };

    // The keys of a typewriter keep their old bytes while nothing is held.
    let old = match named {
        NamedKey::Enter => Some((13, &b"\r"[..])),
        NamedKey::Tab => Some((9, &b"\t"[..])),
        NamedKey::Backspace => Some((127, &b"\x7f"[..])),
        NamedKey::Escape => Some((27, &b"\x1b"[..])),
        _ => None,
    };
    if let Some((number, bytes)) = old {
        if kitty && (all || bits != 0 || named == NamedKey::Escape) {
            return escape(&number.to_string(), 'u', bits, event(press, mode));
        }
        let mut out = match (named, bits) {
            (NamedKey::Tab, b) if b & 1 != 0 => b"\x1b[Z".to_vec(),
            (NamedKey::Backspace, b) if b & 4 != 0 => b"\x08".to_vec(),
            _ => bytes.to_vec(),
        };
        if bits & 2 != 0 {
            out.insert(0, 0x1b);
        }
        return plain(&out);
    }
    let Some(Code { number, end }) = code_of(named) else {
        return Vec::new();
    };
    let event = event(press, mode);
    if bits == 0 && event.is_none() {
        let application = mode.contains(TermMode::APP_CURSOR) && !kitty;
        return match end {
            'P' | 'Q' | 'S' => format!("\x1bO{end}").into_bytes(),
            '~' => format!("\x1b[{number}~").into_bytes(),
            'u' if !kitty => Vec::new(),
            'u' => format!("\x1b[{number}u").into_bytes(),
            _ if application => format!("\x1bO{end}").into_bytes(),
            _ => format!("\x1b[{end}").into_bytes(),
        };
    }
    if end == 'u' && !kitty {
        return Vec::new();
    }
    escape(&number.to_string(), end, bits, event)
}

/// The kind of event, where it is told and is not a first press.
fn event(press: &Press, mode: TermMode) -> Option<u8> {
    if !mode.contains(TermMode::REPORT_EVENT_TYPES) {
        return None;
    }
    match press.state {
        ElementState::Released => Some(3),
        ElementState::Pressed if press.repeat => Some(2),
        ElementState::Pressed => None,
    }
}

fn escape(code: &str, end: char, bits: u8, event: Option<u8>) -> Vec<u8> {
    match (bits, event) {
        (0, None) => format!("\x1b[{code}{end}"),
        (bits, None) => format!("\x1b[{code};{}{end}", bits + 1),
        (bits, Some(event)) => format!("\x1b[{code};{}:{event}{end}", bits + 1),
    }
    .into_bytes()
}

/// A shortcut in the old codes: a control byte, after Escape for Alt.
fn legacy_shortcut(press: &Press, base: char, text: &str) -> Vec<u8> {
    if press.mods.super_key() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if press.mods.alt_key() {
        out.push(0x1b);
    }
    if press.mods.control_key() {
        let byte = match base {
            'a'..='z' => base as u8 - b'a' + 1,
            ' ' | '2' | '@' => 0,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '6' | '^' => 0x1e,
            '/' | '7' | '-' | '_' => 0x1f,
            '8' => 0x7f,
            _ => return Vec::new(),
        };
        out.push(byte);
        return out;
    }
    match press.key {
        Key::Character(c) => out.extend_from_slice(c.as_bytes()),
        _ => out.extend_from_slice(text.as_bytes()),
    }
    out
}

fn code_of(key: NamedKey) -> Option<Code> {
    let code = |number, end| Some(Code { number, end });
    match key {
        NamedKey::ArrowUp => code(1, 'A'),
        NamedKey::ArrowDown => code(1, 'B'),
        NamedKey::ArrowRight => code(1, 'C'),
        NamedKey::ArrowLeft => code(1, 'D'),
        NamedKey::Home => code(1, 'H'),
        NamedKey::End => code(1, 'F'),
        NamedKey::Insert => code(2, '~'),
        NamedKey::Delete => code(3, '~'),
        NamedKey::PageUp => code(5, '~'),
        NamedKey::PageDown => code(6, '~'),
        NamedKey::F1 => code(1, 'P'),
        NamedKey::F2 => code(1, 'Q'),
        NamedKey::F3 => code(13, '~'),
        NamedKey::F4 => code(1, 'S'),
        NamedKey::F5 => code(15, '~'),
        NamedKey::F6 => code(17, '~'),
        NamedKey::F7 => code(18, '~'),
        NamedKey::F8 => code(19, '~'),
        NamedKey::F9 => code(20, '~'),
        NamedKey::F10 => code(21, '~'),
        NamedKey::F11 => code(23, '~'),
        NamedKey::F12 => code(24, '~'),
        NamedKey::F13 => code(57376, 'u'),
        NamedKey::F14 => code(57377, 'u'),
        NamedKey::F15 => code(57378, 'u'),
        NamedKey::F16 => code(57379, 'u'),
        NamedKey::F17 => code(57380, 'u'),
        NamedKey::F18 => code(57381, 'u'),
        NamedKey::F19 => code(57382, 'u'),
        NamedKey::F20 => code(57383, 'u'),
        NamedKey::ContextMenu => code(57363, 'u'),
        _ => None,
    }
}

/// What the pointer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Button(MouseButton, ElementState),
    /// Moved, with this button held.
    Moved(Option<MouseButton>),
    Wheel(Wheel),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
    Up,
    Down,
    Left,
    Right,
}

/// The bytes for the pointer at the cell `(col, row)`, in the SGR form, the
/// one croft and every program of today asks for.
pub fn encode_pointer(
    what: Pointer,
    (col, row): (usize, usize),
    mods: ModifiersState,
    mode: TermMode,
) -> Vec<u8> {
    let told = match what {
        Pointer::Moved(None) => mode.contains(TermMode::MOUSE_MOTION),
        Pointer::Moved(Some(_)) => mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG),
        _ => mode.intersects(TermMode::MOUSE_MODE),
    };
    if !told || !mode.contains(TermMode::SGR_MOUSE) {
        return Vec::new();
    }
    let number = |button| match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Back => Some(128),
        MouseButton::Forward => Some(129),
        MouseButton::Other(_) => None,
    };
    let button = match what {
        Pointer::Button(button, _) => number(button),
        Pointer::Moved(None) => Some(32 + 3),
        Pointer::Moved(Some(button)) => number(button).map(|n| n + 32),
        Pointer::Wheel(Wheel::Up) => Some(64),
        Pointer::Wheel(Wheel::Down) => Some(65),
        Pointer::Wheel(Wheel::Left) => Some(66),
        Pointer::Wheel(Wheel::Right) => Some(67),
    };
    let Some(button) = button else {
        return Vec::new();
    };
    // A mouse report has no bit for the Cmd or Super key.
    let held = u32::from(mods.shift_key()) * 4
        + u32::from(mods.alt_key()) * 8
        + u32::from(mods.control_key()) * 16;
    let end = match what {
        Pointer::Button(_, ElementState::Released) => 'm',
        _ => 'M',
    };
    format!("\x1b[<{};{};{}{end}", button + held, col + 1, row + 1).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CROFT: TermMode = TermMode::DISAMBIGUATE_ESC_CODES.union(TermMode::REPORT_EVENT_TYPES);

    fn sent(key: Key, base: Key, mods: ModifiersState, mode: TermMode) -> String {
        sent_as(key, base, mods, mode, ElementState::Pressed, false)
    }

    fn sent_as(
        key: Key,
        base: Key,
        mods: ModifiersState,
        mode: TermMode,
        state: ElementState,
        repeat: bool,
    ) -> String {
        let text = key.to_text().map(str::to_string);
        let press = Press {
            key: &key,
            base: &base,
            text: text.as_deref(),
            mods,
            option_types: false,
            state,
            repeat,
        };
        String::from_utf8(encode(&press, mode)).unwrap()
    }

    fn chr(c: &str) -> Key {
        Key::Character(c.into())
    }

    #[test]
    fn croft_reads_every_shortcut() {
        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        let ctrl = ModifiersState::CONTROL;
        let cmd = ModifiersState::SUPER;
        let chars = [
            ("a", "a", none, "a"),
            ("A", "a", shift, "A"),
            ("p", "p", ctrl, "\x1b[112;5u"),
            ("P", "p", ctrl | shift, "\x1b[112;6u"),
            ("s", "s", cmd, "\x1b[115;9u"),
            ("∑", "w", ModifiersState::ALT, "\x1b[119;3u"),
        ];
        for (key, base, mods, want) in chars {
            assert_eq!(sent(chr(key), chr(base), mods, CROFT), want, "{key}");
        }
        let named = [
            (NamedKey::Enter, none, "\r"),
            (NamedKey::Enter, ctrl, "\x1b[13;5u"),
            (NamedKey::Tab, shift, "\x1b[9;2u"),
            (NamedKey::Escape, none, "\x1b[27u"),
            (NamedKey::Space, none, " "),
            (NamedKey::Space, ctrl, "\x1b[32;5u"),
            (NamedKey::ArrowUp, none, "\x1b[A"),
            (NamedKey::ArrowUp, cmd | shift, "\x1b[1;10A"),
            (NamedKey::Delete, none, "\x1b[3~"),
            (NamedKey::F1, none, "\x1bOP"),
            (NamedKey::F9, ctrl | shift, "\x1b[20;6~"),
            (NamedKey::Shift, shift, ""),
        ];
        for (key, mods, want) in named {
            let key = Key::Named(key);
            assert_eq!(sent(key.clone(), key.clone(), mods, CROFT), want, "{key:?}");
        }
    }

    /// The right `Option` key on a Mac types the character it has on the
    /// keyboard, `@` on a German one; the left one makes a shortcut of it.
    #[test]
    fn the_option_key_that_types_sends_text() {
        let (key, base) = (chr("@"), chr("l"));
        let sent = |mods, option_types, mode| {
            let press = Press {
                key: &key,
                base: &base,
                text: Some("@"),
                mods,
                option_types,
                state: ElementState::Pressed,
                repeat: false,
            };
            String::from_utf8(encode(&press, mode)).unwrap()
        };
        let alt = ModifiersState::ALT;
        assert_eq!(sent(alt, true, CROFT), "@");
        assert_eq!(sent(alt | ModifiersState::SHIFT, true, CROFT), "@");
        assert_eq!(sent(alt, true, TermMode::empty()), "@");
        assert_eq!(sent(alt, false, CROFT), "\x1b[108;3u");
        let with_ctrl = alt | ModifiersState::CONTROL;
        assert_eq!(sent(with_ctrl, true, CROFT), "\x1b[108;7u");
    }

    #[test]
    fn a_release_is_told_only_of_keys_written_as_escapes() {
        let up =
            |key: Key, mods| sent_as(key.clone(), key, mods, CROFT, ElementState::Released, false);
        let none = ModifiersState::empty();
        assert_eq!(up(chr("a"), none), "");
        assert_eq!(up(Key::Named(NamedKey::Enter), none), "");
        assert_eq!(up(Key::Named(NamedKey::ArrowUp), none), "\x1b[1;1:3A");
        assert_eq!(up(chr("k"), ModifiersState::CONTROL), "\x1b[107;5:3u");
        let down = Key::Named(NamedKey::ArrowDown);
        let held = sent_as(down.clone(), down, none, CROFT, ElementState::Pressed, true);
        assert_eq!(held, "\x1b[1;1:2B");
    }

    #[test]
    fn a_program_of_the_old_kind_gets_the_old_codes() {
        let old = TermMode::empty();
        let none = ModifiersState::empty();
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(sent(chr("c"), chr("c"), ctrl, old), "\x03");
        assert_eq!(sent(chr("b"), chr("b"), ModifiersState::ALT, old), "\x1bb");
        assert_eq!(sent(chr("s"), chr("s"), ModifiersState::SUPER, old), "");
        let escape = Key::Named(NamedKey::Escape);
        assert_eq!(sent(escape.clone(), escape, none, old), "\x1b");
        let up = Key::Named(NamedKey::ArrowUp);
        assert_eq!(sent(up.clone(), up, none, TermMode::APP_CURSOR), "\x1bOA");
        let tab = Key::Named(NamedKey::Tab);
        assert_eq!(sent(tab.clone(), tab, ModifiersState::SHIFT, old), "\x1b[Z");
    }

    #[test]
    fn the_pointer_is_told_as_far_as_asked() {
        let none = ModifiersState::empty();
        let all = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
        let say =
            |what, mods, mode| String::from_utf8(encode_pointer(what, (4, 2), mods, mode)).unwrap();
        let left = MouseButton::Left;
        let press = Pointer::Button(left, ElementState::Pressed);
        assert_eq!(say(press, none, all), "\x1b[<0;5;3M");
        let release = Pointer::Button(left, ElementState::Released);
        assert_eq!(say(release, ModifiersState::CONTROL, all), "\x1b[<16;5;3m");
        assert_eq!(say(Pointer::Moved(None), none, all), "\x1b[<35;5;3M");
        assert_eq!(say(Pointer::Moved(Some(left)), none, all), "\x1b[<32;5;3M");
        assert_eq!(say(Pointer::Wheel(Wheel::Down), none, all), "\x1b[<65;5;3M");
        let clicks = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(say(Pointer::Moved(None), none, clicks), "");
        assert_eq!(say(press, none, TermMode::empty()), "");
    }
}

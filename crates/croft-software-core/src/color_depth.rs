//! The terminal's colour depth, and the pass that fits a frame to it
//! (#1433). Themes, syntax colours and terminal panes all paint
//! `Color::Rgb`, which ratatui writes as 24-bit SGR (`38;2;r;g;b`). A
//! terminal that only knows the 256-colour palette (Terminal.app before
//! macOS 26, `screen`, PuTTY's defaults) or the 16 ANSI colours (the Linux
//! console) draws those wrong or not at all, so below truecolor every
//! `Rgb` in the frame is mapped to the nearest colour the terminal has.
//!
//! The same pass drops underline colours where the terminal cannot read
//! them (#2661): see [`underline_colors_supported`].

use ratatui::buffer::Buffer;
use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorDepth {
    TrueColor,
    Ansi256,
    Ansi16,
}

impl ColorDepth {
    /// The `color_depth` setting's value, when it names a depth.
    pub fn from_setting(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "truecolor" | "24bit" => Some(Self::TrueColor),
            "256" => Some(Self::Ansi256),
            "16" => Some(Self::Ansi16),
            _ => None,
        }
    }

    /// The depth the terminal advertises through its environment. Truecolor
    /// when `COLORTERM` says so, for a terminal known to draw 24-bit colour
    /// (by `TERM_PROGRAM` or `TERM`, which outlive an SSH hop where
    /// `COLORTERM` often does not), and inside tmux, which converts colours
    /// for the terminal outside it. Otherwise 256 colours for a `256color`
    /// `TERM`, and 16 for anything else.
    pub fn detect(env: impl Fn(&str) -> Option<String>) -> Self {
        let var = |name: &str| env(name).unwrap_or_default().to_ascii_lowercase();
        let colorterm = var("COLORTERM");
        if colorterm == "truecolor" || colorterm == "24bit" {
            return Self::TrueColor;
        }
        const TRUECOLOR_PROGRAMS: &[&str] = &[
            "iterm.app",
            "wezterm",
            "ghostty",
            "vscode",
            "tmux",
            "hyper",
            "tabby",
            "warpterminal",
            "rio",
        ];
        if TRUECOLOR_PROGRAMS.contains(&var("TERM_PROGRAM").as_str()) {
            return Self::TrueColor;
        }
        // Windows Terminal names itself only through this variable.
        if env("WT_SESSION").is_some_and(|s| !s.is_empty()) {
            return Self::TrueColor;
        }
        let term = var("TERM");
        const TRUECOLOR_TERMS: &[&str] = &[
            "kitty",
            "ghostty",
            "alacritty",
            "wezterm",
            "foot",
            "contour",
            "rio",
            "direct",
            "truecolor",
            "24bit",
        ];
        if TRUECOLOR_TERMS.iter().any(|t| term.contains(t)) {
            return Self::TrueColor;
        }
        if term.contains("256color") {
            return Self::Ansi256;
        }
        Self::Ansi16
    }

    /// `color` as this depth can show it. Named and indexed colours pass
    /// through, except a 256-palette index on a 16-colour terminal.
    pub fn fit(self, color: Color) -> Color {
        match (self, color) {
            (Self::TrueColor, c) => c,
            (Self::Ansi256, Color::Rgb(r, g, b)) => Color::Indexed(nearest_256(r, g, b)),
            (Self::Ansi16, Color::Rgb(r, g, b)) => nearest_16(r, g, b),
            (Self::Ansi16, Color::Indexed(i)) if i >= 16 => {
                let (r, g, b) = palette_256(i);
                nearest_16(r, g, b)
            }
            (_, c) => c,
        }
    }

    /// Fit every colour of a finished frame to this depth, before ratatui
    /// writes it out. One pass covers the chrome, syntax colours and the
    /// cells terminal panes copied from their programs.
    pub fn fit_buffer(self, buffer: &mut Buffer) {
        if self == Self::TrueColor {
            return;
        }
        for cell in &mut buffer.content {
            cell.fg = self.fit(cell.fg);
            cell.bg = self.fit(cell.bg);
            cell.underline_color = self.fit(cell.underline_color);
        }
    }
}

/// The variable that carries [`underline_colors_supported`]'s answer to a
/// croft that draws into the same terminal from elsewhere: over SSH or in a
/// dev container, where the terminal's own variables do not follow. `1` or
/// `0`; a user may also set it for a terminal the list below leaves out.
pub const UNDERLINE_COLORS_ENV: &str = "CROFT_UNDERLINE_COLORS";

/// Whether the terminal reads underline colours (SGR 58, #2661). One that
/// does not skips the 58 and reads the numbers after it as codes of its own:
/// in xterm `58;5;8` turns on blink and hides the text (code 8) for the rest
/// of the frame. So underline colours go only to terminals known to read
/// them: [`UNDERLINE_COLORS_ENV`] when set, then `TERM_PROGRAM` or `TERM`,
/// tmux (which converts them for the terminal outside it), and VTE 0.52 or
/// newer (GNOME Terminal and others). `COLORTERM` says nothing here: xterm
/// draws 24-bit colour but not underline colours.
pub fn underline_colors_supported(env: impl Fn(&str) -> Option<String>) -> bool {
    match env(UNDERLINE_COLORS_ENV).as_deref().map(str::trim) {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    let var = |name: &str| env(name).unwrap_or_default().to_ascii_lowercase();
    const PROGRAMS: &[&str] = &[
        "iterm.app",
        "wezterm",
        "ghostty",
        "vscode",
        "tmux",
        "rio",
        "croft",
        "croft-app",
    ];
    if PROGRAMS.contains(&var("TERM_PROGRAM").as_str()) {
        return true;
    }
    const TERMS: &[&str] = &[
        "kitty",
        "ghostty",
        "alacritty",
        "wezterm",
        "foot",
        "contour",
        "rio",
        "tmux",
    ];
    let term = var("TERM");
    if TERMS.iter().any(|t| term.contains(t)) {
        return true;
    }
    var("VTE_VERSION").parse::<u32>().is_ok_and(|v| v >= 5200)
}

/// Clear every underline colour in a finished frame, for a terminal that
/// cannot read them: the underline stays, in the text's own colour.
pub fn drop_underline_colors(buffer: &mut Buffer) {
    for cell in &mut buffer.content {
        cell.underline_color = Color::Reset;
    }
}

/// Removes underline colours (SGR 58) from a byte stream on its way to a
/// terminal that cannot read them (#2661), for the bytes croft does not draw
/// itself: a persistent session's output, shared by every attached client,
/// is filtered per client. Only `ESC [ … m` sequences change; everything
/// else, pictures and OSC strings included, passes through byte for byte.
/// A sequence split across two writes is held until its end arrives.
#[derive(Default)]
pub struct UnderlineColorFilter {
    pending: Vec<u8>,
}

impl UnderlineColorFilter {
    /// A sequence longer than this without its final byte is not one croft
    /// writes; it is passed on as it came.
    const LONGEST: usize = 256;

    /// Append `input` to `out` with every underline colour removed.
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) {
        let joined;
        let data: &[u8] = if self.pending.is_empty() {
            input
        } else {
            self.pending.extend_from_slice(input);
            joined = std::mem::take(&mut self.pending);
            &joined
        };
        let mut at = 0;
        while let Some(found) = memchr::memchr(0x1b, &data[at..]) {
            let esc = at + found;
            out.extend_from_slice(&data[at..esc]);
            if esc + 1 == data.len() {
                self.pending.extend_from_slice(&data[esc..]);
                return;
            }
            if data[esc + 1] != b'[' {
                out.push(0x1b);
                at = esc + 1;
                continue;
            }
            let body = esc + 2;
            let Some(end) = data[body..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                if data.len() - esc > Self::LONGEST {
                    out.extend_from_slice(&data[esc..]);
                } else {
                    self.pending.extend_from_slice(&data[esc..]);
                }
                return;
            };
            let fin = body + end;
            let params = &data[body..fin];
            match (data[fin], without_underline_color(params)) {
                (b'm', Some(kept)) if kept.is_empty() => {}
                (b'm', Some(kept)) => {
                    out.extend_from_slice(b"\x1b[");
                    out.extend_from_slice(&kept);
                    out.push(b'm');
                }
                _ => out.extend_from_slice(&data[esc..=fin]),
            }
            at = fin + 1;
        }
        out.extend_from_slice(&data[at..]);
    }
}

/// `params` of an SGR sequence with its underline colours removed, or `None`
/// when it holds none (or is not plain SGR parameters). `58;5;n` and
/// `58;2;r;g;b` take their arguments with them; `38` and `48` keep theirs, so
/// a `58` that is a colour index (`38;5;58`) stays.
fn without_underline_color(params: &[u8]) -> Option<Vec<u8>> {
    if !params
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b';' || *b == b':')
    {
        return None;
    }
    let fields: Vec<&[u8]> = params.split(|b| *b == b';').collect();
    let mut kept: Vec<&[u8]> = Vec::with_capacity(fields.len());
    let mut changed = false;
    let mut i = 0;
    while i < fields.len() {
        let field = fields[i];
        let head = field.split(|b| *b == b':').next().unwrap_or_default();
        let span = if field.contains(&b':') {
            1
        } else {
            match (head, fields.get(i + 1).copied()) {
                (b"38" | b"48" | b"58", Some(b"5")) => 3,
                (b"38" | b"48" | b"58", Some(b"2")) => 5,
                _ => 1,
            }
        };
        let group = &fields[i..(i + span).min(fields.len())];
        if head == b"58" {
            changed = true;
        } else {
            kept.extend_from_slice(group);
        }
        i += span;
    }
    changed.then(|| kept.join(&b';'))
}

/// The xterm colour cube's six levels per channel.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn distance(a: (u8, u8, u8), b: (u8, u8, u8)) -> u32 {
    let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).pow(2) as u32;
    d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2)
}

/// The index of the closest colour among the 6×6×6 cube (16-231) and the
/// grey ramp (232-255). The 16 system colours are left out: terminals
/// theme them, so their RGB is not known.
fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    let level = |v: u8| {
        (0..6)
            .min_by_key(|&i| (i32::from(CUBE[i]) - i32::from(v)).abs())
            .unwrap_or(0)
    };
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube_index = 16 + 36 * ri + 6 * gi + bi;
    let cube = (CUBE[ri], CUBE[gi], CUBE[bi]);
    let avg = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let grey_step = ((avg.saturating_sub(8) + 5) / 10).min(23) as u8;
    let grey_level = 8 + 10 * grey_step;
    let grey = (grey_level, grey_level, grey_level);
    if distance((r, g, b), grey) < distance((r, g, b), cube) {
        232 + grey_step
    } else {
        cube_index as u8
    }
}

/// The RGB of a 256-palette index from 16 up.
fn palette_256(i: u8) -> (u8, u8, u8) {
    if i >= 232 {
        let v = 8 + 10 * (i - 232);
        return (v, v, v);
    }
    let i = i.saturating_sub(16) as usize;
    (CUBE[i / 36], CUBE[(i / 6) % 6], CUBE[i % 6])
}

/// The closest of the 16 ANSI colours, by xterm's default values for them.
fn nearest_16(r: u8, g: u8, b: u8) -> Color {
    const ANSI: [(Color, (u8, u8, u8)); 16] = [
        (Color::Black, (0, 0, 0)),
        (Color::Red, (205, 0, 0)),
        (Color::Green, (0, 205, 0)),
        (Color::Yellow, (205, 205, 0)),
        (Color::Blue, (0, 0, 238)),
        (Color::Magenta, (205, 0, 205)),
        (Color::Cyan, (0, 205, 205)),
        (Color::Gray, (229, 229, 229)),
        (Color::DarkGray, (127, 127, 127)),
        (Color::LightRed, (255, 0, 0)),
        (Color::LightGreen, (0, 255, 0)),
        (Color::LightYellow, (255, 255, 0)),
        (Color::LightBlue, (92, 92, 255)),
        (Color::LightMagenta, (255, 0, 255)),
        (Color::LightCyan, (0, 255, 255)),
        (Color::White, (255, 255, 255)),
    ];
    ANSI.iter()
        .min_by_key(|(_, rgb)| distance((r, g, b), *rgb))
        .map_or(Color::Reset, |(c, _)| *c)
}

#[cfg(test)]
mod tests {
    use super::{
        ColorDepth, UNDERLINE_COLORS_ENV, UnderlineColorFilter, drop_underline_colors,
        underline_colors_supported,
    };
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    fn filtered(chunks: &[&[u8]]) -> Vec<u8> {
        let mut filter = UnderlineColorFilter::default();
        let mut out = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut out);
        }
        out
    }

    /// #1433: environment detection and `color_depth` setting resolution cover
    /// truecolor (`COLORTERM`, known terminals, tmux, `WT_SESSION`), 256-color
    /// terminals, and 16-color/unknown fallbacks.
    #[test]
    fn detect_and_setting_resolve_color_depth() {
        let cases: &[(&[(&str, &str)], ColorDepth)] = &[
            (
                &[("COLORTERM", "truecolor"), ("TERM", "xterm-256color")],
                ColorDepth::TrueColor,
            ),
            (
                &[("COLORTERM", "24bit"), ("TERM", "xterm-256color")],
                ColorDepth::TrueColor,
            ),
            (
                &[("COLORTERM", "TrueColor"), ("TERM", "xterm-256color")],
                ColorDepth::TrueColor,
            ),
            (&[("TERM", "xterm-ghostty")], ColorDepth::TrueColor),
            (&[("TERM", "xterm-kitty")], ColorDepth::TrueColor),
            (&[("TERM", "alacritty")], ColorDepth::TrueColor),
            (
                &[("TERM", "xterm-256color"), ("TERM_PROGRAM", "iTerm.app")],
                ColorDepth::TrueColor,
            ),
            (
                &[("TERM", "xterm-256color"), ("TERM_PROGRAM", "WezTerm")],
                ColorDepth::TrueColor,
            ),
            (
                &[("TERM", "xterm-256color"), ("TERM_PROGRAM", "vscode")],
                ColorDepth::TrueColor,
            ),
            (
                &[("TERM", "tmux-256color"), ("TERM_PROGRAM", "tmux")],
                ColorDepth::TrueColor,
            ),
            (
                &[("TERM", "xterm-256color"), ("WT_SESSION", "abc")],
                ColorDepth::TrueColor,
            ),
            (&[("TERM", "xterm-256color")], ColorDepth::Ansi256),
            (
                &[
                    ("TERM", "xterm-256color"),
                    ("TERM_PROGRAM", "Apple_Terminal"),
                ],
                ColorDepth::Ansi256,
            ),
            (&[("TERM", "screen-256color")], ColorDepth::Ansi256),
            (&[("TERM", "linux")], ColorDepth::Ansi16),
            (&[], ColorDepth::Ansi16),
        ];
        for (vars, expected) in cases {
            assert_eq!(ColorDepth::detect(env(vars)), *expected, "{vars:?}");
        }

        for (setting, expected) in [
            ("truecolor", Some(ColorDepth::TrueColor)),
            ("24bit", Some(ColorDepth::TrueColor)),
            ("256", Some(ColorDepth::Ansi256)),
            ("16", Some(ColorDepth::Ansi16)),
            ("auto", None),
            ("88", None),
        ] {
            assert_eq!(ColorDepth::from_setting(setting), expected, "{setting}");
        }
    }

    /// #1433: `ColorDepth::fit` maps RGB to the nearest 256-palette index or
    /// 16-color ANSI name while passing native/reset colors through untouched.
    #[test]
    fn fit_maps_rgb_and_preserves_native_colors() {
        let cases = [
            (
                ColorDepth::Ansi256,
                Color::Rgb(0x1e, 0x1e, 0x1e),
                Color::Indexed(234),
            ),
            (ColorDepth::Ansi256, Color::Rgb(0, 0, 0), Color::Indexed(16)),
            (
                ColorDepth::Ansi256,
                Color::Rgb(255, 255, 255),
                Color::Indexed(231),
            ),
            (
                ColorDepth::Ansi256,
                Color::Rgb(255, 0, 0),
                Color::Indexed(196),
            ),
            (
                ColorDepth::Ansi256,
                Color::Rgb(0x56, 0x9c, 0xd6),
                Color::Indexed(74),
            ),
            (
                ColorDepth::Ansi256,
                Color::Indexed(200),
                Color::Indexed(200),
            ),
            (
                ColorDepth::Ansi16,
                Color::Rgb(0x1e, 0x1e, 0x1e),
                Color::Black,
            ),
            (ColorDepth::Ansi16, Color::Rgb(250, 10, 10), Color::LightRed),
            (ColorDepth::Ansi16, Color::Indexed(231), Color::White),
            (ColorDepth::Ansi16, Color::Indexed(1), Color::Indexed(1)),
            (
                ColorDepth::TrueColor,
                Color::Rgb(1, 2, 3),
                Color::Rgb(1, 2, 3),
            ),
        ];
        for (depth, input, expected) in cases {
            assert_eq!(depth.fit(input), expected, "{depth:?} {input:?}");
        }
        for depth in [ColorDepth::Ansi256, ColorDepth::Ansi16] {
            for c in [Color::Reset, Color::Red, Color::Indexed(7)] {
                assert_eq!(depth.fit(c), c, "{depth:?} {c:?}");
            }
        }
    }

    /// #1433 / #2661: frame buffer passes leave truecolor untouched, fit RGB
    /// channels below truecolor, and clear underline colors without dropping
    /// the underline modifier or foreground.
    #[test]
    fn buffer_passes_fit_colors_and_drop_underline_colors() {
        let mut tc = Buffer::empty(Rect::new(0, 0, 2, 1));
        tc.content[0].fg = Color::Rgb(1, 2, 3);
        let before = tc.clone();
        ColorDepth::TrueColor.fit_buffer(&mut tc);
        assert_eq!(tc, before);

        let mut ul = Buffer::empty(Rect::new(0, 0, 2, 1));
        ul.content[0].underline_color = Color::Rgb(0x4f, 0xb1, 0xa6);
        ul.content[0].modifier = Modifier::UNDERLINED;
        ul.content[0].fg = Color::Rgb(1, 2, 3);
        drop_underline_colors(&mut ul);
        assert_eq!(ul.content[0].underline_color, Color::Reset);
        assert_eq!(ul.content[0].modifier, Modifier::UNDERLINED);
        assert_eq!(ul.content[0].fg, Color::Rgb(1, 2, 3));

        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        for cell in &mut buf.content {
            cell.fg = Color::Rgb(0x1e, 0x1e, 0x1e);
            cell.bg = Color::Rgb(0, 0, 0);
            cell.underline_color = Color::Rgb(255, 0, 0);
        }
        ColorDepth::Ansi256.fit_buffer(&mut buf);
        for cell in &buf.content {
            assert_eq!(cell.fg, Color::Indexed(234));
            assert_eq!(cell.bg, Color::Indexed(16));
            assert_eq!(cell.underline_color, Color::Indexed(196));
        }
    }

    /// #2661: underline color support checks the explicit carried env override
    /// first, then known terminals and VTE >= 0.52 (ignoring `COLORTERM`).
    #[test]
    fn underline_colors_supported_checks_override_and_terminal_env() {
        let cases: &[(&[(&str, &str)], bool)] = &[
            (&[("TERM", "xterm")], false),
            (
                &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")],
                false,
            ),
            (&[("TERM", "linux")], false),
            (&[("TERM", "screen-256color")], false),
            (
                &[
                    ("TERM_PROGRAM", "Apple_Terminal"),
                    ("TERM", "xterm-256color"),
                ],
                false,
            ),
            (&[], false),
            (&[("TERM_PROGRAM", "iTerm.app")], true),
            (&[("TERM_PROGRAM", "WezTerm")], true),
            (&[("TERM_PROGRAM", "ghostty")], true),
            (&[("TERM_PROGRAM", "vscode")], true),
            (&[("TERM_PROGRAM", "tmux")], true),
            (&[("TERM_PROGRAM", "croft")], true),
            (&[("TERM", "xterm-kitty")], true),
            (&[("TERM", "alacritty")], true),
            (&[("TERM", "foot")], true),
            (&[("TERM", "tmux-256color")], true),
            (&[("TERM", "xterm-256color"), ("VTE_VERSION", "7600")], true),
            (
                &[("TERM", "xterm-256color"), ("VTE_VERSION", "5000")],
                false,
            ),
            (&[("TERM", "xterm"), (UNDERLINE_COLORS_ENV, "1")], true),
            (
                &[("TERM_PROGRAM", "ghostty"), (UNDERLINE_COLORS_ENV, "0")],
                false,
            ),
            (
                &[("TERM_PROGRAM", "ghostty"), (UNDERLINE_COLORS_ENV, "maybe")],
                true,
            ),
        ];
        for (vars, expected) in cases {
            assert_eq!(underline_colors_supported(env(vars)), *expected, "{vars:?}");
        }
    }

    #[test]
    fn the_filter_removes_underline_colours_and_nothing_else() {
        let cases: &[(&[u8], &[u8])] = &[
            (b"a\x1b[58;5;8mb", b"ab"),
            (b"a\x1b[58;2;1;2;3mb", b"ab"),
            (b"a\x1b[58:2::1:2:3mb", b"ab"),
            (b"\x1b[4;58;5;8mx", b"\x1b[4mx"),
            (b"\x1b[1;58;2;9;9;9;3mx", b"\x1b[1;3mx"),
            // A colour index of 58 is a colour, not code 58.
            (b"\x1b[38;5;58mx", b"\x1b[38;5;58mx"),
            (b"\x1b[48;2;58;58;58mx", b"\x1b[48;2;58;58;58mx"),
            // Resetting the underline colour, a reset and other sequences.
            (b"\x1b[59m\x1b[m\x1b[0m", b"\x1b[59m\x1b[m\x1b[0m"),
            (b"\x1b[58;5H\x1b[?2026h", b"\x1b[58;5H\x1b[?2026h"),
            // Pictures and OSC strings pass byte for byte.
            (
                b"\x1bP0;1;0q#58;2;1;2;3~\x1b\\",
                b"\x1bP0;1;0q#58;2;1;2;3~\x1b\\",
            ),
            (
                b"\x1b]1337;File=inline=1:AAAA\x07",
                b"\x1b]1337;File=inline=1:AAAA\x07",
            ),
            (
                "caf\u{e9} \u{2014}".as_bytes(),
                "caf\u{e9} \u{2014}".as_bytes(),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(
                filtered(&[input]).as_slice(),
                *want,
                "{}",
                String::from_utf8_lossy(input)
            );
        }
    }

    /// A write may end anywhere, even inside a sequence: the result is the
    /// same however the stream is cut.
    #[test]
    fn the_filter_gives_the_same_bytes_however_the_stream_is_cut() {
        let stream: &[u8] =
            b"tab \x1b[3m\x1b[4m\x1b[58;5;8mname\x1b[24m\x1b[59m rest\x1b[38;5;58m!\x1b[0m\x1b";
        let whole = filtered(&[stream]);
        assert!(
            !String::from_utf8_lossy(&whole).contains("[58;"),
            "{whole:?}"
        );
        for cut in 0..=stream.len() {
            let (a, b) = stream.split_at(cut);
            assert_eq!(filtered(&[a, b]), whole, "cut at {cut}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(filtered(&bytes), whole, "one byte at a time");
    }
}

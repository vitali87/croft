//! SGR span parsing for the rendered ANSI log view (#257).
//!
//! A log file is a stream transcript, not a screen: it has unbounded line
//! width and no cursor. So this parses SGR (colour/attribute) sequences into
//! styled spans over the *stripped* text and discards every other escape —
//! cursor movement, OSC, scroll regions — rather than interpreting them.
//! Driving a real terminal grid instead would impose a fixed width the file
//! does not have.
//!
//! Colours stay symbolic ([`AnsiColor::Indexed`] for the low 16) so the
//! active theme's palette resolves them at paint time and a theme switch
//! recolours the view without reparsing.

use ratatui::style::Color;

/// A colour named by an SGR sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnsiColor {
    /// One of the 16 base slots, resolved through the theme's ANSI palette.
    /// Kept symbolic so a theme switch recolours without a reparse.
    Indexed(u8),
    /// A 256-colour cube / greyscale entry (SGR 38;5;n) outside the low 16.
    Palette256(u8),
    /// A 24-bit colour (SGR 38;2;r;g;b).
    Rgb(u8, u8, u8),
}

/// The style in force for a run of characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnsiStyle {
    pub fg: Option<AnsiColor>,
    pub bg: Option<AnsiColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    /// SGR 7. Swapping fg/bg is left to the painter, which knows the
    /// theme's default pair to swap against.
    pub inverse: bool,
    /// SGR 9, cleared by 29.
    pub strikeout: bool,
}

impl AnsiStyle {
    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// A run of characters sharing one style. `start`/`end` are byte offsets into
/// the STRIPPED line text, so a caller can slice the visible string directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnsiSpan {
    pub start: usize,
    pub end: usize,
    pub style: AnsiStyle,
}

/// One parsed line: the escape-free text plus the spans that colour it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnsiLine {
    pub text: String,
    pub spans: Vec<AnsiSpan>,
}

impl AnsiLine {
    /// A line with no escapes in it: its text in the default style.
    pub fn plain(text: impl Into<String>) -> Self {
        let text = text.into();
        let spans = if text.is_empty() {
            Vec::new()
        } else {
            vec![AnsiSpan {
                start: 0,
                end: text.len(),
                style: AnsiStyle::default(),
            }]
        };
        Self { text, spans }
    }

    /// Put `lead` in front of the line, in the default style, moving the
    /// spans along with the text they colour.
    pub fn prefix(&mut self, lead: &str) {
        if lead.is_empty() {
            return;
        }
        let n = lead.len();
        for span in &mut self.spans {
            span.start += n;
            span.end += n;
        }
        self.spans.insert(
            0,
            AnsiSpan {
                start: 0,
                end: n,
                style: AnsiStyle::default(),
            },
        );
        self.text.insert_str(0, lead);
    }
}

/// The parser state one output stream carries between its chunks: the SGR
/// state left in force, an escape sequence cut off mid-chunk, and the line
/// the stream is in the middle of. Each debug session keeps its own, one per
/// output category (#1501), since two programs' output is two streams, not
/// one terminal: a shared one let one session's cut `ESC[3` swallow the next
/// session's first letter, and its unreset colour paint the other's text.
///
/// A chunk is not a line (#932): `print("i =", i)` can reach a debug adapter
/// as `i =` and ` 0\n`, and an empty `print()` as a lone `\n`. A line ends at
/// its newline, blank or not, and the text after the last one stays open
/// until a later chunk ends it.
#[derive(Clone, Debug, Default)]
pub struct AnsiStream {
    style: AnsiStyle,
    cut: String,
    open: AnsiLine,
    /// A carriage return came after the open line's text: the next visible
    /// text replaces the line rather than extending it, as a progress bar's
    /// redraw does in a terminal. `\r\n` still just ends the line.
    rewind: bool,
}

/// How long an open line may grow before it is ended anyway: a program that
/// prints a dot per step and never a newline must not grow one line, and
/// the copy of it each chunk updates, without bound.
const OPEN_LINE_CAP: usize = 64 * 1024;

/// How long an escape sequence a chunk ends inside of may be held back
/// waiting for its end: an OSC with no terminator (an `ESC ]` in binary
/// output, say) would otherwise be kept, and rescanned on every chunk,
/// without bound. Past it the held bytes are dropped, as a terminal
/// swallows an escape it never sees the end of.
const ESCAPE_CAP: usize = 64 * 1024;

impl AnsiStream {
    /// Parse the next chunk and return the lines it ends, blank ones
    /// included. Text after its last newline joins the open line,
    /// [`open_line`](Self::open_line), and an escape sequence the chunk ends
    /// in the middle of waits for the next one.
    pub fn feed(&mut self, text: &str) -> Vec<AnsiLine> {
        let mut raw = std::mem::take(&mut self.cut);
        raw.push_str(text);
        let whole = raw.len() - unfinished_escape_len(&raw);
        self.cut = if raw.len() - whole > ESCAPE_CAP {
            String::new()
        } else {
            raw[whole..].to_string()
        };
        let mut ended = Vec::new();
        let mut rest = &raw[..whole];
        loop {
            let stop = rest.find(['\n', '\r']);
            self.append(&rest[..stop.unwrap_or(rest.len())]);
            let Some(at) = stop else { break };
            if rest.as_bytes()[at] == b'\n' {
                ended.push(std::mem::take(&mut self.open));
                self.rewind = false;
            } else {
                self.rewind = true;
            }
            rest = &rest[at + 1..];
        }
        if self.open.text.len() >= OPEN_LINE_CAP {
            ended.push(std::mem::take(&mut self.open));
            self.rewind = false;
        }
        ended
    }

    /// The line the stream is in the middle of, as it reads so far, or
    /// `None` when the last chunk ended at a newline.
    pub fn open_line(&self) -> Option<&AnsiLine> {
        (!self.open.text.is_empty()).then_some(&self.open)
    }

    /// End the stream: its open line, if it has one, as a finished line.
    pub fn finish(&mut self) -> Option<AnsiLine> {
        self.rewind = false;
        let line = std::mem::take(&mut self.open);
        (!line.text.is_empty()).then_some(line)
    }

    /// Add one piece of text with no line break in it to the open line.
    fn append(&mut self, raw: &str) {
        let piece = parse_line(raw, &mut self.style);
        if piece.text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.rewind) {
            self.open = AnsiLine::default();
        }
        let offset = self.open.text.len();
        self.open.text.push_str(&piece.text);
        for span in piece.spans {
            match self.open.spans.last_mut() {
                Some(last) if last.end == offset + span.start && last.style == span.style => {
                    last.end = offset + span.end;
                }
                _ => self.open.spans.push(AnsiSpan {
                    start: offset + span.start,
                    end: offset + span.end,
                    style: span.style,
                }),
            }
        }
    }
}

/// How many bytes at the end of `raw` are an escape sequence that has not
/// finished yet: a stream cut mid-sequence (a debug adapter's output event,
/// #1501) holds these back until the next chunk completes them, where
/// [`parse_line`] would drop a truncated CSI and print a lone ESC. Only the
/// last line counts, since a newline ends any line the parser reads.
pub fn unfinished_escape_len(raw: &str) -> usize {
    let line = raw.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let bytes = &raw.as_bytes()[line..];
    let Some(esc) = bytes.iter().rposition(|&b| b == 0x1b) else {
        return 0;
    };
    let tail = &bytes[esc..];
    let unfinished = match tail.get(1) {
        None => true,
        Some(b'[') => !tail[2..].iter().any(|b| (0x40..=0x7e).contains(b)),
        Some(b']' | b'P' | b'X' | b'^' | b'_') => !tail[2..].contains(&0x07),
        Some(b'(' | b')' | b'*' | b'+' | b'#') => tail.len() < 3,
        Some(_) => false,
    };
    if unfinished { tail.len() } else { 0 }
}

/// Parse one line, carrying `style` in and out so colours persist across
/// lines the way a terminal does (a log that sets red on one line and resets
/// three lines later paints all three red).
pub fn parse_line(raw: &str, style: &mut AnsiStyle) -> AnsiLine {
    let mut out = AnsiLine::default();
    parse_into(raw, style, &mut out);
    out
}

/// [`parse_line`] into a caller-owned line, so a bulk scan can reuse one
/// allocation instead of building a `String` and a span `Vec` per line.
///
/// There is ONE implementation of the stripping rules on purpose: a second
/// "just strip the escapes" copy would be the cheap thing to write and would
/// drift from this one the first time a sequence is handled differently, and
/// the two are compared by everything that trusts `text` (find, copy,
/// `path:line` scanning) to describe the same characters.
pub fn parse_into(raw: &str, style: &mut AnsiStyle, out: &mut AnsiLine) {
    out.text.clear();
    out.spans.clear();
    let mut run_start = 0usize;
    let mut run_style = *style;
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    let close_run = |out: &mut AnsiLine, end: usize, start: usize, st: AnsiStyle| {
        if end > start {
            out.spans.push(AnsiSpan {
                start,
                end,
                style: st,
            });
        }
    };

    while i < bytes.len() {
        if bytes[i] != 0x1b {
            // Copy through to the next ESC in one go; `raw` is valid UTF-8 and
            // ESC never appears inside a multi-byte sequence, so slicing at an
            // ESC boundary is always a char boundary.
            let next = bytes[i..].iter().position(|&b| b == 0x1b);
            let end = next.map(|n| i + n).unwrap_or(bytes.len());
            out.text.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        // An ESC at end-of-line has no sequence to close it: emit it as text
        // rather than swallowing a byte the file really contains.
        let Some(&next) = bytes.get(i + 1) else {
            out.text.push('\u{1b}');
            i += 1;
            continue;
        };
        match next {
            b'[' => {
                // CSI: params until a byte in 0x40..=0x7e ends it.
                let mut j = i + 2;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                if j >= bytes.len() {
                    // Truncated sequence (the file ends mid-escape): drop it.
                    i = bytes.len();
                    continue;
                }
                if bytes[j] == b'm' {
                    let params = &raw[i + 2..j];
                    let end = out.text.len();
                    close_run(out, end, run_start, run_style);
                    apply_sgr(params, style);
                    run_start = end;
                    run_style = *style;
                }
                // Every other CSI final byte (cursor movement, erase, …) is
                // dropped: a transcript has no cursor to move.
                i = j + 1;
            }
            b']' => {
                // OSC: ends at BEL or ST (ESC \). Dropped entirely — a title
                // or hyperlink has no meaning in a static buffer.
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
            }
            // Three-byte forms: charset selection (`ESC ( B`) and friends.
            b'(' | b')' | b'*' | b'+' | b'#' => i = next_boundary(raw, i + 3),
            // DCS / SOS / PM / APC carry a payload terminated like OSC, so
            // scanning to ST/BEL is the only way not to leak it as text.
            b'P' | b'X' | b'^' | b'_' => {
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
            }
            // A two-byte escape is `ESC` + one ASCII final byte (RI, NEL,
            // DECSC…). If the byte after ESC is NOT ASCII, this is not an
            // escape at all — it is a stray ESC in the text before a real
            // character. Dropping just the ESC keeps the character, where
            // advancing two bytes would swallow it (and, before the boundary
            // guard, could land mid-character and panic on the next slice).
            _ if next.is_ascii() => i += 2,
            _ => {
                out.text.push('\u{1b}');
                i += 1;
            }
        }
    }
    let end = out.text.len();
    close_run(out, end, run_start, run_style);
}

/// The next char boundary at or after `i`, clamped to the string's length.
/// Escape-consuming arms advance by a fixed byte count, which can land inside
/// a multi-byte character when a file carries a stray ESC before UTF-8 text;
/// slicing there panics.
fn next_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Apply one SGR parameter string to `style`. Unknown parameters are ignored
/// rather than aborting the sequence, matching what terminals do.
fn apply_sgr(params: &str, style: &mut AnsiStyle) {
    // A bare `ESC[m` means reset, same as `ESC[0m`.
    if params.is_empty() {
        style.reset();
        return;
    }
    let parts: Vec<&str> = params.split(';').collect();
    let mut k = 0usize;
    while k < parts.len() {
        // An empty parameter is a zero (`ESC[;31m` is reset then red).
        let n: u16 = if parts[k].is_empty() {
            0
        } else {
            match parts[k].parse() {
                Ok(v) => v,
                Err(_) => {
                    k += 1;
                    continue;
                }
            }
        };
        match n {
            0 => style.reset(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            7 => style.inverse = true,
            9 => style.strikeout = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            27 => style.inverse = false,
            29 => style.strikeout = false,
            30..=37 => style.fg = Some(AnsiColor::Indexed((n - 30) as u8)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(AnsiColor::Indexed((n - 40) as u8)),
            49 => style.bg = None,
            // Bright aliases occupy palette slots 8..15.
            90..=97 => style.fg = Some(AnsiColor::Indexed((n - 90 + 8) as u8)),
            100..=107 => style.bg = Some(AnsiColor::Indexed((n - 100 + 8) as u8)),
            38 | 48 => {
                let (colour, consumed) = extended_color(&parts[k + 1..]);
                if let Some(c) = colour {
                    if n == 38 {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                }
                k += consumed;
            }
            _ => {}
        }
        k += 1;
    }
}

/// Parse the tail of a `38`/`48` sequence: `5;n` (palette) or `2;r;g;b`
/// (truecolor). Returns the colour and how many extra parameters it ate, so a
/// malformed sequence consumes what it can instead of desynchronising the
/// rest of the parameter list.
fn extended_color(rest: &[&str]) -> (Option<AnsiColor>, usize) {
    let num = |s: &str| s.parse::<u16>().ok();
    match rest.first().and_then(|s| num(s)) {
        Some(5) => match rest.get(1).and_then(|s| num(s)) {
            Some(v) if v < 256 => {
                let v = v as u8;
                // The low 16 stay symbolic so the theme palette owns them.
                let c = if v < 16 {
                    AnsiColor::Indexed(v)
                } else {
                    AnsiColor::Palette256(v)
                };
                (Some(c), 2)
            }
            _ => (None, 1),
        },
        Some(2) => {
            let r = rest.get(1).and_then(|s| num(s));
            let g = rest.get(2).and_then(|s| num(s));
            let b = rest.get(3).and_then(|s| num(s));
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) if r < 256 && g < 256 && b < 256 => {
                    (Some(AnsiColor::Rgb(r as u8, g as u8, b as u8)), 4)
                }
                _ => (None, 1),
            }
        }
        _ => (None, 0),
    }
}

/// Whether `sample` looks like ANSI-coloured output: an SGR sequence in the
/// sniffed prefix. Deliberately narrower than "contains ESC" — a file full of
/// cursor movement is a terminal recording, not a colour log, and rendering
/// it as if the escapes were decoration would mislead.
pub fn looks_like_ansi(sample: &str) -> bool {
    let b = sample.as_bytes();
    for i in 0..b.len() {
        if b[i] != 0x1b || b.get(i + 1) != Some(&b'[') {
            continue;
        }
        let mut j = i + 2;
        while j < b.len() && !(0x40..=0x7e).contains(&b[j]) {
            j += 1;
        }
        if b.get(j) == Some(&b'm') {
            return true;
        }
    }
    false
}

/// Resolve one parsed ANSI colour against the active theme, so the rendered
/// log matches what a terminal pane would show under the same theme. The low
/// 16 stay symbolic until here precisely so a theme switch recolours without
/// reparsing the file.
pub(crate) fn ansi_color_to_tui(
    c: crate::ansi_text::AnsiColor,
    theme: crate::theme::Theme,
) -> Color {
    use crate::ansi_text::AnsiColor;
    match c {
        AnsiColor::Indexed(i) => {
            let p = theme.ansi();
            let (r, g, b) = p[(i as usize).min(15)];
            Color::Rgb(r, g, b)
        }
        // The 6x6x6 cube and the 24-step greyscale ramp are fixed by the
        // xterm spec, not by the theme, so they are computed rather than
        // looked up.
        AnsiColor::Palette256(i) => {
            let i = i as u16;
            if i < 232 {
                let n = i - 16;
                let lvl = |v: u16| -> u8 { if v == 0 { 0 } else { (55 + v * 40) as u8 } };
                Color::Rgb(lvl(n / 36), lvl((n / 6) % 6), lvl(n % 6))
            } else {
                let v = (8 + (i - 232) * 10) as u8;
                Color::Rgb(v, v, v)
            }
        }
        AnsiColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> AnsiLine {
        let mut st = AnsiStyle::default();
        parse_line(raw, &mut st)
    }

    fn texts(lines: &[AnsiLine]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    /// SGR plain text, basic/bright/256/truecolor sequences, resets (bare and
    /// empty params), and cross-line style persistence all parse accurately.
    #[test]
    fn sgr_colors_resets_and_cross_line_persistence() {
        let plain = parse("hello");
        assert_eq!(plain.text, "hello");
        assert_eq!(plain.spans.len(), 1);
        assert_eq!(plain.spans[0].style, AnsiStyle::default());

        let basic = parse("\u{1b}[31mred\u{1b}[0m plain");
        assert_eq!(basic.text, "red plain", "escapes never reach the text");
        assert_eq!(basic.spans[0].style.fg, Some(AnsiColor::Indexed(1)));
        assert_eq!(&basic.text[basic.spans[0].start..basic.spans[0].end], "red");
        assert_eq!(basic.spans[1].style, AnsiStyle::default());

        let fg_cases = [
            (
                "bright fg",
                "\u{1b}[91mbright\u{1b}[0m",
                AnsiColor::Indexed(9),
            ),
            (
                "256-color",
                "\u{1b}[38;5;208morange\u{1b}[0m",
                AnsiColor::Palette256(208),
            ),
            // Low 16 stay symbolic even in 256-colour form so the theme owns them.
            (
                "256-color low 16",
                "\u{1b}[38;5;3myellow\u{1b}[0m",
                AnsiColor::Indexed(3),
            ),
            (
                "truecolor",
                "\u{1b}[38;2;10;20;30mrgb\u{1b}[0m",
                AnsiColor::Rgb(10, 20, 30),
            ),
        ];
        for (label, raw, expected_fg) in fg_cases {
            let line = parse(raw);
            assert_eq!(line.spans[0].style.fg, Some(expected_fg), "{label}");
        }
        assert_eq!(
            parse("\u{1b}[103mbg\u{1b}[0m").spans[0].style.bg,
            Some(AnsiColor::Indexed(11)),
            "bright bg"
        );

        // Truecolor consumes its r;g;b params without swallowing trailing bold.
        let tc_bold = parse("\u{1b}[38;2;1;2;3;1mx\u{1b}[0m");
        assert_eq!(tc_bold.spans[0].style.fg, Some(AnsiColor::Rgb(1, 2, 3)));
        assert!(tc_bold.spans[0].style.bold, "trailing 1 is still bold");

        // Bare `ESC[m` and leading empty parameter `ESC[;31m` both reset first.
        let mut st = AnsiStyle {
            bold: true,
            fg: Some(AnsiColor::Indexed(2)),
            ..Default::default()
        };
        parse_line("\u{1b}[mx", &mut st);
        assert_eq!(st, AnsiStyle::default(), "ESC[m is a reset");
        let empty_param = parse("\u{1b}[1m\u{1b}[;31mx");
        let last_style = empty_param.spans.last().unwrap().style;
        assert_eq!(last_style.fg, Some(AnsiColor::Indexed(1)));
        assert!(!last_style.bold, "empty parameter reset bold before red");

        // Style carries across lines like a terminal until reset.
        let mut st = AnsiStyle::default();
        let a = parse_line("\u{1b}[31mred starts", &mut st);
        let b = parse_line("still red", &mut st);
        let c = parse_line("\u{1b}[0mplain", &mut st);
        assert_eq!(a.spans[0].style.fg, Some(AnsiColor::Indexed(1)));
        assert_eq!(b.spans[0].style.fg, Some(AnsiColor::Indexed(1)));
        assert_eq!(c.spans[0].style.fg, None);
    }

    /// Bold, italic, underline, and strikeout (SGR 9/29) set and clear
    /// independently without disturbing other active attributes.
    #[test]
    fn sgr_attributes_set_and_clear_independently() {
        let l = parse("\u{1b}[1;3;4;9ma\u{1b}[23mb\u{1b}[24mc\u{1b}[22md\u{1b}[29me");
        assert_eq!(l.text, "abcde");
        let s = |i: usize| l.spans[i].style;
        assert!(s(0).bold && s(0).italic && s(0).underline && s(0).strikeout);
        assert!(s(1).bold && !s(1).italic && s(1).underline && s(1).strikeout);
        assert!(s(2).bold && !s(2).underline && s(2).strikeout);
        assert!(!s(3).bold && s(3).strikeout);
        assert!(!s(4).strikeout);
    }

    /// Non-SGR escapes (cursor, OSC/OSC-8, 2-byte) are stripped, malformed or
    /// truncated sequences never panic or eat text, and UTF-8 boundaries hold.
    #[test]
    fn non_sgr_malformed_and_multibyte_escapes() {
        let cases = [
            (
                "cursor, erase, OSC BEL",
                "\u{1b}[2Ka\u{1b}[10;20Hb\u{1b}]0;title\u{7}c",
                "abc",
            ),
            (
                "OSC-8 ST hyperlink",
                "\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("real 2-byte escape", "\u{1b}7saved", "saved"),
            ("overflow SGR param", "\u{1b}[999999999999m x", " x"),
            ("truncated 256-color", "\u{1b}[38;5mtruncated", "truncated"),
            ("short truecolor", "\u{1b}[38;2;1;2mshort", "short"),
            ("trailing lone ESC kept", "tail\u{1b}", "tail\u{1b}"),
            ("unterminated CSI at EOF dropped", "head\u{1b}[31", "head"),
            // Stray ESC before non-ASCII UTF-8 is kept rather than panicking mid-char.
            (
                "ESC before 2-byte UTF-8",
                "\u{1b}\u{e9} tail",
                "\u{1b}\u{e9} tail",
            ),
            (
                "ESC before 4-byte UTF-8",
                "\u{1b}\u{1F642} tail",
                "\u{1b}\u{1F642} tail",
            ),
        ];
        for (label, raw, expected) in cases {
            assert_eq!(parse(raw).text, expected, "{label}");
        }

        let utf8 = parse("héllo \u{1b}[31mwörld 🙂\u{1b}[0m ok");
        assert_eq!(utf8.text, "héllo wörld 🙂 ok");
        for span in &utf8.spans {
            assert!(utf8.text.is_char_boundary(span.start) && utf8.text.is_char_boundary(span.end));
        }
        assert_eq!(
            &utf8.text[utf8.spans[1].start..utf8.spans[1].end],
            "wörld 🙂"
        );
    }

    /// Sniffing requires an SGR sequence, and `unfinished_escape_len` holds
    /// back only incomplete trailing escapes on the last line (#1501).
    #[test]
    fn looks_like_ansi_and_unfinished_escape_detection() {
        let sniff_cases = [
            ("plain + SGR", "plain \u{1b}[31mred", true),
            ("compound SGR", "\u{1b}[1;32mok", true),
            (
                "cursor/erase screen recording",
                "\u{1b}[2J\u{1b}[10;1H",
                false,
            ),
            ("no escapes", "no escapes here", false),
            ("truncated CSI", "\u{1b}[31", false),
        ];
        for (label, sample, expected) in sniff_cases {
            assert_eq!(looks_like_ansi(sample), expected, "{label}");
        }

        let unfinished_cases = [
            ("cut CSI param", "ok \u{1b}[3", 3),
            ("cut CSI opener", "ok \u{1b}[", 2),
            ("lone trailing ESC", "ok \u{1b}", 1),
            ("unterminated OSC", "\u{1b}]0;title", 9),
            ("cut CSI on last line", "a\n\u{1b}[1;3", 5),
            ("empty", "", 0),
            ("plain text", "plain [31m text", 0),
            ("complete SGR", "\u{1b}[31mred\u{1b}[0m", 0),
            ("complete OSC BEL", "\u{1b}]0;title\u{7}after", 0),
            ("complete OSC ST", "\u{1b}]8;;x\u{1b}\\", 0),
            ("cut CSI ended by newline", "\u{1b}[3\nnext", 0),
        ];
        for (label, raw, expected) in unfinished_cases {
            assert_eq!(unfinished_escape_len(raw), expected, "{label}");
        }
    }

    /// `AnsiLine::plain` handles empty/non-empty text and `prefix` shifts
    /// existing styled spans alongside the prepended text.
    #[test]
    fn ansi_line_plain_and_prefix() {
        let mut line = parse("\u{1b}[31mred\u{1b}[0m done");
        line.prefix("[A] ");
        assert_eq!(line.text, "[A] red done");
        let red: Vec<&str> = line
            .spans
            .iter()
            .filter(|s| s.style.fg == Some(AnsiColor::Indexed(1)))
            .map(|s| &line.text[s.start..s.end])
            .collect();
        assert_eq!(red, ["red"]);
        assert_eq!(line.spans[0].style, AnsiStyle::default());
        assert!(AnsiLine::plain("").spans.is_empty());
        assert_eq!(AnsiLine::plain("x").text, "x");
    }

    /// Streams assemble lines across chunks, preserve blank lines and `\r\n`,
    /// rewrite in place on bare `\r`, and merge same-colour spans (#932).
    #[test]
    fn stream_chunks_carriage_return_and_color_continuity() {
        let mut stream = AnsiStream::default();
        assert!(texts(&stream.feed("print: i =")).is_empty());
        assert_eq!(stream.open_line().unwrap().text, "print: i =");
        let mut lines = stream.feed(" 0\n");
        assert_eq!(stream.open_line(), None);
        for chunk in ["\n", "Section 2\n"] {
            lines.extend(stream.feed(chunk));
        }
        assert_eq!(texts(&lines), ["print: i = 0", "", "Section 2"]);
        assert_eq!(texts(&stream.feed("a\n\nb\r\nc")), ["a", "", "b"]);
        assert_eq!(stream.finish().unwrap().text, "c");
        assert_eq!(stream.finish(), None);

        // Carriage return redraws in place; bare `\r` keeps text until overwritten.
        stream.feed("\r 10%|#");
        stream.feed("\r 50%|#####");
        assert_eq!(stream.open_line().unwrap().text, " 50%|#####");
        stream.feed("\r");
        assert_eq!(stream.open_line().unwrap().text, " 50%|#####");
        assert_eq!(
            texts(&stream.feed("100%|##########\n")),
            ["100%|##########"]
        );
        assert!(texts(&stream.feed("done\r")).is_empty());
        assert_eq!(texts(&stream.feed("\n")), ["done"]);

        // Colour carries across chunks of one line with adjacent runs merged.
        stream.feed("\u{1b}[31mred");
        let colored = stream.feed(" still\u{1b}[0m plain\n").remove(0);
        assert_eq!(colored.text, "red still plain");
        assert_eq!(colored.spans.len(), 2, "{:?}", colored.spans);
        assert_eq!(
            (colored.spans[0].end, colored.spans[0].style.fg),
            (9, Some(AnsiColor::Indexed(1)))
        );
        assert_eq!(colored.spans[1].style.fg, None);
    }

    /// Runaway open lines and unterminated escapes are bounded at their caps so
    /// streams never grow without limit and subsequent output still flows.
    #[test]
    fn stream_enforces_open_line_and_escape_caps() {
        let mut stream = AnsiStream::default();
        let mut ended = Vec::new();
        for _ in 0..OPEN_LINE_CAP {
            ended.extend(stream.feed("."));
        }
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].text.len(), OPEN_LINE_CAP);
        assert_eq!(ended[0].spans.len(), 1, "one run, not one per dot");
        assert_eq!(stream.open_line(), None);

        let mut esc_stream = AnsiStream::default();
        esc_stream.feed("\u{1b}]0;");
        let chunk = "x".repeat(1024);
        for _ in 0..ESCAPE_CAP / chunk.len() + 2 {
            esc_stream.feed(&chunk);
            assert!(
                esc_stream.cut.len() <= ESCAPE_CAP,
                "{} held back",
                esc_stream.cut.len()
            );
        }
        let flushed = esc_stream.feed("done\n");
        assert!(flushed.last().unwrap().text.ends_with("done"));
    }
}

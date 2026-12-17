//! Custom zero-allocation ANSI terminal backend for `ratatui`.
//!
//! Replaces `CrosstermBackend` on the live render path with a tight compositor
//! tailored for croft's full-screen truecolor IDE frames:
//!
//! 1. **Independent fg / bg / modifier state tracking**: `CrosstermBackend`
//!    emits both `38;2;...` and `48;2;...` whenever either colour changes,
//!    repeating the unchanged editor background on nearly every syntax token.
//!    `CroftAnsiBackend` tracks `fg`, `bg`, and `modifier` independently and
//!    merges all delta attributes into one combined SGR (`\x1b[...m`).
//! 2. **Relative cursor moves**: uses `\x1b[H`, `\r`, `\r\n`, `\x1b[nC`, and
//!    col-1 `\x1b[rH` instead of full `\x1b[r;cH` whenever shorter.
//! 3. **ECMA-48 `REP` (`\x1b[nb`)** on terminals known to support it: collapses
//!    runs of 6+ identical printable ASCII cells (trailing whitespace, rules)
//!    into 5–6 bytes. Disabled for `Apple_Terminal`, `linux`, `screen`, etc.
//! 4. **Single-syscall synchronized frames**: `begin_frame()` / `end_frame_and_flush()`
//!    wraps `\x1b[?2026h`, ratatui's diff, caret style, inline images, minimap,
//!    chrome badges, tooltips, and `\x1b[?2026l` into one reusable `Vec<u8>`
//!    buffer written in a single `write_all` + `flush` syscall.

use std::io::{self, Write};

use ratatui::{
    backend::{Backend, ClearType, WindowSize},
    buffer::Cell,
    layout::{Position, Size},
    style::{Color, Modifier},
};

/// DEC private mode 2026: begin synchronized update.
const BEGIN_SYNC_UPDATE: &[u8] = b"\x1b[?2026h";
/// DEC private mode 2026: end synchronized update.
pub(crate) const END_SYNC_UPDATE: &[u8] = b"\x1b[?2026l";

/// Minimum run length of identical printable ASCII bytes before using ECMA-48
/// `REP` (`<ch>\x1b[{n-1}b`, 5–6 bytes).
const REP_MIN_RUN: u16 = 6;

/// Returns whether the host terminal reliably supports ECMA-48 `REP` (CSI Ps b).
///
/// Conservative allowlist: enabled for modern terminals that implement `REP`
/// (xterm, WezTerm, Kitty, Ghostty, Alacritty, iTerm2, Foot, Rio, tmux) and
/// disabled for `Apple_Terminal`, `screen`, `linux`, `dumb`, `vt100`, or
/// unknown terminals.
pub fn supports_rep() -> bool {
    let term_program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    if term_program.eq_ignore_ascii_case("Apple_Terminal") {
        return false;
    }
    let term = std::env::var("TERM").unwrap_or_default();
    let term_lower = term.to_ascii_lowercase();
    if term_lower.starts_with("dumb")
        || term_lower.starts_with("linux")
        || term_lower.starts_with("vt100")
        || term_lower.starts_with("screen")
    {
        return false;
    }
    if std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("WEZTERM_PANE").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some()
    {
        return true;
    }
    if matches!(
        term_program.as_str(),
        "WezTerm" | "iTerm.app" | "ghostty" | "Alacritty" | "Rio" | "vscode"
    ) {
        return true;
    }
    term_lower.starts_with("xterm")
        || term_lower.contains("kitty")
        || term_lower.contains("ghostty")
        || term_lower.contains("wezterm")
        || term_lower.contains("alacritty")
        || term_lower.starts_with("foot")
        || term_lower.starts_with("tmux")
}

/// Custom ANSI backend wrapping any `Write` sink with a single reusable frame
/// buffer, independent SGR delta emission, and optional synchronized-frame
/// batching.
pub struct CroftAnsiBackend<W: Write> {
    writer: W,
    buf: Vec<u8>,
    batching: bool,
    rep_enabled: bool,
}

impl<W: Write> CroftAnsiBackend<W> {
    /// Construct a new backend wrapping `writer`, auto-detecting `REP` support
    /// from the terminal environment.
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::with_capacity(64 * 1024),
            batching: false,
            rep_enabled: supports_rep(),
        }
    }

    /// Construct a backend with an explicit `REP` toggle for deterministic
    /// unit tests.
    #[cfg(test)]
    pub fn with_rep(writer: W, rep_enabled: bool) -> Self {
        Self {
            writer,
            buf: Vec::with_capacity(4096),
            batching: false,
            rep_enabled,
        }
    }

    /// Open a synchronized frame: appends `\x1b[?2026h` and defers all
    /// `Backend::flush` / `Write::flush` calls until [`Self::end_frame_and_flush`].
    pub fn begin_frame(&mut self) {
        self.batching = true;
        self.buf.extend_from_slice(BEGIN_SYNC_UPDATE);
    }

    /// Close the synchronized frame with `\x1b[?2026l`, emit the entire
    /// buffered frame in one `write_all` call, and flush the underlying sink.
    pub fn end_frame_and_flush(&mut self) -> io::Result<()> {
        self.buf.extend_from_slice(END_SYNC_UPDATE);
        self.batching = false;
        self.flush_buf_and_writer()
    }

    /// Discard any incomplete synchronized frame and exit batching mode so
    /// subsequent writes (such as teardown escapes after a draw error) go
    /// directly to the underlying writer.
    pub fn abort_frame(&mut self) {
        self.buf.clear();
        self.batching = false;
    }

    /// Drain `self.buf` into `self.writer` in a single `write_all` call and
    /// flush `self.writer`.
    fn flush_buf_and_writer(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let res = self.writer.write_all(&self.buf);
            self.buf.clear();
            res?;
        }
        self.writer.flush()
    }

    /// Flush immediately when not inside a [`Self::begin_frame`] batch.
    #[inline]
    fn flush_if_unbatched(&mut self) -> io::Result<()> {
        if self.batching {
            Ok(())
        } else {
            self.flush_buf_and_writer()
        }
    }
}

impl<W: Write> Write for CroftAnsiBackend<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.batching {
            self.buf.extend_from_slice(data);
            Ok(data.len())
        } else {
            if !self.buf.is_empty() {
                let res = self.writer.write_all(&self.buf);
                self.buf.clear();
                res?;
            }
            self.writer.write(data)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_if_unbatched()
    }
}

/// Format an unsigned byte in decimal directly into `buf` without `core::fmt`.
#[inline]
fn push_u8(buf: &mut Vec<u8>, n: u8) {
    if n >= 100 {
        buf.push(b'0' + (n / 100));
        buf.push(b'0' + ((n / 10) % 10));
        buf.push(b'0' + (n % 10));
    } else if n >= 10 {
        buf.push(b'0' + (n / 10));
        buf.push(b'0' + (n % 10));
    } else {
        buf.push(b'0' + n);
    }
}

/// Format a `u16` in decimal directly into `buf` without `core::fmt`.
#[inline]
fn push_u16(buf: &mut Vec<u8>, mut n: u16) {
    let mut digits = [0u8; 5];
    let mut i = 5;
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    buf.extend_from_slice(&digits[i..]);
}

/// Push a `;` SGR parameter separator before every parameter after the first.
#[inline]
fn push_sgr_sep(buf: &mut Vec<u8>, first: &mut bool) {
    if *first {
        *first = false;
    } else {
        buf.push(b';');
    }
}

/// Append the SGR parameter code(s) for a foreground or background `Color`.
#[inline]
fn push_color_sgr(buf: &mut Vec<u8>, color: Color, is_bg: bool, first: &mut bool) {
    push_sgr_sep(buf, first);
    let base: u8 = if is_bg { 40 } else { 30 };
    let bright: u8 = if is_bg { 100 } else { 90 };
    match color {
        Color::Reset => push_u8(buf, base + 9),
        Color::Black => push_u8(buf, base),
        Color::Red => push_u8(buf, base + 1),
        Color::Green => push_u8(buf, base + 2),
        Color::Yellow => push_u8(buf, base + 3),
        Color::Blue => push_u8(buf, base + 4),
        Color::Magenta => push_u8(buf, base + 5),
        Color::Cyan => push_u8(buf, base + 6),
        Color::Gray => push_u8(buf, base + 7),
        Color::DarkGray => push_u8(buf, bright),
        Color::LightRed => push_u8(buf, bright + 1),
        Color::LightGreen => push_u8(buf, bright + 2),
        Color::LightYellow => push_u8(buf, bright + 3),
        Color::LightBlue => push_u8(buf, bright + 4),
        Color::LightMagenta => push_u8(buf, bright + 5),
        Color::LightCyan => push_u8(buf, bright + 6),
        Color::White => push_u8(buf, bright + 7),
        Color::Indexed(idx) => {
            buf.extend_from_slice(if is_bg { b"48;5;" } else { b"38;5;" });
            push_u8(buf, idx);
        }
        Color::Rgb(r, g, b) => {
            buf.extend_from_slice(if is_bg { b"48;2;" } else { b"38;2;" });
            push_u8(buf, r);
            buf.push(b';');
            push_u8(buf, g);
            buf.push(b';');
            push_u8(buf, b);
        }
    }
}

/// Emit one combined SGR sequence `\x1b[...m` transitioning `(fg, bg, modifier)`
/// to `(cell.fg, cell.bg, cell.modifier)`.
#[inline]
fn emit_style_diff(
    buf: &mut Vec<u8>,
    cur_fg: &mut Color,
    cur_bg: &mut Color,
    cur_mod: &mut Modifier,
    next_fg: Color,
    next_bg: Color,
    next_mod: Modifier,
) {
    if *cur_fg == next_fg && *cur_bg == next_bg && *cur_mod == next_mod {
        return;
    }
    buf.extend_from_slice(b"\x1b[");
    let mut first = true;

    if *cur_mod != next_mod {
        let removed = *cur_mod - next_mod;
        let added = next_mod - *cur_mod;

        if removed.contains(Modifier::REVERSED) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"27");
        }
        if removed.contains(Modifier::BOLD) || removed.contains(Modifier::DIM) {
            // SGR 22 resets both bold and dim; re-enable whichever stays active.
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"22");
            if next_mod.contains(Modifier::DIM) {
                buf.extend_from_slice(b";2");
            }
            if next_mod.contains(Modifier::BOLD) {
                buf.extend_from_slice(b";1");
            }
        }
        if removed.contains(Modifier::ITALIC) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"23");
        }
        if removed.contains(Modifier::UNDERLINED) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"24");
        }
        if removed.contains(Modifier::CROSSED_OUT) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"29");
        }
        if removed.contains(Modifier::SLOW_BLINK) || removed.contains(Modifier::RAPID_BLINK) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"25");
        }
        if removed.contains(Modifier::HIDDEN) {
            push_sgr_sep(buf, &mut first);
            buf.extend_from_slice(b"28");
        }

        if added.contains(Modifier::REVERSED) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'7');
        }
        if added.contains(Modifier::BOLD) && !removed.contains(Modifier::DIM) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'1');
        }
        if added.contains(Modifier::DIM) && !removed.contains(Modifier::BOLD) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'2');
        }
        if added.contains(Modifier::ITALIC) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'3');
        }
        if added.contains(Modifier::UNDERLINED) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'4');
        }
        if added.contains(Modifier::CROSSED_OUT) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'9');
        }
        if added.contains(Modifier::SLOW_BLINK) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'5');
        }
        if added.contains(Modifier::RAPID_BLINK) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'6');
        }
        if added.contains(Modifier::HIDDEN) {
            push_sgr_sep(buf, &mut first);
            buf.push(b'8');
        }
        *cur_mod = next_mod;
    }

    if *cur_fg != next_fg {
        push_color_sgr(buf, next_fg, false, &mut first);
        *cur_fg = next_fg;
    }
    if *cur_bg != next_bg {
        push_color_sgr(buf, next_bg, true, &mut first);
        *cur_bg = next_bg;
    }
    buf.push(b'm');
}

/// Emit the shortest cursor move from `cursor_pos` to `(x, y)` (0-based).
#[inline]
fn emit_move_to(buf: &mut Vec<u8>, cursor_pos: Option<(u16, u16)>, x: u16, y: u16) {
    if let Some((cx, cy)) = cursor_pos {
        if cx == x && cy == y {
            return;
        }
        if cy == y {
            if x == 0 {
                buf.push(b'\r');
                return;
            }
            if x > cx {
                let dx = x - cx;
                buf.extend_from_slice(b"\x1b[");
                if dx > 1 {
                    push_u16(buf, dx);
                }
                buf.push(b'C');
                return;
            }
        } else if y == cy.saturating_add(1) && x == 0 {
            buf.extend_from_slice(b"\r\n");
            return;
        }
    }
    if x == 0 && y == 0 {
        buf.extend_from_slice(b"\x1b[H");
    } else if x == 0 {
        buf.extend_from_slice(b"\x1b[");
        push_u16(buf, y + 1);
        buf.push(b'H');
    } else {
        buf.extend_from_slice(b"\x1b[");
        push_u16(buf, y + 1);
        buf.push(b';');
        push_u16(buf, x + 1);
        buf.push(b'H');
    }
}

/// Flush a pending run of identical printable ASCII bytes using `REP` when
/// enabled and profitable, otherwise repeating the raw byte.
#[inline]
fn flush_ascii_run(buf: &mut Vec<u8>, ch: u8, count: u16, rep_enabled: bool) {
    if count == 0 {
        return;
    }
    if rep_enabled && count >= REP_MIN_RUN {
        buf.push(ch);
        buf.extend_from_slice(b"\x1b[");
        push_u16(buf, count - 1);
        buf.push(b'b');
    } else {
        buf.resize(buf.len() + count as usize, ch);
    }
}

/// Single-byte printable ASCII check for `REP` eligibility and exact 1-cell
/// width tracking.
#[inline]
fn single_printable_ascii(sym: &str) -> Option<u8> {
    let bytes = sym.as_bytes();
    if bytes.len() == 1 && (0x20..=0x7e).contains(&bytes[0]) {
        Some(bytes[0])
    } else {
        None
    }
}

/// True for single-scalar Unicode box-drawing and block-element glyphs whose
/// terminal advance width is universally 1 cell.
#[inline]
fn is_single_cell_box_drawing(sym: &str) -> bool {
    let mut chars = sym.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('\u{2500}'..='\u{259f}'), None)
    )
}

impl<W: Write> Backend for CroftAnsiBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut fg = Color::Reset;
        let mut bg = Color::Reset;
        let mut modifier = Modifier::empty();
        // Known terminal cursor position (0-based) right after the last written
        // cell, or `None` when uncertain (start of frame or after a glyph whose
        // terminal width could vary, such as emoji/CJK/combining marks).
        let mut cursor_pos: Option<(u16, u16)> = None;
        // Pending consecutive run of identical printable ASCII cells with the
        // current `(fg, bg, modifier)`: `(byte, next_expected_x, y, count)`.
        let mut pending_run: Option<(u8, u16, u16, u16)> = None;

        for (x, y, cell) in content {
            let sym = cell.symbol();
            let ascii = single_printable_ascii(sym);

            if let Some((run_ch, next_x, run_y, run_count)) = pending_run {
                if y == run_y
                    && x == next_x
                    && ascii == Some(run_ch)
                    && cell.fg == fg
                    && cell.bg == bg
                    && cell.modifier == modifier
                {
                    pending_run = Some((run_ch, next_x.saturating_add(1), run_y, run_count + 1));
                    cursor_pos = Some((next_x.saturating_add(1), run_y));
                    continue;
                }
                flush_ascii_run(&mut self.buf, run_ch, run_count, self.rep_enabled);
                pending_run = None;
            }

            emit_move_to(&mut self.buf, cursor_pos, x, y);
            emit_style_diff(
                &mut self.buf,
                &mut fg,
                &mut bg,
                &mut modifier,
                cell.fg,
                cell.bg,
                cell.modifier,
            );

            if let Some(ch) = ascii {
                pending_run = Some((ch, x.saturating_add(1), y, 1));
                cursor_pos = Some((x.saturating_add(1), y));
            } else {
                self.buf.extend_from_slice(sym.as_bytes());
                cursor_pos = if is_single_cell_box_drawing(sym) {
                    Some((x.saturating_add(1), y))
                } else {
                    None
                };
            }
        }

        if let Some((run_ch, _, _, run_count)) = pending_run {
            flush_ascii_run(&mut self.buf, run_ch, run_count, self.rep_enabled);
        }
        if fg != Color::Reset || bg != Color::Reset || !modifier.is_empty() {
            self.buf.extend_from_slice(b"\x1b[0m");
        }
        Ok(())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.buf.resize(self.buf.len() + n as usize, b'\n');
        self.flush_if_unbatched()
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.buf.extend_from_slice(b"\x1b[?25l");
        self.flush_if_unbatched()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.buf.extend_from_slice(b"\x1b[?25h");
        self.flush_if_unbatched()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        crossterm::cursor::position()
            .map(|(x, y)| Position { x, y })
            .map_err(io::Error::other)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let Position { x, y } = position.into();
        emit_move_to(&mut self.buf, None, x, y);
        self.flush_if_unbatched()
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        let seq: &[u8] = match clear_type {
            ClearType::All => b"\x1b[2J",
            ClearType::AfterCursor => b"\x1b[J",
            ClearType::BeforeCursor => b"\x1b[1J",
            ClearType::CurrentLine => b"\x1b[2K",
            ClearType::UntilNewLine => b"\x1b[K",
        };
        self.buf.extend_from_slice(seq);
        self.flush_if_unbatched()
    }

    fn size(&self) -> io::Result<Size> {
        let (width, height) = crossterm::terminal::size()?;
        Ok(Size { width, height })
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        let crossterm::terminal::WindowSize {
            columns,
            rows,
            width,
            height,
        } = crossterm::terminal::window_size()?;
        Ok(WindowSize {
            columns_rows: Size {
                width: columns,
                height: rows,
            },
            pixels: Size { width, height },
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_if_unbatched()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(sym: &str, fg: Color, bg: Color, modifier: Modifier) -> Cell {
        let mut c = Cell::default();
        c.set_symbol(sym);
        c.set_fg(fg);
        c.set_bg(bg);
        c.modifier = modifier;
        c
    }

    /// Independent fg/bg tracking emits the shared background exactly once
    /// across multiple syntax tokens instead of repeating `48;2;...` per token.
    #[test]
    fn draw_tracks_fg_bg_independently_and_merges_sgr() {
        let bg = Color::Rgb(0x1e, 0x1e, 0x1e);
        let c0 = cell("f", Color::Rgb(0x56, 0x9c, 0xd6), bg, Modifier::BOLD);
        let c1 = cell("n", Color::Rgb(0x56, 0x9c, 0xd6), bg, Modifier::BOLD);
        let c2 = cell(" ", Color::Rgb(0xd4, 0xd4, 0xd4), bg, Modifier::empty());
        let c3 = cell("x", Color::Rgb(0xdc, 0xdc, 0xaa), bg, Modifier::ITALIC);

        let mut backend = CroftAnsiBackend::with_rep(Vec::new(), false);
        backend
            .draw([(0, 0, &c0), (1, 0, &c1), (2, 0, &c2), (3, 0, &c3)].into_iter())
            .unwrap();
        Backend::flush(&mut backend).unwrap();

        let out = String::from_utf8(backend.writer).unwrap();
        assert_eq!(out.matches("48;2;30;30;30").count(), 1, "got: {out:?}");
        assert!(out.contains("\x1b[1;38;2;86;156;214;48;2;30;30;30mfn"));
        assert!(out.contains("\x1b[22;38;2;212;212;212m "));
        assert!(out.contains("\x1b[3;38;2;220;220;170mx"));
        assert!(out.ends_with("\x1b[0m"));
    }

    /// Runs of 6+ identical printable ASCII bytes collapse into ECMA-48 `REP`
    /// when enabled, and expand literally when disabled (e.g. Terminal.app).
    #[test]
    fn draw_uses_rep_only_when_enabled() {
        let bg = Color::Rgb(10, 20, 30);
        let cells: Vec<Cell> = (0..12)
            .map(|_| cell(" ", Color::Reset, bg, Modifier::empty()))
            .collect();

        let mut with_rep = CroftAnsiBackend::with_rep(Vec::new(), true);
        with_rep
            .draw(cells.iter().enumerate().map(|(i, c)| (i as u16, 0, c)))
            .unwrap();
        Backend::flush(&mut with_rep).unwrap();
        let s_rep = String::from_utf8(with_rep.writer).unwrap();
        assert!(s_rep.contains(" \x1b[11b"), "got: {s_rep:?}");

        let mut no_rep = CroftAnsiBackend::with_rep(Vec::new(), false);
        no_rep
            .draw(cells.iter().enumerate().map(|(i, c)| (i as u16, 0, c)))
            .unwrap();
        Backend::flush(&mut no_rep).unwrap();
        let s_plain = String::from_utf8(no_rep.writer).unwrap();
        assert!(!s_plain.contains("\x1b[11b"), "got: {s_plain:?}");
        assert!(s_plain.contains("            "));
    }

    /// Relative cursor moves emit `\x1b[nC`, `\r\n`, and col-1 `\x1b[rH`.
    #[test]
    fn draw_uses_compact_relative_cursor_moves() {
        let c = cell("a", Color::Reset, Color::Reset, Modifier::empty());
        let mut backend = CroftAnsiBackend::with_rep(Vec::new(), false);
        backend
            .draw([(0, 0, &c), (4, 0, &c), (0, 1, &c), (0, 5, &c)].into_iter())
            .unwrap();
        Backend::flush(&mut backend).unwrap();
        let out = String::from_utf8(backend.writer).unwrap();
        assert_eq!(out, "\x1b[Ha\x1b[3Ca\r\na\x1b[6Ha");
    }

    /// Synchronized frame batching emits everything — hide_cursor, draw,
    /// inline overlays, show_cursor, and `?2026h`/`?2026l` — in ONE write call.
    #[test]
    fn begin_frame_batches_into_single_write() {
        struct CountWrites {
            writes: usize,
            flushes: usize,
            bytes: Vec<u8>,
        }
        impl Write for CountWrites {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let sink = CountWrites {
            writes: 0,
            flushes: 0,
            bytes: Vec::new(),
        };
        let mut backend = CroftAnsiBackend::with_rep(sink, true);
        let c = cell("X", Color::Reset, Color::Reset, Modifier::empty());
        backend.begin_frame();
        backend.hide_cursor().unwrap();
        backend.draw([(0, 0, &c)].into_iter()).unwrap();
        Backend::flush(&mut backend).unwrap();
        backend.write_all(b"\x1b]1337;overlay\x07").unwrap();
        backend.show_cursor().unwrap();
        backend.end_frame_and_flush().unwrap();

        assert_eq!(backend.writer.writes, 1);
        assert_eq!(backend.writer.flushes, 1);
        let s = String::from_utf8(backend.writer.bytes).unwrap();
        assert!(s.starts_with("\x1b[?2026h"));
        assert!(s.ends_with("\x1b[?2026l"));
        assert!(s.contains("\x1b]1337;overlay\x07"));
    }

    /// Discarding an incomplete synchronized frame clears staged bytes and
    /// leaves batching mode so teardown escapes flush directly to the writer.
    #[test]
    fn abort_frame_discards_batch_and_flushes_teardown() {
        let mut backend = CroftAnsiBackend::with_rep(Vec::new(), true);
        let c = cell("Z", Color::Reset, Color::Reset, Modifier::empty());
        backend.begin_frame();
        backend.draw([(0, 0, &c)].into_iter()).unwrap();
        backend.abort_frame();
        backend.write_all(END_SYNC_UPDATE).unwrap();
        std::io::Write::flush(&mut backend).unwrap();
        assert_eq!(backend.writer, END_SYNC_UPDATE);
    }
}

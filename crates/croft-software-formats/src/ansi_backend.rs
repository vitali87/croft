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
pub const END_SYNC_UPDATE: &[u8] = b"\x1b[?2026l";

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
        "WezTerm" | "iTerm.app" | "ghostty" | "Alacritty" | "Rio" | "vscode" | "croft-app"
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
    #[cfg(any(test, feature = "test-hooks"))]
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

    /// Inline graphics may hide or move the hardware cursor. Replay the
    /// frame's tracking cursor last, inside the same synchronized update.
    pub fn write_overlays(&mut self, bytes: &[u8], cursor: Option<Position>) -> io::Result<()> {
        if !bytes.is_empty() {
            self.write_all(bytes)?;
            if let Some(pos) = cursor {
                self.set_cursor_position(pos)?;
                self.show_cursor()?;
            }
        }
        Ok(())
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

/// Precomputed decimal byte representations for `0..=255` (`(bytes, len)`).
const U8_DEC_LUT: [([u8; 3], u8); 256] = {
    let mut lut = [([0u8; 3], 0u8); 256];
    let mut i = 0usize;
    while i < 256 {
        if i >= 100 {
            lut[i] = (
                [
                    b'0' + (i / 100) as u8,
                    b'0' + ((i / 10) % 10) as u8,
                    b'0' + (i % 10) as u8,
                ],
                3,
            );
        } else if i >= 10 {
            lut[i] = ([b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, 0], 2);
        } else {
            lut[i] = ([b'0' + i as u8, 0, 0], 1);
        }
        i += 1;
    }
    lut
};

/// Format an unsigned byte in decimal directly into `buf` without `core::fmt`.
#[inline]
fn push_u8(buf: &mut Vec<u8>, n: u8) {
    let (digits, len) = U8_DEC_LUT[n as usize];
    buf.extend_from_slice(&digits[..len as usize]);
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

/// Hint that a rectangular pane scrolled vertically by `delta` rows (`delta > 0`
/// means content shifted up / user scrolled down; `delta < 0` means content
/// shifted down / user scrolled up).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollHint {
    pub rect: ratatui::layout::Rect,
    pub delta: i32,
}

impl<W: Write> CroftAnsiBackend<W> {
    /// Emit a hardware scroll command over `rect` (`DECSTBM` for full-width
    /// regions, or `DECLRMM` mode 69 + `DECSLRM` + `DECSTBM` for sub-rect
    /// panes), immediately restoring full-screen margins afterward so any
    /// subsequent cursor moves and diff cells operate in standard coordinates.
    pub fn emit_scroll_region(
        &mut self,
        rect: ratatui::layout::Rect,
        full_width: bool,
        delta: i32,
    ) {
        let lines = delta.unsigned_abs() as u16;
        if lines == 0 || rect.width == 0 || rect.height == 0 {
            return;
        }
        let top = rect.y + 1;
        let bottom = rect.y + rect.height;
        let left = rect.x + 1;
        let right = rect.x + rect.width;

        // Reset SGR before scrolling so revealed rows do not inherit stale
        // attributes (revealed rows are also invalidated in `prev` below).
        self.buf.extend_from_slice(b"\x1b[0m");
        if !full_width {
            // Enable DECLRMM (mode 69) and set DECSLRM left;right margins.
            self.buf.extend_from_slice(b"\x1b[?69h\x1b[");
            push_u16(&mut self.buf, left);
            self.buf.push(b';');
            push_u16(&mut self.buf, right);
            self.buf.push(b's');
        }
        // Set DECSTBM top;bottom margins.
        self.buf.extend_from_slice(b"\x1b[");
        push_u16(&mut self.buf, top);
        self.buf.push(b';');
        push_u16(&mut self.buf, bottom);
        self.buf.push(b'r');
        // Move cursor inside the scroll region before issuing SU/SD.
        self.buf.extend_from_slice(b"\x1b[");
        push_u16(&mut self.buf, top);
        self.buf.push(b';');
        push_u16(&mut self.buf, left);
        self.buf.push(b'H');
        // Emit SU (scroll up, content moves up) or SD (scroll down).
        self.buf.extend_from_slice(b"\x1b[");
        if lines > 1 {
            push_u16(&mut self.buf, lines);
        }
        self.buf.push(if delta > 0 { b'S' } else { b'T' });
        // Immediately restore full-screen margins so the following diff runs
        // with unconstrained coordinates.
        self.buf.extend_from_slice(b"\x1b[r");
        if !full_width {
            self.buf.extend_from_slice(b"\x1b[s\x1b[?69l");
        }
    }

    /// Stream changed cells from `prev -> curr` directly into `self.buf` with
    /// zero intermediate `Vec` allocation, preserving `ratatui::Buffer::diff`'s
    /// exact wide-character and VS16 trailing-cell invalidation semantics.
    pub fn draw_diff(
        &mut self,
        prev: &ratatui::buffer::Buffer,
        curr: &ratatui::buffer::Buffer,
    ) -> io::Result<()> {
        use unicode_width::UnicodeWidthStr;

        let previous_buffer = &prev.content;
        let next_buffer = &curr.content;
        let area = curr.area;
        let width = area.width as usize;
        if width == 0 || previous_buffer.len() != next_buffer.len() {
            return Ok(());
        }

        let mut fg = Color::Reset;
        let mut bg = Color::Reset;
        let mut modifier = Modifier::empty();
        let mut cursor_pos: Option<(u16, u16)> = None;
        let mut pending_run: Option<(u8, u16, u16, u16)> = None;
        let mut invalidated: usize = 0;
        let mut to_skip: usize = 0;

        let emit_cell = |buf: &mut Vec<u8>,
                         x: u16,
                         y: u16,
                         cell: &Cell,
                         fg: &mut Color,
                         bg: &mut Color,
                         modifier: &mut Modifier,
                         cursor_pos: &mut Option<(u16, u16)>,
                         pending_run: &mut Option<(u8, u16, u16, u16)>,
                         rep_enabled: bool| {
            let sym = cell.symbol();
            let ascii = single_printable_ascii(sym);
            if let Some((run_ch, next_x, run_y, run_count)) = *pending_run {
                if y == run_y
                    && x == next_x
                    && ascii == Some(run_ch)
                    && cell.fg == *fg
                    && cell.bg == *bg
                    && cell.modifier == *modifier
                {
                    *pending_run = Some((run_ch, next_x.saturating_add(1), run_y, run_count + 1));
                    *cursor_pos = Some((next_x.saturating_add(1), run_y));
                    return;
                }
                flush_ascii_run(buf, run_ch, run_count, rep_enabled);
                *pending_run = None;
            }
            emit_move_to(buf, *cursor_pos, x, y);
            emit_style_diff(buf, fg, bg, modifier, cell.fg, cell.bg, cell.modifier);
            if let Some(ch) = ascii {
                *pending_run = Some((ch, x.saturating_add(1), y, 1));
                *cursor_pos = Some((x.saturating_add(1), y));
            } else {
                buf.extend_from_slice(sym.as_bytes());
                *cursor_pos = if is_single_cell_box_drawing(sym) {
                    Some((x.saturating_add(1), y))
                } else {
                    None
                };
            }
        };

        let rep_enabled = self.rep_enabled;
        #[inline]
        fn cell_display_width(sym: &str) -> usize {
            let b = sym.as_bytes();
            if b.len() == 1 && b[0] >= 0x20 && b[0] < 0x7f {
                return 1;
            }
            // Box-drawing (U+2500..U+257F), block elements (U+2580..U+259F),
            // and geometric shapes/arrows (U+25A0..U+25BF) are 3-byte UTF-8
            // `0xE2 0x94..=0x96 xx` and are single-cell width.
            if b.len() == 3 && b[0] == 0xE2 && (0x94..=0x96).contains(&b[1]) {
                return 1;
            }
            sym.width()
        }
        let mut x_off = 0usize;
        let mut y_off = 0usize;
        for (i, (current, previous)) in next_buffer.iter().zip(previous_buffer.iter()).enumerate() {
            let same = current == previous;
            let cur_sym = current.symbol();
            let cur_width = cell_display_width(cur_sym);
            if !current.skip && (!same || invalidated > 0) && to_skip == 0 {
                let x = area.x + x_off as u16;
                let y = area.y + y_off as u16;
                emit_cell(
                    &mut self.buf,
                    x,
                    y,
                    current,
                    &mut fg,
                    &mut bg,
                    &mut modifier,
                    &mut cursor_pos,
                    &mut pending_run,
                    rep_enabled,
                );
                if cur_width > 1 && cur_sym.contains('\u{FE0F}') {
                    for k in 1..cur_width {
                        let j = i + k;
                        if j >= next_buffer.len() {
                            break;
                        }
                        let prev_trailing = &previous_buffer[j];
                        let next_trailing = &next_buffer[j];
                        if !next_trailing.skip && prev_trailing != next_trailing {
                            let tx = area.x + (j % width) as u16;
                            let ty = area.y + (j / width) as u16;
                            emit_cell(
                                &mut self.buf,
                                tx,
                                ty,
                                next_trailing,
                                &mut fg,
                                &mut bg,
                                &mut modifier,
                                &mut cursor_pos,
                                &mut pending_run,
                                rep_enabled,
                            );
                        }
                    }
                }
            }
            to_skip = cur_width.saturating_sub(1);
            let prev_width = if same {
                cur_width
            } else {
                cell_display_width(previous.symbol())
            };
            let affected_width = cur_width.max(prev_width);
            invalidated = affected_width.max(invalidated).saturating_sub(1);
            x_off += 1;
            if x_off == width {
                x_off = 0;
                y_off += 1;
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
}

/// Sentinel cell stamped into newly revealed rows of `prev` after a hardware
/// scroll (`SU`/`SD`) so every revealed cell is explicitly repainted regardless
/// of terminal BCE (Background Color Erase) behavior.
fn scroll_reveal_sentinel() -> Cell {
    let mut c = Cell::default();
    c.set_symbol(" ");
    c.set_fg(Color::Indexed(255));
    c.set_bg(Color::Indexed(0));
    c.modifier = Modifier::HIDDEN | Modifier::CROSSED_OUT;
    c.skip = false;
    c
}

/// Dual-buffer `ratatui::Terminal` wrapper that adds self-verifying hardware
/// scroll-region (`DECSTBM` + `DECLRMM` mode 69) shifting and zero-allocation
/// direct diff streaming on top of [`CroftAnsiBackend`].
pub struct CroftScreen<W: Write> {
    inner: ratatui::Terminal<CroftAnsiBackend<W>>,
    prev: ratatui::buffer::Buffer,
    prev_valid: bool,
    declrmm: bool,
    hidden_cursor: bool,
}

impl<W: Write> CroftScreen<W> {
    pub fn new(backend: CroftAnsiBackend<W>) -> io::Result<Self> {
        let inner = ratatui::Terminal::new(backend)?;
        Ok(Self {
            inner,
            prev: ratatui::buffer::Buffer::default(),
            prev_valid: false,
            declrmm: false,
            hidden_cursor: false,
        })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_options(
        backend: CroftAnsiBackend<W>,
        options: ratatui::TerminalOptions,
    ) -> io::Result<Self> {
        let inner = ratatui::Terminal::with_options(backend, options)?;
        Ok(Self {
            inner,
            prev: ratatui::buffer::Buffer::default(),
            prev_valid: false,
            declrmm: false,
            hidden_cursor: false,
        })
    }

    /// Enable or disable `DECLRMM` (DEC mode 69) left/right margin scrolling
    /// for sub-rect panes once the host terminal has positively answered
    /// `DECRQM ?69$p`.
    pub fn set_declrmm(&mut self, enabled: bool) {
        self.declrmm = enabled;
    }

    pub fn backend_mut(&mut self) -> &mut CroftAnsiBackend<W> {
        self.inner.backend_mut()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn backend(&self) -> &CroftAnsiBackend<W> {
        self.inner.backend()
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()?;
        self.prev.reset();
        self.prev_valid = false;
        Ok(())
    }

    pub fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()?;
        self.hidden_cursor = false;
        Ok(())
    }

    /// Render a frame with no scroll hints.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn draw<F>(&mut self, render_callback: F) -> io::Result<&ratatui::buffer::Buffer>
    where
        F: FnOnce(&mut ratatui::Frame),
    {
        self.draw_with_scroll(|f| {
            render_callback(f);
            (std::iter::empty::<ScrollHint>(), None)
        })
    }

    /// Render a frame with `render_callback` (which returns any post-layout
    /// [`ScrollHint`]s and optional hardware cursor position computed during
    /// rendering), emit self-verified hardware scroll regions into the backend,
    /// stream the minimal cell diff, update the cursor, and return the
    /// completed frame buffer in place.
    pub fn draw_with_scroll<F, I>(
        &mut self,
        render_callback: F,
    ) -> io::Result<&ratatui::buffer::Buffer>
    where
        F: FnOnce(&mut ratatui::Frame) -> (I, Option<Position>),
        I: IntoIterator<Item = ScrollHint>,
    {
        self.inner.autoresize()?;
        let (area, (hints, cursor_position)) = {
            let mut frame = self.inner.get_frame();
            let result = render_callback(&mut frame);
            (frame.area(), result)
        };

        if !self.prev_valid || self.prev.area != area {
            self.prev = ratatui::buffer::Buffer::empty(area);
            self.prev_valid = false;
        }

        if self.prev_valid {
            for hint in hints {
                self.try_apply_scroll_hint(hint);
            }
        }

        // Borrow `self.prev` immutably while `self.inner` borrows `curr` and
        // `backend` — split struct fields are disjoint!
        {
            let curr_buf = std::mem::take(self.inner.current_buffer_mut());
            let draw_res = self.inner.backend_mut().draw_diff(&self.prev, &curr_buf);
            *self.inner.current_buffer_mut() = curr_buf;
            draw_res?;
        }

        match cursor_position {
            None => {
                if !self.hidden_cursor {
                    self.inner.backend_mut().hide_cursor()?;
                    self.hidden_cursor = true;
                }
            }
            Some(pos) => {
                if self.hidden_cursor {
                    self.inner.backend_mut().show_cursor()?;
                    self.hidden_cursor = false;
                }
                self.inner.backend_mut().set_cursor_position(pos)?;
            }
        }

        let curr = self.inner.current_buffer_mut();
        std::mem::swap(&mut self.prev, curr);
        curr.reset();
        self.prev_valid = true;

        Backend::flush(self.inner.backend_mut())?;
        Ok(&self.prev)
    }

    /// Validate a candidate scroll hint against `self.prev` and `curr`, and if
    /// it saves >= 60% of interior cells without bisecting wide characters, emit
    /// the hardware scroll region and shift `self.prev` in lockstep.
    fn try_apply_scroll_hint(&mut self, hint: ScrollHint) -> bool {
        if hint.delta == 0 {
            return false;
        }
        let area = self.prev.area;
        let rect = hint.rect;
        if rect.width < 8
            || rect.height < 4
            || rect.x < area.x
            || rect.y < area.y
            || rect.right() > area.right()
            || rect.bottom() > area.bottom()
        {
            return false;
        }
        let k = hint.delta.unsigned_abs();
        if k == 0 || k >= (rect.height as u32) / 2 {
            return false;
        }
        let k = k as u16;
        let full_width = rect.x == area.x && rect.width == area.width;
        if !full_width && !self.declrmm {
            return false;
        }

        let curr = self.inner.current_buffer_mut();
        if curr.area != area {
            return false;
        }
        let stride = area.width as usize;
        let left_col = (rect.x - area.x) as usize;
        let right_col = (rect.right() - area.x) as usize;
        let top_row = (rect.y - area.y) as usize;
        let bot_row = (rect.bottom() - area.y) as usize;
        let ku = k as usize;

        // Guard against bisecting a wide character at the left/right margin of
        // a sub-rect scroll region.
        if !full_width {
            for row in top_row..bot_row {
                let row_off = row * stride;
                if left_col > 0 && self.prev.content[row_off + left_col].skip {
                    return false;
                }
                if right_col < stride && self.prev.content[row_off + right_col].skip {
                    return false;
                }
            }
        }

        // Self-verify shifted cell match ratio before emitting a single byte.
        let mut matched = 0usize;
        let mut total = 0usize;
        let mut unchanged_without_scroll = 0usize;
        for row in top_row..(bot_row - ku) {
            let (src_row, dst_row) = if hint.delta > 0 {
                (row + ku, row)
            } else {
                (row, row + ku)
            };
            let src_slice =
                &self.prev.content[src_row * stride + left_col..src_row * stride + right_col];
            let dst_slice =
                &curr.content[dst_row * stride + left_col..dst_row * stride + right_col];
            let cur_prev_slice =
                &self.prev.content[dst_row * stride + left_col..dst_row * stride + right_col];
            for ((s, d), p) in src_slice
                .iter()
                .zip(dst_slice.iter())
                .zip(cur_prev_slice.iter())
            {
                total += 1;
                if s == d {
                    matched += 1;
                }
                if p == d {
                    unchanged_without_scroll += 1;
                }
            }
        }
        // Only emit hardware scroll when shifted rows match at least 60% of
        // cells AND strictly beat leaving the buffer unshifted (e.g. avoids
        // shifting a blank pane or a pane covered by a modal overlay).
        if total == 0 || matched * 10 < total * 6 || matched <= unchanged_without_scroll {
            return false;
        }

        // Emit hardware scroll sequence into the active frame buffer.
        self.inner
            .backend_mut()
            .emit_scroll_region(rect, full_width, hint.delta);

        // Shift `self.prev` inside `rect` in lockstep, stamping revealed rows
        // with `scroll_reveal_sentinel()` so the diff repaints every revealed cell.
        let sentinel = scroll_reveal_sentinel();
        let rect_w = right_col - left_col;
        if hint.delta > 0 {
            if full_width {
                self.prev.content[top_row * stride..bot_row * stride].rotate_left(ku * stride);
            } else {
                for row in top_row..(bot_row - ku) {
                    let dst_start = row * stride + left_col;
                    let src_start = (row + ku) * stride + left_col;
                    let (head, tail) = self.prev.content.split_at_mut(src_start);
                    head[dst_start..dst_start + rect_w].swap_with_slice(&mut tail[..rect_w]);
                }
            }
            for row in (bot_row - ku)..bot_row {
                let dst_start = row * stride + left_col;
                for cell in &mut self.prev.content[dst_start..dst_start + rect_w] {
                    cell.clone_from(&sentinel);
                }
            }
        } else {
            if full_width {
                self.prev.content[top_row * stride..bot_row * stride].rotate_right(ku * stride);
            } else {
                for row in (top_row + ku..bot_row).rev() {
                    let src_start = (row - ku) * stride + left_col;
                    let dst_start = row * stride + left_col;
                    let (head, tail) = self.prev.content.split_at_mut(dst_start);
                    head[src_start..src_start + rect_w].swap_with_slice(&mut tail[..rect_w]);
                }
            }
            for row in top_row..(top_row + ku) {
                let dst_start = row * stride + left_col;
                for cell in &mut self.prev.content[dst_start..dst_start + rect_w] {
                    cell.clone_from(&sentinel);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_graphics_restore_the_tracking_cursor_before_flush() {
        let mut backend = CroftAnsiBackend::with_rep(Vec::new(), true);
        backend.begin_frame();
        backend
            .write_overlays(b"\x1b[?25l", Some(Position { x: 3, y: 5 }))
            .unwrap();
        backend.end_frame_and_flush().unwrap();
        assert!(
            backend
                .writer
                .ends_with(b"\x1b[?25l\x1b[6;4H\x1b[?25h\x1b[?2026l")
        );
    }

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

    fn make_screen(width: u16, height: u16, declrmm: bool) -> CroftScreen<Vec<u8>> {
        let backend = CroftAnsiBackend::with_rep(Vec::new(), true);
        let mut screen = CroftScreen::with_options(
            backend,
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, width, height)),
            },
        )
        .unwrap();
        screen.set_declrmm(declrmm);
        screen
    }

    fn paint_numbered_lines(
        buf: &mut ratatui::buffer::Buffer,
        rect: ratatui::layout::Rect,
        first_line: usize,
    ) {
        let fg = Color::Rgb(0xd4, 0xd4, 0xd4);
        let bg = Color::Rgb(0x1e, 0x1e, 0x1e);
        let style = ratatui::style::Style::default().fg(fg).bg(bg);
        for row in 0..rect.height {
            let n = first_line + row as usize;
            let indent = "  ".repeat(n % 4);
            let text = format!(
                "{n:>4} {indent}fn compute_item_{n:04}(val_{n}: usize) -> usize {{ val_{n} * {} + {n} }}",
                (n % 7) + 1
            );
            for col in 0..rect.width {
                let c = &mut buf[(rect.x + col, rect.y + row)];
                c.set_symbol(" ");
                c.set_style(style);
            }
            buf.set_stringn(rect.x, rect.y + row, &text, rect.width as usize, style);
        }
    }

    /// Full-width DECSTBM vertical scroll emits `\x1b[t;br` + `\x1b[S` + `\x1b[r`
    /// and shrinks a 120x40 1-line scroll frame below 350 bytes on the wire.
    #[test]
    fn full_width_scroll_uses_decstbm_and_stays_under_wire_budget() {
        let mut screen = make_screen(120, 40, false);
        let rect = ratatui::layout::Rect::new(0, 2, 120, 36);
        screen
            .draw(|f| paint_numbered_lines(f.buffer_mut(), rect, 1))
            .unwrap();
        screen.backend_mut().writer.clear();

        screen.backend_mut().begin_frame();
        screen
            .draw_with_scroll(|f| {
                paint_numbered_lines(f.buffer_mut(), rect, 2);
                ([ScrollHint { rect, delta: 1 }], None)
            })
            .unwrap();
        screen.backend_mut().end_frame_and_flush().unwrap();

        let bytes = &screen.backend().writer;
        let out = String::from_utf8_lossy(bytes);
        assert!(out.contains("\x1b[3;38r"), "missing DECSTBM: {out:?}");
        assert!(out.contains("\x1b[S"), "missing SU: {out:?}");
        assert!(out.contains("\x1b[r"), "missing DECSTBM reset: {out:?}");
        assert!(
            !out.contains("\x1b[?69h"),
            "full-width scroll must not emit DECLRMM: {out:?}"
        );
        assert!(
            bytes.len() < 350,
            "1-line 120x40 scroll wire frame was {} bytes (budget < 350)",
            bytes.len()
        );
    }

    /// Sub-rect split-pane scroll uses DECLRMM mode 69 when enabled and falls
    /// back cleanly to normal cell diff when DECLRMM is unsupported.
    #[test]
    fn split_pane_scroll_respects_declrmm_capability_and_resets_margins() {
        let rect = ratatui::layout::Rect::new(24, 2, 96, 36);

        let mut with_declrmm = make_screen(120, 40, true);
        with_declrmm
            .draw(|f| paint_numbered_lines(f.buffer_mut(), rect, 10))
            .unwrap();
        with_declrmm.backend_mut().writer.clear();
        with_declrmm.backend_mut().begin_frame();
        with_declrmm
            .draw_with_scroll(|f| {
                paint_numbered_lines(f.buffer_mut(), rect, 9);
                ([ScrollHint { rect, delta: -1 }], None)
            })
            .unwrap();
        with_declrmm.backend_mut().end_frame_and_flush().unwrap();
        let bytes_on = with_declrmm.backend().writer.clone();
        let out_on = String::from_utf8_lossy(&bytes_on);
        assert!(out_on.contains("\x1b[?69h"), "expected DECLRMM enable");
        assert!(out_on.contains("\x1b[25;120s"), "expected DECSLRM margins");
        assert!(out_on.contains("\x1b[T"), "expected SD for scroll-down");
        assert!(out_on.contains("\x1b[s\x1b[?69l"), "expected DECLRMM reset");

        let mut without_declrmm = make_screen(120, 40, false);
        without_declrmm
            .draw(|f| paint_numbered_lines(f.buffer_mut(), rect, 10))
            .unwrap();
        without_declrmm.backend_mut().writer.clear();
        without_declrmm.backend_mut().begin_frame();
        without_declrmm
            .draw_with_scroll(|f| {
                paint_numbered_lines(f.buffer_mut(), rect, 9);
                ([ScrollHint { rect, delta: -1 }], None)
            })
            .unwrap();
        without_declrmm.backend_mut().end_frame_and_flush().unwrap();
        let bytes_off = without_declrmm.backend().writer.clone();
        let out_off = String::from_utf8_lossy(&bytes_off);
        assert!(!out_off.contains("\x1b[?69h"));
        assert!(
            bytes_on.len() * 5 < bytes_off.len(),
            "DECLRMM ({} B) should be >5x smaller than full repaint ({} B)",
            bytes_on.len(),
            bytes_off.len()
        );
    }

    /// A modal covering most of a scrolled pane fails the self-verification
    /// threshold and emits no scroll sequence, avoiding visual corruption.
    #[test]
    fn modal_overlay_disables_hardware_scroll_automatically() {
        let rect = ratatui::layout::Rect::new(0, 2, 80, 24);
        let mut screen = make_screen(80, 30, true);
        screen
            .draw(|f| paint_numbered_lines(f.buffer_mut(), rect, 1))
            .unwrap();
        screen.backend_mut().writer.clear();
        screen.backend_mut().begin_frame();
        screen
            .draw_with_scroll(|f| {
                let buf = f.buffer_mut();
                paint_numbered_lines(buf, rect, 2);
                // Paint an opaque modal box covering >60% of the pane.
                for y in 4..24 {
                    for x in 4..76 {
                        buf[(x, y)].set_symbol("#");
                        buf[(x, y)].set_bg(Color::Rgb(0x30, 0x30, 0x40));
                    }
                }
                ([ScrollHint { rect, delta: 1 }], None)
            })
            .unwrap();
        screen.backend_mut().end_frame_and_flush().unwrap();
        let out = String::from_utf8_lossy(&screen.backend().writer);
        assert!(!out.contains("\x1b[3;26r"), "modal overlap must bail out");
    }

    /// `push_u8` lookup table reproduces decimal formatting for every byte `0..=255`.
    #[test]
    fn push_u8_lut_matches_decimal_format_for_all_bytes() {
        let mut buf = Vec::new();
        for n in 0u8..=255 {
            buf.clear();
            push_u8(&mut buf, n);
            assert_eq!(std::str::from_utf8(&buf).unwrap(), n.to_string());
        }
    }
}

//! The terminal model both sides of a pane share: the listener that carries
//! what the model answers and announces, the resize that clips rows rather than
//! re-wrapping them, and the grid read out as coloured rows. The pane widget
//! draws the model; the pane host (#694) keeps one with no widget at all.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as AlacEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, GridCell, Row};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{ClipboardType, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor};

/// Listener for events the embedded `Term` emits. Most variants (title
/// changes, cursor-blink toggles, clipboard load, child exit, etc.)
/// are owned by the outer croft TUI and ignored here. A clipboard STORE
/// (OSC 52 copy) is latched for the app to deliver (#678). Two more
/// MUST be reflected back into the shell's stdin or interactive TUIs
/// running inside the embedded terminal hang waiting for replies:
///
///   * `PtyWrite(text)` — DSR (`ESC[6n`), DA1/DA2 (`ESC[c`, `ESC[>c`),
///     keyboard modifier reports, sixel/synchronised-output queries,
///     and OSC 52 read backs all surface here. atuin times out with
///     "The cursor position could not be read within a normal duration"
///     when the DSR reply never lands on the PTY; helix, fzf, btop and
///     other Rust/Go TUIs do the same.
///   * `TextAreaSizeRequest(cb)` — `CSI 14 t` / `CSI 18 t` pixel/cell
///     size queries from TUIs that scale glyph cells (e.g. helix's
///     terminal-size detection, sixel-aware viewers). The callback
///     builds the reply string from the supplied `WindowSize`.
///
/// In tests we use `VoidListener::default()` (both channels `None`) so
/// the listener silently drops every event — the test helpers exercise
/// the parser, not the round-trip.
#[derive(Clone, Default)]
pub struct VoidListener {
    pub pty_response_tx: Option<std::sync::mpsc::Sender<String>>,
    pub size: Option<Arc<std::sync::Mutex<(u16, u16)>>>,
    /// Latched when the child rings BEL (`\a`); the app drains it via
    /// `PtyTerminal::take_bell` to surface the bell in the UI.
    pub bell: Option<Arc<AtomicBool>>,
    /// The newest OSC 52 clipboard store from the child (#678); drained by
    /// `PtyTerminal::take_clipboard_store`.
    pub clipboard: Option<Arc<std::sync::Mutex<Option<String>>>>,
}

impl EventListener for VoidListener {
    fn send_event(&self, event: AlacEvent) {
        match event {
            AlacEvent::Bell => {
                if let Some(bell) = self.bell.as_ref() {
                    bell.store(true, Ordering::Release);
                }
            }
            // A program copying through OSC 52: Claude Code, tmux, nvim.
            // Over SSH it is their ONLY way to copy (a remote box has no
            // clipboard tool), so dropping it broke copy on a remote while
            // the same program copied fine locally through pbcopy (#678).
            // Only the clipboard, never the primary selection: X's
            // select-to-copy buffer has no counterpart on the user's side,
            // and writing it into the clipboard would clobber real copies.
            AlacEvent::ClipboardStore(ClipboardType::Clipboard, text) => {
                if let Some(clip) = self.clipboard.as_ref() {
                    *clip.lock().unwrap() = Some(text);
                }
            }
            AlacEvent::PtyWrite(text) => {
                if let Some(tx) = self.pty_response_tx.as_ref() {
                    let _ = tx.send(text);
                }
            }
            AlacEvent::TextAreaSizeRequest(cb) => {
                let (Some(tx), Some(size)) = (self.pty_response_tx.as_ref(), self.size.as_ref())
                else {
                    return;
                };
                let (cols, rows) = *size.lock().unwrap();
                let ws = alacritty_terminal::event::WindowSize {
                    num_lines: rows,
                    num_cols: cols,
                    cell_width: 1,
                    cell_height: 1,
                };
                let _ = tx.send(cb(ws));
            }
            _ => {}
        }
    }
}

/// A `Flags` bit alacritty leaves unused (its own stop at bit 14), set on
/// every cell of a row [`resize_term`] clipped. Writing a cell replaces its
/// flags, so a row whose shown cells all still carry it is one no program
/// has written to since: the cells kept past its edge still belong to it.
pub const CLIPPED: Flags = Flags::from_bits_retain(0x8000);

/// Resize a pane's model, clipping rows rather than re-wrapping them (#1857).
///
/// alacritty reflows every row wider than a narrowed pane onto the row
/// below. Anything a program laid out to the old width falls apart: each
/// row of a Rich panel or a table splits in two, its right border lands
/// halfway along the next row, and a program that redraws by counting rows
/// up from the cursor misses the extra ones. So a row the program ended
/// itself (no soft wrap into it or out of it) is cut at the new width
/// instead. The cells cut off are kept past the row's last shown column,
/// where nothing draws or writes, and widening shows them again. A row a
/// program wrote to while cut drops them, since they no longer belong to
/// what it shows. Soft-wrapped lines still reflow, and so does the cursor's
/// row, as the shell redrawing a prompt expects. The primary screen is out
/// of reach while a full-screen program holds the alternate one, so a
/// resize then reflows it as before.
pub fn resize_term(term: &mut Term<VoidListener>, size: TermSize) {
    let (old, new) = (term.columns(), size.columns());
    if old == new || term.mode().contains(TermMode::ALT_SCREEN) {
        term.resize(size);
        return;
    }
    let grid = term.grid_mut();
    let cursor = grid.cursor.point.line.0;
    // A shorter pane drops the screen rows from here down (alacritty keeps
    // the cursor's row on it); a tail queued for one would go on another.
    let kept = (size.screen_lines() as i32).max(cursor + 1);
    let mut tails = Vec::new();
    let mut wrapped_into = false;
    for l in grid.topmost_line().0..=grid.bottommost_line().0 {
        let row = &mut grid[Line(l)];
        let restored = unclip_row(row, old);
        let wraps = !restored && row[Column(old - 1)].flags.contains(Flags::WRAPLINE);
        let overflows = row[..].iter().skip(new).any(|c| !c.is_empty());
        if overflows && l < kept && !wrapped_into && !wraps && (new > old || l != cursor) {
            let mut tail = clip_row(row, new);
            if new > old {
                // alacritty only grows a row narrower than the pane.
                row.append(&mut tail);
            } else {
                // Narrowing would reflow the tail; it goes back on after.
                tails.push(tail);
            }
        }
        wrapped_into = wraps;
    }
    term.resize(size);
    // The rows just clipped are the only marked ones, still in order, and
    // the oldest are the ones a full scrollback drops: match from the bottom.
    let grid = term.grid_mut();
    let mut tails = tails.into_iter().rev();
    for l in (grid.topmost_line().0..=grid.bottommost_line().0).rev() {
        let row = &mut grid[Line(l)];
        if row[Column(0)].flags.contains(CLIPPED)
            && let Some(mut tail) = tails.next()
        {
            row.append(&mut tail);
        }
    }
}

/// Cut `row` to show `cols` cells, marking them and returning the rest
/// (trailing blanks dropped), marked too. A wide char the edge would split
/// goes whole into the rest, leaving alacritty's placeholder for a wide
/// char moved on to the next row.
pub fn clip_row(row: &mut Row<Cell>, cols: usize) -> Vec<Cell> {
    let mut cells = row[..].to_vec();
    let end = cells
        .iter()
        .rposition(|c| !c.is_empty())
        .map_or(0, |i| i + 1);
    cells.truncate(end);
    let cut = if cells[cols - 1].flags.contains(Flags::WIDE_CHAR) {
        cols - 1
    } else {
        cols
    };
    let mut tail = cells.split_off(cut);
    if cut < cols {
        cells.push(Cell {
            flags: Flags::LEADING_WIDE_CHAR_SPACER,
            ..Cell::default()
        });
    }
    for cell in cells.iter_mut().chain(&mut tail) {
        cell.flags.insert(CLIPPED);
    }
    *row = Row::from_vec(cells, cols);
    tail
}

/// Undo [`clip_row`] on a row showing `cols` cells: put back what it kept
/// past its edge, or drop that when a program has written to the row since.
/// Whether the row came back whole.
pub fn unclip_row(row: &mut Row<Cell>, cols: usize) -> bool {
    if row.len() <= cols {
        // A clipped row alacritty reflowed under a full-screen program.
        if row[Column(0)].flags.contains(CLIPPED) {
            for cell in &mut row[..] {
                cell.flags.remove(CLIPPED);
            }
        }
        return false;
    }
    let intact = row[..Column(cols)]
        .iter()
        .all(|c| c.flags.contains(CLIPPED));
    let mut cells = row[..].to_vec();
    if !intact {
        cells.truncate(cols);
    } else if cells[cols - 1]
        .flags
        .contains(Flags::LEADING_WIDE_CHAR_SPACER)
    {
        cells.remove(cols - 1);
    }
    for cell in &mut cells {
        cell.flags.remove(CLIPPED);
    }
    let len = cells.len();
    *row = Row::from_vec(cells, len);
    intact
}

/// Grid rows from `top` to the bottom of the screen as `(plain, coloured,
/// wraps)`: see `PtyTerminal::grid_lines_ansi_wrapped`, which reads from
/// the top of the scrollback, and `PtyTerminal::screen_ansi_wrapped`,
/// which reads the visible screen only.
pub fn ansi_rows(term: &Term<VoidListener>, top: i32) -> Vec<(String, String, bool)> {
    let bottom = term.screen_lines() as i32 - 1;
    let ncols = term.columns();
    let mut lines = Vec::new();
    let mut l = top;
    while l <= bottom {
        // Cells are collected as (col, base char, style key) - Copy values,
        // no allocation per cell - so trailing default-styled blanks can
        // be trimmed before anything is serialised, combining marks from
        // `cell.zerowidth()` stay intact (#1046), and the SGR string is built
        // once per run of equal style rather than once per cell. This runs
        // under the term lock the reader thread shares, and a saturated
        // scrollback is hundreds of thousands of rows.
        let mut cells: Vec<(usize, char, (AnsiColor, AnsiColor, Flags))> =
            Vec::with_capacity(ncols);
        for c in 0..ncols {
            let cell = &term.grid()[Point::new(Line(l), Column(c))];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let ch = cell_glyph(cell.c);
            // Only the flags an SGR carries: the soft-wrap mark on a row's
            // last cell and a wide char's own flag are not styles, and keyed
            // on them a run of one colour was reset and set again around them
            // (a cast wrote `w\e[0m\e[33mr` at the wrap column, #356).
            cells.push((c, ch, (cell.fg, cell.bg, cell.flags & SGR_FLAGS)));
        }
        let wraps_on = l < bottom && row_wraps(term, l);
        let mut plain = String::with_capacity(cells.len());
        for &(col, ch, _) in &cells {
            plain.push(ch);
            if let Some(marks) = term.grid()[Point::new(Line(l), Column(col))].zerowidth() {
                for &m in marks {
                    if !m.is_control() {
                        plain.push(m);
                    }
                }
            }
        }
        // Trailing blanks trimmed only where the row does not wrap (see
        // `grid_lines_wrapped`).
        let plain = if wraps_on {
            plain
        } else {
            plain.trim_end().to_string()
        };
        while cells.last().is_some_and(|&(col, ch, (fg, bg, flags))| {
            ch == ' '
                && style_is_default(fg, bg, flags)
                && term.grid()[Point::new(Line(l), Column(col))]
                    .zerowidth()
                    .is_none_or(<[char]>::is_empty)
        }) {
            cells.pop();
        }
        let mut out = String::new();
        let mut current: Option<(AnsiColor, AnsiColor, Flags)> = None;
        let mut styled = false;
        for (col, ch, key) in cells {
            if current != Some(key) {
                if styled {
                    out.push_str("\x1b[0m");
                }
                let sgr = cell_sgr(key.0, key.1, key.2);
                styled = !sgr.is_empty();
                out.push_str(&sgr);
                current = Some(key);
            }
            out.push(ch);
            if let Some(marks) = term.grid()[Point::new(Line(l), Column(col))].zerowidth() {
                for &m in marks {
                    if !m.is_control() {
                        out.push(m);
                    }
                }
            }
        }
        if styled {
            out.push_str("\x1b[0m");
        }
        lines.push((plain, out, wraps_on));
        l += 1;
    }
    lines
}

/// Whether grid row `line_idx` soft-wraps into the next (WRAPLINE on its
/// last cell).
pub fn row_wraps(term: &Term<VoidListener>, line_idx: i32) -> bool {
    let cols = term.columns();
    cols > 0
        && term.grid()[Point::new(Line(line_idx), Column(cols - 1))]
            .flags
            .contains(Flags::WRAPLINE)
}

/// What a grid cell shows: a blank for an empty cell and for a control
/// char. alacritty leaves `'\t'` in the cell a TAB started from so copy
/// can give the tab back, but painted raw the host terminal jumps to its
/// own tab stop while ratatui counts one cell, and the rest of the row
/// lands too far right over the previous frame's text (#1287).
pub fn cell_glyph(c: char) -> char {
    if c == '\0' || c.is_control() { ' ' } else { c }
}

/// The cell flags [`cell_sgr`] writes as SGR: everything else a cell carries
/// (wrap marks, wide-char spacers) is layout, not style.
pub const SGR_FLAGS: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::UNDERLINE)
    .union(Flags::DOUBLE_UNDERLINE)
    .union(Flags::UNDERCURL)
    .union(Flags::DOTTED_UNDERLINE)
    .union(Flags::DASHED_UNDERLINE)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

/// The SGR sequence that reproduces a cell's colours and attributes, or an
/// empty string for a default cell (#257). Named and low-indexed colours go
/// out as the 16 standard codes so the reader resolves them through ITS
/// theme palette, the way the pane does; the 256-cube and truecolour pass
/// through as `38;5;n` / `38;2;r;g;b`.
pub fn cell_sgr(fg: AnsiColor, bg: AnsiColor, flags: Flags) -> String {
    let mut codes: Vec<String> = Vec::new();
    if flags.contains(Flags::BOLD) {
        codes.push("1".into());
    }
    if flags.contains(Flags::DIM) {
        codes.push("2".into());
    }
    if flags.contains(Flags::ITALIC) {
        codes.push("3".into());
    }
    if flags.intersects(
        Flags::UNDERLINE
            | Flags::DOUBLE_UNDERLINE
            | Flags::UNDERCURL
            | Flags::DOTTED_UNDERLINE
            | Flags::DASHED_UNDERLINE,
    ) {
        codes.push("4".into());
    }
    if flags.contains(Flags::INVERSE) {
        codes.push("7".into());
    }
    if flags.contains(Flags::HIDDEN) {
        codes.push("8".into());
    }
    if flags.contains(Flags::STRIKEOUT) {
        codes.push("9".into());
    }
    if let Some(code) = color_sgr(fg, false) {
        codes.push(code);
    }
    if let Some(code) = color_sgr(bg, true) {
        codes.push(code);
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

/// Whether a cell carries no colour and no attribute the export would
/// write: the cheap test the trailing-blank trim uses, with no SGR string
/// built to find out.
pub fn style_is_default(fg: AnsiColor, bg: AnsiColor, flags: Flags) -> bool {
    let plain = |c: AnsiColor| matches!(c, AnsiColor::Named(n) if named_slot(n).is_none());
    plain(fg)
        && plain(bg)
        && !flags.intersects(
            Flags::BOLD
                | Flags::DIM
                | Flags::ITALIC
                | Flags::UNDERLINE
                | Flags::DOUBLE_UNDERLINE
                | Flags::UNDERCURL
                | Flags::DOTTED_UNDERLINE
                | Flags::DASHED_UNDERLINE
                | Flags::INVERSE
                | Flags::HIDDEN
                | Flags::STRIKEOUT,
        )
}

/// One colour as its SGR parameter(s): `30..37`/`90..97` (or the `40..`
/// / `100..` background forms) for the 16 slots, `38;5;n` beyond them,
/// `38;2;r;g;b` for truecolour, `None` for the default colour.
pub fn color_sgr(c: AnsiColor, background: bool) -> Option<String> {
    let base = if background { 40 } else { 30 };
    let bright = if background { 100 } else { 90 };
    let extended = if background { 48 } else { 38 };
    let slot = |i: u8| {
        if i < 8 {
            (base + i as u16).to_string()
        } else {
            (bright + (i - 8) as u16).to_string()
        }
    };
    match c {
        AnsiColor::Spec(rgb) => Some(format!("{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b)),
        AnsiColor::Indexed(i) if i < 16 => Some(slot(i)),
        AnsiColor::Indexed(i) => Some(format!("{extended};5;{i}")),
        AnsiColor::Named(named) => named_slot(named).map(slot),
    }
}

/// The 16-slot index a named colour maps to, mirroring `named_to_ratatui`;
/// the terminal's own defaults (`Foreground`, `Background`, cursor colours)
/// have no slot and stay default.
pub fn named_slot(n: NamedColor) -> Option<u8> {
    use NamedColor::*;
    Some(match n {
        Foreground | Background | Cursor | DimForeground | BrightForeground => return None,
        Black | DimBlack => 0,
        Red | DimRed => 1,
        Green | DimGreen => 2,
        Yellow | DimYellow => 3,
        Blue | DimBlue => 4,
        Magenta | DimMagenta => 5,
        Cyan | DimCyan => 6,
        White | DimWhite => 7,
        BrightBlack => 8,
        BrightRed => 9,
        BrightGreen => 10,
        BrightYellow => 11,
        BrightBlue => 12,
        BrightMagenta => 13,
        BrightCyan => 14,
        BrightWhite => 15,
    })
}

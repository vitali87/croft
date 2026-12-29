//! The screen in pixels. Each row is painted by itself, from its cells and the
//! pictures over it, and only when one of them changed.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent, Weight,
    Wrap,
};
use image::RgbaImage;

use crate::boxes;
use crate::fonts::{Fonts, SYMBOLS_FAMILY};
use crate::pictures::{Layer, Picture};
use crate::session::{Screen, Size};

/// The space around the cells, in points.
const MARGIN: f32 = 2.0;
/// How far apart lines are, in font sizes, when the font does not say.
const LINE_HEIGHT: f32 = 1.2;

/// `resize` first makes a picture as wide as the original and as high as the
/// result, 16 bytes a pixel; one of more pixels than this is not made.
const SMOOTHED: usize = 16 << 20;

/// A picture of one character, placed from its cell's corner.
struct Glyph {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    /// Alpha alone, taking the text's color, or a color of its own per pixel.
    pixels: Pixels,
}

enum Pixels {
    Mask(Vec<u8>),
    Color(Vec<u8>),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Look {
    text: String,
    bold: bool,
    italic: bool,
    wide: bool,
}

pub struct Painter {
    fonts: FontSystem,
    swash: SwashCache,
    family: String,
    /// See [`Fonts::partial`].
    partial: bool,
    size: f32,
    scale: f32,
    pub cell_w: usize,
    pub cell_h: usize,
    baseline: f32,
    glyphs: HashMap<Look, Arc<Vec<Glyph>>>,
    scaled: HashMap<(u64, u32, u32), Arc<RgbaImage>>,
    canvas: Vec<u32>,
    width: usize,
    height: usize,
    /// What each row was painted from.
    painted: Vec<u64>,
}

impl std::fmt::Debug for Painter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Painter({:?})", self.family)
    }
}

/// The cursor as the window wants it shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorLook {
    pub focused: bool,
    /// The dark half of a blink.
    pub blinked_off: bool,
}

fn pack(c: Rgb) -> u32 {
    u32::from_be_bytes([0, c.r, c.g, c.b])
}

/// `over` on `under`, `alpha` of 255 opaque.
fn blend(under: u32, over: u32, alpha: u8) -> u32 {
    match alpha {
        0 => under,
        255 => over,
        _ => {
            let a = u32::from(alpha);
            let mix = |shift: u32| {
                let (u, o) = (under >> shift & 0xff, over >> shift & 0xff);
                ((u * (255 - a) + o * a + 127) / 255) << shift
            };
            mix(16) | mix(8) | mix(0)
        }
    }
}

/// The color of a window with nothing in it yet.
pub fn background(screen: &Screen) -> u32 {
    pack(screen.color(NamedColor::Background as usize))
}

/// Where a cell of a row is, and what it is painted from.
#[derive(Hash)]
struct Ink {
    text: String,
    fg: u32,
    bg: u32,
    own_bg: bool,
    line: u32,
    flags: u16,
}

fn margin(scale: f32) -> usize {
    (MARGIN * scale).round() as usize
}

fn grid(margin: usize, (cell_w, cell_h): (usize, usize), width: u32, height: u32) -> Size {
    let room = |n: u32| (n as usize).saturating_sub(2 * margin);
    Size {
        cols: (room(width) / cell_w).max(2),
        rows: (room(height) / cell_h).max(1),
        cell_w,
        cell_h,
    }
}

/// The grid most fonts give, whose letters are 0.6 as wide as they are high:
/// croft starts with it when the font is not known yet, and hears of another
/// only if the font turns out to need it.
pub fn likely_grid(size: f32, scale: f32, width: u32, height: u32) -> Size {
    let size = (size * scale).round().max(4.0);
    let cell = |n: f32| (n.round() as usize).max(1);
    let cells = (cell(size * 0.6), cell(size * LINE_HEIGHT));
    grid(margin(scale), cells, width, height)
}

impl Painter {
    /// A painter with the font matched for every look text has. That opens
    /// font files, any of the computer's, so it is not for the window's
    /// thread; [`Self::set_size`] is, and has none to open.
    pub fn new(fonts: Fonts, size: f32, scale: f32) -> Self {
        let mut painter = Self {
            fonts: fonts.system,
            swash: SwashCache::new(),
            family: fonts.family,
            partial: fonts.partial,
            size,
            scale,
            cell_w: 1,
            cell_h: 1,
            baseline: 0.0,
            glyphs: HashMap::new(),
            scaled: HashMap::new(),
            canvas: Vec::new(),
            width: 0,
            height: 0,
            painted: Vec::new(),
        };
        for (bold, italic) in [(true, false), (false, true), (true, true)] {
            painter.shape("M", bold, italic, size);
        }
        // An icon is of a family of its own.
        painter.shape("\u{e0b0}", false, false, size);
        painter.measure();
        painter
    }

    /// The font size, in points.
    pub fn size(&self) -> f32 {
        self.size
    }

    /// Draw in another size, or for a screen of another density.
    pub fn set_size(&mut self, size: f32, scale: f32) {
        self.size = size.clamp(6.0, 72.0);
        self.scale = scale;
        self.glyphs.clear();
        self.painted.clear();
        self.measure();
    }

    fn pixels(&self) -> f32 {
        (self.size * self.scale).round().max(4.0)
    }

    fn margin(&self) -> usize {
        margin(self.scale)
    }

    /// Learn how large a cell is from the font.
    fn measure(&mut self) {
        let size = self.pixels();
        let line = (size * LINE_HEIGHT).round();
        let buffer = self.shape("M", false, false, line);
        let run = buffer.layout_runs().next();
        let glyph = run.as_ref().and_then(|run| run.glyphs.first());
        let advance = glyph.map_or(size * 0.6, |g| g.w);
        let baseline = run.as_ref().map_or(line * 0.8, |run| run.line_y);
        self.cell_w = (advance.round() as usize).max(1);
        self.cell_h = (line as usize).max(1);
        self.baseline = baseline.round();
    }

    fn shape(&mut self, text: &str, bold: bool, italic: bool, line: f32) -> Buffer {
        let icon = text.starts_with(is_icon);
        let family = if icon && !self.family.contains("Nerd Font") {
            Family::Name(SYMBOLS_FAMILY)
        } else if self.family.is_empty() {
            Family::Monospace
        } else {
            Family::Name(&self.family)
        };
        let attrs = Attrs::new()
            .family(family)
            .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
            .style(if italic { Style::Italic } else { Style::Normal });
        let mut buffer = Buffer::new_empty(Metrics::new(self.size * self.scale, line));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer
    }

    fn glyph(&mut self, look: &Look) -> Arc<Vec<Glyph>> {
        if let Some(known) = self.glyphs.get(look) {
            return known.clone();
        }
        let buffer = self.shape(&look.text, look.bold, look.italic, self.cell_h as f32);
        let room = (self.cell_w * if look.wide { 2 } else { 1 }) as f32;
        let mut drawn = Vec::new();
        for run in buffer.layout_runs() {
            // A character of another font than the cells were measured by is
            // put in the middle of its own.
            let left = ((room - run.line_w) / 2.0).max(0.0);
            let left = if run.line_w <= self.cell_w as f32 + 0.5 && !look.wide {
                0.0
            } else {
                left
            };
            for glyph in run.glyphs {
                // A box would only flash: the font that has it is on its way.
                if self.partial && glyph.glyph_id == 0 {
                    continue;
                }
                let at = glyph.physical((left, 0.0), 1.0);
                let Some(image) = self.swash.get_image(&mut self.fonts, at.cache_key) else {
                    continue;
                };
                let (w, h) = (image.placement.width, image.placement.height);
                let pixels = match image.content {
                    SwashContent::Mask => Pixels::Mask(image.data.clone()),
                    SwashContent::Color => Pixels::Color(image.data.clone()),
                    SwashContent::SubpixelMask => {
                        Pixels::Mask(image.data.iter().skip(1).step_by(4).copied().collect())
                    }
                };
                drawn.push(Glyph {
                    x: at.x + image.placement.left,
                    y: self.baseline as i32 + at.y - image.placement.top,
                    w: w as usize,
                    h: h as usize,
                    pixels,
                });
            }
        }
        if self.glyphs.len() > 8192 {
            self.glyphs.clear();
        }
        let drawn = Arc::new(drawn);
        self.glyphs.insert(look.clone(), drawn.clone());
        drawn
    }

    /// The cells that fit in a window of `width` by `height` pixels.
    pub fn grid_for(&self, width: u32, height: u32) -> Size {
        grid(self.margin(), (self.cell_w, self.cell_h), width, height)
    }

    /// The window's pixel at which a cell starts.
    pub fn corner_of(&self, col: usize, row: usize) -> (usize, usize) {
        let margin = self.margin();
        (margin + col * self.cell_w, margin + row * self.cell_h)
    }

    /// The cell under a point of the window, the nearest for one outside.
    pub fn cell_at(&self, x: f64, y: f64, size: Size) -> (usize, usize) {
        let cell = |at: f64, cell: usize, cells: usize| {
            let inside = (at - self.margin() as f64).max(0.0) as usize / cell;
            inside.min(cells.saturating_sub(1))
        };
        (
            cell(x, self.cell_w, size.cols),
            cell(y, self.cell_h, size.rows),
        )
    }

    /// Paint what changed on `screen`, and give the whole window's pixels.
    pub fn paint(
        &mut self,
        screen: &Screen,
        width: u32,
        height: u32,
        cursor: CursorLook,
    ) -> &[u32] {
        let (width, height) = (width as usize, height as usize);
        // What is there stays until the frame being written is whole.
        if screen.half && self.canvas.len() == width * height && self.width == width {
            return &self.canvas;
        }
        let base = background(screen);
        let margin = self.margin();
        let mut whole = DefaultHasher::new();
        (width, height, base, screen.term.columns(), self.cell_w).hash(&mut whole);
        let whole = whole.finish();
        // The first entry stands for all that is not a row.
        if self.painted.first() != Some(&whole) {
            self.painted = vec![whole];
            self.canvas.clear();
            self.canvas.resize(width * height, base);
            (self.width, self.height) = (width, height);
        }
        let rows = screen.term.screen_lines();
        self.painted.resize(rows + 1, 0);
        let pictures = screen.pictures.up();
        self.scaled
            .retain(|(stamp, ..), _| pictures.iter().any(|p| p.stamp == *stamp));
        for row in 0..rows {
            let inks = self.inks(screen, row, base);
            let over: Vec<&Picture> = pictures
                .iter()
                .filter(|p| (p.row..p.row + p.rows).contains(&row))
                .collect();
            let caret = self.caret(screen, row, cursor);
            let mut now = DefaultHasher::new();
            inks.hash(&mut now);
            for p in &over {
                (p.stamp, p.row, p.col).hash(&mut now);
            }
            caret
                .map(|(col, wide, shape, color)| (col, wide, shape as u8, color))
                .hash(&mut now);
            let now = now.finish() | 1;
            if self.painted[row + 1] == now {
                continue;
            }
            self.painted[row + 1] = now;
            let top = margin + row * self.cell_h;
            self.fill(0, top, width, self.cell_h, base);
            for p in over.iter().filter(|p| p.layer() == Layer::UnderBackgrounds) {
                self.picture(p, row, top);
            }
            for (col, ink) in inks.iter().enumerate().filter(|(_, ink)| ink.own_bg) {
                let x = margin + col * self.cell_w;
                self.fill(x, top, self.cell_w, self.cell_h, ink.bg);
            }
            for p in over.iter().filter(|p| p.layer() == Layer::UnderText) {
                self.picture(p, row, top);
            }
            let block = caret.filter(|(_, _, shape, _)| *shape == CursorShape::Block);
            if let Some((col, wide, _, color)) = block {
                let w = self.cell_w * if wide { 2 } else { 1 };
                self.fill(margin + col * self.cell_w, top, w, self.cell_h, color);
            }
            for (col, ink) in inks.iter().enumerate() {
                let under_block = block.is_some_and(|(at, ..)| at == col);
                let fg = if under_block { ink.bg } else { ink.fg };
                self.ink(ink, fg, margin + col * self.cell_w, top);
            }
            for p in over.iter().filter(|p| p.layer() == Layer::OverText) {
                self.picture(p, row, top);
            }
            if let Some((col, wide, shape, color)) = caret {
                self.line_caret(margin + col * self.cell_w, top, wide, shape, color);
            }
        }
        &self.canvas
    }

    fn inks(&self, screen: &Screen, row: usize, base: u32) -> Vec<Ink> {
        let grid = screen.term.grid();
        let line = Line(row as i32 - grid.display_offset() as i32);
        (0..screen.term.columns())
            .map(|col| {
                let cell = &grid[Point::new(line, Column(col))];
                let (fg, bg, own_bg) = colors(screen, cell, base);
                let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
                let mut text = String::new();
                if !cell.flags.intersects(spacer | Flags::HIDDEN) && cell.c != '\t' {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().into_iter().flatten());
                    if text == " " {
                        text.clear();
                    }
                }
                Ink {
                    text,
                    fg,
                    bg,
                    own_bg,
                    line: cell
                        .underline_color()
                        .map_or(fg, |c| pack(rgb_of(screen, c))),
                    flags: cell.flags.bits(),
                }
            })
            .collect()
    }

    /// Where the cursor is on `row` and how it looks, if it is there.
    fn caret(
        &self,
        screen: &Screen,
        row: usize,
        look: CursorLook,
    ) -> Option<(usize, bool, CursorShape, u32)> {
        let cursor = screen.term.renderable_content().cursor;
        let here = usize::try_from(cursor.point.line.0) == Ok(row);
        if !here || cursor.shape == CursorShape::Hidden || (look.focused && look.blinked_off) {
            return None;
        }
        let col = cursor.point.column.0;
        let cell = &screen.term.grid()[cursor.point];
        let shape = if look.focused {
            cursor.shape
        } else {
            CursorShape::HollowBlock
        };
        let color = pack(screen.color(NamedColor::Cursor as usize));
        Some((col, cell.flags.contains(Flags::WIDE_CHAR), shape, color))
    }

    fn line_caret(&mut self, x: usize, y: usize, wide: bool, shape: CursorShape, color: u32) {
        let w = self.cell_w * if wide { 2 } else { 1 };
        let h = self.cell_h;
        let thick = (self.scale.round() as usize).max(1);
        match shape {
            CursorShape::Beam => self.fill(x, y, thick.max(self.cell_w / 6), h, color),
            CursorShape::Underline => {
                let thick = thick.max(h / 10);
                self.fill(x, y + h - thick, w, thick, color);
            }
            CursorShape::HollowBlock => {
                self.fill(x, y, w, thick, color);
                self.fill(x, y + h - thick, w, thick, color);
                self.fill(x, y, thick, h, color);
                self.fill(x + w - thick, y, thick, h, color);
            }
            CursorShape::Block | CursorShape::Hidden => {}
        }
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32) {
        let (x1, y1) = ((x + w).min(self.width), (y + h).min(self.height));
        for y in y..y1 {
            if x < x1 {
                self.canvas[y * self.width + x..y * self.width + x1].fill(color);
            }
        }
    }

    /// Blend one pixel, if it is in the row that starts at `top`.
    fn dot(&mut self, x: i64, y: i64, top: usize, color: u32, alpha: u8) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x < self.width && y >= top && y < (top + self.cell_h).min(self.height) {
            let pixel = &mut self.canvas[y * self.width + x];
            *pixel = blend(*pixel, color, alpha);
        }
    }

    fn ink(&mut self, ink: &Ink, fg: u32, x: usize, top: usize) {
        let flags = Flags::from_bits_truncate(ink.flags);
        let wide = flags.contains(Flags::WIDE_CHAR);
        let mut chars = ink.text.chars();
        let one = chars.next().filter(|_| chars.next().is_none());
        if let Some(fills) = one.and_then(|c| boxes::fills(c, self.cell_w, self.cell_h)) {
            for f in fills {
                for y in f.y0..f.y1 {
                    for x1 in f.x0..f.x1 {
                        self.dot((x + x1) as i64, (top + y) as i64, top, fg, f.alpha);
                    }
                }
            }
        } else if !ink.text.is_empty() {
            let look = Look {
                text: ink.text.clone(),
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                wide,
            };
            for glyph in self.glyph(&look).iter() {
                let (left, up) = (
                    x as i64 + i64::from(glyph.x),
                    top as i64 + i64::from(glyph.y),
                );
                for y in 0..glyph.h {
                    for x in 0..glyph.w {
                        let i = y * glyph.w + x;
                        let (color, alpha) = match &glyph.pixels {
                            Pixels::Mask(mask) => (fg, mask[i]),
                            Pixels::Color(rgba) => {
                                let [r, g, b, a] = [0, 1, 2, 3].map(|n| rgba[i * 4 + n]);
                                (pack(Rgb { r, g, b }), a)
                            }
                        };
                        if alpha > 0 {
                            self.dot(left + x as i64, up + y as i64, top, color, alpha);
                        }
                    }
                }
            }
        }
        self.lines(flags, ink.line, fg, x, top);
    }

    /// The lines under and through a cell.
    fn lines(&mut self, flags: Flags, line: u32, fg: u32, x: usize, top: usize) {
        let thick = (self.cell_h / 16).max(1);
        let (w, h) = (self.cell_w, self.cell_h);
        let low = (self.baseline as usize + 2 * thick).min(h - thick);
        if flags.contains(Flags::UNDERCURL) {
            let deep = (h - thick).saturating_sub(low).clamp(1, 2 * thick + 1);
            for i in 0..w {
                // One wave a cell, so it goes on from one to the next.
                let turn = (i as f32 + 0.5) / w as f32 * std::f32::consts::TAU;
                let y = low + ((1.0 - turn.cos()) / 2.0 * deep as f32).round() as usize;
                self.fill(x + i, top + y.min(h - thick), 1, thick, line);
            }
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            for i in (0..w).step_by(2 * thick) {
                self.fill(x + i, top + low, thick.min(w - i), thick, line);
            }
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            self.fill(x, top + low, w * 2 / 3, thick, line);
        } else if flags.intersects(Flags::ALL_UNDERLINES) {
            self.fill(x, top + low, w, thick, line);
        }
        if flags.contains(Flags::DOUBLE_UNDERLINE) {
            let second = low.saturating_sub(2 * thick);
            self.fill(x, top + second, w, thick, line);
        }
        if flags.contains(Flags::STRIKEOUT) {
            self.fill(x, top + self.baseline as usize * 2 / 3, w, thick, fg);
        }
    }

    /// The part of a picture that is over `row`.
    fn picture(&mut self, p: &Picture, row: usize, top: usize) {
        let (w, h) = (p.cols * self.cell_w, p.rows * self.cell_h);
        // A program may ask for any size, of a picture of any shape. No copy is
        // made of one larger than the window or one that takes too much on the
        // way, only the pixels that show are looked up.
        let fits = w <= self.width
            && h <= self.height
            && (p.image.width() as usize).saturating_mul(h) <= SMOOTHED;
        let image = if fits && p.image.dimensions() != (w as u32, h as u32) {
            self.scaled
                .entry((p.stamp, w as u32, h as u32))
                .or_insert_with(|| {
                    let filter = image::imageops::FilterType::Triangle;
                    let scaled = image::imageops::resize(&*p.image, w as u32, h as u32, filter);
                    Arc::new(scaled)
                })
                .clone()
        } else {
            p.image.clone()
        };
        let (from_w, from_h) = (image.width() as usize, image.height() as usize);
        let left = self.margin() + p.col * self.cell_w;
        let from = (row - p.row) * self.cell_h;
        for y in 0..self.cell_h {
            let from_y = (from + y) * from_h / h;
            for x in 0..w.min(self.width) {
                let from_x = x * from_w / w;
                let [r, g, b, a] = image.get_pixel(from_x as u32, from_y as u32).0;
                if a > 0 {
                    let color = pack(Rgb { r, g, b });
                    self.dot((left + x) as i64, (top + y) as i64, top, color, a);
                }
            }
        }
    }
}

/// Whether a character has no meaning but what an icon font gives it.
pub fn is_icon(c: char) -> bool {
    ('\u{e000}'..='\u{f8ff}').contains(&c) || c >= '\u{f0000}'
}

fn rgb_of(screen: &Screen, color: Color) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(index) => screen.color(usize::from(index)),
        Color::Named(name) => screen.color(name as usize),
    }
}

/// A cell's text color, its background, and whether it has one of its own.
fn colors(screen: &Screen, cell: &Cell, base: u32) -> (u32, u32, bool) {
    let mut fg = rgb_of(screen, cell.fg);
    if cell.flags.contains(Flags::DIM) {
        fg = fg * 0.66;
    }
    let own = cell.bg != Color::Named(NamedColor::Background);
    let bg = if own {
        pack(rgb_of(screen, cell.bg))
    } else {
        base
    };
    if cell.flags.contains(Flags::INVERSE) {
        (bg, pack(fg), true)
    } else {
        (pack(fg), bg, own)
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    use super::*;

    const LOOK: CursorLook = CursorLook {
        focused: true,
        blinked_off: false,
    };

    /// The pixels after `bytes`, on a window of 8 by 3 cells.
    struct Shown {
        painter: Painter,
        screen: Screen,
        parser: Processor<StdSyncHandler>,
        window: (u32, u32),
    }

    impl Shown {
        fn new() -> Self {
            let painter = Painter::new(Fonts::all(None), 13.0, 1.0);
            let (w, h) = painter.corner_of(8, 3);
            let window = (w as u32 + 2, h as u32 + 2);
            let size = painter.grid_for(window.0, window.1);
            assert_eq!((size.cols, size.rows), (8, 3));
            Self {
                painter,
                screen: Screen::new(size, Default::default()),
                parser: Processor::new(),
                window,
            }
        }

        fn write(&mut self, bytes: &str) -> Vec<u32> {
            self.parser.advance(&mut self.screen.term, bytes.as_bytes());
            self.paint()
        }

        fn paint(&mut self) -> Vec<u32> {
            let (w, h) = self.window;
            self.painter.paint(&self.screen, w, h, LOOK).to_vec()
        }

        /// The colors in a cell, most of it first.
        fn colors(&self, pixels: &[u32], col: usize, row: usize) -> Vec<u32> {
            let (x, y) = self.painter.corner_of(col, row);
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for y in y..y + self.painter.cell_h {
                for x in x..x + self.painter.cell_w {
                    *counts
                        .entry(pixels[y * self.window.0 as usize + x])
                        .or_default() += 1;
                }
            }
            let mut colors: Vec<_> = counts.into_iter().collect();
            colors.sort_by_key(|&(color, n)| (std::cmp::Reverse(n), color));
            colors.into_iter().map(|(color, _)| color).collect()
        }
    }

    #[test]
    fn the_grid_is_known_before_the_font() {
        let cells = |size: Size| (size.cols, size.rows, size.cell_w, size.cell_h);
        assert_eq!(cells(likely_grid(13.0, 1.0, 804, 484)), (100, 30, 8, 16));
        assert_eq!(cells(likely_grid(13.0, 2.0, 1608, 938)), (100, 30, 16, 31));
    }

    #[test]
    fn cells_are_painted_in_their_colors() {
        let mut shown = Shown::new();
        let base = pack(crate::palette::color(NamedColor::Background as usize));
        // Without a cursor; a block, a space on red, one the other way round.
        let pixels = shown.write(
            "\x1b[?25l\x1b[38;2;1;2;3m\u{2588}\x1b[48;2;200;0;0m \x1b[7m \x1b[0m\x1b[4;58;2;0;9;0m \x1b[0m",
        );
        assert_eq!(shown.colors(&pixels, 0, 0), [0x010203]);
        assert_eq!(shown.colors(&pixels, 1, 0), [0xc80000]);
        assert_eq!(shown.colors(&pixels, 2, 0), [0x010203]);
        assert_eq!(shown.colors(&pixels, 3, 0), [base, 0x000900], "a line");
        assert_eq!(shown.colors(&pixels, 4, 0), [base]);

        // The program's own background, everywhere at once.
        let pixels = shown.write("\x1b]11;#102030\x07");
        assert_eq!(shown.colors(&pixels, 7, 2), [0x102030]);
        assert_eq!(pixels[0], 0x102030, "the margin too");
    }

    #[test]
    fn a_letter_and_an_icon_are_drawn_and_go() {
        let mut shown = Shown::new();
        let blank = shown.write("\x1b[?25l");
        let pixels = shown.write("M\u{eaf0}");
        assert!(shown.colors(&pixels, 0, 0).len() > 1, "a letter");
        assert!(shown.colors(&pixels, 1, 0).len() > 1, "an icon");
        assert_eq!(shown.write("\x1b[2J"), blank);
    }

    #[test]
    fn the_cursor_is_where_the_program_put_it() {
        let mut shown = Shown::new();
        let cursor = pack(crate::palette::color(NamedColor::Cursor as usize));
        let pixels = shown.write("\x1b[2 q\x1b[2;3H");
        assert_eq!(shown.colors(&pixels, 2, 1), [cursor], "a block");
        assert!(!shown.colors(&pixels, 2, 0).contains(&cursor));
        let pixels = shown.write("\x1b[6 q");
        assert_eq!(shown.colors(&pixels, 2, 1)[1], cursor, "a bar");
        let pixels = shown.write("\x1b[H");
        assert!(!shown.colors(&pixels, 2, 1).contains(&cursor), "it moved");
    }

    /// A picture shows below text or over it, as it was sent, and is gone when
    /// the program removes it.
    #[test]
    fn pictures_are_layered_with_the_text() {
        use base64::Engine as _;
        let mut png = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(1, 1, image::Rgba([9, 8, 7, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let mut shown = Shown::new();
        shown.write("\x1b[?25l\u{2588}");
        let put = |z: i32| format!("Ga=T,f=100,i=1,p=1,c=2,r=2,z={z};{png}");
        shown.screen.pictures.command(put(-1).as_bytes(), (0, 0));
        let pixels = shown.paint();
        assert_ne!(shown.colors(&pixels, 0, 0), [0x090807], "below the text");
        assert_eq!(shown.colors(&pixels, 1, 1), [0x090807]);
        shown.screen.pictures.command(put(1).as_bytes(), (0, 0));
        let pixels = shown.paint();
        assert_eq!(shown.colors(&pixels, 0, 0), [0x090807], "over the text");
        shown.screen.pictures.command(b"Ga=d,d=i,i=1", (0, 0));
        let pixels = shown.paint();
        assert_ne!(shown.colors(&pixels, 1, 1), [0x090807]);
    }

    /// However large a program wants its picture, and whatever the picture's
    /// own shape, no large copy of it is made.
    #[test]
    fn a_picture_of_any_size_needs_little_memory() {
        use base64::Engine as _;
        // The left half in one color, the right half in another.
        let halves = |width: u32| {
            let mut png = std::io::Cursor::new(Vec::new());
            let color = |x| image::Rgba([9, 8, if x < width / 2 { 7 } else { 8 }, 255]);
            RgbaImage::from_fn(width, 1, |x, _| color(x))
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            base64::engine::general_purpose::STANDARD.encode(png.into_inner())
        };
        let mut shown = Shown::new();
        let png = halves(2);
        for (cols, rows) in [(65535, 65535), (12, 1)] {
            let put = format!("Ga=T,f=100,i=1,p=1,c={cols},r={rows};{png}");
            shown.screen.pictures.command(put.as_bytes(), (0, 0));
            let pixels = shown.paint();
            assert_eq!(shown.colors(&pixels, 0, 0), [0x090807]);
        }
        // The second one's right half starts at its seventh cell.
        let pixels = shown.paint();
        assert_eq!(shown.colors(&pixels, 5, 0), [0x090807]);
        assert_eq!(shown.colors(&pixels, 6, 0), [0x090808]);
        assert!(shown.painter.scaled.is_empty());

        // It fits the window, but smoothing it would take 700 MB.
        let put = format!("Ga=T,f=100,i=1,p=1,c=8,r=3;{}", halves(1_000_000));
        shown.screen.pictures.command(put.as_bytes(), (0, 0));
        let pixels = shown.paint();
        assert_eq!(shown.colors(&pixels, 3, 2), [0x090807]);
        assert_eq!(shown.colors(&pixels, 4, 0), [0x090808]);
        assert!(shown.painter.scaled.is_empty());
        // One of a usual shape is still smoothed.
        let put = format!("Ga=T,f=100,i=1,p=1,c=8,r=3;{png}");
        shown.screen.pictures.command(put.as_bytes(), (0, 0));
        shown.paint();
        assert_eq!(shown.painter.scaled.len(), 1);
    }

    /// Half a frame is never drawn.
    #[test]
    fn a_frame_being_written_is_not_shown() {
        let mut shown = Shown::new();
        let before = shown.write("\x1b[?25l");
        shown.screen.half = true;
        assert_eq!(shown.write("\u{2588}"), before);
        shown.screen.half = false;
        assert_ne!(shown.paint(), before);
    }
}

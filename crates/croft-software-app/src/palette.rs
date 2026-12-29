//! The colors of a screen nobody has set yet. croft paints its own from the
//! first frame on; these are what a shell or a login prompt shows in.

use alacritty_terminal::vte::ansi::{NamedColor, Rgb};

const NAMED: [u32; 16] = [
    0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666666,
    0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
];
const FOREGROUND: u32 = 0xd4d4d4;
const BACKGROUND: u32 = 0x111214;

fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    Rgb { r, g, b }
}

/// Color `index` of a terminal: the 16 named ones, the 6×6×6 cube, the
/// grays, then the special ones.
pub fn color(index: usize) -> Rgb {
    const DIM_FIRST: usize = NamedColor::DimBlack as usize;
    const DIM_LAST: usize = NamedColor::DimWhite as usize;
    match index {
        0..16 => rgb(NAMED[index]),
        16..232 => {
            let level = |n: usize| match n % 6 {
                0 => 0,
                n => (55 + 40 * n) as u8,
            };
            let n = index - 16;
            Rgb {
                r: level(n / 36),
                g: level(n / 6),
                b: level(n),
            }
        }
        232..256 => {
            let gray = (8 + 10 * (index - 232)) as u8;
            Rgb {
                r: gray,
                g: gray,
                b: gray,
            }
        }
        i if i == NamedColor::Background as usize => rgb(BACKGROUND),
        DIM_FIRST..=DIM_LAST => rgb(NAMED[index - DIM_FIRST]) * 0.66,
        i if i == NamedColor::DimForeground as usize => rgb(FOREGROUND) * 0.66,
        _ => rgb(FOREGROUND),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cube_and_the_grays_are_xterms() {
        assert_eq!(color(16), rgb(0x000000));
        assert_eq!(color(196), rgb(0xff0000));
        assert_eq!(color(110), rgb(0x87afd7));
        assert_eq!(color(231), rgb(0xffffff));
        assert_eq!(color(232), rgb(0x080808));
        assert_eq!(color(255), rgb(0xeeeeee));
        assert_eq!(color(NamedColor::Background as usize), rgb(BACKGROUND));
    }
}

//! Lines and blocks drawn to the cell's own pixels, so they meet from one cell
//! to the next. A font's are made for its own line height, and croft's borders
//! would show gaps.

/// A part of a cell to fill, `x0..x1` by `y0..y1`, this opaque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
    pub alpha: u8,
}

/// How thick each arm of a line is, in thin lines: left, up, right, down.
type Arms = [u8; 4];

fn arms(c: char) -> Option<Arms> {
    Some(match c {
        '─' | '╌' | '┄' | '┈' => [1, 0, 1, 0],
        '━' | '╍' | '┅' | '┉' => [2, 0, 2, 0],
        '│' | '╎' | '┆' | '┊' => [0, 1, 0, 1],
        '┃' | '╏' | '┇' | '┋' => [0, 2, 0, 2],
        '┌' => [0, 0, 1, 1],
        '┏' => [0, 0, 2, 2],
        '┐' => [1, 0, 0, 1],
        '┓' => [2, 0, 0, 2],
        '└' => [0, 1, 1, 0],
        '┗' => [0, 2, 2, 0],
        '┘' => [1, 1, 0, 0],
        '┛' => [2, 2, 0, 0],
        '├' => [0, 1, 1, 1],
        '┣' => [0, 2, 2, 2],
        '┤' => [1, 1, 0, 1],
        '┫' => [2, 2, 0, 2],
        '┬' => [1, 0, 1, 1],
        '┳' => [2, 0, 2, 2],
        '┴' => [1, 1, 1, 0],
        '┻' => [2, 2, 2, 0],
        '┼' => [1, 1, 1, 1],
        '╋' => [2, 2, 2, 2],
        '╴' => [1, 0, 0, 0],
        '╵' => [0, 1, 0, 0],
        '╶' => [0, 0, 1, 0],
        '╷' => [0, 0, 0, 1],
        '╸' => [2, 0, 0, 0],
        '╹' => [0, 2, 0, 0],
        '╺' => [0, 0, 2, 0],
        '╻' => [0, 0, 0, 2],
        _ => return None,
    })
}

/// What to fill for `c` in a cell of `w` by `h`, or `None` for a character
/// the font draws.
pub fn fills(c: char, w: usize, h: usize) -> Option<Vec<Fill>> {
    let fill = |x0, y0, x1, y1| Fill {
        x0,
        y0,
        x1: std::cmp::min(x1, w),
        y1: std::cmp::min(y1, h),
        alpha: 255,
    };
    if let Some([left, up, right, down]) = arms(c) {
        let thin = (w / 8).max(1);
        let thick = |n: u8| usize::from(n) * thin;
        // Each line runs to the far side of the ones it meets.
        let across = thick(up.max(down)).max(thin);
        let along = thick(left.max(right)).max(thin);
        let (mx, my) = ((w - across.min(w)) / 2, (h - along.min(h)) / 2);
        let mut out = Vec::new();
        let level = |n: u8| {
            let t = thick(n);
            let y = (h - t.min(h)) / 2;
            (y, y + t)
        };
        let plumb = |n: u8| {
            let t = thick(n);
            let x = (w - t.min(w)) / 2;
            (x, x + t)
        };
        if left > 0 {
            let (y0, y1) = level(left);
            out.push(fill(0, y0, mx + across, y1));
        }
        if right > 0 {
            let (y0, y1) = level(right);
            out.push(fill(mx, y0, w, y1));
        }
        if up > 0 {
            let (x0, x1) = plumb(up);
            out.push(fill(x0, 0, x1, my + along));
        }
        if down > 0 {
            let (x0, x1) = plumb(down);
            out.push(fill(x0, my, x1, h));
        }
        return Some(out);
    }
    let eighth = |n: usize, of: usize| (of * n + 4) / 8;
    let half_w = w / 2;
    let half_h = h / 2;
    let quarters = |parts: &[(usize, usize)]| {
        parts
            .iter()
            .map(|&(x, y)| {
                fill(
                    x * half_w,
                    y * half_h,
                    if x == 0 { half_w } else { w },
                    if y == 0 { half_h } else { h },
                )
            })
            .collect()
    };
    Some(match c {
        '▀' => vec![fill(0, 0, w, half_h)],
        '▁'..='█' => {
            let n = c as usize - '▁' as usize + 1;
            vec![fill(0, h - eighth(n, h).max(1), w, h)]
        }
        '▉'..='▏' => {
            let n = 7 - (c as usize - '▉' as usize);
            vec![fill(0, 0, eighth(n, w).max(1), h)]
        }
        '▐' => vec![fill(half_w, 0, w, h)],
        '░' | '▒' | '▓' => vec![Fill {
            alpha: (c as u32 - '░' as u32 + 1) as u8 * 64,
            ..fill(0, 0, w, h)
        }],
        '▔' => vec![fill(0, 0, w, eighth(1, h).max(1))],
        '▕' => vec![fill(w - eighth(1, w).max(1), 0, w, h)],
        '▖' => quarters(&[(0, 1)]),
        '▗' => quarters(&[(1, 1)]),
        '▘' => quarters(&[(0, 0)]),
        '▙' => quarters(&[(0, 0), (0, 1), (1, 1)]),
        '▚' => quarters(&[(0, 0), (1, 1)]),
        '▛' => quarters(&[(0, 0), (1, 0), (0, 1)]),
        '▜' => quarters(&[(0, 0), (1, 0), (1, 1)]),
        '▝' => quarters(&[(1, 0)]),
        '▞' => quarters(&[(1, 0), (0, 1)]),
        '▟' => quarters(&[(1, 0), (0, 1), (1, 1)]),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covers(c: char, x: usize, y: usize) -> bool {
        fills(c, 9, 20)
            .unwrap()
            .iter()
            .any(|f| (f.x0..f.x1).contains(&x) && (f.y0..f.y1).contains(&y))
    }

    #[test]
    fn lines_reach_the_edge_and_meet() {
        assert!(covers('─', 0, 9) && covers('─', 8, 9));
        assert!(covers('│', 4, 0) && covers('│', 4, 19));
        assert!(covers('┌', 4, 19) && covers('┌', 8, 9) && covers('┌', 4, 9));
        assert!(!covers('┌', 0, 9) && !covers('┌', 4, 0));
        assert!(covers('┼', 0, 9) && covers('┼', 4, 0));
    }

    #[test]
    fn every_block_stays_in_its_cell() {
        for (w, h) in [(9, 20), (1, 2), (17, 35)] {
            for c in ('─'..='▟').filter(|&c| fills(c, w, h).is_some()) {
                for f in fills(c, w, h).unwrap() {
                    assert!(
                        f.x0 <= f.x1 && f.x1 <= w && f.y0 <= f.y1 && f.y1 <= h,
                        "{c}"
                    );
                }
            }
        }
        assert!(covers('▁', 0, 19) && !covers('▁', 0, 10));
        assert!(covers('▏', 0, 0) && !covers('▏', 4, 0));
        assert!(covers('█', 0, 0) && covers('█', 8, 19));
        assert_eq!(fills('a', 9, 20), None);
        assert_eq!(fills('╭', 9, 20), None, "round corners are the font's");
    }
}

//! The FLEET tab (#363): one tile per host a fleet run reached, with an
//! exit-status dot and the time it took, under a `7 identical · 2 differ ·
//! 1 failed` summary. In diff mode a tile shows only how its output differs
//! from the reference: the plurality output, or the tile the user picked.

use crate::fleet::{HostResult, HostStatus};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};

/// The narrowest a tile gets before the grid drops a column.
const TILE_MIN_WIDTH: u16 = 36;

#[derive(Debug, Clone)]
pub struct FleetView {
    pub command: String,
    pub results: Vec<HostResult>,
    /// True while a fleet run is still in flight (#1040): tiles show live
    /// `running…` placeholders instead of stale results from an earlier run.
    pub running: bool,
    /// Per-host deadline for the active run (`None` = no limit).
    pub timeout: Option<std::time::Duration>,
    /// The tile a user chose as the reference, overriding the plurality.
    pub reference_host: Option<String>,
    pub selected: usize,
    pub diff_mode: bool,
    /// Frame truth for mouse hits: each tile's rect, in `results` order.
    pub tile_rects: Vec<Rect>,
    /// Columns in the last frame's grid, for Up and Down.
    pub columns: usize,
}

/// How a tile's host fared, which picks its dot's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    Running,
    Same,
    Differs,
    Failed,
    TimedOut,
    Cancelled,
}

impl FleetView {
    pub fn new(command: String, results: Vec<HostResult>) -> FleetView {
        FleetView {
            command,
            results,
            running: false,
            timeout: None,
            reference_host: None,
            selected: 0,
            // A comparison is the point of a fleet run; start in it.
            diff_mode: true,
            tile_rects: Vec::new(),
            columns: 1,
        }
    }

    /// Placeholder grid shown while a fleet run is in flight (#1040), clearing
    /// any previous run's stale results and offering `c` to cancel.
    pub fn running(
        command: String,
        hosts: &[String],
        timeout: Option<std::time::Duration>,
    ) -> FleetView {
        let results = hosts
            .iter()
            .map(|h| HostResult {
                host: h.clone(),
                output: String::from("running\u{2026}"),
                status: HostStatus::Running,
                elapsed: std::time::Duration::ZERO,
            })
            .collect();
        FleetView {
            command,
            results,
            running: true,
            timeout,
            reference_host: None,
            selected: 0,
            diff_mode: true,
            tile_rects: Vec::new(),
            columns: 1,
        }
    }

    /// The output every other tile is compared with: the chosen tile's,
    /// else the plurality of the hosts that succeeded (none on a tie).
    pub fn reference(&self) -> Option<&str> {
        match &self.reference_host {
            Some(host) => self
                .results
                .iter()
                .find(|r| &r.host == host)
                .map(|r| r.output.as_str()),
            None => crate::fleet::reference_output(&self.results),
        }
    }

    pub fn state(&self, r: &HostResult) -> TileState {
        if self.running {
            TileState::Running
        } else if r.status == HostStatus::Cancelled {
            TileState::Cancelled
        } else if r.status == HostStatus::TimedOut {
            TileState::TimedOut
        } else if !r.ok() {
            TileState::Failed
        } else if Some(r.output.as_str()) == self.reference() {
            TileState::Same
        } else {
            TileState::Differs
        }
    }

    /// The summary line over the grid.
    pub fn summary(&self) -> String {
        if self.running {
            let limit = match self.timeout {
                Some(d) => format!("timeout {}", crate::fleet::format_duration_short(d)),
                None => String::from("no timeout"),
            };
            let n = self.results.len();
            let noun = if n == 1 { "host" } else { "hosts" };
            return format!("running on {n} {noun}\u{2026} ({limit})");
        }
        crate::fleet::summarise(&self.results, self.reference()).line()
    }

    /// The lines a tile shows: its output, or in diff mode only how it
    /// differs from the reference (`- ` missing, `+ ` extra).
    fn tile_lines<'a>(&self, r: &'a HostResult) -> std::borrow::Cow<'a, str> {
        match (self.diff_mode, self.reference(), self.state(r)) {
            (true, Some(reference), TileState::Differs) => {
                crate::fleet::differing_lines(reference, &r.output)
                    .join("\n")
                    .into()
            }
            (true, Some(_), TileState::Same) => "(same as the reference)".into(),
            _ => r.output.as_str().into(),
        }
    }

    /// Move the selection by `delta` tiles, clamped.
    pub fn move_selection(&mut self, delta: isize) {
        let last = self.results.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    pub fn selected_result(&self) -> Option<&HostResult> {
        self.results.get(self.selected)
    }

    /// Make the selected tile the reference, or go back to the plurality
    /// when it already is.
    pub fn toggle_reference(&mut self) {
        let Some(host) = self.selected_result().map(|r| r.host.clone()) else {
            return;
        };
        self.reference_host = if self.reference_host.as_deref() == Some(host.as_str()) {
            None
        } else {
            Some(host)
        };
    }

    /// The run as text, for saving: the command, the summary, then each
    /// host's full output under its heading.
    pub fn capture(&self) -> String {
        let mut out = format!("$ {}\n{}\n", self.command, self.summary());
        for r in &self.results {
            let status = r.status.label();
            out.push_str(&format!(
                "\n== {} ({status}, {:.1}s)\n{}\n",
                r.host,
                r.elapsed.as_secs_f64(),
                r.output.trim_end()
            ));
        }
        out
    }

    /// The tile under screen cell (`x`, `y`), from the last frame.
    pub fn tile_at(&self, x: u16, y: u16) -> Option<usize> {
        self.tile_rects
            .iter()
            .position(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
    }
}

pub fn render(
    view: &mut FleetView,
    area: Rect,
    buf: &mut Buffer,
    bg: Color,
    theme: crate::theme::Theme,
) {
    view.tile_rects.clear();
    if area.width < 10 || area.height < 4 {
        return;
    }
    let dim = Style::default()
        .fg(theme.ui(Color::Rgb(0x9a, 0xa4, 0xb2)))
        .bg(bg);
    let head = Style::default()
        .fg(theme.ui(Color::Rgb(0xe8, 0xee, 0xf8)))
        .bg(bg)
        .add_modifier(Modifier::BOLD);
    buf.set_stringn(
        area.x + 1,
        area.y,
        format!("$ {}", view.command),
        area.width as usize - 2,
        head,
    );
    let mode = if view.diff_mode {
        "diff"
    } else {
        "full output"
    };
    let reference = match &view.reference_host {
        Some(h) => format!("reference: {h}"),
        None => String::from("reference: most common output"),
    };
    buf.set_stringn(
        area.x + 1,
        area.y + 1,
        format!("{} · {mode} · {reference}", view.summary()),
        area.width as usize - 2,
        dim,
    );
    let footer = if view.running {
        "←→↑↓ select · c cancel · Esc close"
    } else {
        "←→↑↓ select · d diff · r reference · Enter shell here · s save · Esc close"
    };
    buf.set_stringn(
        area.x + 1,
        area.y + area.height - 1,
        footer,
        area.width as usize - 2,
        dim,
    );
    let grid = Rect {
        x: area.x,
        y: area.y + 2,
        width: area.width,
        height: area.height.saturating_sub(3),
    };
    let n = view.results.len();
    if n == 0 || grid.height < 3 {
        return;
    }
    let cols = ((grid.width / TILE_MIN_WIDTH).max(1) as usize).min(n);
    let rows = n.div_ceil(cols);
    view.columns = cols;
    let tile_w = grid.width / cols as u16;
    let tile_h = (grid.height / rows as u16).max(3);
    for (i, r) in view.results.iter().enumerate() {
        let (col, row) = ((i % cols) as u16, (i / cols) as u16);
        let rect = Rect {
            x: grid.x + col * tile_w,
            y: grid.y + row * tile_h,
            width: tile_w,
            height: tile_h,
        };
        if rect.y + rect.height > grid.y + grid.height {
            break;
        }
        view.tile_rects.push(rect);
        let state = view.state(r);
        let dot = match state {
            TileState::Running => theme.accent(),
            TileState::Same => theme.git_added(),
            TileState::Differs => theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)),
            TileState::Failed | TileState::TimedOut | TileState::Cancelled => theme.git_deleted(),
        };
        let selected = i == view.selected;
        let border = Style::default()
            .fg(if selected {
                theme.accent()
            } else if matches!(
                state,
                TileState::Failed | TileState::TimedOut | TileState::Cancelled
            ) {
                theme.git_deleted()
            } else {
                theme.ui(Color::Rgb(0x3a, 0x41, 0x50))
            })
            .bg(bg);
        let block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_style(border);
        let inner = block.inner(rect);
        ratatui::widgets::Widget::render(block, rect, buf);
        let status = if r.ok() {
            String::new()
        } else {
            r.status.label()
        };
        let title = if state == TileState::Running {
            format!(" {} {status}", r.host)
        } else {
            format!(" {} {:.1}s {status}", r.host, r.elapsed.as_secs_f64())
        };
        buf.set_string(
            rect.x + 1,
            rect.y,
            "\u{25cf}",
            Style::default().fg(dot).bg(bg),
        );
        buf.set_stringn(
            rect.x + 2,
            rect.y,
            &title,
            rect.width.saturating_sub(3) as usize,
            border.add_modifier(Modifier::BOLD),
        );
        // Wrap long tile lines so errors (e.g. host/port/Connection refused)
        // never silently chop mid-port at the tile edge (#1040).
        let inner_w = inner.width as usize;
        let max_rows = inner.height as usize;
        let mut wrapped: Vec<(String, Color)> = Vec::new();
        // One extra row detects clipping without wrapping the entire output.
        'lines: for line in view.tile_lines(r).lines() {
            let fg = if view.diff_mode && line.starts_with("- ") {
                theme.git_deleted()
            } else if view.diff_mode && line.starts_with("+ ") {
                theme.git_added()
            } else {
                theme.ui(Color::Rgb(0xcc, 0xcc, 0xcc))
            };
            for piece in wrap_tile_line(&line, inner_w) {
                wrapped.push((piece.to_string(), fg));
                if wrapped.len() > max_rows {
                    break 'lines;
                }
            }
        }
        let clipped = wrapped.len() > max_rows;
        if clipped {
            wrapped.truncate(max_rows);
            if let Some((last, _)) = wrapped.last_mut() {
                *last = add_ellipsis(last, inner_w);
            }
        }
        for (k, (row_text, fg)) in wrapped.into_iter().enumerate() {
            buf.set_stringn(
                inner.x,
                inner.y + k as u16,
                &row_text,
                inner_w,
                Style::default().fg(fg).bg(bg),
            );
        }
    }
}

/// Wrap `line` into display-width chunks fitting within `width` cells.
fn wrap_tile_line(line: &str, width: usize) -> impl Iterator<Item = &str> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let mut rest = (width > 0).then_some(line);
    std::iter::from_fn(move || {
        let line = rest.take()?;
        let mut cells = 0;
        for (i, cluster) in line.grapheme_indices(true) {
            let cw = cluster.width();
            if cells + cw > width {
                if i == 0 {
                    // A two-cell grapheme cannot fit a one-cell tile.
                    rest = line.get(cluster.len()..).filter(|s| !s.is_empty());
                    return Some("…");
                }
                rest = Some(&line[i..]);
                return Some(&line[..i]);
            }
            cells += cw;
        }
        Some(line)
    })
}

/// The last visible row ends in an ellipsis if any rows remain.
fn add_ellipsis(row: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let first = wrap_tile_line(row, width - 1).next().unwrap_or_default();
    format!("{first}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn r(host: &str, output: &str, exit: Option<i32>) -> HostResult {
        HostResult {
            host: host.into(),
            output: output.into(),
            status: exit.map_or(HostStatus::TimedOut, HostStatus::Exited),
            elapsed: Duration::from_millis(200),
        }
    }

    pub fn sample() -> FleetView {
        FleetView::new(
            String::from("uname -r"),
            vec![
                r("a", "6.8.0-45", Some(0)),
                r("b", "6.8.0-45", Some(0)),
                r("c", "6.8.0-31", Some(0)),
                r("slow", "timed out", None),
            ],
        )
    }

    #[test]
    fn tiles_compare_with_the_plurality_or_the_chosen_reference() {
        let mut v = sample();
        let states: Vec<_> = v.results.iter().map(|r| v.state(r)).collect();
        assert_eq!(
            states,
            [
                TileState::Same,
                TileState::Same,
                TileState::Differs,
                TileState::TimedOut
            ]
        );
        assert_eq!(
            v.tile_lines(&v.results[2]).lines().collect::<Vec<_>>(),
            ["- 6.8.0-45", "+ 6.8.0-31"]
        );
        assert_eq!(v.summary(), "2 identical · 1 differ · 1 timed out");
        // Diff against the first-listed odd host instead.
        v.selected = 2;
        v.toggle_reference();
        assert_eq!(v.state(&v.results[0].clone()), TileState::Differs);
        assert_eq!(v.state(&v.results[2].clone()), TileState::Same);
        v.toggle_reference();
        assert_eq!(
            v.reference_host, None,
            "a second press goes back to the plurality"
        );
        v.diff_mode = false;
        assert_eq!(
            v.tile_lines(&v.results[2]).lines().collect::<Vec<_>>(),
            ["6.8.0-31"]
        );
    }

    #[test]
    fn the_grid_draws_one_tile_per_host_and_marks_the_timeout() {
        let mut v = sample();
        let area = Rect::new(0, 0, 120, 20);
        let mut buf = Buffer::empty(area);
        render(
            &mut v,
            area,
            &mut buf,
            Color::Black,
            crate::theme::Theme::default(),
        );
        assert_eq!(v.tile_rects.len(), 4);
        assert_eq!(v.columns, 3);
        let text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(
            text.contains("2 identical · 1 differ · 1 timed out"),
            "{text}"
        );
        assert!(text.contains("slow 0.2s timed out"), "{text}");
        assert!(text.contains("+ 6.8.0-31"), "{text}");
        assert_eq!(
            v.tile_at(v.tile_rects[2].x + 1, v.tile_rects[2].y + 1),
            Some(2)
        );
    }

    #[test]
    fn a_capture_holds_every_hosts_full_output() {
        let c = sample().capture();
        assert!(
            c.starts_with("$ uname -r\n2 identical · 1 differ · 1 timed out\n"),
            "{c}"
        );
        assert!(c.contains("== c (exit 0, 0.2s)\n6.8.0-31\n"));
        assert!(c.contains("== slow (timed out, 0.2s)"));
    }

    #[test]
    fn wrap_respects_wide_graphemes_and_the_last_visible_cell() {
        let rows = |s, w| wrap_tile_line(s, w).collect::<Vec<_>>();
        assert_eq!(rows("ab界e\u{301}", 3), ["ab", "界e\u{301}"]);
        assert_eq!(rows("a👩‍💻b", 3), ["a👩‍💻", "b"]);
        assert_eq!(rows("界", 1), ["…"]);
        assert_eq!(add_ellipsis("abc界", 4), "abc…");
        assert_eq!(add_ellipsis("hello", 1), "…");
        assert!(rows("x", 0).is_empty());
    }

    #[test]
    fn long_tile_lines_wrap_inside_tile_and_running_view_clears_stale_results() {
        let err = "ssh: connect to host 127.0.0.1 port 2299: Connection refused";
        let mut v = FleetView::new(
            String::from("uptime"),
            vec![r("deadbox", err, Some(255)), r("okbox", "up", Some(0))],
        );
        // 80 wide -> 2 columns -> 40 cols per tile (38 inner cols), narrower than `err`.
        let area = Rect::new(0, 0, 80, 12);
        let mut buf = Buffer::empty(area);
        render(
            &mut v,
            area,
            &mut buf,
            Color::Black,
            crate::theme::Theme::default(),
        );
        let text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        // Reconstruct the left tile's inner lines (cols 1..39, rows 3..10) so a
        // wrap splitting `2299` across the 38-col tile boundary still proves no
        // characters were truncated.
        let left_tile_joined: String = (3..10)
            .map(|y| (1..39).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        assert!(
            left_tile_joined.contains("2299") && left_tile_joined.contains("Connection refused"),
            "wrapped tile must keep full port and error text:\n{text}"
        );

        let mut running = FleetView::running(
            String::from("sleep 15"),
            &[String::from("box1"), String::from("box2")],
            Some(Duration::from_secs(60)),
        );
        let mut rbuf = Buffer::empty(area);
        render(
            &mut running,
            area,
            &mut rbuf,
            Color::Black,
            crate::theme::Theme::default(),
        );
        let rtext: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| rbuf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(
            rtext.contains("running on 2 hosts") && rtext.contains("timeout 1m"),
            "running header should show live status and timeout:\n{rtext}"
        );
        assert!(
            rtext.contains("c cancel"),
            "running footer should advertise cancel key:\n{rtext}"
        );
    }
}

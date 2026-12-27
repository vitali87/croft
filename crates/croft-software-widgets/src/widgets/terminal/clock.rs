//! The scroll clock and row times: how far output has scrolled, which keeps selections and
//! notes on their text, and the time each row was printed.

use super::*;

/// A row arriving this long after its predecessor is highlighted amber in
/// the timestamps gutter (the "where did the deploy stall" signal).
pub(super) const STALL_GAP_MS: u64 = 60_000;

impl ScrollClock {
    pub(super) fn new() -> Self {
        Self {
            base: 0,
            planted: None,
            hist: 0,
            stamp_cursor: None,
        }
    }

    /// Plant the one-cell tracer selection at `line` in alacritty's own
    /// `Term::selection` slot (croft paints selections itself, so the slot
    /// is otherwise unused). alacritty rotates it on every scroll —
    /// including ring rotation once the scrollback is full, where
    /// `history_size` saturates and stops counting — so its drift between
    /// ticks is the true lines-scrolled count.
    pub(super) fn plant_tracer(term: &mut Term<VoidListener>, line: i32) {
        let point = Point::new(Line(line), Column(0));
        let mut tracer = TracerSelection::new(SelectionType::Simple, point, Side::Left);
        tracer.update(point, Side::Right);
        term.selection = Some(tracer);
    }

    /// Where the tracer sits now, when it survived since the last plant
    /// (screen clears, alt-screen swaps and content rotating fully off the
    /// scrollback kill it).
    pub(super) fn tracer_line(term: &Term<VoidListener>) -> Option<i32> {
        let range = term.selection.as_ref()?.to_range(term)?;
        Some(range.start.line.0)
    }

    pub(super) fn now(&self, term: &Term<VoidListener>) -> i64 {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return self.base;
        }
        match (self.planted, Self::tracer_line(term)) {
            (Some(planted), Some(cur)) => self.base + i64::from(planted - cur),
            _ => {
                let growth = term.grid().history_size() as i64 - self.hist;
                self.base + growth.max(0)
            }
        }
    }

    /// Fold the tracer's drift into the clock, re-plant it fresh and return
    /// the folded reading. The newest history line is the parking spot:
    /// application clears only touch live-screen rows, so nothing kills it
    /// there, and it sits a full scrollback's depth from rotating off the
    /// top before the next tick (every rendered frame ticks).
    pub(super) fn tick(&mut self, term: &mut Term<VoidListener>) -> i64 {
        let now = self.now(term);
        if !term.mode().contains(TermMode::ALT_SCREEN) {
            self.base = now;
            self.hist = term.grid().history_size() as i64;
            let park = if self.hist > 0 { -1 } else { 0 };
            Self::plant_tracer(term, park);
            self.planted = Some(park);
        }
        now
    }
}

pub(super) fn stamp_chunk(
    term: &mut Term<VoidListener>,
    clock: &mut ScrollClock,
    lt: &mut std::collections::BTreeMap<i64, u64>,
    prev_id: &mut i64,
    now_ms: u64,
) {
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return;
    }
    if let Some(id) = clock.stamp_cursor.take() {
        *prev_id = id;
    }
    let now = clock.tick(term);
    let cur_id = now + i64::from(term.grid().cursor.point.line.0);
    // Stamp from the PREVIOUS cursor row inclusive (last touch wins: the
    // row content just landed on is re-stamped as it fills). A redraw that
    // moved the cursor UP re-arrives at existing rows: stamp only the
    // cursor row, never wipe.
    let from = (*prev_id).min(cur_id);
    for a in from..=cur_id {
        lt.insert(a, now_ms);
    }
    *prev_id = cur_id;
    // Bounded by the largest configurable scrollback plus a screen;
    // oldest stamps go first.
    while lt.len() > 210_000 {
        lt.pop_first();
    }
}

/// Row stamps lifted off the grid for a resize that changes its width
/// (#953 review): see [`hold_line_times`].
pub(super) struct HeldTimes {
    /// The grid's width when the stamps were lifted.
    cols: usize,
    /// Each stamped line, by its place among the line starts counted up from
    /// the cursor's line ([`line_starts_upward`]), with the stamp of each of
    /// its rows.
    lines: Vec<(usize, Vec<Option<u64>>)>,
    /// Stamps on rows below the cursor's line, by grid line.
    below: Vec<(i32, u64)>,
}

/// The last row of the line the cursor is on: the cursor's row, or further
/// down when that line soft-wraps on below it.
fn cursor_line_end(term: &Term<VoidListener>) -> i32 {
    let bottom = term.grid().bottommost_line().0;
    let mut end = term.grid().cursor.point.line.0;
    while end < bottom && row_wraps(term, end) {
        end += 1;
    }
    end
}

/// Lift the row stamps off the grid before a resize re-wraps it (#953
/// review). A stamp is keyed by the row it was printed on, and a re-wrap
/// moves text to other rows: without this, a soft-wrapped line printed
/// before the timestamps gutter opened (or the window narrowed) showed
/// other rows' times. A resize keeps every line and their order, as
/// [`CaptureRows::reflow`] relies on, so each stamp is held by its line's
/// place among the line starts and its row within that line. `None` under a
/// full-screen program, whose resize re-wraps the primary grid out of reach.
pub(super) fn hold_line_times(
    term: &mut Term<VoidListener>,
    clock: &mut ScrollClock,
    lt: &std::collections::BTreeMap<i64, u64>,
) -> Option<HeldTimes> {
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return None;
    }
    let now = clock.tick(term);
    let starts = line_starts_upward(term);
    let top = term.grid().topmost_line().0;
    let bottom = term.grid().bottommost_line().0;
    let end = cursor_line_end(term);
    let mut held = HeldTimes {
        cols: term.columns(),
        lines: Vec::new(),
        below: Vec::new(),
    };
    let range = now + i64::from(top)..=now + i64::from(bottom);
    for (&id, &ms) in lt.range(range) {
        let line = (id - now) as i32;
        if line > end {
            held.below.push((line, ms));
            continue;
        }
        let k = starts.partition_point(|&s| s > line);
        let first = starts[k];
        let last = if k == 0 { end } else { starts[k - 1] - 1 };
        let row = (line - first) as usize;
        match held.lines.last_mut() {
            Some((at, rows)) if *at == k => rows[row] = Some(ms),
            _ => {
                let mut rows = vec![None; (last - first + 1) as usize];
                rows[row] = Some(ms);
                held.lines.push((k, rows));
            }
        }
    }
    Some(held)
}

/// Put [`hold_line_times`]'s stamps back on the rows their lines now take.
/// A row of a re-wrapped line takes the time of the old row its last cell
/// came from, as a row is stamped when its last text lands. Stamps of lines
/// pushed off the top of the scrollback go, and the reader's next pass
/// starts from the cursor's row as it now stands.
pub(super) fn restore_line_times(
    term: &mut Term<VoidListener>,
    clock: &mut ScrollClock,
    lt: &mut std::collections::BTreeMap<i64, u64>,
    held: HeldTimes,
) {
    let now = clock.tick(term);
    let starts = line_starts_upward(term);
    let end = cursor_line_end(term);
    let cols = term.columns();
    lt.clear();
    for (k, rows) in held.lines {
        let Some(&first) = starts.get(k) else {
            continue;
        };
        let last = if k == 0 { end } else { starts[k - 1] - 1 };
        for j in 0..=(last - first) as usize {
            let from = ((j + 1) * cols - 1) / held.cols;
            if let Some(ms) = rows[from.min(rows.len() - 1)] {
                lt.insert(now + i64::from(first) + j as i64, ms);
            }
        }
    }
    for (line, ms) in held.below {
        lt.insert(now + i64::from(line), ms);
    }
    clock.stamp_cursor = Some(now + i64::from(term.grid().cursor.point.line.0));
}

impl PtyTerminal {
    /// The pane's monotonic scroll-clock reading (see `clock_now`): the
    /// content anchor the app pairs with grid coordinates it captures now
    /// (annotation prompts, copy mode), so the pair survives streaming
    /// output and scrollback saturation alike.
    pub fn scroll_clock(&mut self) -> i64 {
        self.tick_clock()
    }

    /// When the row at current grid `line` arrived (epoch millis), if the
    /// reader thread stamped it.
    pub fn row_time(&self, line: i32) -> Option<u64> {
        let term = self.term.lock();
        let now = self.clock_now(&term);
        drop(term);
        self.line_times
            .lock()
            .unwrap()
            .get(&(i64::from(line) + now))
            .copied()
    }

    /// The current scroll-clock reading against an already-locked term.
    pub(super) fn clock_now(&self, term: &Term<VoidListener>) -> i64 {
        self.clock.lock().unwrap().now(term)
    }

    /// Fold the tracer's drift into the clock, re-plant it fresh and return
    /// the folded reading (see [`ScrollClock::tick`]).
    pub(super) fn tick_clock(&mut self) -> i64 {
        let mut term = self.term.lock();
        self.clock.lock().unwrap().tick(&mut term)
    }

    /// Test-only: run one reader-thread timestamp pass over the current
    /// grid, exactly as a real chunk arrival would.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn stamp_chunk_for_test(&self, prev_id: &mut i64, now_ms: u64) {
        let mut term = self.term.lock();
        let mut clock = self.clock.lock().unwrap();
        let mut lt = self.line_times.lock().unwrap();
        stamp_chunk(&mut term, &mut clock, &mut lt, prev_id, now_ms);
    }

    /// Test-only: the stamped (content id, arrival ms) pairs.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn line_time_entries_for_test(&self) -> Vec<(i64, u64)> {
        self.line_times
            .lock()
            .unwrap()
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect()
    }
}

/// Epoch millis → local wall-clock `HH:MM:SS` as 8 stack ASCII bytes (no heap
/// allocation, safe to call per visible row in the timestamps gutter).
pub(super) fn hhmmss_bytes(millis: u64) -> [u8; 8] {
    // `localtime_r` takes a `*const time_t`, so the binding's own definition is
    // the only correct type here. musl's is mid-migration to 64-bit and libc
    // marks the alias deprecated ahead of the change, which `-D warnings`
    // turns into a build error on the Linux targets; naming the field type
    // through `tm` is not possible (it has no `time_t` member), so the alias
    // stays and the deprecation is acknowledged at this one call.
    #[allow(deprecated)]
    let secs = (millis / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return *b"--:--:--";
    }
    let h = tm.tm_hour.clamp(0, 99) as u8;
    let m = tm.tm_min.clamp(0, 99) as u8;
    let s = tm.tm_sec.clamp(0, 99) as u8;
    [
        b'0' + (h / 10),
        b'0' + (h % 10),
        b':',
        b'0' + (m / 10),
        b'0' + (m % 10),
        b':',
        b'0' + (s / 10),
        b'0' + (s % 10),
    ]
}

/// Epoch millis → local wall-clock `HH:MM:SS` (libc localtime, the same
/// no-date-crate route the trash metadata writer takes).
#[cfg(test)]
pub(super) fn hhmmss(millis: u64) -> String {
    let b = hhmmss_bytes(millis);
    // SAFETY: `hhmmss_bytes` produces only ASCII digits, `:` or `-`.
    unsafe { std::str::from_utf8_unchecked(&b) }.to_string()
}

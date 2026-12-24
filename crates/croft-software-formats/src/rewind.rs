//! The rewind buffer: the last few minutes of terminal output, in memory (#357).
//!
//! Local history covers saves. Nothing covers "what did that command print
//! before I cleared the screen", because the bytes are gone the moment the
//! screen scrolls. This keeps them — bounded, so a runaway `yes` cannot eat
//! the machine — so a scrubber can replay the session backwards.
//!
//! # Why frames and keyframes rather than a byte log
//!
//! Replaying a terminal means replaying its *state*, and a terminal's state
//! is not a function of the last N bytes: a single escape sequence early in
//! the stream can set a scroll region that changes how everything after it
//! renders. Replaying from an arbitrary offset therefore produces a screen
//! that never existed.
//!
//! So the buffer stores two things. **Frames** are the raw output chunks with
//! their timestamps. **Keyframes** are full screen snapshots taken every so
//! often; rewinding to time `t` means finding the newest keyframe at or before
//! `t` and replaying only the frames between it and `t`. That bounds the
//! replay work and makes the reconstruction exact rather than approximate.
//!
//! # The cap is on bytes, not on frames
//!
//! The obvious ring buffer holds N frames, which is the wrong bound: a frame
//! is anything from one byte to a megabyte, so a frame count says nothing
//! about memory. `yes` produces millions of tiny frames and a `cat` of a
//! large file produces a few enormous ones, and a frame-capped buffer is
//! either useless for the first or unbounded for the second. The cap here is
//! on bytes held — each frame's payload and its bookkeeping (below) — and
//! eviction is by age until the total fits.
//!
//! A single frame larger than the whole budget is truncated rather than
//! dropped: losing the tail of one enormous write is recoverable, while
//! silently discarding it would leave the replay showing a gap it cannot
//! explain.
//!
//! Everything held counts against the cap (#694): each frame's slot as well
//! as its payload, and keyframes as well as frames. The charge is the worst
//! case (#735): two slots per frame, since a `VecDeque`'s slot array can be
//! up to twice its length (and is shrunk back whenever eviction leaves it
//! more than that), and the payload's allocation rounded up the way malloc
//! rounds it, never under 32 bytes. What the allocator's own free lists and
//! the keyframe deque's slots cost is not counted. Nothing stores keyframes
//! yet (the reader drops the request until the replay overlay lands), so
//! charging them is a guard for that caller, not a saving today.
//!
//! # The cap is shared, not per pane
//!
//! Every pane's buffer draws on one [`RewindBudget`], split evenly between
//! the panes that are open, so the total is a single figure however many
//! panes there are. It is the `terminal_rewind_mb` setting, off when unset
//! until something can replay the buffer ([`configured_budget_bytes`]).
//!
//! # Why this module never renders a screen itself
//!
//! [`RewindBuffer::push`] takes bytes and returns a bool asking for a
//! keyframe; it never reaches for a terminal. That is deliberate, and it is a
//! locking constraint rather than a taste one. The pane's shared state has a
//! documented lock order — `term` → `clock` → `line_times` — and the reader
//! thread calls `push` from inside the section where it already holds `term`.
//! A buffer that rendered its own keyframe would have to take `term` again
//! there, which is the deadlock. So the buffer asks, and the caller — which
//! already holds the lock, or takes it later during a render — supplies the
//! screen through [`RewindBuffer::push_keyframe`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

/// The rewind memory ALL panes share when `terminal_rewind_mb` is unset, in
/// bytes: none (#1342).
///
/// Nothing replays the buffer yet (there is no Session: Rewind to show it),
/// so recording by default only held memory nobody could use: up to 128 MiB
/// locally and 32 MiB over SSH, where croft was being OOM-killed (#694). The
/// change that adds the overlay gives this a default again. Until then the
/// recorder runs only for someone who sets `terminal_rewind_mb`, and that
/// figure is split evenly across live panes by [`RewindBudget`].
pub const DEFAULT_BUDGET_BYTES: usize = 0;

/// The largest `terminal_rewind_mb` honoured. A typo of a few extra zeros
/// must not hand the rewind buffer the machine.
pub const MAX_BUDGET_MB: usize = 4096;

/// The shared budget in bytes for a `terminal_rewind_mb` setting.
///
/// Unset is [`DEFAULT_BUDGET_BYTES`] (off); `0` turns rewind off; any other
/// value is megabytes, clamped to [`MAX_BUDGET_MB`].
pub fn configured_budget_bytes(setting_mb: Option<usize>) -> usize {
    match setting_mb {
        None => DEFAULT_BUDGET_BYTES,
        // Saturating: 4096 MiB is exactly 2^32, which wraps to 0 on a 32-bit
        // host and would turn rewind off instead of maximising it.
        Some(mb) => mb.min(MAX_BUDGET_MB).saturating_mul(1024 * 1024),
    }
}

/// How often a keyframe is taken, in bytes of output between snapshots.
///
/// Time would be the intuitive interval, but it is the wrong axis: an idle
/// session would accumulate keyframes of an unchanging screen, while a flood
/// would go a long way between them and make the replay after each one
/// expensive. Bytes track the work the replay will actually have to do.
pub const KEYFRAME_INTERVAL_BYTES: usize = 256 * 1024;

/// One chunk of terminal output, as it arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Milliseconds since the buffer started, from a MONOTONIC source.
    ///
    /// The pane passes `Instant::elapsed()` rather than a wall clock for a
    /// reason that binds any other caller too: every read here — `span_ms`,
    /// `replay_from`, the orphan-keyframe sweep — compares these values, so a
    /// clock that steps backwards puts a frame before its predecessors and
    /// out of the range a scrubber would ask for. `span_ms` covers such a
    /// frame rather than reporting an inverted range, but the ordering is
    /// still the caller's to keep.
    pub at_ms: u64,
    /// Position in the buffer's own recording order.
    ///
    /// `at_ms` cannot order records on its own: it comes from a millisecond
    /// clock, and a burst of output produces many records sharing a value.
    /// The sweep below has to know whether a frame recorded AFTER a keyframe
    /// was evicted, which a tie makes unanswerable. This counter is total.
    seq: u64,
    pub data: Vec<u8>,
}

/// A full screen snapshot, so replay never has to start from the beginning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyframe {
    pub at_ms: u64,
    /// Position in the recording order, from the same counter as [`Frame`].
    seq: u64,
    /// The rendered screen at `at_ms`, one entry per row.
    pub screen: Vec<String>,
    /// What this snapshot costs against the budget: [`keyframe_cost`] of
    /// `screen`, computed once so eviction does not re-walk every row.
    cost: usize,
}

/// A keyframe's charge against the byte budget: each row's text plus the
/// `String` header that holds it.
///
/// Counted because a keyframe is a whole screen, and one is asked for every
/// [`KEYFRAME_INTERVAL_BYTES`] of output. Nothing stores one yet; left out of
/// the cap, the replay overlay that will would let ~256 of them ride on top
/// of a full frame budget.
fn keyframe_cost(screen: &[String]) -> usize {
    screen
        .iter()
        .map(|row| row.len() + std::mem::size_of::<String>())
        .sum()
}

/// What one frame's slot costs: two `Frame`s, since the deque's slot array
/// holds up to twice as many slots as frames ([`RewindBuffer::shrink_slots`]
/// keeps it there).
const FRAME_OVERHEAD: usize = 2 * std::mem::size_of::<Frame>();

/// The smallest heap chunk a payload's allocation takes: glibc's minimum,
/// and at least musl's.
const MIN_ALLOCATION: usize = 32;

/// What a payload of `len` bytes costs to allocate: malloc's header and
/// 16-byte rounding, and never under [`MIN_ALLOCATION`].
fn allocation_cost(len: usize) -> usize {
    (len + 16).next_multiple_of(16).max(MIN_ALLOCATION)
}

/// The longest payload whose [`allocation_cost`] fits in `room`, if any.
fn largest_payload(room: usize) -> Option<usize> {
    (room >= MIN_ALLOCATION).then(|| room / 16 * 16 - 16)
}

/// A frame's charge against the byte budget: its payload's allocation plus
/// its slots.
///
/// Payload alone undercounts badly where it matters most (#694 review, and
/// #735): the reader records one frame per `read()`, and output that
/// trickles in a byte at a time costs about 110 real bytes per byte counted.
fn frame_cost(payload: usize) -> usize {
    allocation_cost(payload) + FRAME_OVERHEAD
}

/// The session's recent output, bounded by total bytes held.
#[derive(Debug)]
pub struct RewindBuffer {
    frames: VecDeque<Frame>,
    keyframes: VecDeque<Keyframe>,
    /// [`frame_cost`] of every frame held plus the [`keyframe_cost`] of every
    /// keyframe — the quantity actually capped.
    bytes: usize,
    capacity: usize,
    /// Bytes seen since the last keyframe, driving the next snapshot.
    since_keyframe: usize,
    /// Hands out [`Frame::seq`] / [`Keyframe::seq`]. Shared by both so the
    /// two interleave in one order rather than two.
    next_seq: u64,
}

impl RewindBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            keyframes: VecDeque::new(),
            bytes: 0,
            capacity,
            since_keyframe: 0,
            next_seq: 0,
        }
    }

    /// Record one chunk of output. Returns `true` when the caller should take
    /// a keyframe — the buffer cannot render a screen itself, so it asks.
    pub fn push(&mut self, at_ms: u64, data: &[u8]) -> bool {
        if self.capacity == 0 {
            return false;
        }
        // An empty write records nothing: a frame with no output replays as
        // nothing, and would still cost its slots and a minimum allocation
        // (`frame_cost(0)`). When `bytes` summed payload alone, it also cost
        // nothing, and repeated empty pushes grew `frames` without bound.
        // The reader cannot emit one today (`Ok(0)` ends its loop), but this
        // is public and the replay half will add callers.
        if data.is_empty() {
            return false;
        }
        // A cap too small to hold even one frame's bookkeeping holds nothing.
        let Some(room) = self
            .capacity
            .checked_sub(FRAME_OVERHEAD)
            .and_then(largest_payload)
            .filter(|&r| r > 0)
        else {
            return false;
        };
        // One frame bigger than the whole budget is truncated to the budget
        // rather than dropped: the replay then shows a shortened write, which
        // is explicable, instead of a hole that looks like lost output.
        let data = if data.len() > room {
            &data[data.len() - room..]
        } else {
            data
        };
        self.bytes += frame_cost(data.len());
        let seq = self.take_seq();
        self.frames.push_back(Frame {
            at_ms,
            seq,
            data: data.to_vec(),
        });
        self.evict();
        // Counts RETAINED bytes: a write truncated to the budget, or one
        // evicted moments later, contributes what the buffer actually holds.
        self.since_keyframe += data.len();
        if self.since_keyframe >= KEYFRAME_INTERVAL_BYTES {
            // Reduced, not zeroed. A single write spanning several intervals
            // would otherwise ask once and discard the surplus, so the next
            // keyframe would come a full interval after a write that had
            // already earned three.
            self.since_keyframe -= KEYFRAME_INTERVAL_BYTES;
            return true;
        }
        false
    }

    /// Store a screen snapshot the caller rendered after [`push`] asked for one.
    ///
    /// The snapshot counts toward the cap like output does, so storing one
    /// can evict the oldest frames. A snapshot bigger than the whole budget
    /// is not stored: making room for it would evict every frame, and a
    /// start point with nothing after it to replay is worth nothing.
    pub fn push_keyframe(&mut self, at_ms: u64, screen: Vec<String>) {
        let cost = keyframe_cost(&screen);
        if self.capacity == 0 || cost > self.capacity {
            return;
        }
        let seq = self.take_seq();
        self.bytes += cost;
        self.keyframes.push_back(Keyframe {
            at_ms,
            seq,
            screen,
            cost,
        });
        // `evict` ends with the orphan sweep, so this both makes room and
        // collapses keyframes taken before any output.
        self.evict();
    }

    /// Change the cap, evicting at once if the buffer now holds too much.
    ///
    /// [`RewindBudget`] calls this when a pane opens or closes, so the shared
    /// budget is re-split without waiting for each pane's next write. A
    /// capacity of 0 empties the buffer entirely.
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        if capacity == 0 {
            // New deques, not `clear`: clearing keeps the slot arrays, and a
            // pane that once held a million frames would keep 40 MB of empty
            // slots after rewind was turned off.
            self.frames = VecDeque::new();
            self.keyframes = VecDeque::new();
            self.bytes = 0;
            self.since_keyframe = 0;
            return;
        }
        self.evict();
        // A smaller share leaves the slot array sized for the old one; give
        // back what is well past what the new share holds.
        self.shrink_slots();
        self.keyframes.shrink_to(self.keyframes.len() * 2);
    }

    /// Keep the frame deque's slot array within twice its length, the most
    /// [`FRAME_OVERHEAD`] pays for. A deque never shrinks by itself, so a
    /// burst of tiny frames that larger ones then evict would otherwise
    /// leave its slots allocated and uncharged. Shrinking to the length
    /// makes the next shrink wait until half of it is evicted, so the cost
    /// stays amortised.
    fn shrink_slots(&mut self) {
        if self.frames.capacity() > 2 * self.frames.len() {
            self.frames.shrink_to(self.frames.len());
        }
    }

    /// The cap currently in force.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    fn take_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }

    /// Drop the oldest records until everything held fits the cap.
    ///
    /// Frames go first, oldest first, and each one can orphan keyframes that
    /// then go with it. The newest frame is kept while keyframes remain: once
    /// only one frame is left, what still exceeds the cap is keyframes, and
    /// they go oldest first before that last frame does. The last frame goes
    /// only when the cap itself shrank below it ([`Self::set_capacity`]).
    fn evict(&mut self) {
        while self.bytes > self.capacity {
            if self.frames.len() > 1 {
                if let Some(f) = self.frames.pop_front() {
                    self.bytes -= frame_cost(f.data.len());
                }
                self.drop_orphan_keyframes();
            } else if self.pop_keyframe_front() {
                // Loop again: the remaining keyframes may still not fit.
            } else if let Some(f) = self.frames.pop_front() {
                self.bytes -= frame_cost(f.data.len());
            } else {
                // Unreachable while `bytes` is the sum of what is held, but
                // a `while` on a counter that a future change could desync
                // is worth ending rather than spinning.
                self.bytes = 0;
                break;
            }
        }
        self.drop_orphan_keyframes();
        self.shrink_slots();
    }

    /// Drop the oldest keyframe and its cost; false when there was none.
    fn pop_keyframe_front(&mut self) -> bool {
        match self.keyframes.pop_front() {
            Some(k) => {
                self.bytes -= k.cost;
                true
            }
            None => false,
        }
    }

    /// Discard keyframes that can no longer start an exact replay.
    ///
    /// A keyframe is a valid start point only if every frame between it and
    /// the target still survives. Once eviction removes output that followed
    /// a keyframe, replaying from it and applying what remains renders a
    /// screen that never existed — the frames that bridged the gap are gone.
    ///
    /// So a keyframe strictly OLDER than the oldest surviving frame is
    /// dropped, including the last one. An earlier version kept the final
    /// keyframe unconditionally, on the theory that a scrub to the very
    /// start needs something to replay from; that was wrong in the way that
    /// matters, because the thing it kept was precisely a start point with a
    /// hole after it. Having no keyframe is honest — [`replay_from`] then
    /// replays from a blank screen, which is slower and correct.
    fn drop_orphan_keyframes(&mut self) {
        let Some(oldest_seq) = self.frames.front().map(|f| f.seq) else {
            // No frames at all. This is NOT the orphan case: a keyframe
            // taken before any output has arrived is a valid start point for
            // everything that arrives next, and clearing here would drop the
            // screen a fresh pane replays from. Only the newest is worth
            // keeping; the older ones describe screens no surviving frame
            // can reach.
            //
            // Note this arm is NOT reached by frames "ageing out": eviction
            // is byte-capped, not age-based, and stops as soon as the budget
            // is met, while a pushed write is truncated to at most the
            // capacity — so at any nonzero capacity the just-pushed frame
            // always survives and a buffer that has held frames never
            // returns to empty. Nor is it reached by a shrinking cap: `evict`
            // drops every keyframe before it drops the last frame. The one
            // reachable state is before the first output (a zero capacity
            // stores no keyframes at all).
            while self.keyframes.len() > 1 {
                self.pop_keyframe_front();
            }
            return;
        };
        // Keyed on the SEQUENCE, not the timestamp. A keyframe is a valid
        // start point exactly when every frame recorded after it survives —
        // that is, when nothing between it and the oldest surviving frame was
        // evicted. `at_ms` cannot answer that: it cannot tell a keyframe that
        // predates the frames because output was EVICTED from one that
        // predates them because output had not yet ARRIVED, and a burst of
        // same-millisecond records makes even the ordering ambiguous. The
        // counter is total and increments once per record, so the frame
        // immediately after a keyframe has exactly `seq + 1`.
        while self.keyframes.len() > 1 && self.keyframes[1].seq < oldest_seq {
            self.pop_keyframe_front();
        }
        if self
            .keyframes
            .front()
            .is_some_and(|k| k.seq + 1 < oldest_seq)
        {
            self.pop_keyframe_front();
        }
    }

    /// Bytes currently held, keyframes included. Never exceeds the capacity.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Retained keyframes. Test-only: production reads keyframes through
    /// [`Self::replay_from`], and an unconditional `pub fn` with no caller
    /// would fail the build under `-D warnings` (which implies dead_code).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn keyframe_count(&self) -> usize {
        self.keyframes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// The span the buffer can rewind over, as `(oldest, newest)` in ms.
    ///
    /// Taken as min/max rather than front/back. The pane feeds a monotonic
    /// clock so the two agree there, but `push` is public: a caller using a
    /// wall clock that stepped backwards would otherwise get an INVERTED
    /// span, and a scrubber sizing its timeline from `end - start` on that
    /// would underflow rather than show a short range.
    pub fn span_ms(&self) -> Option<(u64, u64)> {
        let lo = self.frames.iter().map(|f| f.at_ms).min()?;
        let hi = self.frames.iter().map(|f| f.at_ms).max()?;
        Some((lo, hi))
    }

    /// The replay needed to show the screen at `at_ms`: the newest keyframe at
    /// or before it, plus every frame from that keyframe up to and including
    /// `at_ms`.
    ///
    /// Returns no keyframe when none precedes the target — the caller then
    /// replays from a blank screen, which is correct for a buffer whose
    /// keyframes have aged out from under it.
    pub fn replay_from(&self, at_ms: u64) -> (Option<&Keyframe>, Vec<&Frame>) {
        let kf = self.keyframes.iter().rev().find(|k| k.at_ms <= at_ms);
        let start = kf.map(|k| k.at_ms).unwrap_or(0);
        let frames = self
            .frames
            .iter()
            // `>=` on the start: a frame landing in the same millisecond as
            // the keyframe is NOT already in it. The keyframe is rendered
            // from the frames strictly before it, so excluding the tie would
            // drop that output from every replay through this keyframe.
            .filter(|f| f.at_ms >= start && f.at_ms <= at_ms)
            .collect();
        (kf, frames)
    }
}

/// The rewind memory every pane shares, split evenly between live panes.
///
/// Each pane's buffer is capped at `total / live panes`. Opening a pane
/// shrinks everyone's share and trims the buffers already over it BEFORE the
/// new pane records anything, and closing one grows the shares back, so the
/// sum held stays under `total` however many panes come and go. An even
/// split rather than a first-come pool: a pool lets one flooding pane take
/// the whole budget, and a quiet pane would then keep nothing.
///
/// Lock order is budget → buffer, one buffer at a time. The reader thread
/// holds a buffer (under `term`) and never takes the budget, so a rebalance
/// only ever waits on a push, never deadlocks with one.
#[derive(Debug)]
pub struct RewindBudget {
    inner: Mutex<BudgetState>,
}

#[derive(Debug)]
struct BudgetState {
    total: usize,
    panes: Vec<Weak<Mutex<RewindBuffer>>>,
}

impl RewindBudget {
    pub const fn new(total: usize) -> Self {
        Self {
            inner: Mutex::new(BudgetState {
                total,
                panes: Vec::new(),
            }),
        }
    }

    /// A new pane's buffer, sized to its share. Every other pane is trimmed
    /// to the smaller share before this returns.
    pub fn register(&self) -> Arc<Mutex<RewindBuffer>> {
        let mut st = self.lock();
        let buf = Arc::new(Mutex::new(RewindBuffer::new(0)));
        st.panes.push(Arc::downgrade(&buf));
        Self::rebalance(&mut st);
        buf
    }

    /// Return a closing pane's share to the others and free its buffer now,
    /// even if another handle to it (the reader thread's) outlives the call.
    pub fn release(&self, buf: &Arc<Mutex<RewindBuffer>>) {
        let mut st = self.lock();
        let target = Arc::downgrade(buf);
        st.panes.retain(|w| !w.ptr_eq(&target));
        lock_buffer(buf).set_capacity(0);
        Self::rebalance(&mut st);
    }

    /// Change the shared total (a settings edit) and re-split it.
    pub fn set_total(&self, total: usize) {
        let mut st = self.lock();
        st.total = total;
        Self::rebalance(&mut st);
    }

    /// The shared total, in bytes.
    pub fn total(&self) -> usize {
        self.lock().total
    }

    /// Bytes held across every live pane — what the budget actually costs.
    pub fn held_bytes(&self) -> usize {
        self.lock()
            .panes
            .iter()
            .filter_map(Weak::upgrade)
            .map(|b| lock_buffer(&b).bytes())
            .sum()
    }

    /// Live panes drawing on the budget.
    pub fn pane_count(&self) -> usize {
        self.lock()
            .panes
            .iter()
            .filter(|w| w.strong_count() > 0)
            .count()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BudgetState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn rebalance(st: &mut BudgetState) {
        // A pane whose buffer is gone without a `release` (a panic in a
        // constructor, say) stops counting here rather than holding a share.
        st.panes.retain(|w| w.strong_count() > 0);
        let live: Vec<_> = st.panes.iter().filter_map(Weak::upgrade).collect();
        let share = st.total / live.len().max(1);
        for buf in live {
            lock_buffer(&buf).set_capacity(share);
        }
    }
}

/// A buffer's lock, poisoned or not. A panic under it leaves the contents
/// intact, and trimming them to the budget is still correct — skipping a
/// poisoned buffer would exempt it from the cap for the pane's life.
fn lock_buffer(buf: &Mutex<RewindBuffer>) -> std::sync::MutexGuard<'_, RewindBuffer> {
    buf.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process-wide budget every terminal pane registers with.
///
/// Starts at the local default; the pane constructor sets the configured
/// total ([`configured_budget_bytes`]) before registering, so a settings
/// edit applies at the next pane without a relaunch.
pub fn budget() -> &'static RewindBudget {
    static BUDGET: RewindBudget = RewindBudget::new(DEFAULT_BUDGET_BYTES);
    &BUDGET
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the buffer holds, summed from the records themselves, to check
    /// the running `bytes` counter against.
    fn recount(b: &RewindBuffer) -> usize {
        b.frames
            .iter()
            .map(|f| frame_cost(f.data.len()))
            .sum::<usize>()
            + b.keyframes.iter().map(|k| k.cost).sum::<usize>()
    }

    fn screen(rows: usize, width: usize) -> Vec<String> {
        vec!["x".repeat(width); rows]
    }

    /// Fill a buffer from the budget with more than its share.
    fn flood(buf: &Arc<Mutex<RewindBuffer>>, bytes: usize) {
        let mut b = buf.lock().unwrap();
        for i in 0..(bytes / 1024) as u64 {
            b.push(i, &[b'q'; 1024]);
        }
    }

    /// #357: byte cap holds under a flood of small writes, eviction is
    /// oldest-first, and a write larger than the budget keeps its tail.
    #[test]
    fn push_caps_bytes_evicts_oldest_and_truncates_oversized_tail() {
        let mut b = RewindBuffer::new(1024);
        for i in 0..10_000u64 {
            b.push(i, b"y\n");
        }
        assert!(b.bytes() <= 1024, "grew past cap: {} bytes", b.bytes());
        assert!(!b.is_empty(), "flood must not evict everything");

        // Oversized write with distinguishable bytes keeps the LAST 16 bytes.
        let mut b = RewindBuffer::new(frame_cost(16));
        let big: Vec<u8> = (0u8..100).collect();
        b.push(1, &big);
        assert_eq!(b.bytes(), frame_cost(16));
        assert!(!b.is_empty());
        let (_, frames) = b.replay_from(u64::MAX);
        let kept: Vec<u8> = frames.iter().flat_map(|f| f.data.clone()).collect();
        assert_eq!(kept, (84u8..100).collect::<Vec<u8>>());

        // Eviction drops the oldest write first and retains the newest.
        let mut b = RewindBuffer::new(2 * frame_cost(5));
        b.push(1, b"aaaaa");
        b.push(2, b"bbbbb");
        b.push(3, b"ccccc");
        let (_, frames) = b.replay_from(3);
        let kept: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert!(!kept.contains(&b"aaaaa".as_slice()), "{kept:?}");
        assert!(kept.contains(&b"ccccc".as_slice()), "{kept:?}");
    }

    /// #735: empty writes, zero capacity, and sub-frame capacities record
    /// nothing while every fitting capacity keeps the exact largest payload.
    #[test]
    fn degenerate_writes_and_small_capacities() {
        let mut b = RewindBuffer::new(1 << 20);
        for _ in 0..10_000 {
            b.push(1, b"");
        }
        assert!(b.is_empty());
        assert_eq!(b.bytes(), 0);
        // Presence control: real output still records.
        b.push(2, b"real");
        let (_, frames) = b.replay_from(u64::MAX);
        let kept: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(kept, [b"real".as_slice()]);

        // Zero capacity records nothing and reports no span.
        let mut zero = RewindBuffer::new(0);
        assert!(!zero.push(1, b"anything"));
        assert!(zero.is_empty());
        assert_eq!(zero.bytes(), 0);
        assert_eq!(zero.span_ms(), None);

        // Exact payload limit across small capacities, and below one frame.
        for cap in 0..600 {
            let mut b = RewindBuffer::new(cap);
            b.push(1, &[b'x'; 1000]);
            assert!(b.bytes() <= cap, "cap {cap}: charged {}", b.bytes());
            if let Some(len) = b.frames.front().map(|f| f.data.len()) {
                assert!(
                    frame_cost(len + 1) > cap,
                    "cap {cap}: {len} bytes kept, one more fits"
                );
            }
        }
        let mut tiny = RewindBuffer::new(FRAME_OVERHEAD);
        assert!(!tiny.push(1, b"x"));
        assert!(tiny.is_empty());
        assert_eq!(tiny.bytes(), 0);
    }

    /// `replay_from` selects the newest keyframe at or before the target,
    /// includes co-timestamped frames, and replays from blank before any keyframe.
    #[test]
    fn replay_selects_keyframe_and_handles_boundaries() {
        let mut b = RewindBuffer::new(1 << 20);
        b.push(10, b"one");
        b.push_keyframe(20, vec![String::from("screen at 20")]);
        b.push(30, b"two");
        b.push_keyframe(40, vec![String::from("screen at 40")]);
        b.push(50, b"three");

        let (kf, frames) = b.replay_from(50);
        assert_eq!(kf.map(|k| k.at_ms), Some(40));
        let data: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(data, [b"three".as_slice()]);

        let (kf, frames) = b.replay_from(35);
        assert_eq!(kf.map(|k| k.at_ms), Some(20));
        let data: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(data, [b"two".as_slice()]);

        // Exact boundary (`<=`, not `<`): target AT keyframe selects it with no frames.
        let (kf_eq, frames_eq) = b.replay_from(20);
        assert_eq!(kf_eq.map(|k| k.at_ms), Some(20));
        assert!(frames_eq.is_empty());

        // Target before every keyframe falls back to blank.
        let (kf_early, frames_early) = b.replay_from(15);
        assert!(kf_early.is_none());
        let data: Vec<&[u8]> = frames_early.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(data, [b"one".as_slice()]);

        // Co-timestamped frame after a keyframe is included in replay.
        let mut same_tick = RewindBuffer::new(1 << 20);
        same_tick.push_keyframe(20, vec![String::from("screen at 20")]);
        same_tick.push(20, b"same tick");
        let (kf, frames) = same_tick.replay_from(30);
        assert_eq!(kf.map(|k| k.at_ms), Some(20));
        let data: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(data, [b"same tick".as_slice()]);
    }

    /// `span_ms` reports `None` when empty, `(oldest, newest)` normally, and
    /// still covers backwards-timestamped frames without hiding them from replay.
    #[test]
    fn span_ms_and_backwards_timestamps() {
        let mut b = RewindBuffer::new(1 << 20);
        assert_eq!(b.span_ms(), None);
        b.push(100, b"a");
        b.push(900, b"b");
        assert_eq!(b.span_ms(), Some((100, 900)));

        let mut b = RewindBuffer::new(1 << 20);
        b.push(1000, b"first");
        b.push(500, b"clock stepped back");
        b.push(1100, b"after");
        let (_, frames) = b.replay_from(u64::MAX);
        let seen: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert!(seen.contains(&b"clock stepped back".as_slice()), "{seen:?}");
        assert_eq!(b.span_ms(), Some((500, 1100)));
    }

    /// Keyframe requests fire on retained byte intervals (including exact `>=`
    /// boundary) rather than frame count, and carry multi-interval surplus.
    #[test]
    fn keyframe_interval_triggers_and_carries_surplus() {
        let mut b = RewindBuffer::new(1 << 30);
        let chunk = [b'x'; 1024];
        let mut asked = 0;
        for i in 0..(KEYFRAME_INTERVAL_BYTES / 1024) as u64 + 1 {
            if b.push(i, &chunk) {
                asked += 1;
            }
        }
        assert_eq!(asked, 1, "one interval of output asks once");

        let mut b = RewindBuffer::new(1 << 30);
        let mut asked = 0;
        for i in 0..1000u64 {
            if b.push(i, b"y\n") {
                asked += 1;
            }
        }
        assert_eq!(asked, 0, "2 KB must not trigger a keyframe");

        // Exact boundary (`>=`).
        let mut exact = RewindBuffer::new(1 << 20);
        assert!(exact.push(1, &[b'x'; KEYFRAME_INTERVAL_BYTES]));

        // Multi-interval write carries the remaining intervals as surplus.
        let mut multi = RewindBuffer::new(1 << 30);
        assert!(multi.push(1, &[b'x'; KEYFRAME_INTERVAL_BYTES * 3]));
        assert!(multi.push(2, b"x"), "second owed keyframe");
        assert!(multi.push(3, b"x"), "third owed keyframe");
        assert!(!multi.push(4, b"x"), "no fourth keyframe owed");
    }

    /// Orphaned keyframes (interleaved, lone trailing, same-millisecond burst,
    /// or adjacent run) are swept when output after them is evicted so replay
    /// never crosses a gap, while unorphaned keyframes remain valid.
    #[test]
    fn orphan_keyframes_are_swept_across_evictions_bursts_and_runs() {
        // Interleaved keyframes: evicting frame 2 invalidates keyframes 1 and 3.
        let kf_bytes = ["ancient", "old", "recent"]
            .iter()
            .map(|s| keyframe_cost(&[String::from(*s)]))
            .sum::<usize>();
        let mut b = RewindBuffer::new(kf_bytes + 2 * frame_cost(5));
        b.push_keyframe(1, vec![String::from("ancient")]);
        b.push(2, b"aaaaa");
        b.push_keyframe(3, vec![String::from("old")]);
        b.push(4, b"bbbbb");
        b.push_keyframe(5, vec![String::from("recent")]);
        b.push(6, b"ccccc");
        let (kf, _) = b.replay_from(6);
        assert_eq!(kf.map(|k| k.screen[0].as_str()), Some("recent"));
        assert!(b.keyframes.len() <= 2);

        // Lone stale keyframe is dropped (never kept unconditionally); positive control keeps valid one.
        let mut b = RewindBuffer::new(keyframe_cost(&[String::from("t=1")]) + 2 * frame_cost(5));
        b.push_keyframe(1, vec![String::from("t=1")]);
        b.push(2, b"aaaaa");
        b.push(3, b"bbbbb");
        b.push(4, b"ccccc");
        let oldest = b.span_ms().expect("frames remain").0;
        let (kf, _) = b.replay_from(4);
        assert!(kf.is_none_or(|k| k.at_ms >= oldest));

        let mut valid = RewindBuffer::new(1 << 20);
        valid.push_keyframe(10, vec![String::from("valid")]);
        valid.push(20, b"x");
        valid.push(30, b"y");
        assert_eq!(valid.replay_from(30).0.map(|k| k.at_ms), Some(10));

        // Same-millisecond burst: sequence number invalidates the keyframe despite equal `at_ms`.
        let mut burst = RewindBuffer::new(
            keyframe_cost(&[String::from("before any output")]) + 3 * frame_cost(5),
        );
        burst.push_keyframe(5, vec![String::from("before any output")]);
        burst.push(5, b"aaaaa");
        burst.push(5, b"bbbbb");
        burst.push(5, b"ccccc");
        burst.push(5, b"ddddd");
        let (kf, frames) = burst.replay_from(5);
        let data: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert!(!data.contains(&b"aaaaa".as_slice()), "precondition");
        assert!(kf.is_none(), "same-ms evicted output must drop keyframe");

        // Adjacent run of stale keyframes is swept completely by the `while` loop.
        let kf_bytes = 3 * keyframe_cost(&[String::from("s1")]);
        let mut run = RewindBuffer::new(kf_bytes + 2 * frame_cost(8));
        run.push(10, b"aaaaaaaa");
        run.push_keyframe(11, vec![String::from("s1")]);
        run.push_keyframe(12, vec![String::from("s2")]);
        run.push_keyframe(13, vec![String::from("s3")]);
        run.push(20, b"bbbbbbbb");
        run.push(30, b"cccccccc");
        let (kf, frames) = run.replay_from(u64::MAX);
        let data: Vec<&[u8]> = frames.iter().map(|f| f.data.as_slice()).collect();
        assert_eq!(data, [b"bbbbbbbb".as_slice(), b"cccccccc".as_slice()]);
        assert!(run.keyframe_count() <= 1, "{} left", run.keyframe_count());
        if let Some(k) = kf {
            assert!(k.seq + 1 >= frames[0].seq);
        }
    }

    /// With NO surviving frames, keyframes still collapse to the newest, and
    /// capacity 0 stores neither frames nor keyframes (#694).
    #[test]
    fn keyframes_collapse_to_the_newest_when_no_frames_survive() {
        let mut b = RewindBuffer::new(1 << 20);
        for i in 0..5u64 {
            b.push_keyframe(i, vec![format!("pre{i}")]);
        }
        assert!(b.is_empty());
        assert_eq!(b.keyframe_count(), 1);
        let (kf, _) = b.replay_from(u64::MAX);
        assert_eq!(
            kf.map(|k| k.screen.clone()),
            Some(vec![String::from("pre4")])
        );
        assert_eq!(b.bytes(), keyframe_cost(&[String::from("pre4")]));

        let mut b = RewindBuffer::new(0);
        for i in 0..5u64 {
            b.push(i, b"never retained");
            b.push_keyframe(i, vec![format!("k{i}")]);
        }
        assert!(b.is_empty());
        assert_eq!(b.keyframe_count(), 0);
        assert_eq!(b.bytes(), 0);
    }

    /// #694: keyframes count toward the cap, evict old frames to fit, refuse
    /// oversized screens without losing frames, and trim/empty via `set_capacity`.
    #[test]
    fn keyframe_accounting_eviction_and_set_capacity() {
        let cap = 64 * 1024;
        let mut b = RewindBuffer::new(cap);
        for i in 0..2_000u64 {
            b.push(i, &[b'y'; 512]);
            b.push_keyframe(i, screen(24, 80));
        }
        assert!(b.bytes() <= cap);
        assert_eq!(b.bytes(), recount(&b));
        assert!(b.keyframe_count() > 0 && b.keyframe_count() < 2_000);

        // Keyframe evicts oldest frame while keeping the newest.
        let kf = screen(2, 10);
        let cap = 3 * frame_cost(10) + keyframe_cost(&kf);
        let mut b = RewindBuffer::new(cap);
        b.push(1, &[b'a'; 10]);
        b.push(2, &[b'b'; 10]);
        b.push(3, &[b'c'; 10]);
        b.push(4, &[b'd'; 10]);
        b.push_keyframe(5, kf);
        assert!(b.bytes() <= cap);
        assert_eq!(b.bytes(), recount(&b));
        assert_eq!(b.keyframe_count(), 1);
        let kept: Vec<u8> = b.frames.iter().map(|f| f.data[0]).collect();
        assert!(!kept.contains(&b'a') && kept.contains(&b'd'), "{kept:?}");

        // Oversized keyframe is refused without evicting existing output.
        let mut b = RewindBuffer::new(200);
        b.push(1, b"output worth keeping");
        b.push_keyframe(2, screen(10, 80));
        assert_eq!(b.keyframe_count(), 0);
        assert_eq!(b.replay_from(u64::MAX).1.len(), 1);

        // `set_capacity` trims immediately, handles sub-frame cap, and zero empties.
        let mut b = RewindBuffer::new(1 << 20);
        for i in 0..100u64 {
            b.push(i, &[b'z'; 1000]);
            b.push_keyframe(i, screen(4, 40));
        }
        let before = b.bytes();
        b.set_capacity(10_000);
        assert!(b.bytes() <= 10_000 && b.bytes() < before);
        assert_eq!(b.bytes(), recount(&b));
        assert!(!b.is_empty());

        b.set_capacity(10);
        assert_eq!(b.bytes(), recount(&b));
        assert!(b.bytes() <= 10);

        b.set_capacity(0);
        assert!(b.is_empty());
        assert_eq!(b.keyframe_count(), 0);
        assert_eq!(b.bytes(), 0);
        assert!(!b.push(1, b"after"));
    }

    /// #694 review, #735: one-byte frames are charged their deque slots and
    /// minimum heap chunks, and big writes / shrinking / zero cap release slots.
    #[test]
    fn one_byte_frames_are_charged_their_slot() {
        let held = |b: &RewindBuffer| {
            b.frames.capacity() * std::mem::size_of::<Frame>()
                + b.frames
                    .iter()
                    .map(|f| f.data.capacity().max(MIN_ALLOCATION))
                    .sum::<usize>()
        };
        let cap = 1 << 20;
        let mut b = RewindBuffer::new(cap);
        for i in 0..(4u64 << 20) {
            b.push(i, b".");
            if i % 4096 == 0 {
                assert!(
                    held(&b) <= cap,
                    "{} held against {cap} at push {i}",
                    held(&b)
                );
            }
        }
        assert!(
            held(&b) <= cap,
            "{} frames hold {} bytes against a {cap} cap",
            b.frames.len(),
            held(&b)
        );
        assert_eq!(b.bytes(), recount(&b));
        assert!(b.frames.len() > 1000, "only {} frames kept", b.frames.len());

        // Big writes evicting the trickle release the deque's slot array.
        let slots_before = b.frames.capacity();
        let big = vec![b'x'; cap / 8];
        for i in 0..8u64 {
            b.push((4 << 20) + i, &big);
        }
        assert!(
            b.frames.capacity() < slots_before / 100,
            "{}",
            b.frames.capacity()
        );
        assert!(held(&b) <= cap, "{} held after big writes", held(&b));

        // Shrinking share and turning rewind off also release slots.
        let mut b = RewindBuffer::new(cap);
        for i in 0..20_000u64 {
            b.push(i, b".");
        }
        let full = b.frames.capacity();
        b.set_capacity(cap / 16);
        assert!(
            b.frames.capacity() <= full / 8,
            "{} of {full}",
            b.frames.capacity()
        );
        assert!(held(&b) <= cap / 16);
        b.set_capacity(0);
        assert_eq!(b.frames.capacity(), 0, "turning rewind off frees the slots");
    }

    /// #694: `RewindBudget` splits its cap evenly across panes, trims on
    /// register, frees released panes even with surviving clones, and resizes
    /// all panes on `set_total`.
    #[test]
    fn rewind_budget_splits_releases_and_resizes_across_panes() {
        let total = 1024 * 1024;
        let budget = RewindBudget::new(total);
        let panes: Vec<_> = (0..10).map(|_| budget.register()).collect();
        for p in &panes {
            flood(p, total);
        }
        assert!(budget.held_bytes() <= total);
        for p in &panes {
            assert!(!p.lock().unwrap().is_empty(), "a pane was starved");
        }

        let extra = budget.register();
        assert!(budget.held_bytes() <= total);
        flood(&extra, total);
        assert!(budget.held_bytes() <= total);
        assert_eq!(budget.pane_count(), 11);
        assert_eq!(panes[0].lock().unwrap().capacity(), total / 11);

        // Releasing a pane empties it immediately and returns its share.
        let budget = RewindBudget::new(total);
        let a = budget.register();
        let b = budget.register();
        flood(&a, total);
        assert_eq!(b.lock().unwrap().capacity(), total / 2);
        let reader_clone = a.clone();
        budget.release(&a);
        assert!(reader_clone.lock().unwrap().is_empty());
        assert_eq!(reader_clone.lock().unwrap().capacity(), 0);
        assert_eq!(budget.pane_count(), 1);
        assert_eq!(b.lock().unwrap().capacity(), total);

        // `set_total` re-splits across open panes and 0 turns rewind off.
        let c = budget.register();
        flood(&b, total);
        budget.set_total(4096);
        assert_eq!(budget.total(), 4096);
        assert_eq!(b.lock().unwrap().capacity(), 2048);
        assert_eq!(c.lock().unwrap().capacity(), 2048);
        assert!(budget.held_bytes() <= 4096);
        budget.set_total(0);
        assert_eq!(budget.held_bytes(), 0);
    }

    /// #1342: `configured_budget_bytes` maps unset/0 to off and clamps MB
    /// values, governing whether registered panes record output.
    #[test]
    fn configured_budget_setting_maps_and_controls_recording() {
        assert_eq!(configured_budget_bytes(None), 0);
        assert_eq!(configured_budget_bytes(Some(0)), 0);
        assert_eq!(configured_budget_bytes(Some(32)), 32 << 20);
        assert_eq!(
            configured_budget_bytes(Some(usize::MAX)),
            MAX_BUDGET_MB.saturating_mul(1 << 20)
        );

        let off = RewindBudget::new(configured_budget_bytes(None));
        let rb = off.register();
        rb.lock().unwrap().push(1, b"a long build log");
        assert!(rb.lock().unwrap().is_empty());
        assert_eq!(off.held_bytes(), 0);

        let on = RewindBudget::new(configured_budget_bytes(Some(64)));
        let rb = on.register();
        rb.lock().unwrap().push(1, b"a long build log");
        assert!(!rb.lock().unwrap().is_empty());
        assert!(on.held_bytes() > 0);
    }
}

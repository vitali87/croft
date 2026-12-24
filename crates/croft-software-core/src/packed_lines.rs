//! Lines of text held in one allocation (#1707).
//!
//! A `Vec<String>` gives every line a 24-byte header and an allocation of
//! its own, which the allocator rounds up and tags: about 45 bytes a line
//! on top of the text, more than the text itself for most source code. The
//! copies croft keeps beside a buffer (the text its syntax colors were
//! computed for, the HEAD version the git gutter diffs against, each undo
//! step) are read and compared but never edited a character at a time, so
//! they live here instead: the lines joined by `\n`, and where each one
//! ends.

/// Lines joined in one `String`, each found by where it ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedLines {
    /// The lines, each followed by `\n` except the last.
    text: String,
    /// Where each line ends in `text`, exclusive of its `\n`.
    ends: Vec<usize>,
}

impl PackedLines {
    /// `text` split at each `\n`, as `str::split` splits it: a trailing
    /// newline leaves an empty last line, and an empty text is one empty
    /// line. Takes the text over without copying it.
    pub fn from_joined(text: String) -> Self {
        let mut ends: Vec<usize> = memchr::memchr_iter(b'\n', text.as_bytes()).collect();
        ends.push(text.len());
        ends.shrink_to_fit();
        Self { text, ends }
    }

    /// Add `line` after the last.
    pub fn push(&mut self, line: &str) {
        if !self.ends.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(line);
        self.ends.push(self.text.len());
    }

    /// How many lines there are.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether there are no lines.
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The heap this holds, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.text.capacity() + self.ends.capacity() * std::mem::size_of::<usize>()
    }

    /// Line `i`, or `None` past the last.
    pub fn get(&self, i: usize) -> Option<&str> {
        let end = *self.ends.get(i)?;
        Some(&self.text[self.start(i)..end])
    }

    /// The lines in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        self.lines_in(0..self.len())
    }

    /// Lines `range`, in order.
    pub fn lines_in(
        &self,
        range: std::ops::Range<usize>,
    ) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        range.map(|i| &self.text[self.start(i)..self.ends[i]])
    }

    /// Replace lines `range` with `with`, as `Vec::splice` would.
    pub fn splice<S: AsRef<str>>(&mut self, range: std::ops::Range<usize>, with: &[S]) {
        let (from, to, n) = (range.start, range.end, self.len());
        let joined = with
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>()
            .join("\n");
        // The bytes replaced, what replaces them, and where the first new
        // line starts.
        let (a, b, insert, first) = match (with.is_empty(), from == to) {
            (true, true) => return,
            // Removed lines take the `\n` after them with them, or the last
            // lines the one before them.
            (true, false) if to < n => (self.start(from), self.start(to), String::new(), 0),
            (true, false) if from > 0 => (self.ends[from - 1], self.text.len(), String::new(), 0),
            (true, false) => (0, self.text.len(), String::new(), 0),
            // Replaced lines leave the `\n`s around them where they are.
            (false, false) => {
                let at = self.start(from);
                (at, self.ends[to - 1], joined, at)
            }
            // Inserted lines go in before line `from`, or after the last.
            (false, true) if from < n => {
                let at = self.start(from);
                (at, at, joined + "\n", at)
            }
            (false, true) if n > 0 => {
                let at = self.text.len();
                (at, at, format!("\n{joined}"), at + 1)
            }
            (false, true) => (0, 0, joined, 0),
        };
        let mut inserted = Vec::with_capacity(with.len());
        let mut at = first;
        for (k, line) in with.iter().enumerate() {
            at += usize::from(k > 0) + line.as_ref().len();
            inserted.push(at);
        }
        let shift = insert.len() as isize - (b - a) as isize;
        self.text.replace_range(a..b, &insert);
        self.ends.splice(from..to, inserted);
        for end in &mut self.ends[from + with.len()..] {
            *end = end.wrapping_add_signed(shift);
        }
    }

    /// The lines joined by `\n`.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Replace bytes `range` of the joined text with `with`, which may hold
    /// line breaks, as `String::replace_range` would.
    pub fn replace_range(&mut self, range: std::ops::Range<usize>, with: &str) {
        if self.ends.is_empty() {
            self.text.replace_range(range, with);
            *self = Self::from_joined(std::mem::take(&mut self.text));
            return;
        }
        let (a, b) = (range.start, range.end);
        // The lines the range touches: from the first ending at or after its
        // start to the first ending at or after its end, which keeps its end.
        let first = self.ends.partition_point(|&e| e < a);
        let last = self.ends.partition_point(|&e| e < b);
        let shift = with.len() as isize - (b - a) as isize;
        self.text.replace_range(a..b, with);
        for end in &mut self.ends[last..] {
            *end = end.wrapping_add_signed(shift);
        }
        let breaks = memchr::memchr_iter(b'\n', with.as_bytes()).map(|i| a + i);
        self.ends.splice(first..last, breaks);
    }

    /// The line and char column of byte `at` of the joined text.
    pub fn position(&self, at: usize) -> (usize, usize) {
        let row = self.ends.partition_point(|&e| e < at);
        let start = self.start(row);
        (row, self.text[start..at.max(start)].chars().count())
    }

    /// Where line `i` starts in `text` (byte offset).
    pub fn line_start(&self, i: usize) -> usize {
        self.start(i)
    }

    /// Byte offset where each line starts in `text`.
    pub fn line_starts(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.ends.len());
        if !self.ends.is_empty() {
            out.push(0);
            for &end in &self.ends[..self.ends.len() - 1] {
                out.push(end + 1);
            }
        }
        out
    }

    /// Where line `i` starts in `text`.
    fn start(&self, i: usize) -> usize {
        match i {
            0 => 0,
            _ => self.ends[i - 1] + 1,
        }
    }
}

/// Shared [`PackedLines`] baseline with a tiny sparse overlay of single-line
/// edits. Carrying syntax/semantic highlights across in-place keystrokes edits
/// only the sparse overlay instead of deep-cloning a shared `Arc<PackedLines>`
/// or memmoving megabytes of file tail on every character.
#[derive(Clone, Debug, Default)]
pub struct CarryBase {
    base: std::sync::Arc<PackedLines>,
    /// Unsorted sparse `(line_index, current_text)` overrides; kept tiny
    /// (typically 0–2 entries between background syntax passes).
    overrides: Vec<(usize, String)>,
}

impl CarryBase {
    /// Maximum sparse single-line overrides retained before folding them into
    /// `base` in one linear pass, keeping both `get()` lookups and subsequent
    /// multi-line splices bounded.
    const MAX_OVERRIDES: usize = 64;

    /// Wrap a shared [`PackedLines`] snapshot with no overrides.
    pub fn from_arc(base: std::sync::Arc<PackedLines>) -> Self {
        Self {
            base,
            overrides: Vec::new(),
        }
    }

    /// Wrap an owned [`PackedLines`] snapshot with no overrides.
    pub fn from_packed(base: PackedLines) -> Self {
        Self::from_arc(std::sync::Arc::new(base))
    }

    /// Number of logical lines represented.
    pub fn len(&self) -> usize {
        self.base.len()
    }

    /// Whether there are no logical lines represented.
    pub fn is_empty(&self) -> bool {
        self.base.is_empty()
    }

    /// Current text of line `i`, consulting sparse overrides before `base`.
    pub fn get(&self, i: usize) -> Option<&str> {
        if let Some((_, text)) = self.overrides.iter().find(|(row, _)| *row == i) {
            return Some(text.as_str());
        }
        self.base.get(i)
    }

    /// Iterate lines in `range` with overrides applied.
    pub fn lines_in(
        &self,
        range: std::ops::Range<usize>,
    ) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        range.map(|i| self.get(i).unwrap_or(""))
    }

    /// Iterate all lines in order with overrides applied.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        self.lines_in(0..self.len())
    }

    /// Fold all pending sparse overrides (and an optional line-range splice)
    /// into a fresh [`PackedLines`] in a single O(N) pass rather than calling
    /// `PackedLines::splice` once per override.
    fn rebuild_with_splice<S: AsRef<str>>(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        with: &[S],
    ) {
        self.overrides.sort_unstable_by_key(|(row, _)| *row);
        let old_len = self.base.len();
        let (from, to) = match range {
            Some(r) => (r.start.min(old_len), r.end.min(old_len)),
            None => (old_len, old_len),
        };
        let new_len = old_len - (to - from) + with.len();
        let mut rebuilt = PackedLines {
            text: String::with_capacity(self.base.text.len()),
            ends: Vec::with_capacity(new_len),
        };
        let mut oi = 0usize;
        fn next_override<'a>(
            row: usize,
            oi: &mut usize,
            overrides: &'a [(usize, String)],
        ) -> Option<&'a str> {
            while *oi < overrides.len() && overrides[*oi].0 < row {
                *oi += 1;
            }
            if *oi < overrides.len() && overrides[*oi].0 == row {
                let text = overrides[*oi].1.as_str();
                *oi += 1;
                Some(text)
            } else {
                None
            }
        }
        for row in 0..from {
            let line = next_override(row, &mut oi, &self.overrides)
                .or_else(|| self.base.get(row))
                .unwrap_or("");
            rebuilt.push(line);
        }
        for line in with {
            rebuilt.push(line.as_ref());
        }
        for row in to..old_len {
            let line = next_override(row, &mut oi, &self.overrides)
                .or_else(|| self.base.get(row))
                .unwrap_or("");
            rebuilt.push(line);
        }
        self.base = std::sync::Arc::new(rebuilt);
        self.overrides.clear();
    }

    /// Update a single line in place without cloning or memmoving `base`.
    pub fn set_line(&mut self, i: usize, line: &str) {
        if let Some((_, existing)) = self.overrides.iter_mut().find(|(row, _)| *row == i) {
            existing.clear();
            existing.push_str(line);
            return;
        }
        if self.base.get(i) == Some(line) {
            return;
        }
        self.overrides.push((i, line.to_string()));
        if self.overrides.len() > Self::MAX_OVERRIDES {
            self.rebuild_with_splice::<&str>(None, &[]);
        }
    }

    /// Replace a line range (multi-line edit / insert / delete), folding any
    /// pending single-line overrides in a single linear pass.
    pub fn splice<S: AsRef<str>>(&mut self, range: std::ops::Range<usize>, with: &[S]) {
        if range.len() == 1 && with.len() == 1 {
            self.set_line(range.start, with[0].as_ref());
            return;
        }
        if self.overrides.is_empty() {
            std::sync::Arc::make_mut(&mut self.base).splice(range, with);
        } else {
            self.rebuild_with_splice(Some(range), with);
        }
    }

    /// Borrow the underlying shared `Arc<PackedLines>` when no sparse overrides
    /// are pending and it matches `lines` exactly (zero-copy handoff to git
    /// diff workers).
    pub fn shared_if_matching<S: AsRef<str>>(
        &self,
        lines: &[S],
    ) -> Option<std::sync::Arc<PackedLines>> {
        if self.overrides.is_empty() && *self.base == *lines {
            Some(std::sync::Arc::clone(&self.base))
        } else {
            None
        }
    }
}

impl<S: AsRef<str>> From<&[S]> for PackedLines {
    fn from(lines: &[S]) -> Self {
        let mut text = String::with_capacity(lines.iter().map(|l| l.as_ref().len() + 1).sum());
        let mut ends = Vec::with_capacity(lines.len());
        for (k, line) in lines.iter().enumerate() {
            if k > 0 {
                text.push('\n');
            }
            text.push_str(line.as_ref());
            ends.push(text.len());
        }
        Self { text, ends }
    }
}

impl<'a> FromIterator<&'a str> for PackedLines {
    fn from_iter<I: IntoIterator<Item = &'a str>>(lines: I) -> Self {
        let mut packed = Self::default();
        for line in lines {
            packed.push(line);
        }
        packed.text.shrink_to_fit();
        packed.ends.shrink_to_fit();
        packed
    }
}

impl From<Vec<String>> for PackedLines {
    fn from(lines: Vec<String>) -> Self {
        Self::from(&lines[..])
    }
}

impl<S: AsRef<str>> PartialEq<[S]> for PackedLines {
    fn eq(&self, other: &[S]) -> bool {
        self.len() == other.len() && self.iter().zip(other).all(|(a, b)| a == b.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(p: &PackedLines) -> Vec<&str> {
        p.iter().collect()
    }

    #[test]
    fn splits_like_str_split() {
        for text in ["", "a", "a\n", "a\nb", "\n\n", "a\n\nb\n"] {
            let p = PackedLines::from_joined(text.to_string());
            assert_eq!(lines(&p), text.split('\n').collect::<Vec<_>>(), "{text:?}");
            assert_eq!(p.len(), text.split('\n').count());
        }
    }

    #[test]
    fn built_from_lines_reads_them_back() {
        let v = ["one".to_string(), String::new(), "three".to_string()];
        let p = PackedLines::from(&v[..]);
        assert_eq!(lines(&p), ["one", "", "three"]);
        assert_eq!(p.get(2), Some("three"));
        assert_eq!(p.get(3), None);
        assert_eq!(p.lines_in(1..3).collect::<Vec<_>>(), ["", "three"]);
        let vec_bytes: usize = v.iter().map(|l| l.capacity() + 24).sum();
        assert!(
            p.heap_bytes() < vec_bytes,
            "{} >= {vec_bytes}",
            p.heap_bytes()
        );
        assert!(p == v[..]);
        assert_eq!(p, PackedLines::from_joined("one\n\nthree".into()));
        assert_eq!(PackedLines::from(&[] as &[&str]).len(), 0);
        let collected: PackedLines = "one\n\nthree\n".lines().collect();
        assert_eq!(collected, p, "collected from an iterator of lines");
    }

    #[test]
    fn compares_line_by_line() {
        let p = PackedLines::from(&["a", "b"][..]);
        assert!(p == ["a", "b"][..]);
        assert!(p != ["a"][..]);
        assert!(p != ["a", "c"][..]);
        assert!(p != ["a\nb"][..], "one line holding a newline is not two");
    }

    /// Every splice a `Vec<String>` can take leaves the packed lines equal to
    /// the vector after the same splice.
    #[test]
    fn splices_as_a_vec_does() {
        let bases: [&[&str]; 4] = [&[], &[""], &["a"], &["a", "bb", "", "ccc"]];
        let inserts: [&[&str]; 4] = [&[], &["x"], &["x", ""], &["", "yy", "z"]];
        for base in bases {
            for from in 0..=base.len() {
                for to in from..=base.len() {
                    for with in inserts {
                        let mut want: Vec<&str> = base.to_vec();
                        want.splice(from..to, with.iter().copied());
                        let mut p = PackedLines::from(base);
                        p.splice(from..to, with);
                        let case = format!("{base:?}[{from}..{to}] <- {with:?}");
                        assert_eq!(lines(&p), want, "{case}");
                        assert_eq!(p, PackedLines::from(&want[..]), "{case}");
                    }
                }
            }
        }
    }

    /// Every byte range of the joined text, replaced with or without line
    /// breaks, leaves the lines a fresh split of the edited text would give,
    /// and every byte maps to the line and column it sits on.
    #[test]
    fn replaces_bytes_as_the_joined_text_does() {
        for base in ["", "a", "a\n", "ab\ncd", "\n\n", "a\n\nbc\n"] {
            for from in 0..=base.len() {
                for to in from..=base.len() {
                    for with in ["", "x", "\n", "y\nzz", "\nq\n"] {
                        let mut want = base.to_string();
                        want.replace_range(from..to, with);
                        let mut p = PackedLines::from_joined(base.to_string());
                        p.replace_range(from..to, with);
                        let case = format!("{base:?}[{from}..{to}] <- {with:?}");
                        assert_eq!(p, PackedLines::from_joined(want.clone()), "{case}");
                        assert_eq!(p.as_str(), want, "{case}");
                    }
                }
            }
        }
        let p = PackedLines::from_joined("ab\nçd\n".to_string());
        let got: Vec<_> = (0..=p.as_str().len())
            .filter(|&at| p.as_str().is_char_boundary(at))
            .map(|at| p.position(at))
            .collect();
        assert_eq!(
            got,
            [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (2, 0)]
        );
    }

    /// `CarryBase` shares the backing `Arc<PackedLines>` across single-line
    /// edits and keeps `get`, `lines_in`, `iter`, `splice`, and
    /// `shared_if_matching` consistent with a flat `Vec<String>`.
    #[test]
    fn carry_base_overrides_and_splice_match_packed_lines() {
        let initial = vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()];
        let arc = std::sync::Arc::new(PackedLines::from(initial.as_slice()));
        let mut base = CarryBase::from_arc(std::sync::Arc::clone(&arc));
        assert!(
            base.shared_if_matching(&initial)
                .is_some_and(|a| std::sync::Arc::ptr_eq(&a, &arc))
        );

        base.set_line(1, "BETA");
        assert_eq!(base.get(0), Some("alpha"));
        assert_eq!(base.get(1), Some("BETA"));
        assert_eq!(base.get(2), Some("gamma"));
        assert_eq!(
            base.iter().collect::<Vec<_>>(),
            vec!["alpha", "BETA", "gamma"]
        );
        assert_eq!(
            base.lines_in(0..3).collect::<Vec<_>>(),
            vec!["alpha", "BETA", "gamma"]
        );
        assert!(base.shared_if_matching(&initial).is_none());

        base.splice(1..2, &["b1".to_string(), "b2".to_string()]);
        assert_eq!(
            base.iter().collect::<Vec<_>>(),
            vec!["alpha", "b1", "b2", "gamma"]
        );
        assert_eq!(base.len(), 4);
    }

    /// `CarryBase` folds overrides into `base` once `MAX_OVERRIDES` is
    /// exceeded and applies pending overrides + multi-line splices in one pass.
    #[test]
    fn carry_base_bounds_overrides_and_folds_multi_line_splice_in_one_pass() {
        let mut expected: Vec<String> = (0..100).map(|i| format!("line-{i}")).collect();
        let mut base = CarryBase::from_packed(PackedLines::from(expected.as_slice()));

        // Exceed MAX_OVERRIDES (64) with distinct-row edits.
        for (i, slot) in expected.iter_mut().enumerate().take(80) {
            let text = format!("edited-{i}");
            base.set_line(i, &text);
            *slot = text;
            assert!(
                base.overrides.len() <= CarryBase::MAX_OVERRIDES,
                "overrides exceeded bound at step {i}: {}",
                base.overrides.len()
            );
        }
        assert_eq!(
            base.iter().collect::<Vec<_>>(),
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );

        // Leave pending overrides before, inside, and after a multi-line splice
        // (15 left over after the fold at step 65, plus these 3 distinct rows).
        for &(row, txt) in &[(2, "before"), (10, "overwritten"), (95, "after")] {
            base.set_line(row, txt);
            expected[row] = txt.to_string();
        }
        assert_eq!(base.overrides.len(), 18);
        let replacement = [
            "mid-a".to_string(),
            "mid-b".to_string(),
            "mid-c".to_string(),
        ];
        base.splice(8..12, &replacement);
        expected.splice(8..12, replacement);
        assert!(base.overrides.is_empty());
        assert_eq!(
            base.iter().collect::<Vec<_>>(),
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }
}

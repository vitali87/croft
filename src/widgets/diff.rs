use std::path::{Path, PathBuf};

use crate::diff::{DIFF_DEADLINE, DiffRow, build_diff_rows_within};
use crate::find::line_matches;
use crate::search::SearchOpts;

/// Max selected-text length that still drives occurrence highlighting,
/// matching VS Code's default `editor.selectionHighlightMaxLength`. Kept in
/// sync with the plain editor's constant of the same purpose.
const SELECTION_HIGHLIGHT_MAX_LEN: usize = 200;

type HunkSpan = (usize, usize);

/// Consume a line without letting a malformed or exhausted range invent
/// a number on the next row (including a trailing patch footer).
fn take_patch_line(span: &mut HunkSpan) -> Option<usize> {
    let (next, remaining) = span;
    if *remaining == 0 {
        return None;
    }
    let line = *next;
    *remaining -= 1;
    *next = next.saturating_add(1);
    Some(line)
}

/// Parse `(old_range, new_range)` as `(start, count)` pairs from a unified
/// `@@ -a,b +c,d @@` or combined `@@@ -a,b -x,y +c,d @@@` hunk header (#964).
/// Only inspects the header between the opening and closing `@` delimiters so
/// trailing function-context text cannot affect parsing.
fn parse_hunk_ranges(text: &str) -> Option<(Option<HunkSpan>, Option<HunkSpan>)> {
    let prefix_ats = text.bytes().take_while(|&b| b == b'@').count();
    if prefix_ats < 2 {
        return None;
    }
    let delim = &text[..prefix_ats];
    let rest = &text[prefix_ats..];
    let close = rest.find(delim)?;
    let inside = rest[..close].trim();
    let parse_span = |s: &str| -> Option<(usize, usize)> {
        if let Some((a, b)) = s.split_once(',') {
            Some((a.parse().ok()?, b.parse().ok()?))
        } else {
            Some((s.parse().ok()?, 1))
        }
    };
    let mut ranges = inside.split_ascii_whitespace();
    let old = parse_span(ranges.next()?.strip_prefix('-')?)?;
    for _ in 2..prefix_ats {
        parse_span(ranges.next()?.strip_prefix('-')?)?;
    }
    let new = parse_span(ranges.next()?.strip_prefix('+')?)?;
    if ranges.next().is_some() {
        return None;
    }
    let old_range = (prefix_ats == 2).then_some(old);
    let new_range = Some(new);
    Some((old_range, new_range))
}

/// How the diff view treats whitespace-only differences (VS Code's
/// `diffEditor.ignoreTrimWhitespace`, made explicit with two levels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffWhitespace {
    /// Every byte counts; the diff is exactly what git reports.
    #[default]
    Off,
    /// Ignore indentation: lines that differ only in their leading
    /// whitespace read as unchanged. The common case — a block wrapped in
    /// an `if`, or a function extracted and re-indented.
    Leading,
    /// Ignore all whitespace: leading, trailing, and internal runs.
    All,
}

impl DiffWhitespace {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Leading => "leading",
            Self::All => "all",
        }
    }

    /// Cycle for the header toggle and the palette command.
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Leading,
            Self::Leading => Self::All,
            Self::All => Self::Off,
        }
    }

    pub fn from_config(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "leading" => Self::Leading,
            "all" => Self::All,
            _ => Self::Off,
        }
    }

    /// The comparison key for one line under this mode. Two lines are
    /// "the same" to the differ exactly when their keys match.
    fn key(self, line: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Off => line.into(),
            Self::Leading => line.trim_start().into(),
            Self::All if line.contains(char::is_whitespace) => line
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .into(),
            Self::All => line.into(),
        }
    }
}

/// Where a diff view's two sides come from, recorded at open so the view can
/// be rebuilt when either side moves (#471): an agent or a save rewrites the
/// working file, a commit moves HEAD, the index changes under a staged view.
/// `App::refresh_open_diff_views` reads this; the openers set it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffSource {
    /// Nothing to re-read (a deletion tombstone, a one-off text diff).
    Static,
    /// Source Control's HEAD-vs-working-tree view: the left side is
    /// `git show HEAD:<rel>` in `root`, the right side is `right_path` on
    /// disk. Both can move.
    HeadVsWorking { root: PathBuf, rel: String },
    /// A fixed left text (a TIMELINE local snapshot) against `right_path` on
    /// disk. Only the right side can move.
    FixedLeft { left_text: String },
    /// Two real files (`left_path`, `right_path`), both re-read from disk.
    TwoFiles,
    /// A raw `git diff` re-run in `root`; the whole view is rebuilt from
    /// the command's output.
    GitCommand { root: PathBuf, kind: GitDiffKind },
}

/// Which `git diff` a [`DiffSource::GitCommand`] view shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitDiffKind {
    Staged,
    AgainstBranch(String),
    PreviousCommit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffData {
    pub left_path: PathBuf,
    pub right_path: PathBuf,
    /// True only when `left_path` is a real file on disk (a two-file
    /// `open_diff`), so Enter on a `Removed` row can open it at that line.
    /// False for synthetic-left diffs (the HEAD-vs-working view, where the
    /// left side is a `"foo (HEAD)"` label) so a `Removed` row falls back to
    /// the real working file on the right instead of a path that ENOENTs.
    pub left_is_real_file: bool,
    pub left_lines: Vec<String>,
    pub right_lines: Vec<String>,
    /// Explicit 1-based line numbers for each entry in `left_lines` and
    /// `right_lines` when built from a raw git patch
    /// (`build_side_by_side_from_git_text`, #964). `None` at an index marks an
    /// unnumbered metadata / banner row (commit header, `diff --git`, `@@`
    /// hunk header, placeholder). Empty for whole-file diffs, which number
    /// lines sequentially `1..=len`.
    left_line_nums: Vec<Option<usize>>,
    right_line_nums: Vec<Option<usize>>,
    /// Cache these once to keep paint, scrolling and hit testing independent of patch length.
    patch_max: (usize, usize),
    /// The REAL diff: rows computed from the untouched line text. This is the
    /// single source of truth for staging — `hunk_range_at` and `hunk_patch`
    /// read it and nothing else, so what reaches the index never depends on
    /// how the view is currently classified. See [`Self::display_rows`].
    pub rows: Vec<DiffRow>,
    /// How the view classifies whitespace-only differences. Affects rendering
    /// and hunk *navigation* only; never staging.
    pub ws_mode: DiffWhitespace,
    /// Rows recomputed over whitespace-normalised text, present only when
    /// `ws_mode` is not `Off`. A line that differs from its counterpart only
    /// under the active normalisation classifies `Equal` here and paints as
    /// unchanged, while `rows` still records the real change.
    ///
    /// Deliberately a SEPARATE field rather than an in-place reclassification:
    /// `hunk_patch` emits an `Equal` row as a context line taken from the LEFT
    /// side, so folding a real change into `Equal` in the staging input would
    /// emit HEAD's bytes as context for a line the working tree spells
    /// differently — a patch `git apply` rejects or, worse, misapplies.
    display_rows: Option<Vec<DiffRow>>,
    /// While realigned, the original row of each right-hand line. Keeps the
    /// authorship bar lookup constant time even at the end of a large diff.
    right_to_raw: Vec<usize>,
    /// Top-most row index visible in the viewport. Mirrors `Editor.scroll_y`
    /// for non-diff tabs.
    pub scroll: usize,
    /// Number of leading characters to skip on each rendered row so the
    /// user can pan horizontally past long lines. Same value applies to
    /// both columns so the side-by-side rows stay aligned.
    pub scroll_x: usize,
    /// True when the raw byte contents differ but `build_diff_rows`
    /// produced zero non-Equal rows — meaning the difference is invisible
    /// at the line level (trailing newline, CRLF↔LF, BOM, or whitespace
    /// the `.lines()` splitter normalises). Surfaces in the diff header
    /// so the user understands why no red/green bands are painted even
    /// though git reports the file as modified.
    pub bytes_differ_but_lines_equal: bool,
    /// True when the line diff ran out of [`DIFF_DEADLINE`] (#1152): the
    /// rows are exact but coarser than the smallest diff, and the header
    /// says so, as VS Code does when it stops a diff early.
    pub coarse: bool,
    /// True when the diff should render as a single-column unified view
    /// instead of the two-column side-by-side. Set by
    /// `build_unified_deletion` so a tombstone for a file the source-
    /// control panel reports as deleted can show every removed line with
    /// a `-` sign and a red band — visually identical to `git diff` for a
    /// removed file.
    pub unified: bool,
    /// Active drag-select on one of the two columns. None when no
    /// selection is in flight; anchor==head is a zero-area selection
    /// (just a click). Side stays fixed for the lifetime of the
    /// selection so dragging across the seam doesn't flip sides
    /// mid-stream.
    pub selection: Option<DiffSelection>,
    /// Inline-find state for the diff view. Holds the active needle, its
    /// search options, and the currently-selected match so the renderer
    /// can light up every occurrence and paint the active one in a
    /// stronger colour, mirroring the plain-text editor's Cmd+F highlight.
    pub find: DiffFindState,
    /// Row of the hunk the last `‹`/`›` (or Shift+F7 / F7) jump landed on.
    /// Hunk-to-hunk navigation anchors on THIS, not on `scroll`, because
    /// `render_diff` clamps `scroll` to `max_scroll` and writes it back:
    /// once the last hunk sits in the bottom-clamped region, a
    /// scroll-derived anchor lands below it and the forward arrow re-selects
    /// the same hunk forever instead of wrapping. Cleared on any manual
    /// vertical scroll so the next jump re-anchors on what the user is
    /// actually looking at.
    pub nav_anchor: Option<usize>,
    /// True only for the Source Control HEAD-vs-working-tree view, the one
    /// diff whose left side is the git blob hunk patches are verified
    /// against. Gates stage/unstage/revert: a Timeline snapshot diff is
    /// built by the same opener and must not reach the git index.
    pub left_is_git_head: bool,
    /// True when the right side is an open tab's unsaved text rather than
    /// the file on disk (#1572). Hunk actions patch the saved file, so they
    /// refuse this view until a save (whose disk write rebuilds it) lines the
    /// two up again.
    pub right_is_unsaved: bool,
    /// The text tab behind the editable column and the revision rendered
    /// here. The tab alone owns undo history, dirty state and disk stamps.
    pub(crate) right_buffer: Option<(u64, u64)>,

    /// The encoding both sides were decoded with: UTF-8 unless the file's tab
    /// was reopened with another (#1242). Hunk patches are built from the
    /// decoded text, so stage/unstage/revert are refused for any other.
    pub text_encoding: &'static encoding_rs::Encoding,
    /// Per-line CRLF flags and final-newline facts for byte-exact hunk
    /// patches: the display lines are `str::lines()`-cleaned, which erases
    /// both. Empty/false when raw text was not supplied (hunk actions are
    /// gated to the builder that supplies it).
    pub left_crlf: Vec<bool>,
    pub right_crlf: Vec<bool>,
    pub left_no_final_nl: bool,
    pub right_no_final_nl: bool,
    /// How to rebuild this view when a side changes (#471). `Static` for
    /// builders that have nothing to re-read; the openers overwrite it.
    pub source: DiffSource,
    /// Who typed each line of the RIGHT side (#349), for the group-by-seat
    /// lens: the working tree's provenance map, keyed on the same 0-based
    /// line index `DiffRow`'s `right` carries. Empty for every diff whose
    /// right side is not the working tree, and empty when nothing is
    /// recorded - an added line with no seat reads as unrecorded, never as
    /// anyone's.
    pub seats: crate::provenance::Provenance,
    /// Whether the group-by-seat lens is on for this view.
    pub group_by_seat: bool,
    /// `(mtime, len)` of each side's file when the view was last built, so
    /// the per-tick refresh can tell "moved on disk" from a stat instead of
    /// re-reading and re-diffing the file. `None` for a side that is not a
    /// file (a HEAD blob, a snapshot, a git command's output).
    pub left_stamp: Option<(std::time::SystemTime, u64)>,
    pub right_stamp: Option<(std::time::SystemTime, u64)>,
    /// Each side's syntax colours (#2020), worked out on a worker thread the
    /// first time the view is painted. See [`Self::colour_syntax`].
    pub syntax: crate::widgets::diff_syntax::DiffSyntax,
}

/// A single occurrence of the find needle inside a diff, located by the
/// visual row index (into `rows`), the column it lives in, and the
/// character span it covers. `col_chars`/`len_chars` are character
/// offsets into that side's source line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffMatch {
    pub row: usize,
    pub side: DiffSide,
    pub col_chars: usize,
    pub len_chars: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffFindState {
    pub needle: Option<String>,
    pub opts: SearchOpts,
    pub active: Option<DiffMatch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    Left,
    Right,
}

/// The file and one-based line a diff row points at, used by Enter in the
/// diff view to open the underlying file at the right place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffJump {
    pub path: PathBuf,
    pub line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffSelection {
    pub side: DiffSide,
    pub anchor_row: usize,
    pub anchor_col: usize,
    pub head_row: usize,
    pub head_col: usize,
}

impl DiffSelection {
    pub fn has_area(&self) -> bool {
        !(self.anchor_row == self.head_row && self.anchor_col == self.head_col)
    }

    pub fn normalized(&self) -> ((usize, usize), (usize, usize)) {
        let a = (self.anchor_row, self.anchor_col);
        let h = (self.head_row, self.head_col);
        if a <= h { (a, h) } else { (h, a) }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Background of the changed characters within a removed line (#1351),
/// stronger than the line's own tint, as VS Code's
/// `diffEditor.removedTextBackground`.
pub const INTRALINE_REMOVED_BG: (u8, u8, u8) = (0x8c, 0x2f, 0x2f);
/// Background of the changed characters within an added line (#1351), as
/// VS Code's `diffEditor.insertedTextBackground`.
pub const INTRALINE_ADDED_BG: (u8, u8, u8) = (0x2f, 0x7a, 0x45);

impl DiffData {
    #[cfg(test)]
    pub fn build(
        left_path: PathBuf,
        right_path: PathBuf,
        left_lines: Vec<String>,
        right_lines: Vec<String>,
    ) -> Self {
        Self::build_with_byte_check(left_path, right_path, left_lines, right_lines, None, None)
    }

    /// Like `build`, but also takes the raw byte contents so the
    /// constructor can detect the "byte-different but line-identical"
    /// case (trailing newline, CRLF, BOM, etc.) and set
    /// `bytes_differ_but_lines_equal` accordingly. Pass `None` for the
    /// raw texts when the caller doesn't have them (synthetic / test
    /// diffs); the flag stays false and the renderer behaves as before.
    pub fn build_with_byte_check(
        left_path: PathBuf,
        right_path: PathBuf,
        left_lines: Vec<String>,
        right_lines: Vec<String>,
        left_raw: Option<&str>,
        right_raw: Option<&str>,
    ) -> Self {
        Self::build_with_budget(
            left_path,
            right_path,
            left_lines,
            right_lines,
            left_raw,
            right_raw,
            DIFF_DEADLINE,
        )
    }

    fn build_with_budget(
        left_path: PathBuf,
        right_path: PathBuf,
        left_lines: Vec<String>,
        right_lines: Vec<String>,
        left_raw: Option<&str>,
        right_raw: Option<&str>,
        budget: std::time::Duration,
    ) -> Self {
        let (mut rows, coarse) = build_diff_rows_within(&left_lines, &right_lines, budget);
        // `str::lines()` (the display split) strips `\r` and forgets whether
        // the file ended in a newline; record both so `hunk_patch` can emit
        // byte-exact lines and the `\ No newline at end of file` marker.
        let side_meta = |raw: Option<&str>, lines: usize| -> (Vec<bool>, bool) {
            match raw {
                Some(t) => (
                    t.split('\n')
                        .take(lines)
                        .map(|l| l.ends_with('\r'))
                        .collect(),
                    !t.is_empty() && !t.ends_with('\n'),
                ),
                None => (Vec::new(), false),
            }
        };
        let (left_crlf, left_no_final_nl) = side_meta(left_raw, left_lines.len());
        let (right_crlf, right_no_final_nl) = side_meta(right_raw, right_lines.len());
        // A line that is the unterminated last line of ONE side only differs
        // by its newline; git counts it as changed (`-x` / `\ No newline` /
        // `+x`), and a patch carrying it as context never applies (#1232).
        for row in &mut rows {
            if let DiffRow::Equal { left, right } = *row {
                let left_open = left_no_final_nl && left + 1 == left_lines.len();
                let right_open = right_no_final_nl && right + 1 == right_lines.len();
                if left_open != right_open {
                    *row = DiffRow::Replaced { left, right };
                }
            }
        }
        let bytes_differ_but_lines_equal = match (left_raw, right_raw) {
            (Some(l), Some(r)) => l != r && rows.iter().all(|r| matches!(r, DiffRow::Equal { .. })),
            _ => false,
        };
        Self {
            source: DiffSource::Static,
            seats: crate::provenance::Provenance::new(),
            group_by_seat: false,
            left_stamp: None,
            right_stamp: None,
            left_path,
            right_path,
            left_is_real_file: false,
            left_lines,
            right_lines,
            left_line_nums: Vec::new(),
            right_line_nums: Vec::new(),
            patch_max: (0, 0),
            rows,
            ws_mode: DiffWhitespace::Off,
            display_rows: None,
            right_to_raw: Vec::new(),
            scroll: 0,
            scroll_x: 0,
            bytes_differ_but_lines_equal,
            coarse,
            unified: false,
            selection: None,
            find: DiffFindState::default(),
            nav_anchor: None,
            left_is_git_head: false,
            right_is_unsaved: false,
            right_buffer: None,

            text_encoding: encoding_rs::UTF_8,
            left_crlf,
            right_crlf,
            left_no_final_nl,
            right_no_final_nl,
            syntax: Default::default(),
        }
    }

    /// Build a single-column unified diff that represents a fully-deleted
    /// file: every line of `text` becomes a `Removed` row keyed off
    /// `left_lines`. The right side is empty; the renderer keys off
    /// `unified == true` to draw a one-column view instead of two.
    pub fn build_unified_deletion(label: PathBuf, text: &str) -> Self {
        let left_lines: Vec<String> = text.lines().map(str::to_string).collect();
        let rows: Vec<DiffRow> = (0..left_lines.len())
            .map(|i| DiffRow::Removed { left: i })
            .collect();
        Self {
            source: DiffSource::Static,
            seats: crate::provenance::Provenance::new(),
            group_by_seat: false,
            left_stamp: None,
            right_stamp: None,
            left_path: label,
            right_path: PathBuf::from("/dev/null"),
            left_is_real_file: false,
            left_lines,
            right_lines: Vec::new(),
            left_line_nums: Vec::new(),
            right_line_nums: Vec::new(),
            patch_max: (0, 0),
            rows,
            ws_mode: DiffWhitespace::Off,
            display_rows: None,
            right_to_raw: Vec::new(),
            scroll: 0,
            scroll_x: 0,
            bytes_differ_but_lines_equal: false,
            coarse: false,
            unified: true,
            selection: None,
            find: DiffFindState::default(),
            nav_anchor: None,
            left_is_git_head: false,
            right_is_unsaved: false,
            right_buffer: None,

            text_encoding: encoding_rs::UTF_8,
            left_crlf: Vec::new(),
            right_crlf: Vec::new(),
            left_no_final_nl: false,
            right_no_final_nl: false,
            syntax: Default::default(),
        }
    }

    /// Build a side-by-side diff from the raw stdout of `git diff` (or
    /// `git show`, `git diff --staged`, etc.) by separating the parsed text
    /// into a left (old) and right (new) stream and emitting the same
    /// Equal/Removed/Added/Replaced rows the two-column renderer uses for
    /// file-vs-file diffs. Real per-side line numbers are parsed from each
    /// `@@ -a,b +c,d @@` header while commit metadata, `diff --git` file
    /// headers, and `@@` hunk headers stay unnumbered banners (#964).
    ///
    /// Empty `raw` produces a single unnumbered Equal row carrying
    /// "(no changes)" so the renderer always has something to paint.
    pub fn build_side_by_side_from_git_text(label: PathBuf, raw: &str) -> Self {
        let mut left_lines: Vec<String> = Vec::new();
        let mut right_lines: Vec<String> = Vec::new();
        let mut left_line_nums: Vec<Option<usize>> = Vec::new();
        let mut right_line_nums: Vec<Option<usize>> = Vec::new();
        let mut rows: Vec<DiffRow> = Vec::new();
        if raw.trim().is_empty() {
            left_lines.push(String::from("(no changes)"));
            right_lines.push(String::from("(no changes)"));
            left_line_nums.push(None);
            right_line_nums.push(None);
            rows.push(DiffRow::Equal { left: 0, right: 0 });
            return Self {
                source: DiffSource::Static,
                seats: crate::provenance::Provenance::new(),
                group_by_seat: false,
                left_stamp: None,
                right_stamp: None,
                left_path: label,
                right_path: PathBuf::new(),
                left_is_real_file: false,
                left_lines,
                right_lines,
                left_line_nums,
                right_line_nums,
                patch_max: (0, 0),
                rows,
                ws_mode: DiffWhitespace::Off,
                display_rows: None,
                right_to_raw: Vec::new(),
                scroll: 0,
                scroll_x: 0,
                bytes_differ_but_lines_equal: false,
                coarse: false,
                unified: false,
                selection: None,
                find: DiffFindState::default(),
                nav_anchor: None,
                left_is_git_head: false,
                right_is_unsaved: false,
                right_buffer: None,

                text_encoding: encoding_rs::UTF_8,
                left_crlf: Vec::new(),
                right_crlf: Vec::new(),
                left_no_final_nl: false,
                right_no_final_nl: false,
                // The placeholder is not code.
                syntax: crate::widgets::diff_syntax::DiffSyntax::with_runs(Vec::new(), Vec::new()),
            };
        }
        let mut pending_remove: Vec<usize> = Vec::new();
        let mut pending_add: Vec<usize> = Vec::new();
        let flush = |pending_remove: &mut Vec<usize>,
                     pending_add: &mut Vec<usize>,
                     rows: &mut Vec<DiffRow>| {
            let pair = pending_remove.len().min(pending_add.len());
            for k in 0..pair {
                rows.push(DiffRow::Replaced {
                    left: pending_remove[k],
                    right: pending_add[k],
                });
            }
            for &left in pending_remove.iter().skip(pair) {
                rows.push(DiffRow::Removed { left });
            }
            for &right in pending_add.iter().skip(pair) {
                rows.push(DiffRow::Added { right });
            }
            pending_remove.clear();
            pending_add.clear();
        };
        // `---` / `+++` / `index` are file headers only before a file's
        // first hunk. Inside one, `--- x` is a removed `-- x` (an SQL, Lua
        // or Haskell comment) and must be shown, not skipped as noise.
        // Commit preamble lines before the first `diff --git` also stay in
        // header mode so bullet points (`- fix`) are not parsed as removed code.
        let mut in_header = true;
        let mut parents = 1;
        let mut old = (0, 0);
        let mut new = (0, 0);
        // The language of the file whose hunks follow (#2020), and each
        // side's line's language: `None` for a header, a commit message or
        // a file with no grammar, so each hunk is coloured on its own.
        let mut lang: Option<crate::highlight::LangKind> = None;
        let mut left_langs: Vec<Option<crate::highlight::LangKind>> = Vec::new();
        let mut right_langs: Vec<Option<crate::highlight::LangKind>> = Vec::new();
        for line in raw.split('\n') {
            // A merge commit's combined diff (`git show <merge>`) starts each
            // file with `diff --cc` / `diff --combined`: headers follow it too.
            // Its lines carry a sign per parent, so they are not coloured.
            let is_combined_hdr =
                line.starts_with("diff --cc ") || line.starts_with("diff --combined ");
            let is_git_hdr = line.starts_with("diff --git ");
            if is_combined_hdr || is_git_hdr || (old.1 == 0 && new.1 == 0) {
                in_header = true;
            }
            if is_combined_hdr || is_git_hdr {
                old = (0, 0);
                new = (0, 0);
                parents = if is_combined_hdr { 2 } else { 1 };
                lang = None;
            }
            if is_git_hdr {
                // `diff.noprefix`, `diff.mnemonicPrefix` and custom prefixes
                // write the paths without `a/` and `b/`; the header's last
                // word still ends in the new file's name.
                let last_word = line.rsplit(' ').next().map(|w| w.trim_matches('"'));
                lang = parse_diff_git_new_path(line)
                    .and_then(|p| crate::highlight::lang_for_path(Path::new(&p)))
                    .or_else(|| crate::highlight::lang_for_path(Path::new(last_word?)));
            }
            let code = if in_header { None } else { lang };
            if is_git_hdr || is_combined_hdr || line.starts_with("@@") {
                if line.starts_with("@@") {
                    in_header = false;
                    parents = line.bytes().take_while(|&b| b == b'@').count() - 1;
                    let (left, right) = parse_hunk_ranges(line).unwrap_or_default();
                    old = left.unwrap_or_default();
                    new = right.unwrap_or_default();
                }
                flush(&mut pending_remove, &mut pending_add, &mut rows);
                let i = left_lines.len();
                let j = right_lines.len();
                left_lines.push(line.to_string());
                right_lines.push(line.to_string());
                left_line_nums.push(None);
                right_line_nums.push(None);
                left_langs.push(None);
                right_langs.push(None);
                rows.push(DiffRow::Equal { left: i, right: j });
            } else if line.starts_with("\\ No newline")
                || (in_header
                    && (line.starts_with("index ")
                        || line.starts_with("--- ")
                        || line.starts_with("+++ ")
                        || line == "---"
                        || line == "+++"
                        || line.starts_with("new file mode")
                        || line.starts_with("deleted file mode")
                        || line.starts_with("old mode")
                        || line.starts_with("new mode")
                        || line.starts_with("similarity index")
                        || line.starts_with("dissimilarity index")
                        || line.starts_with("rename from")
                        || line.starts_with("rename to")
                        || line.starts_with("copy from")
                        || line.starts_with("copy to")))
            {
                // Header / metadata noise — skip; the `diff --git` line
                // already names the file pair.
                continue;
            } else if !in_header
                && parents == 1
                && let Some(rest) = line.strip_prefix('-')
            {
                let i = left_lines.len();
                let l_num = take_patch_line(&mut old);
                left_lines.push(rest.to_string());
                left_line_nums.push(l_num);
                left_langs.push(code);
                pending_remove.push(i);
            } else if !in_header
                && parents == 1
                && let Some(rest) = line.strip_prefix('+')
            {
                let j = right_lines.len();
                let r_num = take_patch_line(&mut new);
                right_lines.push(rest.to_string());
                right_line_nums.push(r_num);
                right_langs.push(code);
                pending_add.push(j);
            } else {
                flush(&mut pending_remove, &mut pending_add, &mut rows);
                let (body, l_num, r_num) = if in_header {
                    (line, None, None)
                } else if parents > 1 {
                    // Combined rows have a sign per parent. A minus in any
                    // parent column means the line is absent from the result.
                    let removed = line.as_bytes().iter().take(parents).any(|&b| b == b'-');
                    let result = if removed {
                        None
                    } else {
                        take_patch_line(&mut new)
                    };
                    (line, None, result)
                } else if line.is_empty() || line.starts_with(' ') {
                    let ctx = line.strip_prefix(' ').unwrap_or(line);
                    (ctx, take_patch_line(&mut old), take_patch_line(&mut new))
                } else {
                    (line, None, None)
                };
                let i = left_lines.len();
                let j = right_lines.len();
                left_lines.push(body.to_string());
                right_lines.push(body.to_string());
                left_line_nums.push(l_num);
                right_line_nums.push(r_num);
                let row_lang = if l_num.is_some() || r_num.is_some() {
                    code
                } else {
                    None
                };
                left_langs.push(row_lang);
                right_langs.push(row_lang);
                rows.push(DiffRow::Equal { left: i, right: j });
            }
        }
        flush(&mut pending_remove, &mut pending_add, &mut rows);
        Self {
            source: DiffSource::Static,
            seats: crate::provenance::Provenance::new(),
            group_by_seat: false,
            left_stamp: None,
            right_stamp: None,
            left_path: label,
            right_path: PathBuf::new(),
            left_is_real_file: false,
            left_lines,
            right_lines,
            patch_max: (
                left_line_nums.iter().flatten().copied().max().unwrap_or(0),
                right_line_nums.iter().flatten().copied().max().unwrap_or(0),
            ),
            left_line_nums,
            right_line_nums,
            rows,
            ws_mode: DiffWhitespace::Off,
            display_rows: None,
            right_to_raw: Vec::new(),
            scroll: 0,
            scroll_x: 0,
            bytes_differ_but_lines_equal: false,
            coarse: false,
            unified: false,
            selection: None,
            find: DiffFindState::default(),
            nav_anchor: None,
            left_is_git_head: false,
            right_is_unsaved: false,
            right_buffer: None,

            text_encoding: encoding_rs::UTF_8,
            left_crlf: Vec::new(),
            right_crlf: Vec::new(),
            left_no_final_nl: false,
            right_no_final_nl: false,
            syntax: crate::widgets::diff_syntax::DiffSyntax::with_runs(
                crate::widgets::diff_syntax::runs_of(&left_langs),
                crate::widgets::diff_syntax::runs_of(&right_langs),
            ),
        }
    }

    /// 1-based line number for `left_lines[idx]`, or `None` for an unnumbered
    /// metadata / header row in a raw git patch diff (#964).
    pub fn left_line_number(&self, idx: usize) -> Option<usize> {
        if self.left_line_nums.is_empty() {
            Some(idx + 1)
        } else {
            self.left_line_nums.get(idx).copied().flatten()
        }
    }

    /// 1-based line number for `right_lines[idx]`, or `None` for an unnumbered
    /// metadata / header row in a raw git patch diff (#964).
    pub fn right_line_number(&self, idx: usize) -> Option<usize> {
        if self.right_line_nums.is_empty() {
            Some(idx + 1)
        } else {
            self.right_line_nums.get(idx).copied().flatten()
        }
    }

    /// Largest 1-based line number shown in the left gutter (drives gutter width).
    pub fn max_left_line_number(&self) -> usize {
        if self.left_line_nums.is_empty() {
            self.left_lines.len()
        } else {
            self.patch_max.0
        }
    }

    /// Largest 1-based line number shown in the right gutter (drives gutter width).
    pub fn max_right_line_number(&self) -> usize {
        if self.right_line_nums.is_empty() {
            self.right_lines.len()
        } else {
            self.patch_max.1
        }
    }

    /// Width in cells of the left line-number gutter (digits + 1 trailing space).
    pub fn left_gutter_width(&self) -> u16 {
        self.max_left_line_number().saturating_add(1).ilog10() as u16 + 2
    }

    /// Width in cells of the right line-number gutter (digits + 1 trailing space).
    pub fn right_gutter_width(&self) -> u16 {
        self.max_right_line_number().saturating_add(1).ilog10() as u16 + 2
    }

    /// True when `row_idx` is an unnumbered metadata / file-header / hunk-header
    /// banner row in a raw patch diff (painted once full-width instead of as a
    /// duplicated numbered file row, #964).
    pub fn is_meta_row(&self, row_idx: usize) -> bool {
        if self.left_line_nums.is_empty() {
            return false;
        }
        matches!(
            self.display_rows().get(row_idx),
            Some(DiffRow::Equal { left, right })
                if self.left_line_number(*left).is_none()
                    && self.right_line_number(*right).is_none()
        )
    }

    /// Every occurrence of `needle` across both columns, in reading order
    /// (top to bottom, left column before right within a row). An Equal
    /// row carries the same text on both sides, so a hit there is reported
    /// twice — once per visible column — matching what the user sees.
    /// Unnumbered metadata/banner rows are painted once, so they report once.
    pub fn find_matches(&self, needle: &str, opts: SearchOpts) -> Vec<DiffMatch> {
        let mut out: Vec<DiffMatch> = Vec::new();
        if needle.is_empty() {
            return out;
        }
        for (row_idx, row) in self.display_rows().iter().enumerate() {
            let left_idx = match row {
                DiffRow::Equal { left, .. }
                | DiffRow::Removed { left }
                | DiffRow::Replaced { left, .. } => Some(*left),
                DiffRow::Added { .. } => None,
            };
            if let Some(line) = left_idx.and_then(|i| self.left_lines.get(i)) {
                for (col, len) in line_matches(line, opts, needle) {
                    out.push(DiffMatch {
                        row: row_idx,
                        side: DiffSide::Left,
                        col_chars: col,
                        len_chars: len,
                    });
                }
            }
            if self.is_meta_row(row_idx) {
                continue;
            }
            let right_idx = match row {
                DiffRow::Equal { right, .. }
                | DiffRow::Added { right }
                | DiffRow::Replaced { right, .. } => Some(*right),
                DiffRow::Removed { .. } => None,
            };
            if let Some(line) = right_idx.and_then(|i| self.right_lines.get(i)) {
                for (col, len) in line_matches(line, opts, needle) {
                    out.push(DiffMatch {
                        row: row_idx,
                        side: DiffSide::Right,
                        col_chars: col,
                        len_chars: len,
                    });
                }
            }
        }
        out
    }

    /// Scroll the viewport so `m` is visible both vertically (its row lands
    /// inside `viewport_rows`) and horizontally (its char span lands inside
    /// `text_cols`). Mirrors the plain-editor `jump_editor_to_match` logic.
    pub fn scroll_to_match(&mut self, m: DiffMatch, viewport_rows: usize, text_cols: usize) {
        // A find jump relocates the viewport independently of hunk
        // navigation, so the next ‹/› should re-anchor on the match, not
        // on the stale hunk we last stepped to.
        self.nav_anchor = None;
        if viewport_rows > 0 {
            if m.row < self.scroll {
                self.scroll = m.row;
            } else if m.row >= self.scroll + viewport_rows {
                self.scroll = m.row + 1 - viewport_rows;
            }
        }
        if text_cols > 0 {
            let end = m.col_chars + m.len_chars;
            if m.col_chars < self.scroll_x {
                self.scroll_x = m.col_chars;
            } else if end > self.scroll_x + text_cols {
                self.scroll_x = end - text_cols;
            }
        }
    }

    /// A raw patch can mention many files. Only whole-file comparisons
    /// have a one-to-one mapping to a writable buffer (#1604).
    pub fn right_is_editable(&self) -> bool {
        !self.unified
            && !self.right_path.as_os_str().is_empty()
            && matches!(
                self.source,
                DiffSource::HeadVsWorking { .. }
                    | DiffSource::FixedLeft { .. }
                    | DiffSource::TwoFiles
            )
    }

    pub fn is_editing_right(&self) -> bool {
        self.right_is_editable() && self.selection.is_some_and(|s| s.side == DiffSide::Right)
    }

    /// Map through the visible alignment, including ignore-whitespace
    /// modes. A deletion gap is not a position in the next line of text.
    pub(crate) fn right_position(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        if self.right_lines.is_empty() {
            return Some((0, 0));
        }
        let &right = match self.display_rows().get(row)? {
            DiffRow::Equal { right, .. }
            | DiffRow::Added { right }
            | DiffRow::Replaced { right, .. } => right,
            DiffRow::Removed { .. } => return None,
        };
        Some((right, col.min(self.right_lines[right].chars().count())))
    }

    pub(crate) fn right_display_row(&self, line: usize) -> usize {
        self.display_rows()
            .iter()
            .position(|row| match row {
                DiffRow::Equal { right, .. }
                | DiffRow::Added { right }
                | DiffRow::Replaced { right, .. } => *right == line,
                DiffRow::Removed { .. } => false,
            })
            .unwrap_or(0)
    }

    /// Keep the left snapshot byte-exact across right-side edits. Use
    /// the same comparison, newline metadata and display lenses as opening
    /// the diff, even when saving normalises line endings.
    pub(crate) fn replace_right(&mut self, lines: Vec<String>, text: &str, dirty: bool) {
        let mut left = String::new();
        for (i, line) in self.left_lines.iter().enumerate() {
            left.push_str(line);
            if self.left_crlf.get(i) == Some(&true) {
                left.push('\r');
            }
            if i + 1 < self.left_lines.len() || !self.left_no_final_nl {
                left.push('\n');
            }
        }
        // Keep pathological replacements out of the keystroke path.
        // Save and Undo back to clean get the full comparison budget.
        let budget = if dirty {
            std::time::Duration::from_millis(12)
        } else {
            DIFF_DEADLINE
        };
        let mut next = Self::build_with_budget(
            self.left_path.clone(),
            self.right_path.clone(),
            self.left_lines.clone(),
            lines,
            Some(&left),
            Some(text),
            budget,
        );
        next.carry_view_with_budget(self, budget);
        next.source = std::mem::replace(&mut self.source, DiffSource::Static);
        next.text_encoding = self.text_encoding;
        next.left_stamp = self.left_stamp;
        next.right_stamp = self.right_stamp;
        *self = next;
    }

    pub fn start_selection(&mut self, side: DiffSide, row: usize, col: usize) {
        let row = row.min(self.display_rows().len().saturating_sub(1));
        // A click is also a hunk-action/jump anchor, like a landed jump; a
        // later jump or scroll then supersedes it (see `action_row`).
        self.nav_anchor = Some(row);
        self.selection = Some(DiffSelection {
            side,
            anchor_row: row,
            anchor_col: col,
            head_row: row,
            head_col: col,
        });
    }

    pub fn extend_selection_to(&mut self, row: usize, col: usize) {
        let max_row = self.display_rows().len().saturating_sub(1);
        if let Some(sel) = self.selection.as_mut() {
            sel.head_row = row.min(max_row);
            sel.head_col = col;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Double-click word selection. Snaps the selection to the word
    /// boundaries containing `col` on the source line that backs
    /// `row` on the chosen side. Same word-boundary semantics as the
    /// regular text editor: a "word" is a maximal run of
    /// alphanumeric-or-underscore characters. A click on whitespace
    /// or punctuation clears the selection and returns without anchoring
    /// anything, matching VS Code / standard text-editor behaviour.
    pub fn select_word_at(&mut self, side: DiffSide, row: usize, col: usize) {
        let Some(row_data) = self.display_rows().get(row).copied() else {
            self.selection = None;
            return;
        };
        let line_idx = match (side, row_data) {
            (DiffSide::Left, DiffRow::Equal { left, .. })
            | (DiffSide::Left, DiffRow::Removed { left })
            | (DiffSide::Left, DiffRow::Replaced { left, .. }) => Some(left),
            (DiffSide::Right, DiffRow::Equal { right, .. })
            | (DiffSide::Right, DiffRow::Added { right })
            | (DiffSide::Right, DiffRow::Replaced { right, .. }) => Some(right),
            _ => None,
        };
        let Some(line_idx) = line_idx else {
            self.selection = None;
            return;
        };
        let lines = match side {
            DiffSide::Left => &self.left_lines,
            DiffSide::Right => &self.right_lines,
        };
        let Some(text) = lines.get(line_idx) else {
            self.selection = None;
            return;
        };
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            self.selection = None;
            return;
        }
        let c = col.min(chars.len());
        let pivot = if c < chars.len() && is_word_char(chars[c]) {
            Some(c)
        } else if c == chars.len() && c > 0 && is_word_char(chars[c - 1]) {
            Some(c - 1)
        } else {
            None
        };
        let Some(p) = pivot else {
            self.selection = None;
            return;
        };
        let mut start = p;
        while start > 0 && is_word_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = p + 1;
        while end < chars.len() && is_word_char(chars[end]) {
            end += 1;
        }
        self.nav_anchor = Some(row);
        self.selection = Some(DiffSelection {
            side,
            anchor_row: row,
            anchor_col: start,
            head_row: row,
            head_col: end,
        });
    }

    /// Linearise the active selection into a copyable string. Walks the
    /// chosen side's source-line texts for the selected `diff.rows` range,
    /// clipping the first and last lines to the selection's char bounds.
    /// Rows that are blank on the selected side (Added rows when Left is
    /// selected, or Removed rows when Right is selected) contribute an
    /// empty line so the row geometry the user sees matches the copied
    /// payload.
    pub fn selection_text(&self) -> Option<String> {
        let sel = self.selection?;
        if !sel.has_area() {
            return None;
        }
        let (start, end) = sel.normalized();
        let lines = match sel.side {
            DiffSide::Left => &self.left_lines,
            DiffSide::Right => &self.right_lines,
        };
        let mut out = String::new();
        for (emitted, row_idx) in (start.0..=end.0).enumerate() {
            let Some(row) = self.display_rows().get(row_idx).copied() else {
                break;
            };
            let line_idx = match (sel.side, row) {
                (DiffSide::Left, DiffRow::Equal { left, .. })
                | (DiffSide::Left, DiffRow::Removed { left })
                | (DiffSide::Left, DiffRow::Replaced { left, .. }) => Some(left),
                (DiffSide::Right, DiffRow::Equal { right, .. })
                | (DiffSide::Right, DiffRow::Added { right })
                | (DiffSide::Right, DiffRow::Replaced { right, .. }) => Some(right),
                _ => None,
            };
            let text = line_idx
                .and_then(|i| lines.get(i).cloned())
                .unwrap_or_default();
            let chars: Vec<char> = text.chars().collect();
            let (cs, ce) = if start.0 == end.0 {
                (start.1.min(chars.len()), end.1.min(chars.len()))
            } else if row_idx == start.0 {
                (start.1.min(chars.len()), chars.len())
            } else if row_idx == end.0 {
                (0, end.1.min(chars.len()))
            } else {
                (0, chars.len())
            };
            if emitted > 0 {
                out.push('\n');
            }
            out.extend(chars[cs..ce].iter());
        }
        if out.is_empty() { None } else { Some(out) }
    }

    /// The literal substring an active single-row selection covers, used to
    /// drive the "highlight every other occurrence" box (VS Code's
    /// `editor.selectionHighlight`). Returns `None` for a zero-area click,
    /// a multi-row selection (VS Code only highlights occurrences for
    /// single-line selections), a whitespace-only selection, or one past the
    /// `editor.selectionHighlightMaxLength` ceiling — mirroring the plain
    /// editor's `selection_occurrence_needle` exactly.
    pub fn selection_occurrence_needle(&self) -> Option<String> {
        let sel = self.selection?;
        if !sel.has_area() {
            return None;
        }
        let (start, end) = sel.normalized();
        if start.0 != end.0 {
            return None;
        }
        let line_idx = match (sel.side, *self.display_rows().get(start.0)?) {
            (DiffSide::Left, DiffRow::Equal { left, .. })
            | (DiffSide::Left, DiffRow::Removed { left })
            | (DiffSide::Left, DiffRow::Replaced { left, .. }) => left,
            (DiffSide::Right, DiffRow::Equal { right, .. })
            | (DiffSide::Right, DiffRow::Added { right })
            | (DiffSide::Right, DiffRow::Replaced { right, .. }) => right,
            _ => return None,
        };
        let lines = match sel.side {
            DiffSide::Left => &self.left_lines,
            DiffSide::Right => &self.right_lines,
        };
        let chars: Vec<char> = lines.get(line_idx)?.chars().collect();
        let cs = start.1.min(chars.len());
        let ce = end.1.min(chars.len());
        if ce <= cs {
            return None;
        }
        let text: String = chars[cs..ce].iter().collect();
        if text.trim().is_empty() || text.chars().count() > SELECTION_HIGHLIGHT_MAX_LEN {
            return None;
        }
        Some(text)
    }

    /// Length (in chars) of the longest line across both files. Used to
    /// clamp horizontal scrolling so the user can't pan into empty space
    /// past the end of the longest content.
    pub fn longest_line_chars(&self) -> usize {
        self.left_lines
            .iter()
            .chain(self.right_lines.iter())
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0)
    }

    pub fn total_rows(&self) -> usize {
        self.display_rows().len()
    }

    /// The caret cell, i.e. the head of the active selection. A single
    /// click leaves a zero-area selection whose head is exactly where the
    /// user clicked, so this doubles as a read-only text cursor the
    /// renderer can blink.
    pub fn caret(&self) -> Option<(DiffSide, usize, usize)> {
        self.selection.map(|s| (s.side, s.head_row, s.head_col))
    }

    pub fn caret_row(&self) -> Option<usize> {
        self.selection.map(|s| s.head_row)
    }

    fn row_left_text(&self, row_idx: usize) -> Option<&str> {
        match self.display_rows().get(row_idx)? {
            DiffRow::Equal { left, .. }
            | DiffRow::Removed { left }
            | DiffRow::Replaced { left, .. } => self.left_lines.get(*left).map(String::as_str),
            DiffRow::Added { .. } => None,
        }
    }

    /// Resolve a diff row to the file and one-based line it represents so
    /// Enter can open the working-tree file there.
    ///
    /// A single-file diff (built from two real paths) stores real file
    /// line numbers in each row, so the answer is `right_path` plus the
    /// row's new-side index. A multi-file `git diff` view stores the
    /// `diff --git` and `@@` headers as ordinary rows and indexes into a
    /// synthetic line array, so the file comes from the nearest preceding
    /// `diff --git` header and the line from the nearest `@@` hunk header
    /// plus a count of the right-bearing rows down to `row_idx`.
    fn nearest_right_line0(&self, row_idx: usize) -> Option<usize> {
        let rows = self.display_rows();
        let right_of = |r: &DiffRow| match r {
            DiffRow::Equal { right, .. }
            | DiffRow::Added { right }
            | DiffRow::Replaced { right, .. } => Some(*right),
            DiffRow::Removed { .. } => None,
        };
        (row_idx + 1..rows.len())
            .find_map(|i| rows.get(i).and_then(right_of))
            .or_else(|| {
                (0..row_idx)
                    .rev()
                    .find_map(|i| rows.get(i).and_then(right_of))
            })
    }

    pub fn jump_target(&self, row_idx: usize, root: &Path) -> Option<DiffJump> {
        let rows = self.display_rows();
        let row = *rows.get(row_idx)?;
        if !self.right_path.as_os_str().is_empty() {
            let (path, line0) = match row {
                DiffRow::Equal { right, .. }
                | DiffRow::Added { right }
                | DiffRow::Replaced { right, .. } => (self.right_path.clone(), right),
                // A removed line lives only on the left. When the left side
                // is a real file (two-file compare) open it there; when it's
                // a synthetic HEAD label the line is gone from the working
                // tree, so open the real right file at the nearest surviving
                // line instead of a label path that ENOENTs.
                DiffRow::Removed { left } => {
                    if self.left_is_real_file {
                        (self.left_path.clone(), left)
                    } else if self.right_path != Path::new("/dev/null") {
                        (self.right_path.clone(), self.nearest_right_line0(row_idx)?)
                    } else {
                        return None;
                    }
                }
            };
            return Some(DiffJump {
                path,
                line: line0 + 1,
            });
        }
        let mut file: Option<PathBuf> = None;
        let mut hunk_row: Option<usize> = None;
        let mut hunk_start: usize = 1;
        for i in (0..=row_idx).rev() {
            if !self.is_meta_row(i) {
                continue;
            }
            let Some(text) = self.row_left_text(i) else {
                continue;
            };
            if hunk_row.is_none() && text.starts_with("@@") {
                hunk_row = Some(i);
                if let Some(n) = parse_hunk_new_start(text) {
                    hunk_start = n;
                }
            }
            if let Some(rel) = parse_diff_git_new_path(text) {
                file = Some(root.join(rel));
                break;
            }
        }
        let path = file?;
        if let DiffRow::Equal { right, .. }
        | DiffRow::Added { right }
        | DiffRow::Replaced { right, .. } = row
            && let Some(line) = self.right_line_number(right)
        {
            return Some(DiffJump { path, line });
        }
        let start = hunk_row.unwrap_or(row_idx);
        let right_count = (start + 1..=row_idx)
            .filter(|&i| rows.get(i).is_some_and(row_has_right))
            .count();
        let line = if right_count == 0 {
            hunk_start
        } else {
            hunk_start.saturating_add(right_count - 1)
        };
        Some(DiffJump { path, line })
    }

    pub fn scroll_up_by(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
        self.nav_anchor = None;
    }

    pub fn scroll_down_by(&mut self, n: usize) {
        let max = self.display_rows().len();
        // Clamp loosely here; render_diff also re-clamps against the live
        // viewport, so we don't need to know it at scroll time.
        self.scroll = (self.scroll + n).min(max);
        self.nav_anchor = None;
    }

    pub fn scroll_home(&mut self) {
        self.scroll = 0;
        self.nav_anchor = None;
    }

    pub fn scroll_end(&mut self) {
        self.scroll = self.display_rows().len();
        self.nav_anchor = None;
    }

    pub fn scroll_left_by(&mut self, n: usize) {
        self.scroll_x = self.scroll_x.saturating_sub(n);
    }

    pub fn scroll_right_by(&mut self, n: usize) {
        let max = self.longest_line_chars();
        self.scroll_x = (self.scroll_x + n).min(max);
    }

    /// Indices into `rows` where each contiguous change hunk begins (an
    /// Added / Removed / Replaced row preceded by either start-of-file or
    /// an Equal row). Drives Next / Prev change navigation in the diff
    /// view and the "jump to first change on open" behaviour the Source
    /// Control panel relies on.
    pub fn hunk_starts(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut in_hunk = false;
        // Navigation follows the VIEW: with ignore-whitespace on, `›` should
        // skip the hunks the user cannot see. Staging is unaffected — it reads
        // `self.rows` directly.
        for (i, r) in self.display_rows().iter().enumerate() {
            let is_change = !matches!(r, DiffRow::Equal { .. });
            if is_change && !in_hunk {
                out.push(i);
                in_hunk = true;
            } else if !is_change {
                in_hunk = false;
            }
        }
        out
    }

    /// First-row index of the first change hunk, or `None` when the two
    /// sides are identical.
    pub fn first_change_row(&self) -> Option<usize> {
        self.hunk_starts().into_iter().next()
    }

    /// First-row index of the next hunk strictly past `current`, or
    /// `None` when `current` is already in/past the last hunk.
    pub fn next_change_row(&self, current: usize) -> Option<usize> {
        self.hunk_starts().into_iter().find(|&s| s > current)
    }

    /// First-row index of the hunk that starts strictly before `current`,
    /// or `None` when `current` is already at/before the first hunk.
    pub fn prev_change_row(&self, current: usize) -> Option<usize> {
        self.hunk_starts().into_iter().rev().find(|&s| s < current)
    }

    /// Like `next_change_row`, but wraps around to the first hunk when
    /// `current` is at/past the last one. Used by the diff-pane ›
    /// arrow and F7 so a user reading bottom-to-top can keep clicking
    /// the same arrow to cycle through every hunk. Returns `None` only
    /// when the diff has no change rows at all.
    pub fn next_change_row_wrap(&self, current: usize) -> Option<usize> {
        let starts = self.hunk_starts();
        if starts.is_empty() {
            return None;
        }
        starts
            .iter()
            .find(|&&s| s > current)
            .copied()
            .or_else(|| starts.first().copied())
    }

    /// Mirror of `next_change_row_wrap` going the other way: when
    /// `current` sits at/before the first hunk, the next call wraps to
    /// the last hunk instead of stalling.
    pub fn prev_change_row_wrap(&self, current: usize) -> Option<usize> {
        let starts = self.hunk_starts();
        if starts.is_empty() {
            return None;
        }
        starts
            .iter()
            .rev()
            .find(|&&s| s < current)
            .copied()
            .or_else(|| starts.last().copied())
    }

    /// Park `scroll` two rows above `target` so the change row lands with
    /// a slice of context above it, the way users read diffs.
    pub fn scroll_to_row(&mut self, target: usize) {
        self.scroll = target.saturating_sub(2);
    }

    /// Row to anchor the next hunk-to-hunk jump on. Prefers `nav_anchor`
    /// (the row the previous jump landed on), which is immune to the
    /// `render_diff` scroll clamp. Falls back to the row currently sitting
    /// two below the top of the viewport (the hunk `scroll_to_row` parks in
    /// view) when no jump is in flight, e.g. right after the diff opens or
    /// after a manual scroll cleared the anchor.
    fn jump_anchor(&self) -> usize {
        self.nav_anchor
            .unwrap_or_else(|| self.scroll.saturating_add(2))
    }

    /// Scroll to the next change hunk, wrapping from the last hunk back to
    /// the first. Tracks the landed row in `nav_anchor` so repeated forward
    /// jumps keep advancing even after the renderer clamps `scroll`. The
    /// shared backend for the diff-pane › arrow and the F7 keybinding.
    pub fn jump_next_change(&mut self) {
        if let Some(row) = self.next_change_row_wrap(self.jump_anchor()) {
            if self.is_editing_right() {
                self.clear_selection();
            }
            self.scroll_to_row(row);
            self.nav_anchor = Some(row);
        }
    }

    /// Mirror of `jump_next_change`: previous hunk, wrapping from the first
    /// back to the last. Backs the ‹ arrow and Shift+F7.
    pub fn jump_prev_change(&mut self) {
        if let Some(row) = self.prev_change_row_wrap(self.jump_anchor()) {
            if self.is_editing_right() {
                self.clear_selection();
            }
            self.scroll_to_row(row);
            self.nav_anchor = Some(row);
        }
    }

    /// The row hunk actions (stage / unstage / revert) anchor on: the most
    /// recent click or hunk jump (both set `nav_anchor`, so the newer one
    /// wins), else the top of the viewport — `hunk_range_at`'s fall-forward
    /// then lands on the first visible hunk. A manual scroll clears the
    /// anchor, so the action always targets something the user has seen:
    /// a stale off-screen caret must never pick the hunk `R` destroys.
    pub fn action_row(&self) -> usize {
        self.nav_anchor.unwrap_or(self.scroll)
    }

    /// The rows the VIEW should paint and navigate: the whitespace-realigned
    /// diff when the toggle is on (#1014), the real diff otherwise. Staging
    /// and hunk patches always read [`Self::rows`] (mapping display rows back
    /// through their source line indices), so git patches stay byte-exact.
    pub fn display_rows(&self) -> &[DiffRow] {
        self.display_rows.as_deref().unwrap_or(&self.rows)
    }

    /// True when `right_idx` is an added or replaced line in the real
    /// un-normalised diff (`Self::rows`), independent of how `display_rows`
    /// realigns or classifies it (#1014).
    pub fn right_line_is_real_change(&self, display_row: usize, right_idx: usize) -> bool {
        let i = self
            .right_to_raw
            .get(right_idx)
            .copied()
            .unwrap_or(display_row);
        matches!(
            self.rows.get(i),
            Some(DiffRow::Added { .. } | DiffRow::Replaced { .. })
        )
    }

    /// Colour each side's code by its language (#2020), starting the pass if
    /// none has run for this text and theme and waiting up to `wait` (`None`:
    /// however long it takes) for it. A side takes its own path's language.
    /// A side whose path is only a label takes the other side's: the left of
    /// a Source Control diff is `foo.rs (HEAD)`, and a deleted file's right
    /// is `/dev/null`. A real file with no grammar stays plain, even beside
    /// one that has one.
    pub fn colour_syntax(&mut self, wait: Option<std::time::Duration>) {
        let (left_path, right_path) = (&self.left_path, &self.right_path);
        let left_is_label = !self.left_is_real_file;
        let right_is_label =
            right_path.as_os_str().is_empty() || right_path == Path::new("/dev/null");
        let langs = || {
            let left = crate::highlight::lang_for_path(left_path);
            let right = crate::highlight::lang_for_path(right_path);
            (
                if left_is_label { left.or(right) } else { left },
                if right_is_label {
                    right.or(left)
                } else {
                    right
                },
            )
        };
        self.syntax
            .ensure(&self.left_lines, &self.right_lines, langs, wait);
    }

    /// Take over the reader's view state from the version of this diff being
    /// replaced (#471): the whitespace mode, the viewport (clamped to the new
    /// row count), the horizontal pan, the hunk-navigation anchor (only while
    /// the rows are unchanged) and the find needle. A rebuild must read as "the rows updated under
    /// me", never as "the tab reopened at the first hunk".
    pub fn carry_view_from(&mut self, old: &DiffData) {
        self.carry_view_with_budget(old, DIFF_DEADLINE);
    }

    fn carry_view_with_budget(&mut self, old: &DiffData, budget: std::time::Duration) {
        self.set_whitespace_with_budget(old.ws_mode, budget);
        self.scroll = old.scroll.min(self.display_rows().len().saturating_sub(1));
        self.scroll_x = old.scroll_x;
        // The hunk-navigation anchor survives only while the rows are the
        // same rows: it is the sole input to `action_row`, which `S`, `U`
        // and `R` read, and a row index over REBUILT rows names whatever now
        // sits there -- `hunk_range_at` would even walk forward from a row
        // that became Equal to the next change, so `R` could destroy a hunk
        // the reader never selected. Dropping it falls back to `scroll`,
        // which is what a manual scroll already does.
        self.nav_anchor = old.nav_anchor.filter(|&row| {
            row < self.display_rows().len()
                && self.rows == old.rows
                && self.display_rows() == old.display_rows()
        });
        // The needle and its options survive; the active match is recomputed
        // against the new rows rather than carried, since it names a row and
        // a span of the old ones. Done here, not only by the app, so a view
        // rebuilt in a background tab or split keeps its band; the app's own
        // `diff_find_apply` still runs for the active tab, which additionally
        // owes the find bar a count, an index and a scroll.
        let active = old
            .find
            .needle
            .as_deref()
            .and_then(|needle| self.find_matches(needle, old.find.opts).first().copied());
        self.find = DiffFindState {
            needle: old.find.needle.clone(),
            opts: old.find.opts,
            active,
        };
        self.left_is_git_head = old.left_is_git_head;
        self.left_is_real_file = old.left_is_real_file;
        // The lens survives, its MAP does not (#349): the map is keyed on
        // line indices the rebuilt rows have renumbered, so carrying it
        // would credit whatever now sits at those lines. The app reloads it
        // against the new right side; until it does, the lens is on with
        // nothing claimed, which reads as unrecorded rather than as wrong.
        self.group_by_seat = old.group_by_seat;
        // A side whose lines did not change keeps its colours while the
        // pass for the other side runs, rather than flashing plain.
        self.syntax.carry_from(
            &old.syntax,
            self.left_lines == old.left_lines,
            self.right_lines == old.right_lines,
        );
        // `source` is not carried here: the rebuild set it before stamping
        // the sides, since which sides are files depends on it.
    }

    /// `(mtime, len)` of a real file, or `None` when it cannot be stat'ed.
    fn stamp_of(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Record the on-disk stamps of whichever sides are files: the right
    /// side for every source but a git command, the left side only when it
    /// is a real file. Called by the openers and after every rebuild so the
    /// next `sides_moved_on_disk` compares against what is on screen.
    pub fn stamp_sides(&mut self) {
        let right_is_file = !matches!(
            self.source,
            DiffSource::Static | DiffSource::GitCommand { .. }
        );
        self.right_stamp = right_is_file
            .then(|| Self::stamp_of(&self.right_path))
            .flatten();
        self.left_stamp = self
            .left_is_real_file
            .then(|| Self::stamp_of(&self.left_path))
            .flatten();
    }

    /// True when a file-backed side's stamp no longer matches the one taken
    /// at the last build: something rewrote it. A side that was never
    /// stamped but exists now counts as moved, so the first refresh after an
    /// opener that forgot to stamp self-corrects. A side whose file is gone
    /// does not count: there is nothing to rebuild from, and the reader
    /// keeps the last good view.
    pub fn sides_moved_on_disk(&self) -> bool {
        let right_is_file = !matches!(
            self.source,
            DiffSource::Static | DiffSource::GitCommand { .. }
        );
        let moved = |stamp: Option<(std::time::SystemTime, u64)>, path: &std::path::Path| {
            match Self::stamp_of(path) {
                Some(now) => stamp != Some(now),
                None => false,
            }
        };
        (right_is_file && moved(self.right_stamp, &self.right_path))
            || (self.left_is_real_file && moved(self.left_stamp, &self.left_path))
    }

    /// True when a rebuild produced exactly what the reader already has:
    /// the same line texts, rows, and BYTE facts on both sides. The byte
    /// facts matter because they feed things the lines do not show -- the
    /// "bytes differ, lines equal" banner, and the `\r` / `\ No newline at
    /// end of file` handling in the hunk patches stage and revert send to
    /// git. A rewrite that only adds a final newline changes no line text,
    /// and skipping it would leave a patch built from bytes no longer on
    /// disk. Used to skip a redraw-and-reset when nothing at all changed.
    pub fn same_content_as(&self, other: &DiffData) -> bool {
        self.left_lines == other.left_lines
            && self.right_lines == other.right_lines
            && self.rows == other.rows
            && self.unified == other.unified
            && self.left_crlf == other.left_crlf
            && self.right_crlf == other.right_crlf
            && self.left_no_final_nl == other.left_no_final_nl
            && self.right_no_final_nl == other.right_no_final_nl
            && self.bytes_differ_but_lines_equal == other.bytes_differ_but_lines_equal
    }

    /// Whether this view still shows `left` and `right` line for line, line
    /// endings and final newlines included. A hunk action reads both texts
    /// again before it writes the index, and rows drawn from older text
    /// would name other lines than the reader picked (#1090).
    pub fn shows(&self, left: &str, right: &str) -> bool {
        let side = |lines: &[String], crlf: &[bool], no_final_nl: bool, text: &str| {
            text.lines().eq(lines.iter().map(String::as_str))
                && text
                    .split('\n')
                    .take(lines.len())
                    .map(|l| l.ends_with('\r'))
                    .eq(crlf.iter().copied())
                && (!text.is_empty() && !text.ends_with('\n')) == no_final_nl
        };
        side(
            &self.left_lines,
            &self.left_crlf,
            self.left_no_final_nl,
            left,
        ) && side(
            &self.right_lines,
            &self.right_crlf,
            self.right_no_final_nl,
            right,
        )
    }

    fn match_source_key(&self, m: DiffMatch) -> Option<(DiffSide, usize, usize, usize)> {
        let row = self.display_rows().get(m.row)?;
        let line_idx = match (m.side, row) {
            (
                DiffSide::Left,
                DiffRow::Equal { left, .. }
                | DiffRow::Removed { left }
                | DiffRow::Replaced { left, .. },
            ) => *left,
            (
                DiffSide::Right,
                DiffRow::Equal { right, .. }
                | DiffRow::Added { right }
                | DiffRow::Replaced { right, .. },
            ) => *right,
            _ => return None,
        };
        Some((m.side, line_idx, m.col_chars, m.len_chars))
    }

    /// Zero-based index of `self.find.active` in `find_matches`, if present.
    pub fn active_find_index(&self) -> Option<usize> {
        let active = self.find.active?;
        let needle = self.find.needle.as_deref()?;
        self.find_matches(needle, self.find.opts)
            .iter()
            .position(|&m| m == active)
    }

    /// Switch whitespace mode, recomputing the display alignment (#1014).
    /// [`Self::rows`] is never touched, so staging stays byte-exact.
    pub fn set_whitespace_mode(&mut self, mode: DiffWhitespace) {
        self.set_whitespace_with_budget(mode, DIFF_DEADLINE);
    }

    fn set_whitespace_with_budget(&mut self, mode: DiffWhitespace, budget: std::time::Duration) {
        let prev_active_key = self.find.active.and_then(|m| self.match_source_key(m));
        self.ws_mode = mode;
        self.display_rows = Self::normalised_rows(
            &self.rows,
            &self.left_lines,
            &self.right_lines,
            mode,
            self.unified,
            self.right_path.as_os_str().is_empty(),
            budget,
        );
        let len = self.display_rows().len();
        self.right_to_raw.clear();
        if self.display_rows.is_some() {
            self.right_to_raw.extend(
                self.rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, row)| row_has_right(row).then_some(i)),
            );
            debug_assert_eq!(self.right_to_raw.len(), self.right_lines.len());
        }
        self.scroll = self.scroll.min(len.saturating_sub(1));
        self.nav_anchor = None;
        self.selection = None;
        if let Some(needle) = self.find.needle.clone() {
            let hits = self.find_matches(&needle, self.find.opts);
            self.find.active = prev_active_key
                .and_then(|key| {
                    hits.iter()
                        .copied()
                        .find(|&h| self.match_source_key(h) == Some(key))
                })
                .or_else(|| hits.first().copied());
        }
    }

    /// Who typed each ADDED line of this diff, newest-seat-first counts
    /// (#349): the summary the group-by-seat lens puts in the header, and
    /// the answer to "which part of this change is the agent's". Only rows
    /// the diff calls added or replaced count, since an unchanged line's
    /// seat describes work this change did not do. Lines with no record
    /// are counted under `None`.
    pub fn added_lines_by_seat(&self) -> Vec<(Option<crate::provenance::Seat>, usize)> {
        // The REAL rows, like staging: the whitespace lens reclassifies a
        // changed line as Equal, and a line this change wrote should not
        // drop out of the tally because of how the view is currently read.
        let mut counts: std::collections::BTreeMap<Option<crate::provenance::Seat>, usize> =
            std::collections::BTreeMap::new();
        for row in &self.rows {
            let right = match row {
                DiffRow::Added { right } | DiffRow::Replaced { right, .. } => *right,
                // An unchanged or removed line's seat describes work this
                // change did not do; a removed line has no right side at all.
                DiffRow::Equal { .. } | DiffRow::Removed { .. } => continue,
            };
            *counts.entry(self.seats.seat(right).cloned()).or_default() += 1;
        }
        // Named seats first, in the enum's own order, and the unrecorded
        // bucket last: it is the one entry that is not a claim about anyone.
        let mut out: Vec<_> = counts.into_iter().collect();
        out.sort_by(|a, b| a.0.is_none().cmp(&b.0.is_none()).then(a.0.cmp(&b.0)));
        out
    }

    /// The group-by-seat lens's header text (#349): who wrote the lines
    /// this change adds, as `you 3 \u{2022} agent (pane 2) 1`, with anything
    /// unattributed named `unrecorded` rather than left out.
    pub fn seat_summary(&self) -> String {
        let tally = self.added_lines_by_seat();
        if tally.is_empty() {
            // A change that only removes lines has no authorship to report.
            // Named, like the unrecorded bucket, rather than left empty: the
            // header and the status line both read "by seat: <this>".
            return String::from("no added lines");
        }
        tally
            .into_iter()
            .map(|(seat, n)| match seat {
                Some(s) => format!("{} {n}", s.label()),
                // Named, not omitted: a change croft did not watch being
                // written must read as unrecorded rather than as nothing.
                None => format!("unrecorded {n}"),
            })
            .collect::<Vec<_>>()
            .join(" \u{2022} ")
    }

    /// Recompute the display row alignment under `mode` (#1014) so wrapping
    /// existing code in a new block (an added/removed line plus re-indented
    /// lines) collapses the re-indented lines to `Equal` instead of showing
    /// every shifted line as changed.
    ///
    /// - Two-sided file diffs run [`build_diff_rows_within`] over the
    ///   whitespace-normalised line keys, then reuse the resulting line-index
    ///   alignment against the original `left` / `right` lines.
    /// - Multi-file `git diff` text views (`right_path_empty`) realign each
    ///   contiguous non-`Equal` change run independently so `diff --git` and
    ///   `@@` headers stay pinned as boundaries.
    /// - Unified deletion views have no right side and keep `self.rows`.
    fn normalised_rows(
        rows: &[DiffRow],
        left: &[String],
        right: &[String],
        mode: DiffWhitespace,
        unified: bool,
        right_path_empty: bool,
        budget: std::time::Duration,
    ) -> Option<Vec<DiffRow>> {
        if mode == DiffWhitespace::Off || unified {
            return None;
        }
        if !right_path_empty {
            let left_keys: Vec<_> = left.iter().map(|l| mode.key(l)).collect();
            let right_keys: Vec<_> = right.iter().map(|r| mode.key(r)).collect();
            let (realigned, _) = build_diff_rows_within(&left_keys, &right_keys, budget);
            return Some(realigned);
        }
        // All hunks share one deadline. A large series of tiny patches
        // cannot buy another 500 ms for each change run.
        let started = std::time::Instant::now();
        let mut out = Vec::with_capacity(rows.len());
        let mut i = 0;
        while i < rows.len() {
            if matches!(rows[i], DiffRow::Equal { .. }) {
                out.push(rows[i]);
                i += 1;
                continue;
            }
            let mut ls = Vec::new();
            let mut rs = Vec::new();
            while i < rows.len() && !matches!(rows[i], DiffRow::Equal { .. }) {
                match rows[i] {
                    DiffRow::Removed { left: l } => ls.push(l),
                    DiffRow::Added { right: r } => rs.push(r),
                    DiffRow::Replaced { left: l, right: r } => {
                        ls.push(l);
                        rs.push(r);
                    }
                    DiffRow::Equal { .. } => unreachable!(),
                }
                i += 1;
            }
            let l_keys: Vec<_> = ls.iter().map(|&idx| mode.key(&left[idx])).collect();
            let r_keys: Vec<_> = rs.iter().map(|&idx| mode.key(&right[idx])).collect();
            let budget = budget.saturating_sub(started.elapsed());
            let (sub, _) = build_diff_rows_within(&l_keys, &r_keys, budget);
            for row in sub {
                out.push(match row {
                    DiffRow::Equal { left: l, right: r } => DiffRow::Equal {
                        left: ls[l],
                        right: rs[r],
                    },
                    DiffRow::Removed { left: l } => DiffRow::Removed { left: ls[l] },
                    DiffRow::Added { right: r } => DiffRow::Added { right: rs[r] },
                    DiffRow::Replaced { left: l, right: r } => DiffRow::Replaced {
                        left: ls[l],
                        right: rs[r],
                    },
                });
            }
        }
        Some(out)
    }

    /// Map a display row index (into [`Self::display_rows`]) back to the
    /// corresponding row index in [`Self::rows`] via the source line indices
    /// it displays (#1014).
    fn real_row_for_display(&self, display_row: usize) -> Option<usize> {
        let Some(disp) = self.display_rows.as_deref() else {
            return (!self.rows.is_empty()).then(|| display_row.min(self.rows.len() - 1));
        };
        if disp.is_empty() || self.rows.is_empty() {
            return None;
        }
        match disp[display_row.min(disp.len() - 1)] {
            DiffRow::Equal { right, .. }
            | DiffRow::Added { right }
            | DiffRow::Replaced { right, .. } => self.right_to_raw.get(right).copied(),
            DiffRow::Removed { left } => self.rows.iter().position(|r| {
                matches!(
                    *r,
                    DiffRow::Equal { left: ll, .. }
                        | DiffRow::Removed { left: ll }
                        | DiffRow::Replaced { left: ll, .. }
                        if ll == left
                )
            }),
        }
    }

    /// Source Control stages raw rows. Both sides of the selected display
    /// span must describe one contiguous span of those same lines. Decline
    /// a partial replacement if its other half moved outside the selection.
    pub(crate) fn raw_selection(
        &self,
        lo: usize,
        hi: usize,
    ) -> Result<Option<(usize, usize)>, String> {
        let Some(display) = &self.display_rows else {
            let end = hi.min(self.rows.len().saturating_sub(1));
            return Ok((lo..=end)
                .any(|i| {
                    self.rows
                        .get(i)
                        .is_some_and(|r| !matches!(r, DiffRow::Equal { .. }))
                })
                .then_some((lo, end)));
        };
        let Some(selected) = display.get(lo..=hi.min(display.len().saturating_sub(1))) else {
            return Ok(None);
        };
        // Each side is in increasing source order even when the columns
        // align differently. Count source lines through each endpoint.
        let counts = |rows: &[DiffRow]| {
            let left = rows
                .iter()
                .filter(|r| !matches!(r, DiffRow::Added { .. }))
                .count();
            let right = rows.iter().filter(|r| row_has_right(r)).count();
            (left, right)
        };
        let (l, r) = counts(&display[..lo]);
        let (nl, nr) = counts(selected);
        let ls = l..l + nl;
        let rs = r..r + nr;
        let mut gap = false;
        let mut first = None;
        let mut last = 0;
        for (i, row) in self.rows.iter().enumerate() {
            let picked = match *row {
                DiffRow::Added { right } => rs.contains(&right),
                DiffRow::Removed { left } => ls.contains(&left),
                DiffRow::Equal { left, right } | DiffRow::Replaced { left, right } => {
                    if ls.contains(&left) != rs.contains(&right) {
                        return Err(
                            "Turn off Ignore Whitespace to pick part of a realigned change".into(),
                        );
                    }
                    ls.contains(&left)
                }
            };
            if matches!(row, DiffRow::Equal { .. }) {
                continue;
            }
            if picked {
                if gap {
                    return Err("Turn off Ignore Whitespace to pick disjoint changes".into());
                }
                first.get_or_insert(i);
                last = i;
            } else if first.is_some() {
                gap = true;
            }
        }
        Ok(first.map(|start| (start, last)))
    }

    /// Inclusive row range of the contiguous change hunk containing
    /// `row` (a display row index, mapped back to [`Self::rows`] when
    /// ignore-whitespace realigned the view, #1014). A `row` sitting on
    /// context falls forward to the next hunk, the same forgiving anchor
    /// Next Change uses. `None` when no change hunk exists at or after `row`.
    pub fn hunk_range_at(&self, row: usize) -> Option<(usize, usize)> {
        let anchor = self.real_row_for_display(row)?;
        // Normalizing repeated lines can change which copy Myers matches.
        // If the displayed removal/addition maps to unchanged source,
        // falling forward would stage (or revert) an unrelated hunk.
        if self
            .display_rows()
            .get(row)
            .is_some_and(|r| !matches!(r, DiffRow::Equal { .. }))
            && matches!(self.rows[anchor], DiffRow::Equal { .. })
        {
            return None;
        }
        let is_change = |i: usize| !matches!(self.rows.get(i), Some(DiffRow::Equal { .. }) | None);
        let start = if is_change(anchor) {
            anchor
        } else {
            (anchor..self.rows.len()).find(|&i| is_change(i))?
        };
        let mut s = start;
        while s > 0 && is_change(s - 1) {
            s -= 1;
        }
        let mut e = start;
        while e + 1 < self.rows.len() && is_change(e + 1) {
            e += 1;
        }
        Some((s, e))
    }

    /// A minimal unified diff containing only the hunk at `range` plus up
    /// to three lines of surrounding context, in the exact shape
    /// `git apply` accepts on stdin (`--- a/rel`, `+++ b/rel`, one `@@`
    /// header). Because `git apply` verifies a hunk against its context
    /// (with offset search), the same patch stages (`--cached`), unstages
    /// (`--cached -R`) or reverts (`-R`) that one hunk.
    pub fn hunk_patch(&self, rel_path: &str, range: (usize, usize)) -> String {
        const CTX: usize = 3;
        let (hs, he) = range;
        let s = hs.saturating_sub(CTX).max(
            // Context must not swallow a neighbouring hunk: back up only
            // across Equal rows.
            (0..hs)
                .rev()
                .take(CTX)
                .take_while(|&i| matches!(self.rows.get(i), Some(DiffRow::Equal { .. })))
                .last()
                .unwrap_or(hs),
        );
        let e = {
            let mut e = he;
            for i in he + 1..self.rows.len() {
                if i > he + CTX || !matches!(self.rows.get(i), Some(DiffRow::Equal { .. })) {
                    break;
                }
                e = i;
            }
            e
        };
        let mut old_start: Option<usize> = None;
        let mut new_start: Option<usize> = None;
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut body: Vec<String> = Vec::new();
        // The display lines were `str::lines()`-cleaned; restore each line's
        // `\r` so the patch byte-matches a CRLF file, and mark a missing
        // final newline the way git spells it — otherwise `git apply`
        // rejects every hunk that reaches the end of such a file.
        const NO_NL: &str = "\\ No newline at end of file";
        let left_line = |sig: char, i: usize| {
            let cr = if self.left_crlf.get(i).copied().unwrap_or(false) {
                "\r"
            } else {
                ""
            };
            format!("{sig}{}{cr}", self.left_lines[i])
        };
        let right_line = |sig: char, i: usize| {
            let cr = if self.right_crlf.get(i).copied().unwrap_or(false) {
                "\r"
            } else {
                ""
            };
            format!("{sig}{}{cr}", self.right_lines[i])
        };
        let left_last = |i: usize| i + 1 == self.left_lines.len() && self.left_no_final_nl;
        let right_last = |i: usize| i + 1 == self.right_lines.len() && self.right_no_final_nl;
        // Within a change run, emit every `-` line before the `+` lines so
        // Replaced pairs read as a canonical delete-then-insert block.
        let mut minus: Vec<String> = Vec::new();
        let mut plus: Vec<String> = Vec::new();
        for i in s..=e {
            match self.rows[i] {
                DiffRow::Equal { left, right } => {
                    body.append(&mut minus);
                    body.append(&mut plus);
                    old_start.get_or_insert(left + 1);
                    new_start.get_or_insert(right + 1);
                    old_count += 1;
                    new_count += 1;
                    body.push(left_line(' ', left));
                    // Both sides end unterminated here: the build turns a
                    // line only one side leaves open into a change.
                    if left_last(left) && right_last(right) {
                        body.push(NO_NL.into());
                    }
                }
                DiffRow::Removed { left } => {
                    old_start.get_or_insert(left + 1);
                    old_count += 1;
                    minus.push(left_line('-', left));
                    if left_last(left) {
                        minus.push(NO_NL.into());
                    }
                }
                DiffRow::Added { right } => {
                    new_start.get_or_insert(right + 1);
                    new_count += 1;
                    plus.push(right_line('+', right));
                    if right_last(right) {
                        plus.push(NO_NL.into());
                    }
                }
                DiffRow::Replaced { left, right } => {
                    old_start.get_or_insert(left + 1);
                    new_start.get_or_insert(right + 1);
                    old_count += 1;
                    new_count += 1;
                    minus.push(left_line('-', left));
                    if left_last(left) {
                        minus.push(NO_NL.into());
                    }
                    plus.push(right_line('+', right));
                    if right_last(right) {
                        plus.push(NO_NL.into());
                    }
                }
            }
        }
        body.append(&mut minus);
        body.append(&mut plus);
        // A side with zero lines names the line BEFORE the change in its
        // `@@` field (`-N,0` / `+N,0`), per the unified-diff format. That
        // only happens with no context at all (edits touching an empty
        // side), so derive it from the other side's insertion point.
        let old_start = old_start.unwrap_or_else(|| {
            (e + 1..self.rows.len())
                .find_map(|i| match self.rows.get(i) {
                    Some(DiffRow::Equal { left, .. })
                    | Some(DiffRow::Removed { left })
                    | Some(DiffRow::Replaced { left, .. }) => Some(*left),
                    _ => None,
                })
                .unwrap_or(self.left_lines.len())
        });
        let new_start = new_start.unwrap_or_else(|| {
            (e + 1..self.rows.len())
                .find_map(|i| match self.rows.get(i) {
                    Some(DiffRow::Equal { right, .. })
                    | Some(DiffRow::Added { right })
                    | Some(DiffRow::Replaced { right, .. }) => Some(*right),
                    _ => None,
                })
                .unwrap_or(self.right_lines.len())
        });
        format!(
            "--- a/{rel_path}\n+++ b/{rel_path}\n@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{}\n",
            body.join("\n")
        )
    }
}

fn row_has_right(row: &DiffRow) -> bool {
    matches!(
        row,
        DiffRow::Equal { .. } | DiffRow::Added { .. } | DiffRow::Replaced { .. }
    )
}

/// New-file start line from a `@@ -a,b +c,d @@` header, i.e. the `c`.
fn parse_hunk_new_start(text: &str) -> Option<usize> {
    let plus = text.find('+')?;
    let after = &text[plus + 1..];
    let end = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    after[..end].parse().ok()
}

/// The new-side path from a `diff --git a/<old> b/<new>` header line.
///
/// git quotes a path holding non-ASCII or special bytes (`"b/\303\244.txt"`
/// under the default `core.quotepath`), and an unquoted path may itself
/// contain ` b/`, so the first ` b/` is only the answer when nothing better
/// is known: the common unrenamed case, `a/P b/P`, is split at its middle.
fn parse_diff_git_new_path(text: &str) -> Option<String> {
    let rest = text.strip_prefix("diff --git ")?;
    if rest.ends_with('"') {
        // The new side is the last quoted token; its opening quote is the
        // last `"` not escaped and not the final one.
        let bytes = rest.as_bytes();
        let open = (0..rest.len() - 1).rev().find(|&i| {
            bytes[i] == b'"'
                && bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 0
                && (i == 0 || bytes[i - 1] == b' ')
        })?;
        let path = crate::git::unquote_porcelain_path(&rest[open..]);
        return path.strip_prefix("b/").map(str::to_string);
    }
    if let Some(p) = rest.strip_prefix("a/")
        && p.len() >= 3
        && (p.len() - 3) % 2 == 0
    {
        let n = (p.len() - 3) / 2;
        // `get` rather than indexing: either end of the window can fall
        // inside a multi-byte character of a renamed path (#1166).
        if p.get(n..n + 3) == Some(" b/") && p[..n] == p[n + 3..] {
            return Some(p[n + 3..].to_string());
        }
    }
    let idx = rest.find(" b/")?;
    Some(rest[idx + 3..].to_string())
}

#[cfg(test)]
mod seat_group_tests {
    use super::*;
    use crate::provenance::Seat;

    fn head_diff(left: &[&str], right: &[&str]) -> DiffData {
        let mut d = DiffData::build(
            PathBuf::from("f.txt (HEAD)"),
            PathBuf::from("f.txt"),
            left.iter().map(|s| (*s).to_string()).collect(),
            right.iter().map(|s| (*s).to_string()).collect(),
        );
        d.left_is_git_head = true;
        d
    }

    /// The seat lens paints bars on seated added lines only (ignoring unchanged
    /// and unrecorded lines), and agrees with the tally under `DiffWhitespace::All` (#349).
    #[test]
    fn seat_lens_paints_bars_on_added_lines_and_agrees_with_whitespace_lens() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::widgets::Widget as _;

        let bar_count = |e: &mut crate::widgets::editor::Editor, height: u16| {
            let area = Rect {
                x: 0,
                y: 0,
                width: 80,
                height,
            };
            let mut buf = Buffer::empty(area);
            e.render(area, &mut buf);
            (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .filter(|&(x, y)| buf[(x, y)].symbol() == "\u{258e}")
                .count()
        };

        let mut e = crate::widgets::editor::Editor::new();
        let mut d = head_diff(&["kept"], &["kept", "mine", "nobody's"]);
        // Line 0 is unchanged AND has a seat: must never wear a bar.
        d.seats.record(0..1, Seat::Navigator);
        d.seats.record(1..2, Seat::Me);
        e.diff = Some(d);
        assert_eq!(bar_count(&mut e, 10), 0, "off, the lens paints nothing");
        e.diff.as_mut().unwrap().group_by_seat = true;
        assert_eq!(
            bar_count(&mut e, 10),
            1,
            "exactly the one added line with a seat wears a bar"
        );

        // Under the whitespace lens, a re-indented line still counts and wears its bar.
        let mut ws = head_diff(&["  x"], &["    x"]);
        ws.seats.record(0..1, Seat::Me);
        ws.set_whitespace_mode(DiffWhitespace::All);
        ws.group_by_seat = true;
        assert_eq!(
            ws.added_lines_by_seat(),
            vec![(Some(Seat::Me), 1)],
            "staging: the tally counts the re-indented line"
        );
        e.diff = Some(ws);
        assert_eq!(
            bar_count(&mut e, 6),
            1,
            "and the renderer paints a bar for it"
        );
    }

    /// Seat tallies and summaries credit added and replaced lines per seat,
    /// isolate unrecorded lines in their own bucket, and label deletion-only diffs (#349).
    #[test]
    fn seat_tally_and_summary_cover_mixed_unrecorded_replaced_and_deletion_only() {
        let mut mixed = head_diff(&["one"], &["one", "mine", "theirs", "nobody's"]);
        // Line 0 is unchanged: its seat describes work this change did not do.
        mixed.seats.record(0..1, Seat::Navigator);
        mixed.seats.record(1..2, Seat::Me);
        mixed
            .seats
            .record(2..3, Seat::Agent(String::from("pane 2")));
        assert_eq!(
            mixed.added_lines_by_seat(),
            vec![
                (Some(Seat::Me), 1),
                (Some(Seat::Agent(String::from("pane 2"))), 1),
                (None, 1),
            ]
        );
        assert_eq!(
            mixed.seat_summary(),
            "you 1 \u{2022} agent (pane 2) 1 \u{2022} unrecorded 1"
        );

        let unrecorded = head_diff(&["one"], &["one", "two", "three"]);
        assert_eq!(unrecorded.added_lines_by_seat(), vec![(None, 2)]);
        assert_eq!(
            head_diff(&["one"], &["one", "two"]).seat_summary(),
            "unrecorded 1"
        );

        let mut replaced = head_diff(&["one", "two"], &["one", "rewritten"]);
        replaced.seats.record(1..2, Seat::Me);
        assert_eq!(replaced.added_lines_by_seat(), vec![(Some(Seat::Me), 1)]);

        let deleted_only = head_diff(&["one", "two"], &["one"]);
        assert_eq!(deleted_only.seat_summary(), "no added lines");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- A huge change is diffed within a deadline (#1152) ----

    /// The issue's lockfile, `packages` entries long, before and after an
    /// `npm install` that rewrote every version and integrity line.
    fn lockfile_bump(packages: usize) -> (Vec<String>, Vec<String>) {
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for i in 0..packages {
            let hash = format!("{:040x}", i * 7919);
            let rev: String = hash.chars().rev().collect();
            for (side, version, hash) in [(&mut before, 0, &hash), (&mut after, 1, &rev)] {
                side.push(format!("    \"node_modules/pkg-{i}\": {{"));
                side.push(format!("      \"version\": \"1.{}.{version}\",", i % 7));
                side.push(format!("      \"integrity\": \"sha512-{hash}\""));
                side.push(String::from("    },"));
            }
        }
        (before, after)
    }

    /// Both texts as the rows walk them: every line of each side exactly
    /// once and in order, and an Equal row only pairs identical lines.
    fn assert_rows_rebuild(rows: &[DiffRow], left: &[String], right: &[String]) {
        let (mut l, mut r) = (0, 0);
        for row in rows {
            let (lo, ro) = match *row {
                DiffRow::Equal { left: a, right: b } => {
                    assert_eq!(left[a], right[b]);
                    (Some(a), Some(b))
                }
                DiffRow::Replaced { left: a, right: b } => (Some(a), Some(b)),
                DiffRow::Removed { left: a } => (Some(a), None),
                DiffRow::Added { right: b } => (None, Some(b)),
            };
            if let Some(a) = lo {
                assert_eq!(a, l, "left lines skipped or repeated");
                l += 1;
            }
            if let Some(b) = ro {
                assert_eq!(b, r, "right lines skipped or repeated");
                r += 1;
            }
        }
        assert_eq!((l, r), (left.len(), right.len()));
    }

    #[test]
    fn a_lockfile_sized_change_is_diffed_within_the_deadline() {
        let (before, after) = lockfile_bump(50_000);
        let started = std::time::Instant::now();
        let data = DiffData::build(
            PathBuf::from("package-lock.json (HEAD)"),
            PathBuf::from("package-lock.json"),
            before.clone(),
            after.clone(),
        );
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_secs(5),
            "200k lines, 100k changed: the diff took {took:?}"
        );
        assert!(data.coarse, "the header must say the diff stopped early");
        assert_rows_rebuild(&data.rows, &before, &after);
    }

    /// Small edits get an exact diff, while an exhausted budget falls back to a
    /// coarser diff that still reconstructs both sides losslessly (#1152).
    #[test]
    fn diff_budget_yields_exact_for_small_and_coarse_when_expired() {
        let (before, mut after) = lockfile_bump(500);
        after.clone_from(&before);
        after[1001] = String::from("      \"version\": \"9.9.9\",");
        let data = DiffData::build(
            PathBuf::from("a (HEAD)"),
            PathBuf::from("a"),
            before.clone(),
            after.clone(),
        );
        assert!(!data.coarse);
        let changed: Vec<_> = data
            .rows
            .iter()
            .filter(|r| !matches!(r, DiffRow::Equal { .. }))
            .collect();
        assert_eq!(
            changed,
            vec![&DiffRow::Replaced {
                left: 1001,
                right: 1001
            }]
        );
        assert_rows_rebuild(&data.rows, &before, &after);

        let (before, after) = lockfile_bump(2_000);
        let (rows, coarse) = build_diff_rows_within(&before, &after, std::time::Duration::ZERO);
        assert!(coarse);
        assert_rows_rebuild(&rows, &before, &after);
        let (exact, coarse) =
            build_diff_rows_within(&before, &after, std::time::Duration::from_secs(60));
        assert!(!coarse);
        assert_rows_rebuild(&exact, &before, &after);
        let equal = |rs: &[DiffRow]| {
            rs.iter()
                .filter(|r| matches!(r, DiffRow::Equal { .. }))
                .count()
        };
        assert!(equal(&exact) >= 4_000, "names and braces are unchanged");
        assert!(equal(&rows) <= equal(&exact));
    }

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    /// Horizontal and vertical scroll helpers clamp at zero and bounds, and
    /// `scroll_to_row` keeps two rows of context above the target.
    #[test]
    fn scroll_helpers_clamp_horizontally_vertically_and_with_context() {
        let mut d = DiffData::build(
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            lines(&["short", "medium length", "much-much-much-much-much-longer"]),
            lines(&["short", "medium length", "much-much-much-much-much-longer"]),
        );
        assert_eq!(d.scroll_x, 0);
        d.scroll_left_by(5);
        assert_eq!(d.scroll_x, 0, "saturating sub at 0");
        d.scroll_right_by(10);
        assert_eq!(d.scroll_x, 10);
        let longest = d.longest_line_chars();
        d.scroll_right_by(99_999);
        assert_eq!(d.scroll_x, longest, "right scroll clamps at longest line");
        d.scroll_left_by(longest);
        assert_eq!(d.scroll_x, 0);

        let mut d = DiffData::build(
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            lines(&["1", "2", "3", "4", "5"]),
            lines(&["1", "2", "X", "4", "5"]),
        );
        assert_eq!(d.scroll, 0);
        d.scroll_up_by(3);
        assert_eq!(d.scroll, 0);
        d.scroll_down_by(2);
        assert_eq!(d.scroll, 2);
        d.scroll_down_by(99);
        assert_eq!(d.scroll, d.rows.len(), "clamp at total rows");
        d.scroll_home();
        assert_eq!(d.scroll, 0);
        d.scroll_end();
        assert_eq!(d.scroll, d.rows.len());

        d.scroll_to_row(2);
        assert_eq!(d.scroll, 0, "row 2 with 2-row context lands scroll at 0");
        d.scroll_to_row(7);
        assert_eq!(d.scroll, 5);
    }

    /// `jump_target` resolves single-file right lines, multi-file git-text
    /// headers/hunks, removed rows with a real left file, and removed rows with
    /// a synthetic HEAD label falling back to the working right file.
    #[test]
    fn jump_target_resolves_paths_and_lines_across_diff_kinds() {
        let root = Path::new("/repo");

        let single = DiffData::build(
            PathBuf::from("/tmp/a.txt"),
            PathBuf::from("/tmp/b.txt"),
            lines(&["x", "y"]),
            lines(&["x", "Y"]),
        );
        let j = single.jump_target(1, root).unwrap();
        assert_eq!((j.path, j.line), (PathBuf::from("/tmp/b.txt"), 2));

        let raw = concat!(
            "diff --git a/src/foo.rs b/src/foo.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/foo.rs\n",
            "+++ b/src/foo.rs\n",
            "@@ -10,3 +10,4 @@ fn x() {\n",
            " keep1\n",
            "-old\n",
            "+new1\n",
            "+new2\n",
            " keep2\n",
        );
        let git_diff = DiffData::build_side_by_side_from_git_text(PathBuf::from("git diff"), raw);
        // Rows: 0 diff-header, 1 @@-header, 2 keep1(10), 3 old->new1(11), 4 +new2(12), 5 keep2(13).
        let added = git_diff.jump_target(4, root).unwrap();
        assert_eq!(
            (added.path, added.line),
            (PathBuf::from("/repo/src/foo.rs"), 12)
        );
        assert_eq!(git_diff.jump_target(2, root).unwrap().line, 10);
        assert_eq!(git_diff.jump_target(3, root).unwrap().line, 11);

        let mut real_left = DiffData::build(
            PathBuf::from("/tmp/a.txt"),
            PathBuf::from("/tmp/b.txt"),
            lines(&["keep", "gone"]),
            lines(&["keep"]),
        );
        real_left.left_is_real_file = true;
        let j = real_left.jump_target(1, root).unwrap();
        assert_eq!((j.path, j.line), (PathBuf::from("/tmp/a.txt"), 2));

        let head_label = DiffData::build(
            PathBuf::from("foo.txt (HEAD)"),
            PathBuf::from("/tmp/foo.txt"),
            lines(&["keep", "gone"]),
            lines(&["keep"]),
        );
        assert_eq!(
            head_label.jump_target(1, root).unwrap().path,
            PathBuf::from("/tmp/foo.txt"),
            "synthetic HEAD label resolves removed rows to the working right file"
        );
    }

    /// `first_change_row`, `hunk_starts`, `hunk_range_at`, and `action_row`
    /// locate contiguous change blocks and let hunk jumps override stale clicks.
    #[test]
    fn hunk_discovery_and_action_row_navigation() {
        let identical = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b"]),
            lines(&["a", "b"]),
        );
        assert_eq!(identical.first_change_row(), None);

        let d = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b", "c", "d", "e", "f"]),
            lines(&["a", "B", "c", "d", "E", "F"]),
        );
        assert_eq!(d.first_change_row(), Some(1));
        assert_eq!(d.hunk_starts(), vec![1, 4]);
        assert_eq!(d.hunk_range_at(1), Some((1, 1)));
        assert_eq!(d.hunk_range_at(4), Some((4, 5)));
        assert_eq!(d.hunk_range_at(5), Some((4, 5)));
        // Context rows fall forward to the next hunk.
        assert_eq!(d.hunk_range_at(2), Some((4, 5)));
        assert_eq!(d.hunk_range_at(0), Some((1, 1)));

        // Skipping multiple leading equals.
        let leading = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b", "c", "d"]),
            lines(&["a", "b", "X", "d"]),
        );
        assert_eq!(leading.first_change_row(), Some(2));

        // Clicking hunk 1 then jumping to hunk 2 moves `action_row` to hunk 2.
        let left: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
        let mut right = left.clone();
        right[1] = "LINE2".into();
        right[17] = "LINE18".into();
        let mut jump = DiffData::build(PathBuf::new(), PathBuf::new(), left, right);
        jump.start_selection(DiffSide::Right, 1, 0);
        assert_eq!(jump.action_row(), 1);
        jump.jump_next_change();
        assert_eq!(
            jump.action_row(),
            17,
            "the jump target must win over the stale click"
        );
    }

    /// Next/previous change-row helpers advance across hunks, wrap at ends when
    /// requested, and return `None` when the diff has no changes.
    #[test]
    fn next_and_prev_change_row_navigation_and_wrapping() {
        let d = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b", "c", "d", "e"]),
            lines(&["a", "B", "c", "d", "E"]),
        );
        assert_eq!(d.next_change_row(0), Some(1));
        assert_eq!(d.next_change_row(1), Some(4));
        assert_eq!(d.next_change_row(4), None);

        assert_eq!(d.prev_change_row(4), Some(1));
        assert_eq!(d.prev_change_row(1), None);
        assert_eq!(d.prev_change_row(0), None);

        assert_eq!(d.next_change_row_wrap(0), Some(1));
        assert_eq!(d.next_change_row_wrap(1), Some(4));
        assert_eq!(d.next_change_row_wrap(4), Some(1));
        assert_eq!(d.next_change_row_wrap(999), Some(1));

        assert_eq!(d.prev_change_row_wrap(4), Some(1));
        assert_eq!(d.prev_change_row_wrap(1), Some(4));
        assert_eq!(d.prev_change_row_wrap(0), Some(4));

        let same = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b", "c"]),
            lines(&["a", "b", "c"]),
        );
        assert_eq!(same.next_change_row_wrap(0), None);
        assert_eq!(same.prev_change_row_wrap(0), None);
    }

    fn git_apply(root: &Path, patch: &str, args: &[&str]) -> Result<(), String> {
        use std::io::Write;
        let mut child = crate::test_git::test_git_command()
            .args(["-C", root.to_str().unwrap(), "apply"])
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(patch.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    /// Stage a croft-built hunk patch with real `git apply` — the only
    /// oracle that matters for the patch shape.
    fn git_apply_check(root: &Path, patch: &str) -> Result<(), String> {
        git_apply(root, patch, &["--cached", "--check"])
    }

    fn git_repo_with(root: &Path, content: &str) {
        let run = |args: &[&str]| {
            let ok = crate::test_git::test_git_command()
                .args(["-C", root.to_str().unwrap()])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(root.join("f.txt"), content).unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
    }

    fn head_diff(root: &Path, head: &str, work: &str) -> DiffData {
        DiffData::build_with_byte_check(
            PathBuf::new(),
            root.join("f.txt"),
            head.lines().map(str::to_string).collect(),
            work.lines().map(str::to_string).collect(),
            Some(head),
            Some(work),
        )
    }

    fn staged_text(root: &Path) -> String {
        let out = crate::test_git::test_git_command()
            .args(["-C", root.to_str().unwrap(), "show", ":f.txt"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// `Leading` collapses reindentation while keeping real edits and trailing/
    /// internal whitespace changes; `All` collapses all whitespace; `Off`
    /// restores the real diff without ever mutating `d.rows` (#258).
    #[test]
    fn whitespace_modes_filter_display_rows_without_mutating_real_rows() {
        let changed = |rows: &[DiffRow]| {
            rows.iter()
                .filter(|r| !matches!(r, DiffRow::Equal { .. }))
                .count()
        };

        let head: Vec<String> = (0..20)
            .map(|i| {
                if i == 7 {
                    "let x = 1;".into()
                } else {
                    format!("line{i};")
                }
            })
            .collect();
        let work: Vec<String> = head
            .iter()
            .enumerate()
            .map(|(i, l)| {
                if i == 7 {
                    "    let x = 2;".to_string()
                } else {
                    format!("    {l}")
                }
            })
            .collect();
        let mut d = DiffData::build(PathBuf::from("HEAD"), PathBuf::from("f.rs"), head, work);
        assert_eq!(changed(&d.rows), 20, "every line differs byte-wise");
        d.set_whitespace_mode(DiffWhitespace::Leading);
        assert_eq!(changed(d.display_rows()), 1, "only the real edit survives");
        assert_eq!(changed(&d.rows), 20, "real rows stay untouched for staging");

        let mut d = DiffData::build(
            PathBuf::from("HEAD"),
            PathBuf::from("f.rs"),
            lines(&["let a = 1;", "let b  =  2;"]),
            lines(&["let a = 1;   ", "let b = 2;"]),
        );
        d.set_whitespace_mode(DiffWhitespace::Leading);
        assert_eq!(changed(d.display_rows()), 2);
        d.set_whitespace_mode(DiffWhitespace::All);
        assert_eq!(changed(d.display_rows()), 0);
        d.set_whitespace_mode(DiffWhitespace::Off);
        assert_eq!(changed(d.display_rows()), 2);
    }

    /// The hard requirement from #258: what reaches the index must not depend
    /// on the view. A hunk that is part whitespace-only and part real edit
    /// must stage byte-identically with the toggle on or off, and git must
    /// accept the patch.
    #[test]
    fn staging_is_byte_identical_with_ignore_whitespace_on_or_off() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let head = "fn main() {\nlet a = 1;\nlet b = 2;\nlet c = 3;\n}\n";
        // Body reindented (whitespace-only) AND `b` genuinely changed.
        let work = "fn main() {\n    let a = 1;\n    let b = 22;\n    let c = 3;\n}\n";
        git_repo_with(&root, head);
        std::fs::write(root.join("f.txt"), work).unwrap();

        let mut d = head_diff(&root, head, work);
        let range = d.hunk_range_at(0).expect("a change hunk exists");
        let patch_off = d.hunk_patch("f.txt", range);

        d.set_whitespace_mode(DiffWhitespace::All);
        let range_on = d.hunk_range_at(0).expect("the REAL hunk is still there");
        let patch_on = d.hunk_patch("f.txt", range_on);

        assert_eq!(
            patch_off, patch_on,
            "the staged patch must not depend on the view's whitespace mode"
        );
        if let Err(e) = git_apply_check(&root, &patch_on) {
            panic!("git apply rejected the patch:\n{patch_on}\n{e}");
        }
    }

    /// #1014: wrapping existing code in a new block (`class Prices:` + indenting
    /// every line below) shifts line indices by 1; under `Leading` and `All`,
    /// ignore-whitespace must realign over normalised keys so only the inserted
    /// wrapper line shows as changed while `self.rows` and hunk staging remain
    /// byte-exact.
    #[test]
    fn ignore_whitespace_realigns_code_wrapped_in_a_new_block() {
        let head = vec![
            "def v1(): return 1".to_string(),
            "def v2(): return 2".to_string(),
            "def v3(): return 3".to_string(),
            "def v4(): return 4".to_string(),
            "def v5(): return 5".to_string(),
        ];
        let mut work = vec!["class Prices:".to_string()];
        work.extend(head.iter().map(|l| format!("    {l}")));

        let mut d = DiffData::build(
            PathBuf::from("HEAD"),
            PathBuf::from("pricing.py"),
            head,
            work,
        );
        fn changed(rows: &[DiffRow]) -> Vec<&DiffRow> {
            rows.iter()
                .filter(|r| !matches!(r, DiffRow::Equal { .. }))
                .collect()
        }
        assert!(
            changed(&d.rows).len() >= 6,
            "raw diff marks wrapper plus every shifted/indented line"
        );

        for mode in [DiffWhitespace::Leading, DiffWhitespace::All] {
            d.set_whitespace_mode(mode);
            let vis = changed(d.display_rows());
            assert_eq!(
                vis,
                vec![&DiffRow::Added { right: 0 }],
                "{mode:?}: only `class Prices:` must show as changed, got {:?}",
                d.display_rows()
            );
            assert_eq!(d.display_rows().len(), 6);
            assert_eq!(d.total_rows(), 6);
            // Jumping from a re-aligned display row opens the right-side line shown there.
            let jump = d
                .jump_target(2, Path::new("/tmp"))
                .expect("jump target on re-aligned row");
            assert_eq!(
                jump.line, 3,
                "display row 2 shows right line index 2 (1-based 3)"
            );
            // Staging still reads the real diff hunk byte-for-byte.
            let range = d.hunk_range_at(0).expect("real hunk exists");
            assert_eq!(range, (0, d.rows.len() - 1));
        }

        // Turning it back off restores the raw diff and row count.
        d.set_whitespace_mode(DiffWhitespace::Off);
        assert_eq!(d.display_rows(), d.rows.as_slice());
    }

    #[test]
    fn ignore_whitespace_all_finds_real_changes_and_keeps_hunk_anchors_safe() {
        let mut d = DiffData::build(
            "HEAD".into(),
            "f.py".into(),
            lines(&["x+y", "keep", "before"]),
            lines(&["wrap", "  x + y", "keep", "after"]),
        );
        d.set_whitespace_mode(DiffWhitespace::All);
        assert_eq!(d.hunk_starts(), [0, 3]);
        assert_eq!(d.find_matches("x + y", SearchOpts::default())[0].row, 1);
        d.start_selection(DiffSide::Right, 1, 2);
        d.extend_selection_to(1, 7);
        assert_eq!(d.selection_text().as_deref(), Some("x + y"));
        assert_eq!(d.raw_selection(0, 1).unwrap(), Some((0, 1)));
        d.set_whitespace_mode(DiffWhitespace::Off);
        assert!(d.selection.is_none());

        let mut repeated = DiffData::build(
            "HEAD".into(),
            "f.py".into(),
            lines(&["a", "keep", "before"]),
            lines(&[" a", "a", "keep", "after"]),
        );
        repeated.set_whitespace_mode(DiffWhitespace::Leading);
        assert!(matches!(
            repeated.display_rows()[1],
            DiffRow::Added { right: 1 }
        ));
        assert!(repeated.hunk_range_at(1).is_none());
    }

    /// #1014: multi-file `git diff` text views realign wrapped blocks inside each
    /// hunk without crossing `diff --git` / `@@` headers.
    #[test]
    fn ignore_whitespace_realigns_wrapped_block_in_git_diff_text_view() {
        let raw = "\
diff --git a/a.py b/a.py
--- a/a.py
+++ b/a.py
@@ -1,2 +1,3 @@
-def f():
-    return 1
+if True:
+    def f():
+        return 1
";
        let mut d = DiffData::build_side_by_side_from_git_text(PathBuf::from("git diff"), raw);
        d.set_whitespace_mode(DiffWhitespace::Leading);
        let changed: Vec<&DiffRow> = d
            .display_rows()
            .iter()
            .filter(|r| !matches!(r, DiffRow::Equal { .. }))
            .collect();
        assert_eq!(
            changed.len(),
            1,
            "only `+if True:` should remain changed, got {:?}",
            d.display_rows()
        );
        assert!(matches!(changed[0], DiffRow::Added { .. }));
    }

    /// #1232: stage the one hunk, then revert it from the work tree; the
    /// index must hold `work` and the file must go back to `head`, byte
    /// for byte.
    fn stage_and_revert_round_trip(head: &str, work: &str) {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git_repo_with(&root, head);
        std::fs::write(root.join("f.txt"), work).unwrap();
        let d = head_diff(&root, head, work);
        let start = (0..d.rows.len())
            .find(|&i| !matches!(d.rows[i], DiffRow::Equal { .. }))
            .expect("a change row");
        let range = d.hunk_range_at(start).unwrap();
        let patch = d.hunk_patch("f.txt", range);
        if let Err(e) = git_apply(&root, &patch, &["--cached"]) {
            panic!("stage failed:\n{patch}\n{e}");
        }
        assert_eq!(staged_text(&root), work, "the index holds the work tree");
        if let Err(e) = git_apply(&root, &patch, &["-R"]) {
            panic!("revert failed:\n{patch}\n{e}");
        }
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            head,
            "revert restores HEAD's bytes"
        );
    }

    /// Hunks touching files with or without final newlines stage into git and
    /// revert back to HEAD byte-for-byte (#1232).
    #[test]
    fn unterminated_eof_hunks_stage_and_revert_round_trip() {
        for (head, work) in [
            ("a\nb", "a\nB"),
            ("no newline end", "no newline end\nadded"),
            ("a", "a\nb\n"),
            ("a\nb\nc", "a\nb"),
            ("a\nb", "a\nb\n"),
            ("a\nb", "A\nb"),
            ("a\nb\n", "a\nb\nc\n"),
        ] {
            stage_and_revert_round_trip(head, work);
        }
    }

    /// Row classification and `\ No newline at end of file` markers distinguish
    /// single-sided termination, shared unterminated EOF, and normal EOF (#1232).
    #[test]
    fn eof_newline_classification_in_rows_and_patches() {
        let one_terminated = DiffData::build_with_byte_check(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a"]),
            lines(&["a", "b"]),
            Some("a"),
            Some("a\nb"),
        );
        assert!(
            matches!(
                one_terminated.rows[0],
                DiffRow::Replaced { left: 0, right: 0 }
            ),
            "git counts `a` as changed: {:?}",
            one_terminated.rows
        );

        let both_unterminated = DiffData::build_with_byte_check(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b"]),
            lines(&["A", "b"]),
            Some("a\nb"),
            Some("A\nb"),
        );
        assert!(matches!(both_unterminated.rows[1], DiffRow::Equal { .. }));
        let patch =
            both_unterminated.hunk_patch("f.txt", both_unterminated.hunk_range_at(0).unwrap());
        assert!(
            patch.ends_with(" b\n\\ No newline at end of file\n"),
            "{patch}"
        );

        let both_terminated = DiffData::build_with_byte_check(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b"]),
            lines(&["a", "b", "c"]),
            Some("a\nb\n"),
            Some("a\nb\nc\n"),
        );
        assert!(
            both_terminated.rows[..2]
                .iter()
                .all(|r| matches!(r, DiffRow::Equal { .. }))
        );
        assert!(
            !both_terminated
                .hunk_patch("f.txt", both_terminated.hunk_range_at(2).unwrap())
                .contains("-b")
        );
    }

    #[test]
    fn hunk_patches_apply_to_crlf_files() {
        // `str::lines()` strips `\r`, so patches must restore CRLF endings.
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (head, work) = (
            "l1\r\nl2\r\nl3\r\nl4\r\nl5\r\n",
            "l1\r\nL2\r\nl3\r\nl4\r\nl5\r\n",
        );
        git_repo_with(&root, head);
        std::fs::write(root.join("f.txt"), work).unwrap();
        let d = head_diff(&root, head, work);
        let range = d.hunk_range_at(1).unwrap();
        let patch = d.hunk_patch("f.txt", range);
        if let Err(e) = git_apply_check(&root, &patch) {
            panic!("git apply rejected the patch:\n{patch}\n{e}");
        }
    }

    /// `hunk_patch` isolates a single requested hunk with 3 context lines and
    /// formats pure additions and end-of-file deletions accurately.
    #[test]
    fn hunk_patch_formats_isolated_hunks_additions_and_eof_deletions() {
        let left: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
        let mut right = left.clone();
        right[1] = "LINE2".into();
        right[17] = "LINE18".into();
        let d = DiffData::build(PathBuf::new(), PathBuf::new(), left, right);
        let range = d.hunk_range_at(1).unwrap();
        assert_eq!(range, (1, 1));
        assert_eq!(
            d.hunk_patch("src/x.rs", range),
            "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1,5 +1,5 @@\n line1\n-line2\n+LINE2\n line3\n line4\n line5\n"
        );

        let add = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b"]),
            lines(&["a", "x", "b"]),
        );
        assert_eq!(
            add.hunk_patch("f.txt", add.hunk_range_at(0).unwrap()),
            "--- a/f.txt\n+++ b/f.txt\n@@ -1,2 +1,3 @@\n a\n+x\n b\n"
        );

        let del = DiffData::build(
            PathBuf::new(),
            PathBuf::new(),
            lines(&["a", "b", "c"]),
            lines(&["a", "b"]),
        );
        assert_eq!(
            del.hunk_patch("f.txt", del.hunk_range_at(0).unwrap()),
            "--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,2 @@\n a\n b\n-c\n"
        );
    }

    /// `build_with_byte_check` flags CRLF-only diffs while keeping the flag off
    /// for lost final newlines (marked as changed rows), real edits, and equal inputs (#1232).
    #[test]
    fn build_with_byte_check_distinguishes_crlf_lost_eof_real_edits_and_equal() {
        let build = |l: &str, r: &str| {
            DiffData::build_with_byte_check(
                PathBuf::from("/x"),
                PathBuf::from("/x"),
                l.lines().map(str::to_string).collect(),
                r.lines().map(str::to_string).collect(),
                Some(l),
                Some(r),
            )
        };

        let crlf = build("alpha\nbeta\n", "alpha\r\nbeta\r\n");
        assert!(crlf.bytes_differ_but_lines_equal);
        assert!(crlf.rows.iter().all(|r| matches!(r, DiffRow::Equal { .. })));

        // #1232: lost final newline is a changed line, not a byte-only banner.
        let lost_eof = build("alpha\nbeta\n", "alpha\nbeta");
        assert!(!lost_eof.bytes_differ_but_lines_equal);
        assert!(matches!(lost_eof.rows[0], DiffRow::Equal { .. }));
        assert!(matches!(
            lost_eof.rows[1],
            DiffRow::Replaced { left: 1, right: 1 }
        ));
        assert_eq!(lost_eof.hunk_range_at(1), Some((1, 1)));

        assert!(!build("alpha\nbeta\n", "alpha\nBETA\n").bytes_differ_but_lines_equal);
        assert!(!build("alpha\nbeta\n", "alpha\nbeta\n").bytes_differ_but_lines_equal);
    }

    /// `build_unified_deletion` sets `unified` with `Removed`-only rows, while
    /// standard side-by-side `DiffData::build` keeps `unified` off.
    #[test]
    fn build_unified_deletion_and_standard_builders_set_unified_flag() {
        let std = DiffData::build(
            PathBuf::from("/tmp/a.txt"),
            PathBuf::from("/tmp/b.txt"),
            lines(&["x", "y"]),
            lines(&["x", "Y"]),
        );
        assert!(!std.unified);
        assert_eq!(std.total_rows(), 2);
        assert_eq!(std.left_lines, lines(&["x", "y"]));
        assert_eq!(std.right_lines, lines(&["x", "Y"]));
        assert_eq!(std.scroll, 0);

        let del = DiffData::build_unified_deletion(
            PathBuf::from("doomed.rs"),
            "fn main() {\n    println!(\"bye\");\n}\n",
        );
        assert!(del.unified);
        assert_eq!(del.left_lines.len(), 3);
        assert!(del.right_lines.is_empty());
        assert_eq!(
            del.rows,
            vec![
                DiffRow::Removed { left: 0 },
                DiffRow::Removed { left: 1 },
                DiffRow::Removed { left: 2 },
            ]
        );
    }

    /// Side-by-side git-text parsing pairs remove/add runs with overflow, skips
    /// index/`---`/`+++` and combined-diff headers, preserves removed `--` lines
    /// inside hunks, and renders a placeholder row for empty input.
    #[test]
    fn build_side_by_side_from_git_text_pairs_hunks_skips_headers_and_handles_empty() {
        let raw = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n keep\n-old\n+new\n";
        let d = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), raw);
        assert!(!d.unified);
        let tags: Vec<&'static str> = d
            .rows
            .iter()
            .map(|r| match r {
                DiffRow::Equal { .. } => "eq",
                DiffRow::Added { .. } => "add",
                DiffRow::Removed { .. } => "rm",
                DiffRow::Replaced { .. } => "rep",
            })
            .collect();
        assert_eq!(tags, vec!["eq", "eq", "eq", "rep", "eq"]);
        assert!(d.left_lines.iter().any(|s| s == "old"));
        assert!(d.right_lines.iter().any(|s| s == "new"));
        for side in [&d.left_lines, &d.right_lines] {
            assert!(
                !side.iter().any(|s| s.starts_with("index ")
                    || s.starts_with("--- a/")
                    || s.starts_with("+++ b/")),
                "header noise skipped: {side:?}"
            );
        }

        // 3 removed + 1 added -> 1 Replaced + 2 Removed.
        let overflow = "diff --git a/x b/x\n@@ -1,4 +1,2 @@\n keep\n-a\n-b\n-c\n+A\n other\n";
        let d = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), overflow);
        let change_tags: Vec<&'static str> = d
            .rows
            .iter()
            .filter_map(|r| match r {
                DiffRow::Replaced { .. } => Some("rep"),
                DiffRow::Removed { .. } => Some("rm"),
                DiffRow::Added { .. } => Some("add"),
                _ => None,
            })
            .collect();
        assert_eq!(change_tags, vec!["rep", "rm", "rm"]);

        // Combined `diff --cc` headers after the first file are skipped too.
        let combined = "diff --cc a.rs\nindex 1,2..3\n--- a/a.rs\n+++ b/a.rs\n@@@ -1,1 -1,1 +1,1 @@@\n  x\ndiff --cc b.rs\nindex 4,5..6\n--- a/b.rs\n+++ b/b.rs\n@@@ -1,1 -1,1 +1,1 @@@\n  y\n";
        let d = DiffData::build_side_by_side_from_git_text(PathBuf::from("m"), combined);
        let all: Vec<&String> = d.left_lines.iter().chain(&d.right_lines).collect();
        assert!(
            !all.iter()
                .any(|l| l.contains("a/b.rs") || l.contains("index 4")),
            "{all:?}"
        );

        // A removed SQL comment (`--- old comment`) inside a hunk is preserved.
        let sql = "diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,1 @@\n--- old comment\n select 1;\n";
        let d = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), sql);
        assert!(d.left_lines.iter().any(|s| s == "-- old comment"));

        // Empty diff text paints a single placeholder row.
        let empty = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), "");
        assert_eq!(empty.rows.len(), 1);
        assert!(matches!(empty.rows[0], DiffRow::Equal { .. }));
        assert_eq!(empty.left_lines, vec!["(no changes)".to_string()]);
        assert!(empty.is_meta_row(0));
        assert!(!empty.unified);
    }

    /// Syntax colouring highlights each file by its own grammar across git-diff
    /// hunks (including noprefix/mnemonicPrefix), real file pairs, and HEAD
    /// labels inheriting the working file's language (#2020).
    #[test]
    fn diff_syntax_colouring_matches_file_languages_and_git_headers() {
        let raw = "diff --git a/src/a.rs b/src/a.rs\n\
                   index 1..2 100644\n\
                   --- a/src/a.rs\n\
                   +++ b/src/a.rs\n\
                   @@ -1,2 +1,2 @@\n\
                   \x20fn main() {\n\
                   -    let x = 1;\n\
                   +    let x = 2;\n\
                   diff --git a/notes.txt b/notes.txt\n\
                   @@ -1 +1 @@\n\
                   -fn not code\n\
                   +fn still not code\n";
        let mut d = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), raw);
        d.colour_syntax(None);
        let at = |ls: &[String], text: &str| ls.iter().position(|l| l == text).unwrap();
        assert!(
            d.syntax
                .left(at(&d.left_lines, "diff --git a/src/a.rs b/src/a.rs"))
                .is_empty()
        );
        assert!(
            d.syntax
                .left(at(&d.left_lines, "@@ -1,2 +1,2 @@"))
                .is_empty()
        );
        assert!(!d.syntax.left(at(&d.left_lines, "fn main() {")).is_empty());
        assert!(
            !d.syntax
                .left(at(&d.left_lines, "    let x = 1;"))
                .is_empty()
        );
        assert!(
            !d.syntax
                .right(at(&d.right_lines, "    let x = 2;"))
                .is_empty()
        );
        assert!(d.syntax.left(at(&d.left_lines, "fn not code")).is_empty());
        assert!(
            d.syntax
                .right(at(&d.right_lines, "fn still not code"))
                .is_empty()
        );

        for header in [
            "diff --git a.rs a.rs",
            "diff --git i/src/a.rs w/src/a.rs",
            "diff --git c/a.rs i/a.rs",
        ] {
            let raw = format!("{header}\n@@ -1 +1 @@\n-fn a() {{}}\n+fn b() {{}}\n");
            let mut d = DiffData::build_side_by_side_from_git_text(PathBuf::from("staged"), &raw);
            d.colour_syntax(None);
            let removed = d.left_lines.iter().position(|l| l == "fn a() {}").unwrap();
            assert!(!d.syntax.left(removed).is_empty(), "{header}");
        }

        // Two real files of different kinds colour independently.
        let mut pair = DiffData::build(
            PathBuf::from("old.rs"),
            PathBuf::from("notes.txt"),
            lines(&["fn a() {}"]),
            lines(&["fn a() {}"]),
        );
        pair.left_is_real_file = true;
        pair.colour_syntax(None);
        assert!(!pair.syntax.left(0).is_empty());
        assert!(pair.syntax.right(0).is_empty());

        // Synthetic `(HEAD)` left side inherits the working file's grammar.
        let mut head = DiffData::build(
            PathBuf::from("src/a.rs (HEAD)"),
            PathBuf::from("src/a.rs"),
            lines(&["fn a() {}"]),
            lines(&["fn b() {}"]),
        );
        head.colour_syntax(None);
        assert!(!head.syntax.left(0).is_empty());
        assert!(!head.syntax.right(0).is_empty());
    }

    /// `parse_diff_git_new_path` decodes octal-quoted paths, paths containing
    /// ` b/`, UTF-8 characters straddling midpoint splits, and rejects headers
    /// lacking a `b/` side (#1166).
    #[test]
    fn parse_diff_git_new_path_handles_quotes_spaces_utf8_midpoints_and_invalid() {
        for (header, want) in [
            (
                r#"diff --git "a/\303\244.txt" "b/\303\244.txt""#,
                Some("\u{e4}.txt"),
            ),
            ("diff --git a/my b/x b/my b/x", Some("my b/x")),
            ("diff --git a/old.rs b/new.rs", Some("new.rs")),
            ("diff --git a/aaaaa\u{1F600} b/x", Some("x")),
            ("diff --git a/a\u{e9}\u{e9}\u{e9}\u{e9} b/x", Some("x")),
            ("diff --git a/\u{1F600}\u{1F600}", None),
            ("index 0000000..1111111", None),
        ] {
            assert_eq!(parse_diff_git_new_path(header).as_deref(), want, "{header}");
        }
    }

    /// #964: commit/patch diffs parse real per-side line numbers from
    /// `@@ -a,b +c,d @@`, leave commit metadata and `diff --git` / `@@` headers
    /// unnumbered, ignore `-`/`+` bullets in commit messages, and track left
    /// and right line numbers independently across additions and multiple hunks.
    #[test]
    fn commit_patch_diff_uses_real_hunk_line_numbers_and_unnumbered_headers() {
        assert_eq!(
            parse_hunk_ranges("@@ -119,7 +119,7 @@ fn add(a - b + c)"),
            Some((Some((119, 7)), Some((119, 7))))
        );
        assert_eq!(
            parse_hunk_ranges("@@ -1 +1 @@"),
            Some((Some((1, 1)), Some((1, 1))))
        );
        assert_eq!(
            parse_hunk_ranges("@@ -0,0 +1,5 @@"),
            Some((Some((0, 0)), Some((1, 5))))
        );
        assert_eq!(
            parse_hunk_ranges("@@@ -1,1 -1,1 +4,2 @@@"),
            Some((None, Some((4, 2))))
        );

        let raw = concat!(
            "commit 1234567890abcdef\n",
            "Author: Alice <a@example.com>\n",
            "Date:   Mon Jan 1 00:00:00 2026 +0000\n",
            "\n",
            "    Double f41\n",
            "    - keep bullet as commit text\n",
            "\n",
            "diff --git a/handlers.py b/handlers.py\n",
            "index 111..222 100644\n",
            "--- a/handlers.py\n",
            "+++ b/handlers.py\n",
            "@@ -119,5 +119,5 @@ def f40():\n",
            " def f41():\n",
            "     x = 1\n",
            " \n",
            "-    return 41\n",
            "+    return 41 * 2  # doubled\n",
            " def f42():\n",
            "@@ -200,2 +200,3 @@ def f99():\n",
            "+# banner\n",
            " def f100():\n",
            "     pass\n",
        );
        let d =
            DiffData::build_side_by_side_from_git_text(PathBuf::from("handlers.py @ 1234"), raw);

        // Commit preamble (including bullet line starting with spaces/'-'),
        // `diff --git`, and `@@` headers must all be unnumbered meta rows.
        for row_idx in 0..9 {
            assert!(
                d.is_meta_row(row_idx),
                "header/meta row {row_idx} ({:?}) must be unnumbered",
                d.row_left_text(row_idx)
            );
        }
        assert!(
            !d.rows
                .iter()
                .any(|r| matches!(r, DiffRow::Removed { left } if d.left_lines[*left].contains("keep bullet"))),
            "a '-' bullet inside a commit message must never parse as a removed code line"
        );

        // Line 122 (`return 41` -> `return 41 * 2`) must carry 122 on BOTH sides.
        let rep = d
            .rows
            .iter()
            .find_map(|r| match *r {
                DiffRow::Replaced { left, right } if d.left_lines[left].contains("return 41") => {
                    Some((d.left_line_number(left), d.right_line_number(right)))
                }
                _ => None,
            })
            .expect("replaced line 122 row");
        assert_eq!(rep, (Some(122), Some(122)));

        // Second hunk starts at 200 and inserts one line, so `def f100():` is
        // left 200 and right 201 (independent per-side counters).
        let f100 = d
            .rows
            .iter()
            .find_map(|r| match *r {
                DiffRow::Equal { left, right } if d.left_lines[left] == "def f100():" => {
                    Some((d.left_line_number(left), d.right_line_number(right)))
                }
                _ => None,
            })
            .expect("second hunk context row");
        assert_eq!(f100, (Some(200), Some(201)));
        assert_eq!(d.max_right_line_number(), 202);
        assert_eq!(d.right_gutter_width(), 4);
        // Find in diff reports a hit in a meta banner once, not twice.
        let header_hits = d.find_matches("Double f41", SearchOpts::default());
        assert_eq!(header_hits.len(), 1);
    }

    /// #964: when lines are inserted at the top of a file, old and new line
    /// numbers diverge cleanly (e.g. `def price` is left 1, right 4).
    #[test]
    fn commit_patch_diff_tracks_diverging_old_and_new_line_numbers() {
        let raw = concat!(
            "commit abcdef0\n",
            "Author: Bob <b@example.com>\n",
            "\n",
            "    Extract TAX_RATE\n",
            "\n",
            "diff --git a/shop.py b/shop.py\n",
            "@@ -1,2 +1,5 @@\n",
            "+TAX_RATE = 0.08\n",
            "+\n",
            "+\n",
            " def price(x):\n",
            "     return x\n",
        );
        let d = DiffData::build_side_by_side_from_git_text(PathBuf::from("shop.py @ abcdef0"), raw);
        let price = d
            .rows
            .iter()
            .find_map(|r| match *r {
                DiffRow::Equal { left, right } if d.left_lines[left] == "def price(x):" => {
                    Some((d.left_line_number(left), d.right_line_number(right)))
                }
                _ => None,
            })
            .expect("def price row");
        assert_eq!(price, (Some(1), Some(4)));
    }

    #[test]
    fn patch_file_boundaries_zero_ranges_and_combined_signs_follow_the_result() {
        let raw = concat!(
            "diff --git a/old b/old\n@@ -4095,1 +0,0 @@\n-bye\n",
            "diff --git a/new b/new\n@@ -0,0 +1,2 @@\n+hello\n+more\n",
            "diff --cc src.rs\n@@@ -1,2 -1,2 +78,2 @@@\n -old\n++new\n  context\n"
        );
        let d = DiffData::build_side_by_side_from_git_text("branch".into(), raw);
        assert_eq!(d.left_line_number(2), Some(4095));
        assert_eq!(d.left_gutter_width(), 5);
        let number =
            |text: &str| d.right_line_number(d.right_lines.iter().position(|s| s == text).unwrap());
        assert_eq!(number("hello"), Some(1));
        assert_eq!(number(" -old"), None);
        assert_eq!(number("++new"), Some(78));
        assert_eq!(number("  context"), Some(79));
        assert_eq!(parse_hunk_ranges("@@ -1 +oops @@ a +123"), None);
    }

    #[test]
    fn patch_jump_ignores_header_like_source_text_and_lands_at_the_number_drawn() {
        let raw = "diff --git a/file b/file\n@@ -5,3 +82,3 @@\n diff --git a/wrong b/wrong\n @@ -1 +7 @@\n-old\n+new\n";
        let d = DiffData::build_side_by_side_from_git_text("file".into(), raw);
        let target = d.jump_target(4, Path::new("/repo")).unwrap();
        assert_eq!(target.path, PathBuf::from("/repo/file"));
        assert_eq!(target.line, 84);
    }

    /// Selection text and caret helpers handle single-row substrings, multi-row
    /// spans, blank opposite columns on Added rows, and zero-area clicks.
    #[test]
    fn selection_text_and_caret_cover_columns_rows_blanks_and_zero_area() {
        let mut d = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["alpha", "beta", "gamma"]),
            lines(&["alpha", "BETA", "GAMMA"]),
        );
        assert_eq!(d.caret(), None);
        d.start_selection(DiffSide::Right, 1, 3);
        assert_eq!(d.caret(), Some((DiffSide::Right, 1, 3)));
        assert_eq!(d.caret_row(), Some(1));
        assert!(
            d.selection_text().is_none(),
            "zero-area click yields no text"
        );

        // Single-row left selection on Replaced row.
        d.start_selection(DiffSide::Left, 1, 0);
        d.extend_selection_to(1, 4);
        assert_eq!(d.selection_text().as_deref(), Some("beta"));

        // Multi-row right selection concatenates right lines with newlines.
        d.start_selection(DiffSide::Right, 0, 0);
        d.extend_selection_to(2, 5);
        assert_eq!(d.selection_text().as_deref(), Some("alpha\nBETA\nGAMMA"));

        // Left selection over an Added row (blank on left) yields no text.
        let mut added = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["alpha", "gamma"]),
            lines(&["alpha", "delta", "gamma"]),
        );
        let idx = added
            .rows
            .iter()
            .position(|r| matches!(r, DiffRow::Added { .. }))
            .unwrap();
        added.start_selection(DiffSide::Left, idx, 0);
        added.extend_selection_to(idx, 999);
        assert!(matches!(added.selection_text().as_deref(), None | Some("")));
    }

    /// `select_word_at` snaps to word boundaries and clears selection on
    /// punctuation or the blank side of an Added row.
    #[test]
    fn select_word_at_snaps_to_words_and_clears_on_punctuation_or_blanks() {
        let mut d = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["alpha bravo charlie", "second"]),
            lines(&["alpha BRAVO charlie", "second"]),
        );
        d.select_word_at(DiffSide::Left, 0, 8);
        let sel = d.selection.expect("word click must produce a selection");
        assert_eq!(
            (
                sel.side,
                sel.anchor_row,
                sel.head_row,
                sel.anchor_col,
                sel.head_col
            ),
            (DiffSide::Left, 0, 0, 6, 11)
        );
        assert_eq!(d.selection_text().as_deref(), Some("bravo"));

        let mut punct = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["foo, bar"]),
            lines(&["foo, bar"]),
        );
        punct.select_word_at(DiffSide::Left, 0, 3);
        assert!(punct.selection.is_none());

        let mut added = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["alpha", "gamma"]),
            lines(&["alpha", "BETA", "gamma"]),
        );
        let idx = added
            .rows
            .iter()
            .position(|r| matches!(r, DiffRow::Added { .. }))
            .unwrap();
        added.select_word_at(DiffSide::Left, idx, 0);
        assert!(added.selection.is_none());
    }

    /// `selection_occurrence_needle` exposes a single-row word selection and
    /// returns `None` for zero-area, multi-row, and whitespace-only selections.
    #[test]
    fn selection_occurrence_needle_handles_words_zero_area_multi_row_and_whitespace() {
        let mut d = DiffData::build(
            PathBuf::from("x"),
            PathBuf::from("y"),
            lines(&["alpha   beta", "alpha gamma"]),
            lines(&["alpha   beta", "alpha gamma"]),
        );
        d.select_word_at(DiffSide::Left, 0, 0);
        assert_eq!(d.selection_occurrence_needle().as_deref(), Some("alpha"));

        // Zero-area click.
        d.start_selection(DiffSide::Left, 0, 2);
        assert_eq!(d.selection_occurrence_needle(), None);

        // Multi-row drag.
        d.start_selection(DiffSide::Left, 0, 0);
        d.extend_selection_to(1, 2);
        assert_eq!(d.selection_occurrence_needle(), None);

        // Whitespace-only selection.
        d.start_selection(DiffSide::Left, 0, 5);
        d.extend_selection_to(0, 8);
        assert_eq!(d.selection_occurrence_needle(), None);
    }
}

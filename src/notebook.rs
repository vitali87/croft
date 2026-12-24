//! Jupyter notebook rendered view (#180): parse .ipynb JSON and build
//! the same (lines, images) state the Markdown preview machinery
//! renders, so scrolling, wrapping, the inline-image overlay, and
//! "Reopen as Text" (the raw JSON) all come for free.
//!
//! Markdown cells render through the markdown builder (local images
//! resolve against the notebook's directory); code cells render as
//! fenced blocks in the kernel's language with an `In [n]` frame;
//! text/stream outputs paint dim (ANSI stripped), errors red, and
//! image/png outputs are written to the session scratch directory and
//! reserve overlay rows exactly like a Markdown picture. Each code cell
//! wears the run glyph; running it goes through the notebook's kernel
//! (`notebook_kernel`, #355), whose outputs land in the file itself.

use crate::markdown::{MdImage, MdRunnable};
use crate::theme::Theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::path::{Path, PathBuf};

const DIM: Color = Color::Rgb(0x80, 0x84, 0x90);
const ERR: Color = Color::Rgb(0xe0, 0x6c, 0x75);
const FRAME: Color = Color::Rgb(0x4e, 0x9a, 0xff);

/// Parse once for routing and rendering. Raw text without a cell array
/// stays in the editor.
pub fn parse(text: &str) -> Option<serde_json::Value> {
    let doc: serde_json::Value = serde_json::from_str(text).ok()?;
    doc["cells"].is_array().then_some(doc)
}

/// Per-output line cap when rendering notebook text/stream/traceback/rich
/// outputs (#1167). Matches the 64 MP image cap: keeps a runaway `print` loop
/// or giant DataFrame repr from generating hundreds of thousands of wrapped
/// `Paragraph` lines that pin a CPU core on idle repaints.
const MAX_OUTPUT_LINES_PER_OUTPUT: usize = 500;

/// Total rendered output lines across an entire notebook (#1167), so dozens of
/// noisy cells cannot multiply past a bounded layout budget.
const MAX_OUTPUT_LINES_PER_NOTEBOOK: usize = 4_000;

/// Character cap per rendered notebook output line (#1167), preventing a single
/// multi-megabyte line without newlines from wrapping into tens of thousands
/// of terminal rows.
const MAX_OUTPUT_LINE_CHARS: usize = 4_096;

/// Byte cap on rich (`text/markdown`, `text/html`) output strings fed into the
/// HTML/Markdown converters (#1167).
const MAX_RICH_OUTPUT_BYTES: usize = 512 * 1024;

/// Format a non-negative integer with comma thousands separators (`119500` ->
/// `"119,500"`).
fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Truncate a single output line at `MAX_OUTPUT_LINE_CHARS` characters so one
/// huge line cannot wrap into tens of thousands of terminal rows.
fn cap_line_chars(line: &str) -> std::borrow::Cow<'_, str> {
    if line.len() <= MAX_OUTPUT_LINE_CHARS {
        return std::borrow::Cow::Borrowed(line);
    }
    match line.char_indices().nth(MAX_OUTPUT_LINE_CHARS) {
        Some((byte_idx, _)) => {
            let mut s = line[..byte_idx].to_string();
            s.push_str(" \u{2026} (line truncated)");
            std::borrow::Cow::Owned(s)
        }
        None => std::borrow::Cow::Borrowed(line),
    }
}

/// Styled truncation marker appended when a notebook output is capped (#1167).
fn truncated_output_notice(omitted: usize, dim: Style) -> Line<'static> {
    let unit = if omitted == 1 { "line" } else { "lines" };
    Line::from(Span::styled(
        format!(
            "  \u{2026} {} more {unit} (output truncated; open as raw JSON to see all)",
            format_count(omitted)
        ),
        dim,
    ))
}

/// Styled notice appended when the notebook's total output line budget is
/// exhausted before an output can render (#1167).
fn budget_exhausted_notice(dim: Style) -> Line<'static> {
    Line::from(Span::styled(
        "  \u{2026} output omitted (notebook output limit reached; open as raw JSON to see all)",
        dim,
    ))
}

/// Parse one SGR-colored output line into styled spans (#199 review, #1167):
/// preserves empty lines (unlike re-running `.lines()` on `""`), maps the 16
/// basic/bright foregrounds through the theme's ANSI palette, honors bold,
/// resets to `base`, and strips unsupported CSI/OSC escapes.
fn ansi_line(raw: &str, base: Style, theme: Theme, indent: &str) -> Line<'static> {
    let ansi = theme.ansi();
    let raw = cap_line_chars(raw);
    let mut spans: Vec<Span<'static>> = vec![Span::raw(indent.to_string())];
    let mut cur = String::new();
    let mut style = base;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            cur.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                let mut params = String::new();
                let mut fin = ' ';
                for t in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&t) {
                        fin = t;
                        break;
                    }
                    params.push(t);
                }
                if fin == 'm' {
                    if !cur.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut cur), style));
                    }
                    for p in params.split(';') {
                        match p.parse::<u8>().unwrap_or(0) {
                            0 => style = base,
                            1 => style = style.add_modifier(Modifier::BOLD),
                            n @ 30..=37 => {
                                let (r, g, b) = ansi[(n - 30) as usize];
                                style = style.fg(Color::Rgb(r, g, b));
                            }
                            n @ 90..=97 => {
                                let (r, g, b) = ansi[(n - 90 + 8) as usize];
                                style = style.fg(Color::Rgb(r, g, b));
                            }
                            39 => style = style.fg(base.fg.unwrap_or(Color::Reset)),
                            _ => {}
                        }
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(t) = chars.next() {
                    if t == '\u{7}' {
                        break;
                    }
                    if t == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        spans.push(Span::styled(cur, style));
    }
    Line::from(spans)
}

/// Cap the total character count across all spans of a rendered rich-output
/// `Line` to [`MAX_OUTPUT_LINE_CHARS`] (#1167) so a giant single-line Markdown
/// paragraph or HTML `<pre>` block cannot keep tens of megabytes in the layout
/// cache.
fn cap_rendered_line(line: Line<'static>, dim: Style) -> Line<'static> {
    let total_chars: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
    if total_chars <= MAX_OUTPUT_LINE_CHARS {
        return line;
    }
    let mut remaining = MAX_OUTPUT_LINE_CHARS;
    let mut spans = Vec::with_capacity(line.spans.len() + 1);
    for span in line.spans {
        if remaining == 0 {
            break;
        }
        let count = span.content.chars().count();
        if count <= remaining {
            remaining -= count;
            spans.push(span);
        } else {
            let cut = span
                .content
                .char_indices()
                .nth(remaining)
                .map(|(i, _)| i)
                .unwrap_or(span.content.len());
            spans.push(Span::styled(span.content[..cut].to_string(), span.style));
            remaining = 0;
        }
    }
    spans.push(Span::styled(" \u{2026} (line truncated)", dim));
    Line { spans, ..line }
}

/// Strip ANSI escape sequences (CSI and OSC) from output text.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for t in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&t) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(t) = chars.next() {
                    if t == '\u{7}' {
                        break;
                    }
                    if t == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Write a scratch image with no-follow semantics (#199 review): the scratch
/// directory must be a private (`0o700`), owner-owned real directory (never
/// adopting a symlink or another user's directory, and treating any
/// `set_permissions` failure as fatal), and the hash-named file is created
/// with `create_new` (`0o600`), refusing planted symlinks.
fn write_scratch_no_follow(scratch: &Path, path: &Path, bytes: &[u8]) -> bool {
    crate::paths::write_private_no_follow(scratch, path, bytes).is_ok()
}

/// Join a notebook "multiline string" (either a JSON string or a list
/// of line strings, per nbformat).
pub(crate) fn joined(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.as_str())
            .collect::<Vec<_>>()
            .concat(),
        _ => String::new(),
    }
}

/// Render the JSON fixture through the same parser and preview path as
/// an editor opening a notebook.
#[cfg(test)]
fn render(
    text: &str,
    theme: Theme,
    registry: &mut crate::highlight::LangRegistry,
    base_dir: Option<&Path>,
    scratch: &Path,
    running: &[usize],
) -> Option<(Vec<Line<'static>>, Vec<MdImage>, Vec<MdRunnable>)> {
    let (lines, images, runnables, _, _) = render_with_cells(
        &parse(text)?,
        theme,
        registry,
        base_dir,
        scratch,
        running,
        None,
        None,
    )?;
    Some((lines, images, runnables))
}

/// Render the notebook to preview lines, decoded images in scratch and
/// one runnable per code cell. Running and queued cells show `In [*]`.
/// Includes per-cell built-line ranges `(start, end_excl)`, active-cell
/// selection highlight, and in-place rendering of an open
/// [`crate::notebook_edit::NotebookCellEditor`] (#1048). Returns the built
/// line index where the edited cell's first source line sits when `editing` is
/// `Some`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn render_with_cells(
    doc: &serde_json::Value,
    theme: Theme,
    registry: &mut crate::highlight::LangRegistry,
    base_dir: Option<&Path>,
    scratch: &Path,
    running: &[usize],
    selected: Option<usize>,
    editing: Option<&crate::notebook_edit::NotebookCellEditor>,
) -> Option<(
    Vec<Line<'static>>,
    Vec<MdImage>,
    Vec<MdRunnable>,
    Vec<(usize, usize)>,
    Option<usize>,
)> {
    let cells = doc.get("cells")?.as_array()?;
    let lang = doc
        .pointer("/metadata/kernelspec/language")
        .and_then(|v| v.as_str())
        .unwrap_or("python")
        .to_string();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut images: Vec<MdImage> = Vec::new();
    let mut runnables: Vec<MdRunnable> = Vec::new();
    let mut cell_ranges: Vec<(usize, usize)> = Vec::with_capacity(cells.len());
    let mut edit_first_line: Option<usize> = None;
    let mut output_budget = MAX_OUTPUT_LINES_PER_NOTEBOOK;
    let mut budget_notice_emitted = false;
    let frame = Style::default()
        .fg(theme.ui(FRAME))
        .add_modifier(Modifier::BOLD);
    let sel_badge = Style::default()
        .fg(theme.ui(Color::Rgb(0x98, 0xc3, 0x79)))
        .add_modifier(Modifier::BOLD);
    let edit_badge = Style::default()
        .fg(theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)))
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(theme.ui(DIM));
    let detached_editor = editing.filter(|e| e.detached);
    let mut detached_rendered = false;
    let render_detached =
        |ed: &crate::notebook_edit::NotebookCellEditor,
         lines: &mut Vec<Line<'static>>,
         edit_first_line: &mut Option<usize>,
         registry: &mut crate::highlight::LangRegistry| {
            lines.push(Line::from(Span::styled(
                format!(
                    "▌ EDITING {} cell (original removed — Esc re-inserts)",
                    ed.kind.label()
                ),
                edit_badge,
            )));
            *edit_first_line = Some(lines.len());
            lines.extend(ed.render_lines(theme, registry));
            lines.push(Line::default());
        };
    for (index, cell) in cells.iter().enumerate() {
        if let Some(ed) = detached_editor
            && !detached_rendered
            && index == ed.cell_index
        {
            render_detached(ed, &mut lines, &mut edit_first_line, registry);
            detached_rendered = true;
        }
        let cell_start = lines.len();
        let kind = cell.get("cell_type").and_then(|v| v.as_str()).unwrap_or("");
        let source = cell.get("source").map(joined).unwrap_or_default();
        let is_selected = selected == Some(index);
        let editor = editing.filter(|e| !e.detached && e.cell_index == index);
        if let Some(ed) = editor
            && kind != "code"
        {
            lines.push(Line::from(Span::styled(
                format!("▌ EDITING {} cell (Esc commit)", ed.kind.label()),
                edit_badge,
            )));
            edit_first_line = Some(lines.len());
            lines.extend(ed.render_lines(theme, registry));
            lines.push(Line::default());
            cell_ranges.push((cell_start, lines.len()));
            continue;
        }
        match kind {
            "markdown" => {
                if is_selected {
                    lines.push(Line::from(Span::styled(
                        "▌ Markdown cell (Enter edit · a/b insert · dd delete · y code)",
                        sel_badge,
                    )));
                }
                // Pasted images live in the cell (#1478): `attachment:name`
                // points at its decoded copy in scratch, which resolves
                // with or without the notebook's own folder.
                let source = with_attachments(&source, cell.get("attachments"), scratch);
                let (mut md_lines, md_images) = crate::markdown::render_markdown_with_images(
                    &source,
                    theme,
                    registry,
                    Some(base_dir.unwrap_or(scratch)),
                );
                let base = lines.len();
                for mut img in md_images {
                    img.first_line += base;
                    images.push(img);
                }
                if md_lines.is_empty() {
                    lines.push(Line::from(Span::styled("(empty markdown cell)", dim)));
                } else {
                    lines.append(&mut md_lines);
                }
                lines.push(Line::default());
            }
            "code" => {
                let n = if running.contains(&index) {
                    String::from("*")
                } else {
                    cell.get("execution_count")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| String::from(" "))
                };
                runnables.push(MdRunnable {
                    first_line: lines.len(),
                    lines: (0, 0),
                    code: source.clone(),
                    interpreter: "kernel",
                    destructive: false,
                    cwd_root: false,
                    persist: false,
                    capture_timeout: None,
                    kernel_cell: Some(index),
                });
                let mut header = vec![
                    Span::styled(crate::markdown::RUN_GLYPH, frame),
                    Span::styled(format!("In [{n}]:"), frame),
                ];
                if editor.is_some() {
                    header.push(Span::styled(
                        "  EDITING (Esc commit · Shift+Enter run)",
                        edit_badge,
                    ));
                } else if is_selected {
                    header.push(Span::styled(
                        "  ◀ Enter edit · Shift+Enter run · a/b insert · dd delete",
                        sel_badge,
                    ));
                }
                lines.push(Line::from(header));
                if let Some(ed) = editor {
                    edit_first_line = Some(lines.len());
                    lines.extend(ed.render_lines(theme, registry));
                } else {
                    let fenced = format!("```{lang}\n{source}\n```");
                    let (mut code_lines, _) = crate::markdown::render_markdown_with_images(
                        &fenced, theme, registry, None,
                    );
                    lines.append(&mut code_lines);
                }
                for output in cell
                    .get("outputs")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let out = OutputSink {
                        scratch,
                        registry: &mut *registry,
                        base_dir,
                        lines: &mut lines,
                        images: &mut images,
                        output_budget: &mut output_budget,
                        budget_notice_emitted: &mut budget_notice_emitted,
                    };
                    render_output(output, out, dim, theme);
                }
                lines.push(Line::default());
            }
            // Raw cells (nbconvert snippets, front matter) show their text
            // as typed, as Jupyter shows them (#1478).
            "raw" => {
                if is_selected {
                    lines.push(Line::from(Span::styled(
                        "▌ Raw cell (Enter edit · a/b insert · dd delete · y code · m md)",
                        sel_badge,
                    )));
                }
                if source.is_empty() {
                    lines.push(Line::from(Span::styled("(empty raw cell)", dim)));
                } else {
                    lines.extend(
                        source
                            .lines()
                            .map(|l| Line::from(Span::styled(l.to_string(), dim))),
                    );
                }
                lines.push(Line::default());
            }
            _ => {}
        }
        cell_ranges.push((cell_start, lines.len()));
    }
    if let Some(ed) = detached_editor
        && !detached_rendered
    {
        render_detached(ed, &mut lines, &mut edit_first_line, registry);
    } else if cells.is_empty() {
        lines.push(Line::from(Span::styled(
            "Empty notebook · a/b insert a cell",
            dim,
        )));
    }
    Some((lines, images, runnables, cell_ranges, edit_first_line))
}

/// `bytes` written to scratch under a name hashed from them, so a rebuild
/// reuses the file. None when it cannot be written.
fn scratch_picture(scratch: &Path, bytes: &[u8], ext: &str) -> Option<PathBuf> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash as _, Hasher as _};
    bytes.hash(&mut hasher);
    let path = scratch.join(format!("nb-{:016x}.{ext}", hasher.finish()));
    write_scratch_no_follow(scratch, &path, bytes).then_some(path)
}

/// A Markdown cell's `source` with each image destination `attachment:name`
/// it can show pointing at the attachment's decoded picture in `scratch`
/// (#1478): PNG and JPEG as stored, SVG rasterized. Only parsed image
/// destinations are rewritten, so code spans, fences, links and prose keep
/// their text, and only attachments an image names are decoded and written,
/// after the same size and dimension caps the Markdown renderer applies.
/// Names it cannot decode stay as written, so they keep the missing-image
/// placeholder.
fn with_attachments(
    source: &str,
    attachments: Option<&serde_json::Value>,
    scratch: &Path,
) -> String {
    use base64::Engine as _;
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let Some(attachments) = attachments.and_then(|a| a.as_object()) else {
        return source.to_string();
    };
    let picture_for = |name: &str| -> Option<PathBuf> {
        let bundle = attachments
            .get(name)
            .or_else(|| attachments.get(&name.replace("%20", " ")))?;
        let data = |mime: &str| bundle.get(mime).map(joined);
        let decoded = |b64: String| {
            let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(compact)
                .ok()
        };
        let (bytes, ext) = [("image/png", "png"), ("image/jpeg", "jpg")]
            .into_iter()
            .find_map(|(mime, ext)| Some((data(mime).and_then(decoded)?, ext)))
            .or_else(|| {
                let svg = data("image/svg+xml")?;
                crate::svg::rasterize(svg.as_bytes())
                    .ok()
                    .map(|(png, _, _)| (png, "png"))
            })?;
        // The renderer would refuse these anyway; do not leave them in
        // scratch.
        if bytes.len() > 25 * 1024 * 1024 {
            return None;
        }
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if u64::from(w) * u64::from(h) > 64_000_000 {
            return None;
        }
        scratch_picture(scratch, &bytes, ext)
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut resolved: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        let Event::Start(Tag::Image { dest_url, .. }) = event else {
            continue;
        };
        let Some(name) = dest_url.strip_prefix("attachment:") else {
            continue;
        };
        // The destination as spelled inside this image's own text; a
        // reference-style image whose definition sits elsewhere is left.
        let spelled = format!("(attachment:{name}");
        let Some(at) = source[range.clone()].rfind(&spelled) else {
            continue;
        };
        let target = resolved.entry(name.to_string()).or_insert_with(|| {
            picture_for(name).map(|p| p.display().to_string().replace(' ', "%20"))
        });
        if let Some(target) = target {
            let start = range.start + at + 1;
            edits.push((start..start + spelled.len() - 1, target.clone()));
        }
    }
    let mut out = source.to_string();
    for (range, target) in edits.into_iter().rev() {
        out.replace_range(range, &target);
    }
    out
}

/// Where an output's lines and pictures go, and what a Markdown output
/// renders with.
struct OutputSink<'a> {
    scratch: &'a Path,
    registry: &'a mut crate::highlight::LangRegistry,
    base_dir: Option<&'a Path>,
    lines: &'a mut Vec<Line<'static>>,
    images: &'a mut Vec<MdImage>,
    output_budget: &'a mut usize,
    budget_notice_emitted: &'a mut bool,
}

impl OutputSink<'_> {
    /// Remaining line budget for a single output, bounded by both the per-output
    /// cap and the notebook-wide output budget (#1167).
    fn allowed_lines(&self) -> usize {
        (*self.output_budget).min(MAX_OUTPUT_LINES_PER_OUTPUT)
    }

    fn charge_lines(&mut self, count: usize) {
        *self.output_budget = self.output_budget.saturating_sub(count);
    }

    /// Emit the notebook-wide budget-exhausted notice at most once per
    /// notebook (#1167) so thousands of tiny stream chunks cannot bypass the
    /// total rendered line cap with thousands of notices.
    fn note_budget_exhausted(&mut self, dim: Style) {
        if !*self.budget_notice_emitted {
            *self.budget_notice_emitted = true;
            self.lines.push(budget_exhausted_notice(dim));
        }
    }

    /// Unchanged outputs can include multi-megabyte plots. Key their
    /// private scratch copies by the original encoded field so subsequent
    /// batches only need the dimensions, without even joining the base64.
    fn encoded_picture(&mut self, raw: &serde_json::Value, ext: &str) -> bool {
        use base64::Engine as _;
        use std::hash::{Hash as _, Hasher as _};
        let mut key = std::collections::hash_map::DefaultHasher::new();
        raw.hash(&mut key);
        let path = self
            .scratch
            .join(format!("nb-output-{:016x}.{ext}", key.finish()));
        match crate::paths::private_scratch_file_exists(self.scratch, &path) {
            Ok(true) => {
                let Ok((w, h)) = image::image_dimensions(&path) else {
                    return false;
                };
                return self.reserve_picture(path, w, h);
            }
            Ok(false) => {}
            Err(_) => return false,
        }
        let mut compact = joined(raw);
        compact.retain(|c| !c.is_whitespace());
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(compact) else {
            return false;
        };
        self.save_picture(&bytes, path)
    }

    /// Write a decoded picture to scratch and reserve rows for it. False
    /// when it is not an image croft can size, or is too large.
    fn save_picture(&mut self, bytes: &[u8], path: PathBuf) -> bool {
        let Ok(Some((px_w, px_h))) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map(|r| r.into_dimensions().ok())
        else {
            return false;
        };
        if (px_w as u64) * (px_h as u64) > 64_000_000 {
            return false;
        }
        if !write_scratch_no_follow(self.scratch, &path, bytes) {
            return false;
        }
        self.reserve_picture(path, px_w, px_h)
    }

    fn reserve_picture(&mut self, path: PathBuf, px_w: u32, px_h: u32) -> bool {
        if (px_w as u64) * (px_h as u64) > 64_000_000 {
            return false;
        }
        let rows = ((px_h as f32 / px_w.max(1) as f32) * 72.0 / 2.0)
            .round()
            .clamp(3.0, 18.0) as u16;
        let first_line = self.lines.len();
        for _ in 0..rows {
            self.lines.push(Line::default());
        }
        self.images.push(MdImage {
            first_line,
            rows,
            path,
        });
        true
    }

    /// Render `md` as a Markdown cell renders, bounded by the remaining output
    /// line budget (#1167).
    fn markdown(&mut self, md: &str, theme: Theme, dim: Style, input_truncated: bool) {
        let cap = self.allowed_lines();
        if cap == 0 {
            self.note_budget_exhausted(dim);
            return;
        }
        let (mut md_lines, md_images) =
            crate::markdown::render_markdown_with_images(md, theme, self.registry, self.base_dir);
        let omitted = md_lines.len().saturating_sub(cap);
        if omitted > 0 {
            md_lines.truncate(cap);
        }
        let kept = md_lines.len();
        let base = self.lines.len();
        // Only register images whose full reserved row block survived
        // truncation so an overlay never paints over the truncation notice or
        // following cells (#1167).
        for mut img in md_images {
            if img.first_line.saturating_add(usize::from(img.rows)) <= kept {
                img.first_line += base;
                self.images.push(img);
            }
        }
        self.lines.extend(
            md_lines
                .into_iter()
                .map(|line| cap_rendered_line(line, dim)),
        );
        self.charge_lines(kept);
        if omitted > 0 {
            self.lines.push(truncated_output_notice(omitted, dim));
        } else if input_truncated {
            self.lines.push(Line::from(Span::styled(
                "  \u{2026} (output truncated; open as raw JSON to see all)",
                dim,
            )));
        }
    }
}

/// Truncate `s` to at most `MAX_RICH_OUTPUT_BYTES` on a clean UTF-8 boundary,
/// returning `(slice, was_truncated)`.
fn cap_rich_bytes(s: &str) -> (&str, bool) {
    if s.len() <= MAX_RICH_OUTPUT_BYTES {
        return (s, false);
    }
    let mut end = MAX_RICH_OUTPUT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// Push up to `cap` ANSI-styled lines from `text` into `out`, returning the
/// count of kept lines and the count of omitted lines without allocating
/// `Line` structs for lines past the cap (#1167).
fn push_capped_ansi_lines(
    text: &str,
    out: &mut OutputSink<'_>,
    base: Style,
    dim: Style,
    theme: Theme,
) {
    let cap = out.allowed_lines();
    if cap == 0 {
        if !text.is_empty() {
            out.note_budget_exhausted(dim);
        }
        return;
    }
    let mut kept = 0usize;
    let mut omitted = 0usize;
    for raw in text.lines() {
        if kept < cap {
            out.lines.push(ansi_line(raw, base, theme, "  "));
            kept += 1;
        } else {
            omitted += 1;
        }
    }
    out.charge_lines(kept);
    if omitted > 0 {
        out.lines.push(truncated_output_notice(omitted, dim));
    }
}

fn render_output(output: &serde_json::Value, mut out: OutputSink<'_>, dim: Style, theme: Theme) {
    let otype = output
        .get("output_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    match otype {
        "stream" => {
            let text = output.get("text").map(joined).unwrap_or_default();
            let collapsed = crate::notebook_kernel::collapse_stream_text(&text, true);
            push_capped_ansi_lines(&collapsed, &mut out, dim, dim, theme);
        }
        "error" => {
            let err = Style::default().fg(theme.ui(ERR));
            let cap = out.allowed_lines();
            let Some(tb) = output.get("traceback").and_then(|v| v.as_array()) else {
                return;
            };
            if cap == 0 {
                if !tb.is_empty() {
                    out.note_budget_exhausted(dim);
                }
                return;
            }
            let mut kept = 0usize;
            let mut omitted = 0usize;
            for tl in tb {
                for raw in tl.as_str().unwrap_or("").lines() {
                    if kept < cap {
                        out.lines.push(ansi_line(raw, err, theme, "  "));
                        kept += 1;
                    } else {
                        omitted += 1;
                    }
                }
            }
            out.charge_lines(kept);
            if omitted > 0 {
                out.lines.push(truncated_output_notice(omitted, dim));
            }
        }
        // The richest type croft can draw wins, in Jupyter's order (#1188):
        // a picture, then Markdown, then HTML, and only then the
        // `text/plain` fallback (`<IPython.core.display.Markdown object>`).
        "execute_result" | "display_data" => {
            let data = |mime: &str| {
                output
                    .get("data")
                    .and_then(|d| d.get(mime))
                    .map(joined)
                    .filter(|s| !s.trim().is_empty())
            };
            for (mime, ext) in [("image/png", "png"), ("image/jpeg", "jpg")] {
                if let Some(raw) = output.get("data").and_then(|data| data.get(mime))
                    && out.encoded_picture(raw, ext)
                {
                    return;
                }
            }
            if let Some(svg) = data("image/svg+xml")
                && let Ok((png, w, h)) = crate::svg::rasterize(svg.as_bytes())
                && let Some(path) = scratch_picture(out.scratch, &png, "png")
                && out.reserve_picture(path, w, h)
            {
                return;
            }
            if let Some(md) = data("text/markdown") {
                let (capped, truncated) = cap_rich_bytes(&md);
                out.markdown(capped, theme, dim, truncated);
                return;
            }
            if let Some(html) = data("text/html") {
                let (capped, truncated) = cap_rich_bytes(&html);
                let md = html_to_markdown(capped);
                if !md.trim().is_empty() {
                    out.markdown(&md, theme, dim, truncated);
                    return;
                }
            }
            let text = strip_ansi(&data("text/plain").unwrap_or_default());
            let cap = out.allowed_lines();
            if cap == 0 {
                if !text.is_empty() {
                    out.note_budget_exhausted(dim);
                }
                return;
            }
            let mut kept = 0usize;
            let mut omitted = 0usize;
            for l in text.lines() {
                if kept < cap {
                    let l = cap_line_chars(l);
                    out.lines
                        .push(Line::from(Span::styled(format!("  {l}"), dim)));
                    kept += 1;
                } else {
                    omitted += 1;
                }
            }
            out.charge_lines(kept);
            if omitted > 0 {
                out.lines.push(truncated_output_notice(omitted, dim));
            }
        }
        _ => {}
    }
}

/// HTML elements whose content is never shown.
const HTML_HIDDEN: &[&str] = &["style", "script", "head", "title", "template"];

/// Turn an HTML output into Markdown for the notebook view (#1188): the
/// structure a reader needs (headings, paragraphs, emphasis, lists, code,
/// tables such as a pandas DataFrame's) survives, every other tag is
/// dropped, and `<style>` / `<script>` contents never show.
fn html_to_markdown(html: &str) -> String {
    let mut md = String::new();
    // The open table, if any.
    let mut table: Option<HtmlTable> = None;
    let mut hidden = 0usize;
    let mut rest = html;
    let push = |md: &mut String, table: &mut Option<HtmlTable>, text: &str| match table {
        None => md.push_str(text),
        // A cell is one line of a pipe table; text between a table's cells
        // is whitespace or junk.
        Some(t) => t.push_text(&text.replace('\n', " ")),
    };
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if hidden == 0 {
                push(&mut md, &mut table, &html_text(rest));
            }
            break;
        };
        if hidden == 0 {
            push(&mut md, &mut table, &html_text(&rest[..lt]));
        }
        rest = &rest[lt..];
        if rest.starts_with("<!--") {
            rest = rest.find("-->").map_or("", |end| &rest[end + 3..]);
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if HTML_HIDDEN.contains(&name.as_str()) {
            if closing {
                hidden = hidden.saturating_sub(1);
            } else if !tag.ends_with('/') {
                hidden += 1;
            }
            continue;
        }
        if hidden > 0 {
            continue;
        }
        // Preformatted text keeps its lines and spacing (#1615): a fenced
        // block of the element's text, verbatim, rather than a paragraph
        // that collapses it onto one line.
        if name == "pre" && !closing && table.is_none() {
            let (inner, after) = match find_ascii_ci(rest, "</pre") {
                Some(end) => (
                    &rest[..end],
                    rest[end..].find('>').map_or("", |gt| &rest[end + gt + 1..]),
                ),
                None => (rest, ""),
            };
            rest = after;
            md.push_str(&fenced_pre(inner));
            continue;
        }
        let mark = match (name.as_str(), closing) {
            ("table", false) => {
                table = Some(HtmlTable::default());
                ""
            }
            ("table", true) => {
                if let Some(t) = table.take() {
                    md.push_str("\n\n");
                    md.push_str(&t.into_pipe_table());
                    md.push('\n');
                }
                ""
            }
            ("thead", closing) => {
                if let Some(t) = table.as_mut() {
                    t.in_head = !closing;
                }
                ""
            }
            ("tr", false) => {
                if let Some(t) = table.as_mut() {
                    t.start_row();
                }
                ""
            }
            ("td" | "th", false) => {
                if let Some(t) = table.as_mut() {
                    t.start_cell(span_attr(tag, "colspan"), span_attr(tag, "rowspan"));
                }
                ""
            }
            ("b" | "strong", _) => "**",
            ("i" | "em", _) => "*",
            ("code", _) => "`",
            ("br", _) => "  \n",
            ("li", false) => "\n- ",
            ("p" | "div" | "ul" | "ol" | "pre" | "blockquote", _) => "\n\n",
            (h, false) if heading_level(h).is_some() => {
                let hashes = "#".repeat(heading_level(h).unwrap_or(1));
                push(&mut md, &mut table, &format!("\n\n{hashes} "));
                ""
            }
            (h, true) if heading_level(h).is_some() => "\n\n",
            _ => "",
        };
        push(&mut md, &mut table, mark);
    }
    if let Some(t) = table.take() {
        md.push_str("\n\n");
        md.push_str(&t.into_pipe_table());
    }
    md.trim().to_string()
}

/// The most columns or rows one cell may span. pandas never comes close;
/// the cap keeps a corrupt `colspan="99999999"` from building a huge row.
const MAX_CELL_SPAN: usize = 1000;

/// Past this many cells in one table, spans are read as 1, so a handful of
/// spanning tags cannot grow the grid a cell per column they claim.
const MAX_SPANNED_CELLS: usize = 100_000;

/// A `colspan` / `rowspan` attribute's value, 1 when absent or unreadable.
fn span_attr(tag: &str, attr: &str) -> usize {
    let lower = tag.to_ascii_lowercase();
    // The attribute by its whole name: `data-colspan` and `aria-colspan`
    // are metadata, not a span.
    let Some(at) = lower.match_indices(attr).map(|(i, _)| i).find(|&i| {
        lower[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
            && !lower[i + attr.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }) else {
        return 1;
    };
    let value = lower[at + attr.len()..]
        .trim_start()
        .strip_prefix('=')
        .map(|v| v.trim_start().trim_start_matches(['"', '\'']))
        .unwrap_or("");
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    digits
        .parse::<usize>()
        .ok()
        .filter(|&n| n >= 1)
        .map_or(1, |n| n.min(MAX_CELL_SPAN))
}

/// The byte index of `needle` (ASCII) in `hay`, ignoring ASCII case.
fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    hay.as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// A `<pre>` element's content as a fenced block: tags dropped, entities
/// decoded, every space and line kept.
fn fenced_pre(inner: &str) -> String {
    let mut raw = String::new();
    let mut rest = inner;
    while let Some(lt) = rest.find('<') {
        raw.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            rest = "";
            break;
        };
        // A `<br>` is a line break of the output; other tags just go.
        let tag = rest[lt + 1..lt + gt].trim_end_matches('/');
        let name = tag.split_whitespace().next().unwrap_or("");
        if name.eq_ignore_ascii_case("br") {
            raw.push('\n');
        }
        rest = &rest[lt + gt + 1..];
    }
    raw.push_str(rest);
    let text = decode_entities(&raw);
    let text = text.strip_prefix('\n').unwrap_or(&text).trim_end();
    if text.trim().is_empty() {
        return String::new();
    }
    let longest_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run.max(2) + 1);
    format!("\n\n{fence}\n{text}\n{fence}\n\n")
}

/// One cell of an HTML table as it is laid out on the grid.
#[derive(Default)]
struct HtmlCell {
    text: String,
    /// A column a `colspan` cell to the left covers: shown as that cell's
    /// text in a header, empty in the body.
    spanned: bool,
}

/// An HTML table laid out on a grid, honouring `colspan` and `rowspan`
/// (#1615): pandas writes both for every MultiIndex, and dropping them
/// slid each later value under the wrong column.
#[derive(Default)]
struct HtmlTable {
    rows: Vec<Vec<HtmlCell>>,
    /// How many of the first rows are header rows (`<thead>`).
    head_rows: usize,
    in_head: bool,
    /// The cell text goes into: its column in the last row.
    current: Option<usize>,
    /// Per column, how many more rows a `rowspan` cell above still covers.
    covered: Vec<usize>,
    /// Cells laid out so far, fillers included.
    cells: usize,
}

impl HtmlTable {
    fn start_row(&mut self) {
        self.finish_row();
        self.rows.push(Vec::new());
        if self.in_head {
            self.head_rows += 1;
        }
        self.current = None;
    }

    /// Fill the columns a `rowspan` from above still covers at the end of
    /// the last row, so the next row's spans line up.
    fn finish_row(&mut self) {
        let Some(row) = self.rows.last_mut() else {
            return;
        };
        for col in row.len()..self.covered.len() {
            if self.covered[col] > 0 {
                self.covered[col] -= 1;
                while row.len() <= col {
                    row.push(HtmlCell::default());
                }
            }
        }
    }

    fn start_cell(&mut self, colspan: usize, rowspan: usize) {
        let (colspan, rowspan) = if self.cells.saturating_add(colspan * rowspan) > MAX_SPANNED_CELLS
        {
            (1, 1)
        } else {
            (colspan, rowspan)
        };
        self.cells += colspan * rowspan;
        if self.rows.is_empty() {
            self.rows.push(Vec::new());
        }
        let row = self.rows.last_mut().expect("a row");
        // Skip the columns a `rowspan` cell above still covers.
        while self.covered.get(row.len()).is_some_and(|&n| n > 0) {
            self.covered[row.len()] -= 1;
            row.push(HtmlCell::default());
        }
        let col = row.len();
        row.push(HtmlCell::default());
        for _ in 1..colspan {
            row.push(HtmlCell {
                text: String::new(),
                spanned: true,
            });
        }
        if self.covered.len() < col + colspan {
            self.covered.resize(col + colspan, 0);
        }
        for c in col..col + colspan {
            self.covered[c] = rowspan - 1;
        }
        self.current = Some(col);
    }

    fn push_text(&mut self, text: &str) {
        let Some(col) = self.current else { return };
        if let Some(cell) = self.rows.last_mut().and_then(|r| r.get_mut(col)) {
            cell.text.push_str(text);
        }
    }

    /// The grid as a pipe table. Several header rows (pandas' MultiIndex
    /// columns, or a named index under them) become one, each column's
    /// labels joined top to bottom, since a pipe table has one header row.
    fn into_pipe_table(mut self) -> String {
        self.finish_row();
        let head_rows = self.head_rows.min(self.rows.len()).max(1);
        let cols = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return String::new();
        }
        let mut body = self.rows.split_off(head_rows.min(self.rows.len()));
        let head = self.rows;
        let mut header = vec![String::new(); cols];
        for row in &head {
            let mut left = String::new();
            for (c, cell) in row.iter().enumerate() {
                let text = if cell.spanned {
                    left.clone()
                } else {
                    cell.text.trim().to_string()
                };
                left = text.clone();
                if !text.is_empty() {
                    if !header[c].is_empty() {
                        header[c].push(' ');
                    }
                    header[c].push_str(&text);
                }
            }
        }
        let mut rows = vec![header];
        rows.extend(
            body.drain(..)
                .map(|r| r.into_iter().map(|cell| cell.text).collect()),
        );
        pipe_table(rows)
    }
}

/// The level of a heading tag name (`h1`..`h6`).
fn heading_level(name: &str) -> Option<usize> {
    match name.as_bytes() {
        [b'h', n @ b'1'..=b'6'] => Some((n - b'0') as usize),
        _ => None,
    }
}

/// HTML entities decoded; everything else, whitespace included, as is.
fn decode_entities(raw: &str) -> String {
    let mut text = String::new();
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        text.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                .ok()
                .and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        });
        match (decoded, end) {
            (Some(c), Some(e)) => {
                text.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                text.push('&');
                rest = &rest[1..];
            }
        }
    }
    text.push_str(rest);
    text
}

/// An HTML text run as Markdown text: entities decoded, whitespace
/// collapsed as a browser does, Markdown's own characters escaped.
fn html_text(raw: &str) -> String {
    let text = decode_entities(raw);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        // Whitespace between two tags still separates their text.
        return if text.is_empty() {
            text
        } else {
            String::from(" ")
        };
    }
    let mut out = crate::docx::md_escape(&collapsed);
    // Keep the spaces at either end: they separate this run from the
    // emphasis or text beside it.
    if text.starts_with(char::is_whitespace) {
        out.insert(0, ' ');
    }
    if text.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    out
}

/// `rows` as a Markdown pipe table, the first row its header.
fn pipe_table(rows: Vec<Vec<String>>) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let mut md = String::new();
    for (i, row) in rows.iter().enumerate() {
        md.push('|');
        for c in 0..cols {
            md.push(' ');
            md.push_str(row.get(c).map_or("", |s| s.trim()));
            md.push_str(" |");
        }
        md.push('\n');
        if i == 0 {
            md.push('|');
            md.push_str(&"---|".repeat(cols));
            md.push('\n');
        }
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nb(cells: &str) -> String {
        format!(
            r#"{{"nbformat":4,"metadata":{{"kernelspec":{{"language":"python"}}}},"cells":[{cells}]}}"#
        )
    }

    fn png_b64(w: u32, h: u32) -> String {
        use base64::Engine as _;
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(w, h)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    }

    fn all_text(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// One code cell whose single output carries `data`.
    fn rich_output(data: &str) -> (tempfile::TempDir, Vec<Line<'static>>, Vec<MdImage>, String) {
        let doc = nb(&format!(
            "{{\"cell_type\":\"code\",\"execution_count\":1,\"source\":[\"show()\"],\
              \"outputs\":[{{\"output_type\":\"display_data\",\"data\":{data}}}]}}"
        ));
        let tmp = tempfile::tempdir().unwrap();
        let mut reg = crate::highlight::LangRegistry::default();
        let (lines, images, _) =
            render(&doc, Theme::BLACK, &mut reg, None, tmp.path(), &[]).expect("parses");
        let text = all_text(&lines);
        (tmp, lines, images, text)
    }

    /// pandas' `groupby("region").agg({"units": ["sum", "mean"], "price":
    /// ["min", "max"]})._repr_html_()`, trimmed of its style block.
    const GROUPBY_HTML: &str = r#"<table border="1" class="dataframe">
  <thead>
    <tr>
      <th></th>
      <th colspan="2" halign="left">units</th>
      <th colspan="2" halign="left">price</th>
    </tr>
    <tr>
      <th></th>
      <th>sum</th>
      <th>mean</th>
      <th>min</th>
      <th>max</th>
    </tr>
    <tr>
      <th>region</th>
      <th></th>
      <th></th>
      <th></th>
      <th></th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <th>north</th>
      <td>255</td>
      <td>127</td>
      <td>9</td>
      <td>10</td>
    </tr>
    <tr>
      <th>south</th>
      <td>175</td>
      <td>87</td>
      <td>10</td>
      <td>11</td>
    </tr>
  </tbody>
</table>"#;

    /// pandas' `set_index(["region", "year"])._repr_html_()`: the shared
    /// `region` cell spans two rows.
    const SET_INDEX_HTML: &str = r#"<table border="1" class="dataframe">
  <thead>
    <tr style="text-align: right;">
      <th></th>
      <th></th>
      <th>units</th>
      <th>price</th>
    </tr>
    <tr>
      <th>region</th>
      <th>year</th>
      <th></th>
      <th></th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <th rowspan="2" valign="top">north</th>
      <th>2024</th>
      <td>120</td>
      <td>9</td>
    </tr>
    <tr>
      <th>2025</th>
      <td>135</td>
      <td>10</td>
    </tr>
    <tr>
      <th rowspan="2" valign="top">south</th>
      <th>2024</th>
      <td>80</td>
      <td>11</td>
    </tr>
    <tr>
      <th>2025</th>
      <td>95</td>
      <td>12</td>
    </tr>
  </tbody>
</table>"#;

    /// `parse` requires a JSON `cells` array, and `strip_ansi`
    /// removes CSI and OSC escape sequences while preserving plain text.
    #[test]
    fn notebook_detection_and_ansi_stripping() {
        for (label, input, expected) in [
            ("valid notebook", r#"{"cells":[],"nbformat":4}"#, true),
            ("missing cells", r#"{"nbformat":4}"#, false),
            ("plain text", "plain text", false),
            ("non-array cells", r#"{"cells":"nope"}"#, false),
        ] {
            assert_eq!(parse(input).is_some(), expected, "{label}");
        }
        for (label, input, expected) in [
            ("csi sgr", "a\u{1b}[31mred\u{1b}[0mb", "aredb"),
            ("osc title", "x\u{1b}]0;title\u{7}y", "xy"),
            ("plain", "plain", "plain"),
        ] {
            assert_eq!(strip_ansi(input), expected, "{label}");
        }
    }

    /// Markdown, raw, and code cells render in order with `In [n]` / `In [*]` /
    /// `In [ ]` headers, runnables only for code cells, and ANSI-stripped stream
    /// and traceback outputs (#1478).
    #[test]
    fn renders_markdown_raw_code_cells_and_streams() {
        let doc = nb(
            "{\"cell_type\":\"markdown\",\"source\":[\"# Head\\n\",\"body text\"]},\
             {\"cell_type\":\"raw\",\"source\":[\"raw cell text\\n\",\"\\\\section{Intro}\"]},\
             {\"cell_type\":\"code\",\"execution_count\":2,\"source\":[\"print(1)\\n\"],\
              \"outputs\":[{\"output_type\":\"stream\",\"text\":[\"out line\\n\"]},\
                           {\"output_type\":\"error\",\"traceback\":[\"\\u001b[31mBoom\\u001b[0m\"]}]},\
             {\"cell_type\":\"code\",\"execution_count\":null,\"source\":\"x = 1\",\"outputs\":[]}",
        );
        let tmp = tempfile::tempdir().unwrap();
        let mut reg = crate::highlight::LangRegistry::default();
        let (lines, images, runnables) =
            render(&doc, Theme::BLACK, &mut reg, None, tmp.path(), &[]).expect("parses");
        // Only code cells (indices 2 and 3) are runnable; markdown and raw cells are not.
        assert_eq!(runnables.len(), 2);
        assert_eq!(runnables[0].kernel_cell, Some(2));
        assert_eq!(runnables[0].code, "print(1)\n");
        assert_eq!(runnables[1].kernel_cell, Some(3));
        let frame = &lines[runnables[0].first_line];
        assert_eq!(frame.spans[0].content.as_ref(), crate::markdown::RUN_GLYPH);
        assert_eq!(frame.spans[1].content.as_ref(), "In [2]:");
        assert_eq!(
            lines[runnables[1].first_line].spans[1].content.as_ref(),
            "In [ ]:"
        );

        let text = all_text(&lines);
        let head = text.find("Head").expect(&text);
        let raw = text.find("raw cell text").expect(&text);
        let code = text.find("In [2]:").expect(&text);
        assert!(head < raw && raw < code, "cell order preserved:\n{text}");
        assert!(text.contains("body text"));
        assert!(text.contains("\\section{Intro}"), "shown as typed: {text}");
        assert!(text.contains("print"));
        assert!(text.contains("out line"));
        assert!(text.contains("Boom"), "traceback text survives: {text}");
        assert!(!text.contains('\u{1b}'), "ANSI stripped");
        assert!(images.is_empty());

        // Running or queued, the count reads `*`, as in Jupyter.
        let (running_lines, _, _) =
            render(&doc, Theme::BLACK, &mut reg, None, tmp.path(), &[2]).expect("parses");
        assert_eq!(
            running_lines[runnables[0].first_line].spans[1]
                .content
                .as_ref(),
            "In [*]:"
        );
    }

    /// #1478: Markdown cell `attachment:` images decode into scratch with or
    /// without a notebook folder (including `%20` names), while non-image/missing
    /// attachments, code cells, code spans, links, fences, and unused attachments
    /// are left untouched.
    #[test]
    fn markdown_attachments_rewrite_only_valid_image_destinations() {
        let doc = nb(&format!(
            "{{\"cell_type\":\"markdown\",\"source\":[\"Pasted:\\n\\n\",\"![shot.png](attachment:shot.png)\\n\\n\",\"![two](attachment:Screen%20Shot.png)\"],\
              \"attachments\":{{\"shot.png\":{{\"image/png\":\"{}\"}},\"Screen Shot.png\":{{\"image/png\":\"{}\"}}}}}}",
            png_b64(100, 50),
            png_b64(40, 40)
        ));
        let scratch = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut reg = crate::highlight::LangRegistry::default();
        for base in [None, Some(folder.path())] {
            let (lines, images, _) =
                render(&doc, Theme::BLACK, &mut reg, base, scratch.path(), &[]).expect("parses");
            assert_eq!(images.len(), 2, "{base:?}: {}", all_text(&lines));
            for img in &images {
                assert!(img.path.starts_with(scratch.path()), "{:?}", img.path);
                assert!(img.path.is_file());
            }
            assert_ne!(images[0].path, images[1].path);
            assert!(
                !all_text(&lines).contains("attachment:"),
                "{}",
                all_text(&lines)
            );
        }

        // Negative: non-image, invalid, missing, and code-cell attachments stay literal.
        let bad_doc = nb(&format!(
            "{{\"cell_type\":\"markdown\",\"source\":\"![n](attachment:notes.txt) ![m](attachment:missing.png)\",\
              \"attachments\":{{\"notes.txt\":{{\"text/plain\":\"hi\"}},\"bad.png\":{{\"image/png\":\"not base64!\"}}}}}},\
             {{\"cell_type\":\"code\",\"execution_count\":1,\"source\":\"s = '(attachment:shot.png)'\",\"outputs\":[],\
              \"attachments\":{{\"shot.png\":{{\"image/png\":\"{}\"}}}}}}",
            png_b64(10, 10)
        ));
        let bad_tmp = tempfile::tempdir().unwrap();
        let (lines, images, _) =
            render(&bad_doc, Theme::BLACK, &mut reg, None, bad_tmp.path(), &[]).expect("parses");
        let text = all_text(&lines);
        assert!(images.is_empty(), "{images:?}");
        for expected in [
            "(attachment:notes.txt)",
            "(attachment:missing.png)",
            "(attachment:shot.png)",
        ] {
            assert!(text.contains(expected), "missing {expected} in:\n{text}");
        }

        // Only parsed image destinations rewrite; unused attachments are never written.
        let source = "![s](attachment:shot.png)\n\n\
                      Write `![s](attachment:shot.png)` or [see](attachment:shot.png).\n\n\
                      ```\n![s](attachment:shot.png)\n```\n";
        let attachments: serde_json::Value = serde_json::from_str(&format!(
            "{{\"shot.png\":{{\"image/png\":\"{}\"}},\"unused.png\":{{\"image/png\":\"{}\"}}}}",
            png_b64(20, 10),
            png_b64(30, 30)
        ))
        .unwrap();
        let scope_tmp = tempfile::tempdir().unwrap();
        let out = with_attachments(source, Some(&attachments), scope_tmp.path());
        assert!(!out.starts_with("![s](attachment:"), "{out}");
        assert_eq!(
            out.matches("(attachment:shot.png)").count(),
            3,
            "code span, link and fence keep their text: {out}"
        );
        assert_eq!(
            std::fs::read_dir(scope_tmp.path()).unwrap().count(),
            1,
            "the unused attachment is not written"
        );
    }

    /// #1188: `display_data` picks the richest drawable MIME type (PNG/SVG to
    /// scratch reusing content hashes, Markdown, inline/table HTML hiding `<style>`)
    /// and falls back to `text/plain` when plain-only or rich data is unusable.
    #[test]
    fn rich_display_outputs_priority_and_fallbacks() {
        // PNG reserves empty overlay rows in scratch and reuses its hash-named file.
        let png_doc = nb(&format!(
            "{{\"cell_type\":\"code\",\"execution_count\":1,\"source\":[\"plot()\"],\
              \"outputs\":[{{\"output_type\":\"display_data\",\"data\":{{\"image/png\":\"{}\"}}}}]}}",
            png_b64(100, 50)
        ));
        let png_tmp = tempfile::tempdir().unwrap();
        let mut reg = crate::highlight::LangRegistry::default();
        let (lines, images, _) =
            render(&png_doc, Theme::BLACK, &mut reg, None, png_tmp.path(), &[]).expect("parses");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].rows, 18);
        assert!(images[0].path.is_file(), "decoded png written to scratch");
        for i in 0..images[0].rows as usize {
            assert!(lines[images[0].first_line + i].spans.is_empty());
        }
        let (_, again, _) =
            render(&png_doc, Theme::BLACK, &mut reg, None, png_tmp.path(), &[]).unwrap();
        assert_eq!(again[0].path, images[0].path);

        // SVG rasterizes to PNG in scratch, beating the text/plain fallback.
        let svg = r##"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"><rect width=\"80\" height=\"40\" fill=\"red\"/></svg>"##;
        let (_tmp, _, svg_images, svg_text) = rich_output(&format!(
            r##"{{"image/svg+xml":"{svg}","text/plain":"<IPython.core.display.SVG object>"}}"##
        ));
        assert_eq!(svg_images.len(), 1, "{svg_text}");
        assert!(svg_images[0].path.is_file());
        assert_eq!(
            svg_images[0].path.extension().and_then(|e| e.to_str()),
            Some("png")
        );
        assert!(!svg_text.contains("SVG object"), "{svg_text}");

        // Markdown beats text/plain and renders headings + tables.
        let (_tmp, _, _, md_text) = rich_output(
            r###"{"text/markdown":"## Result\n\n| a | b |\n|---|---|\n| 1 | 2 |",
                "text/plain":"<IPython.core.display.Markdown object>"}"###,
        );
        assert!(
            md_text.contains("Result") && !md_text.contains("##"),
            "heading rendered: {md_text}"
        );
        assert!(md_text.contains('│'), "table drawn: {md_text}");
        assert!(!md_text.contains("Markdown object"), "{md_text}");

        // Inline HTML renders emphasis and decodes entities, beating text/plain.
        let (_tmp, html_lines, _, html_text) = rich_output(
            r##"{"text/html":"<b>bold</b> and <i>more</i> &amp; done","text/plain":"<IPython.core.display.HTML object>"}"##,
        );
        assert!(html_text.contains("bold and more & done"), "{html_text}");
        assert!(!html_text.contains("<b>") && !html_text.contains("HTML object"));
        let bold = html_lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("bold"))
            .unwrap();
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));

        // Pandas HTML table hides `<style>` and decodes cell entities.
        let tbl_html = "<div><style scoped>.dataframe tbody tr th { vertical-align: top; }</style>\
            <table border=\\\"1\\\" class=\\\"dataframe\\\"><thead><tr><th></th><th>name</th><th>n</th></tr></thead>\
            <tbody><tr><th>0</th><td>apple</td><td>3</td></tr><tr><th>1</th><td>pear &lt;ripe&gt;</td><td>5</td></tr></tbody></table></div>";
        let (_tmp, _, _, tbl_text) = rich_output(&format!(
            r##"{{"text/html":"{tbl_html}","text/plain":"   name  n\n0  apple  3"}}"##
        ));
        assert!(!tbl_text.contains("vertical-align"), "{tbl_text}");
        let row = tbl_text
            .lines()
            .find(|l| l.contains("apple"))
            .expect(&tbl_text);
        assert!(row.contains('│') && row.contains('3'), "{tbl_text}");
        assert!(tbl_text.contains("pear <ripe>"), "{tbl_text}");

        // Plain-only and unusable rich outputs fall back to `text/plain`.
        for (label, data, expected) in [
            ("plain only", r##"{"text/plain":"42"}"##, "  42"),
            (
                "invalid svg",
                r##"{"image/svg+xml":"<svg nope","text/plain":"fallback one"}"##,
                "fallback one",
            ),
            (
                "style-only html",
                r##"{"text/html":"<style>p { color: red }</style>","text/plain":"fallback two"}"##,
                "fallback two",
            ),
        ] {
            let (_tmp, _, imgs, text) = rich_output(data);
            assert!(imgs.is_empty(), "{label}: unexpected images {imgs:?}");
            assert!(
                text.contains(expected),
                "{label}: missing {expected:?} in {text}"
            );
        }
    }

    /// #1615: `html_to_markdown` preserves `colspan`/`rowspan` MultiIndex tables
    /// (both in Markdown and rendered column alignment), keeps plain tables and
    /// inline HTML intact, caps corrupt spans, parses `span_attr` strictly by
    /// whole attribute name, and keeps `<pre>` lines, spacing, entities, and `<br>`.
    #[test]
    fn html_to_markdown_tables_spans_and_pre() {
        assert_eq!(
            html_to_markdown(GROUPBY_HTML),
            "| region | units sum | units mean | price min | price max |\n\
             |---|---|---|---|---|\n\
             | north | 255 | 127 | 9 | 10 |\n\
             | south | 175 | 87 | 10 | 11 |"
        );
        assert_eq!(
            html_to_markdown(SET_INDEX_HTML),
            "| region | year | units | price |\n\
             |---|---|---|---|\n\
             | north | 2024 | 120 | 9 |\n\
             |  | 2025 | 135 | 10 |\n\
             | south | 2024 | 80 | 11 |\n\
             |  | 2025 | 95 | 12 |"
        );

        // End-to-end rendered MultiIndex table puts 135 under units and 2025 under year.
        let html = SET_INDEX_HTML.replace('"', "\\\"").replace('\n', "\\n");
        let (_tmp, _, _, text) =
            rich_output(&format!(r##"{{"text/html":"{html}","text/plain":"x"}}"##));
        let cells = |needle: &str| -> Vec<String> {
            let row = text.lines().find(|l| l.contains(needle)).expect(&text);
            row.split('│').map(|c| c.trim().to_string()).collect()
        };
        let header = cells("units");
        let row = cells("135");
        let col = |cells: &[String], v: &str| cells.iter().position(|c| c == v);
        assert_eq!(col(&row, "135"), col(&header, "units"), "{text}");
        assert_eq!(col(&row, "2025"), col(&header, "year"), "{text}");

        // Plain tables, inline HTML, and corrupt span cap.
        for (label, input, expected) in [
            (
                "thead plain table",
                "<table><thead><tr><th></th><th>name</th></tr></thead>\
                 <tbody><tr><th>0</th><td>apple</td></tr></tbody></table>",
                "|  | name |\n|---|---|\n| 0 | apple |",
            ),
            (
                "no thead uses first row as header",
                "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>",
                "| a | b |\n|---|---|\n| c | d |",
            ),
            (
                "inline bold and code",
                "<b>bold</b> and <code>x</code>",
                "**bold** and `x`",
            ),
        ] {
            assert_eq!(html_to_markdown(input), expected, "{label}");
        }
        let huge = html_to_markdown(
            "<table><tr><td colspan=\"99999999\" rowspan=\"99999999\">a</td></tr><tr><td>b</td></tr></table>",
        );
        assert!(
            huge.len() < 10_000,
            "a corrupt span is capped: {} bytes",
            huge.len()
        );

        for (tag, attr, expected) in [
            ("td colspan=\"0\"", "colspan", 1),
            ("td colspan='3'", "colspan", 3),
            ("td data-colspan=\"2\"", "colspan", 1),
            ("td aria-colspan=\"2\"", "colspan", 1),
            ("td data-colspan=\"2\" colspan=\"3\"", "colspan", 3),
            ("td ROWSPAN=2", "rowspan", 2),
            ("td", "rowspan", 1),
        ] {
            assert_eq!(span_attr(tag, attr), expected, "{tag} ({attr})");
        }

        // Preformatted HTML keeps lines, spacing, entities, and `<br>` breaks.
        assert_eq!(
            html_to_markdown("<pre>step  loss\n   1  0.912\n   2  0.640</pre>"),
            "```\nstep  loss\n   1  0.912\n   2  0.640\n```"
        );
        assert_eq!(
            html_to_markdown("<pre>a<br>b<br/>c<BR class=\"x\">d</pre>"),
            "```\na\nb\nc\nd\n```"
        );
        let (_tmp, _, _, pre_text) = rich_output(
            r##"{"text/html":"<pre>step  loss\n   1  0.912\n   2  &lt;0.640&gt;</pre>","text/plain":"<HTML>"}"##,
        );
        assert!(pre_text.contains("step  loss"), "{pre_text}");
        assert!(pre_text.contains("   1  0.912"), "{pre_text}");
        assert!(pre_text.contains("<0.640>"), "entities decoded: {pre_text}");
        assert!(
            !pre_text.contains("loss 1"),
            "not joined onto one line: {pre_text}"
        );
    }

    /// #1167: huge stream and text/plain cell outputs are capped at
    /// `MAX_OUTPUT_LINES_PER_OUTPUT` with a truncation notice rather than
    /// emitting hundreds of thousands of `Line`s that pin CPU during idle
    /// `Paragraph` wrapping, and a giant multi-cell notebook stays within
    /// `MAX_OUTPUT_LINES_PER_NOTEBOOK`.
    #[test]
    fn large_notebook_outputs_are_capped_with_truncation_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let mut reg = crate::highlight::LangRegistry::new();
        let big_stream: Vec<String> = (0..2_000).map(|i| format!("row {i}\n")).collect();
        let nb = serde_json::json!({
            "nbformat": 4,
            "metadata": { "kernelspec": { "language": "python" } },
            "cells": [
                {
                    "cell_type": "code",
                    "execution_count": 1,
                    "source": ["print('lots')"],
                    "outputs": [
                        { "output_type": "stream", "name": "stdout", "text": big_stream }
                    ]
                },
                {
                    "cell_type": "code",
                    "execution_count": 2,
                    "source": ["'x' * 10000"],
                    "outputs": [
                        {
                            "output_type": "execute_result",
                            "data": { "text/plain": "x".repeat(MAX_OUTPUT_LINE_CHARS + 500) }
                        }
                    ]
                }
            ]
        });
        let (lines, _, _) = render(
            &nb.to_string(),
            Theme::default(),
            &mut reg,
            None,
            tmp.path(),
            &[],
        )
        .expect("notebook renders");
        assert!(
            lines.len() < MAX_OUTPUT_LINES_PER_OUTPUT + 40,
            "2,000-line stream should be capped near {MAX_OUTPUT_LINES_PER_OUTPUT}, got {}",
            lines.len()
        );
        let text: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let omitted = 2_000 - MAX_OUTPUT_LINES_PER_OUTPUT;
        assert!(
            text.contains(&format!(
                "{} more lines (output truncated",
                format_count(omitted)
            )),
            "missing truncation notice in:\n{}",
            &text[text.len().saturating_sub(400)..]
        );
        assert!(
            text.contains("(line truncated)"),
            "oversized single line should be truncated"
        );

        // Blank lines in ordinary stream output survive (#3039 review),
        // rich Markdown lines obey MAX_OUTPUT_LINE_CHARS, and thousands of
        // tiny stream outputs emit only ONE budget-exhausted notice.
        let mut many_outputs = Vec::with_capacity(MAX_OUTPUT_LINES_PER_NOTEBOOK + 200);
        many_outputs.push(serde_json::json!({
            "output_type": "stream",
            "name": "stdout",
            "text": "first\n\nsecond\n"
        }));
        many_outputs.push(serde_json::json!({
            "output_type": "display_data",
            "data": { "text/markdown": format!("`{}`", "m".repeat(MAX_OUTPUT_LINE_CHARS + 500)) }
        }));
        for i in 0..(MAX_OUTPUT_LINES_PER_NOTEBOOK + 150) {
            many_outputs.push(serde_json::json!({
                "output_type": "stream",
                "name": "stdout",
                "text": format!("tiny-{i}\n")
            }));
        }
        let nb2 = serde_json::json!({
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": { "kernelspec": { "language": "python" } },
            "cells": [{
                "cell_type": "code",
                "execution_count": 1,
                "source": ["pass"],
                "outputs": many_outputs,
            }]
        });
        let (lines2, _, _) = render(
            &nb2.to_string(),
            Theme::default(),
            &mut reg,
            None,
            tmp.path(),
            &[],
        )
        .expect("notebook 2 renders");
        let rendered2: Vec<String> = lines2
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        let first_idx = rendered2
            .iter()
            .position(|l| l.trim() == "first")
            .expect("first line rendered");
        assert_eq!(
            rendered2[first_idx + 1].trim(),
            "",
            "blank line between first and second must be preserved"
        );
        assert_eq!(rendered2[first_idx + 2].trim(), "second");
        assert!(
            rendered2
                .iter()
                .all(|l| l.chars().count() <= MAX_OUTPUT_LINE_CHARS + 32),
            "every rendered Markdown/stream line must stay within char cap"
        );
        let notice_count = rendered2
            .iter()
            .filter(|l| l.contains("notebook output limit reached"))
            .count();
        assert_eq!(
            notice_count, 1,
            "exhausted notebook budget must emit exactly one shared notice, got {notice_count}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_scratch_no_follow_refuses_symlinked_dir_and_sets_private_modes() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let sym = tmp.path().join("sym");
        std::os::unix::fs::symlink(&real, &sym).unwrap();
        assert!(!write_scratch_no_follow(
            &sym,
            &sym.join("nb-1.png"),
            b"png"
        ));
        assert!(!real.join("nb-1.png").exists());

        let clean = tmp.path().join("clean");
        let out = clean.join("nb-2.png");
        assert!(write_scratch_no_follow(&clean, &out, b"png"));
        assert_eq!(
            std::fs::symlink_metadata(&clean)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(&out)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

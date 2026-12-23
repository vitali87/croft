//! docx / odt read-only rich-text preview (#181): both formats are
//! zip + XML. The walker emits MARKDOWN from the document XML -
//! headings, emphasis, lists, tables, and embedded images (extracted
//! into the session scratch directory) - and the proven markdown
//! builder turns that into the preview's (lines, images) state, so
//! styling, wrapping, and the inline-image overlay all reuse. Nothing
//! edits or saves; fidelity is document STRUCTURE, not layout.

mod styles;
use quick_xml::events::Event;
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use styles::{List, ListItem, Numbering, Paragraph, StyledText, Styles, TextStyle, attr};

/// Source cap: these parse fully in memory. This bounds the DECOMPRESSED
/// bytes a member may yield, which is why it is generous.
pub const MAX_DOC_BYTES: u64 = 50 * 1024 * 1024;

const CONTENT_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_1;
const NORMALIZE_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_0;

/// Pre-parse cap on the FILE, checked before `ZipArchive::new` (#506).
///
/// A different limit from [`MAX_DOC_BYTES`], and conflating them is the bug
/// this fixes: that one bounds how much a member may DECOMPRESS to once the
/// archive is open, while the constructor's cost is the central-directory
/// parse it performs to open it at all. That parse allocates per member
/// before the entry count is knowable, so it cannot be bounded from the
/// inside.
///
/// A CRUDE PROXY, and the honest description of it. File size is not a
/// measure of parse cost: media is bytes without members, a crafted archive
/// is members without bytes. Measured against this 8 MB cap:
///
/// | shape | size | members | parse | verdict |
/// |---|---|---|---|---|
/// | crafted, empty members | 8.39 MB | 97,799 | 384 ms | ADMITTED |
/// | document of 600 KB photos | 12.3 MB | 21 | 0.19 ms | REFUSED |
///
/// The most expensive thing it admits costs about 2000x the cheapest thing
/// it blocks. It orders the two cases backwards: uncorrelated with cost
/// benignly, anti-correlated adversarially.
///
/// The benign threshold is a RANGE, not a number. Holding this cap fixed
/// and varying only the media size inside moves it 27x -- 165 members of
/// 50 KB images, 26 of 330 KB, 6 of 2 MB photographs. So do not read a
/// member count out of these rows and tune against it: any such figure
/// describes the fixture it came from, not the format.
///
/// The residual is explicit: a crafted archive of ~98k empty members fits
/// under this cap and still costs ~400 ms on the frame loop. Bounding the
/// real cost needs a member-count limit, which needs a partial
/// central-directory reader.
///
/// It stays at `ZIP_LIST_CAP` rather than being raised toward
/// [`MAX_DOC_BYTES`], although the rows above show size buys little. That
/// sibling's own doc accepts ~800 ms as its bounded worst case at this
/// value, so the ~400 ms this admits is INSIDE the budget #504 chose
/// deliberately for the same constructor. Raising this one would take the
/// same parse several times past that bound on one of its two routes,
/// break the alias that keeps them honest, and trade a recoverable refusal
/// for a longer freeze -- the direction the asymmetry below argues against.
///
/// It ships anyway because file size is the only thing checkable BEFORE the
/// call whose cost we are bounding: `ZipArchive::len()` exists, but only on
/// a constructed archive, so asking how many members there are costs
/// exactly what we are trying to avoid. Bounding the count properly needs a
/// partial central-directory reader, which is a design change rather than a
/// constant.
///
/// This is a TRADE, not an improvement. A large real document that opened
/// under the old 50 MB gate will now be refused. The justification is the
/// asymmetry of the two failures: a refused document is recoverable -- it
/// opens in the hex viewer and says why -- and a frame loop frozen inside
/// the parse is not.
///
/// Aliased to `archive::ZIP_LIST_CAP` rather than repeating its value: it
/// is the same parse reached by a second route, the editor's docx/odt
/// branch, which `croft view` (#362) makes reachable from any pane. One
/// definition means the two cannot drift.
pub const MAX_DOC_LISTING_BYTES: u64 = crate::archive::ZIP_LIST_CAP;

/// Whether the preview declined this file only because of its SIZE (#506),
/// as opposed to not recognising it. The cascade needs the distinction:
/// `archive::kind_from_ext` claims `.zip`/`.jar`/`.whl` and NOT `.docx`
/// or `.odt`, so an over-cap document does not reach the archive route
/// and cannot pick up that route's cap refusal. Without this it falls
/// past every viewer to hex with nothing said, which is the silent dump
/// #504 added `route_note` to prevent.
pub fn is_past_listing_cap(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    // The cap is the one the route reading these bytes applies, and the bytes
    // pick the route, not the name: a Word 97 compound file is no zip, while
    // a docx named `.doc` is one (#1979).
    let cap = if is_word97(path) {
        MAX_DOC_BYTES
    } else {
        MAX_DOC_LISTING_BYTES
    };
    extension_is_doc(ext) && std::fs::metadata(path).is_ok_and(|m| m.len() > cap)
}

/// Whether `path` is a compound file, the container of a Word 97-2003
/// `.doc`, which [`crate::word97`] reads instead of the zip walker.
fn is_word97(path: &Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && crate::word97::is_compound_file(&head)
}

pub fn extension_is_doc(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "docx" | "odt" | "doc")
}

/// Escape markdown metacharacters in document text (#200 review): the
/// walker SYNTHESISES markdown, so literal #, -, *, _, |, etc. in the
/// document must not become structure.
pub(crate) fn md_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_md_meta(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether `c` is markdown structure, which [`md_escape`] escapes.
pub(crate) fn is_md_meta(c: char) -> bool {
    matches!(
        c,
        '\\' | '`' | '*' | '_' | '#' | '|' | '[' | ']' | '<' | '>' | '~'
    )
}

fn read_member(z: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    // Cap the DECOMPRESSED bytes (#200 review): the on-disk cap says
    // nothing about what a crafted member inflates to.
    let mut s = String::new();
    let member = z.by_name(name).ok()?;
    let mut limited = member.take(MAX_DOC_BYTES + 1);
    limited.read_to_string(&mut s).ok()?;
    (s.len() as u64 <= MAX_DOC_BYTES).then_some(s)
}

/// Extract an embedded image into `scratch` (hash-named) and return
/// its path.
fn extract_image(
    z: &mut zip::ZipArchive<std::fs::File>,
    member: &str,
    scratch: &mut dyn FnMut() -> Option<PathBuf>,
    used_scratch: &mut Option<PathBuf>,
) -> Option<PathBuf> {
    let mut bytes = Vec::new();
    let m = z.by_name(member).ok()?;
    let mut limited = m.take(MAX_DOC_BYTES + 1);
    limited.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_DOC_BYTES {
        return None;
    }
    image::load_from_memory(&bytes).ok()?;
    let dir = match used_scratch {
        Some(existing) => existing.clone(),
        None => {
            let fresh = scratch()?;
            *used_scratch = Some(fresh.clone());
            fresh
        }
    };
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    let ext = Path::new(member)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("png");
    let path = dir.join(format!("doc-{:016x}.{ext}", h.finish()));
    crate::paths::write_private_no_follow(&dir, &path, &bytes).ok()?;
    Some(path)
}

/// Convert the document into markdown text, requesting a scratch directory
/// lazily only when an embedded image is actually extracted.
pub fn to_markdown_lazy(
    path: &Path,
    scratch: &mut dyn FnMut() -> Option<PathBuf>,
) -> Option<(String, Option<PathBuf>)> {
    // A Word 97-2003 `.doc` is a compound file, read by its own walker
    // (#1979). Decided by the bytes, not the name: a `.doc` that is really
    // a docx goes on to the zip route below.
    if is_word97(path) {
        return crate::word97::to_markdown(path).map(|md| (md, None));
    }
    let meta = std::fs::metadata(path).ok()?;
    // Before the open, not after: the constructor below is where the
    // per-member central-directory cost is paid (#506).
    if meta.len() > MAX_DOC_LISTING_BYTES {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    let mut z = zip::ZipArchive::new(f).ok()?;
    let mut used_scratch = None;
    if let Some(xml) = read_member(&mut z, "word/document.xml") {
        let rels = read_member(&mut z, "word/_rels/document.xml.rels").unwrap_or_default();
        let md = docx_to_md(&xml, &rels, &mut z, scratch, &mut used_scratch);
        return Some((md, used_scratch));
    }
    if let Some(xml) = read_member(&mut z, "content.xml") {
        let md = odt_to_md(&xml, &mut z, scratch, &mut used_scratch);
        return Some((md, used_scratch));
    }
    None
}

/// Convert the document into markdown text plus the scratch dir images
/// resolve against. `None` when the file is not a recognisable
/// docx/odt/doc.
#[cfg_attr(not(test), allow(dead_code))]
pub fn to_markdown(path: &Path, scratch: &Path) -> Option<String> {
    to_markdown_lazy(path, &mut || Some(scratch.to_path_buf())).map(|(md, _)| md)
}

#[derive(Default)]
struct Targets {
    images: HashMap<String, String>,
    links: HashMap<String, String>,
}

/// Validate and Markdown-escape a hyperlink destination in one pass, stopping
/// early once the escaped result would exceed `max_len`.
fn sanitize_link_url(raw: &str, max_len: usize) -> Option<String> {
    let url = raw.trim();
    if url.len() > max_len
        || !(url.starts_with("https://")
            || url.starts_with("http://")
            || url.starts_with("mailto:")
            || url.starts_with('#'))
    {
        return None;
    }
    let mut out = String::with_capacity(url.len());
    for ch in url.chars() {
        if ch.is_control() {
            return None;
        }
        match ch {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\\' => out.push_str("%5C"),
            '|' => out.push_str("%7C"),
            other => out.push(other),
        }
        if out.len() > max_len {
            return None;
        }
    }
    Some(out)
}

/// Keep external hyperlinks separate from internal media members.
fn rel_targets(rels: &str) -> Targets {
    let mut out = Targets::default();
    let mut r = quick_xml::Reader::from_str(rels);
    let dec = r.decoder();
    while let Ok(event) = r.read_event() {
        match event {
            Event::Empty(e) | Event::Start(e) if e.local_name().as_ref() == b"Relationship" => {
                let (Some(id), Some(path)) = (attr(&e, dec, b"Id"), attr(&e, dec, b"Target"))
                else {
                    continue;
                };
                if attr(&e, dec, b"Type").is_some_and(|t| t.ends_with("/hyperlink")) {
                    if let Some(safe) = sanitize_link_url(&path, MAX_DOC_BYTES as usize) {
                        out.links.insert(id, safe);
                    }
                } else if attr(&e, dec, b"TargetMode").as_deref() != Some("External") {
                    out.images
                        .insert(id, format!("word/{}", path.trim_start_matches("./")));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

struct Link {
    start: usize,
    url: String,
}

impl Link {
    /// Start a hyperlink from an already-sanitized DOCX relationship target.
    /// Once `budget` cannot fit `url`, returns immediately in O(1) without
    /// scanning or allocating.
    fn begin_prepared(text: &mut StyledText, url: &str, budget: &mut usize) -> Option<Self> {
        *budget = budget.checked_sub(url.len())?;
        let start = text.flushed_mut().len();
        Some(Self {
            start,
            url: url.to_owned(),
        })
    }

    fn begin(text: &mut StyledText, url: &str, budget: &mut usize) -> Option<Self> {
        // A short attribute can repeat a long URL. Check remaining budget
        // before scanning or escaping; once exhausted, keep ordinary text.
        let url = sanitize_link_url(url, *budget)?;
        *budget -= url.len();
        let start = text.flushed_mut().len();
        Some(Self { start, url })
    }

    fn finish(self, text: &mut StyledText) {
        let out = text.flushed_mut();
        let label = out.split_off(self.start);
        if label.trim().is_empty() {
            out.push_str(&label);
            return;
        }
        out.push('[');
        out.push_str(&label);
        out.push_str("](");
        out.push_str(&self.url);
        out.push(')');
    }
}

/// Quick-XML reports character references separately from text events.
fn reference(r: &quick_xml::events::BytesRef<'_>) -> Option<String> {
    let name = r.xml_content(CONTENT_XML_VERSION).ok()?;
    quick_xml::escape::unescape(&format!("&{name};"))
        .ok()
        .map(|v| v.into_owned())
}

/// Most copies a `number-*-repeated` count may make. LibreOffice pads a row
/// to the sheet's full width (and a table to its full height) this way, so
/// the count can be a million; the trailing blanks are trimmed anyway.
const MAX_REPEAT: usize = 256;

/// The count in attribute `name` (a span or repeat), at least 1.
fn attr_count(
    e: &quick_xml::events::BytesStart,
    dec: quick_xml::encoding::Decoder,
    name: &[u8],
) -> usize {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                .ok()?
                .parse()
                .ok()
        })
        .unwrap_or(1)
        .clamp(1, MAX_REPEAT)
}

/// Repeat the last item until it appears `n` times in all.
fn repeat_last<T: Clone>(items: &mut Vec<T>, n: usize) {
    if let Some(last) = items.last().cloned() {
        items.extend(std::iter::repeat_n(last, n.saturating_sub(1)));
    }
}

/// The most cells a previewed table is written with, rows times columns.
///
/// Every row is padded to the widest one, so the cells written are not the
/// cells the document holds: one wide row and many empty ones multiply. A
/// real table sits far below this; a crafted one of a few megabytes could
/// otherwise ask for trillions of cells (#1979 review).
pub(crate) const MAX_TABLE_CELLS: usize = 100_000;

/// Write `rows` as a pipe table, header first. Trailing columns and rows
/// with nothing in them are dropped, so padding never widens the table.
/// Past [`MAX_TABLE_CELLS`], or when the caller already dropped some of the
/// table (`cut`), the rest is left out and a note under the table says so.
pub(crate) fn push_table(md: &mut String, mut rows: Vec<Vec<String>>, mut cut: bool) {
    let mut cols = rows
        .iter()
        .filter_map(|r| r.iter().rposition(|c| !c.is_empty()))
        .max()
        .map_or(0, |last| last + 1);
    while rows.last().is_some_and(|r| r.iter().all(String::is_empty)) {
        rows.pop();
    }
    if cols == 0 || rows.is_empty() {
        return;
    }
    if cols > MAX_TABLE_CELLS {
        cols = MAX_TABLE_CELLS;
        cut = true;
    }
    let max_rows = MAX_TABLE_CELLS / cols;
    if rows.len() > max_rows {
        rows.truncate(max_rows);
        cut = true;
    }
    for (i, row) in rows.iter().enumerate() {
        md.push('|');
        for c in 0..cols {
            md.push_str(row.get(c).map(String::as_str).unwrap_or(""));
            md.push('|');
        }
        md.push('\n');
        if i == 0 {
            md.push('|');
            for _ in 0..cols {
                md.push_str("---|");
            }
            md.push('\n');
        }
    }
    md.push('\n');
    if cut {
        md.push_str("*The rest of this table is too large to preview.*\n\n");
    }
}

/// Open `<w:tbl>` frame on the `.docx` walker's table stack (#1145).
struct DocxTable {
    rows: Vec<Vec<String>>,
    /// How many grid columns the open cell covers (`<w:gridSpan>`, #1225).
    span: usize,
    /// Some nested-table text in this table was clipped at
    /// [`MAX_NESTED_TABLE_BYTES`], so the preview must say the table is not
    /// shown in full.
    cut: bool,
}

/// Maximum tracked `.docx` table nesting depth (#1145). Deeper nested tables
/// stream directly into the deepest tracked cell so a crafted deeply nested
/// document cannot trigger quadratic cell-copying.
const MAX_NESTED_TABLE_DEPTH: usize = 8;

/// Byte cap for nested-table text flattened into a single outer Markdown table
/// cell (#1145). Only nested content is capped: an ordinary top-level cell
/// keeps all of its own text, and any clip is reported under the table.
const MAX_NESTED_TABLE_BYTES: usize = 64 * 1024;

/// Append `text` to a table cell, space-separated from what is already there.
/// With a `limit`, the cell stops at that many bytes and the clip point is
/// marked with `…`. Returns whether any of `text` was dropped, so the caller
/// can flag the table as cut and the preview says so (#1145).
fn push_cell_text(cell: &mut String, text: &str, limit: Option<usize>) -> bool {
    if text.is_empty() {
        return false;
    }
    let sep = usize::from(!cell.is_empty());
    let Some(limit) = limit.filter(|&l| cell.len() + sep + text.len() > l) else {
        if sep == 1 {
            cell.push(' ');
        }
        cell.push_str(text);
        return false;
    };
    let mut end = limit.saturating_sub(cell.len() + sep);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    // `md_escape` writes `\` before metacharacters: a clip must not keep the
    // escape and drop the character it escapes.
    let trailing = text[..end]
        .bytes()
        .rev()
        .take_while(|&b| b == b'\\')
        .count();
    end -= trailing % 2;
    if end > 0 {
        if sep == 1 {
            cell.push(' ');
        }
        cell.push_str(&text[..end]);
    }
    if !cell.ends_with('\u{2026}') {
        cell.push('\u{2026}');
    }
    true
}

/// Open `<w:p>` frame on the `.docx` walker's paragraph stack (#1145), so
/// nested paragraphs (e.g. inside text boxes) do not wipe the enclosing
/// paragraph's text.
#[derive(Default)]
struct DocxPara {
    text: StyledText,
    style: Paragraph,
    link: Option<Link>,
    /// Active tracked table stack depth (`tables.len()`) when this paragraph
    /// opened, so a table inside a text box inside an outer paragraph routes
    /// its cell paragraphs into the table cell rather than the outer paragraph.
    table_depth: usize,
}

/// Flatten a nested table's non-empty cells into single-line text suitable for
/// placement inside an outer Markdown pipe-table cell (which cannot nest pipe
/// tables or contain unescaped `|`) (#1145).
fn flatten_nested_table(rows: &[Vec<String>]) -> String {
    let mut flat_rows = Vec::new();
    for row in rows {
        let cells: Vec<&str> = row
            .iter()
            .map(String::as_str)
            .filter(|c| !c.is_empty())
            .collect();
        if !cells.is_empty() {
            flat_rows.push(cells.join(" \u{00b7} "));
        }
    }
    flat_rows.join("; ")
}

/// Positions of field openings without a matching end. A broken field
/// must not suppress the rest of the story. Documents without complex
/// fields skip the extra XML walk.
fn unmatched_fields(xml: &str) -> Vec<u64> {
    let mut stack = Vec::new();
    if !xml.contains("fldChar") {
        return stack;
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut deleted = 0usize;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Eof => break,
            Event::Start(ref e) if matches!(e.local_name().as_ref(), b"del" | b"moveFrom") => {
                deleted += 1
            }
            Event::End(ref e) if matches!(e.local_name().as_ref(), b"del" | b"moveFrom") => {
                deleted = deleted.saturating_sub(1)
            }
            Event::Start(e) | Event::Empty(e)
                if deleted == 0 && e.local_name().as_ref() == b"fldChar" =>
            {
                for a in e.attributes().flatten() {
                    if a.key.local_name().as_ref() == b"fldCharType"
                        && let Ok(v) =
                            a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, reader.decoder())
                    {
                        match v.as_ref() {
                            "begin" => stack.push(reader.buffer_position()),
                            "end" => {
                                stack.pop();
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    stack
}

fn docx_to_md(
    xml: &str,
    rels: &str,
    z: &mut zip::ZipArchive<std::fs::File>,
    scratch: &mut dyn FnMut() -> Option<PathBuf>,
    used_scratch: &mut Option<PathBuf>,
) -> String {
    let targets = rel_targets(rels);
    let styles = Styles::word(&read_member(z, "word/styles.xml").unwrap_or_default());
    let numbering = Numbering::read(&read_member(z, "word/numbering.xml").unwrap_or_default());
    let mut list = List::default();
    let mut link_budget = MAX_DOC_BYTES as usize;
    let mut md = String::new();
    let mut r = quick_xml::Reader::from_str(xml);
    let dec = r.decoder();
    let mut para_stack: Vec<DocxPara> = Vec::new();
    // Flatten deeper text boxes into the innermost tracked paragraph,
    // bounding the number of times any run can be copied on the way out.
    const MAX_PARAGRAPH_DEPTH: usize = 16;
    let mut extra_paragraphs = 0usize;
    let mut unmatched = unmatched_fields(xml).into_iter().peekable();
    let mut run = TextStyle::default();
    let mut in_text = false;
    let mut in_rpr = false;
    let mut tables: Vec<DocxTable> = Vec::new();
    // Tracked deletions (`<w:del>`, `<w:delText>`, `<w:moveFrom>`) and field
    // instructions (`<w:instrText>`, `<w:delInstrText>`, `<w:fldData>`, and
    // complex fields between `begin` and `separate`) are hidden in Word's
    // final view and must not render as live body text (#1145).
    let mut del_depth = 0usize;
    let mut hidden_text_depth = 0usize;
    // Stack of open complex fields (`<w:fldChar>`): `false` while reading
    // instructions (`begin`..`separate`), `true` once past `separate` (result).
    // `instr_fields` tracks how many stack entries are `false` so every text
    // event checks instruction state in O(1) time (#1145).
    let mut field_stack: Vec<bool> = Vec::new();
    let mut instr_fields = 0usize;
    let mut table_nesting = 0usize;
    while let Ok(ev) = r.read_event() {
        let is_start = matches!(&ev, Event::Start(_));
        match &ev {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"del" | b"moveFrom" if is_start => del_depth += 1,
                b"delText" | b"instrText" | b"delInstrText" | b"fldData" if is_start => {
                    hidden_text_depth += 1;
                }
                b"fldChar" if del_depth == 0 => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == b"fldCharType"
                            && let Ok(v) =
                                a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                        {
                            match v.as_ref() {
                                "begin" => {
                                    if unmatched.next_if_eq(&r.buffer_position()).is_some() {
                                        // Keep a stack entry so a separator cannot
                                        // switch an enclosing field to its result.
                                        field_stack.push(true);
                                    } else {
                                        field_stack.push(false);
                                        instr_fields += 1;
                                    }
                                }
                                "separate" => {
                                    if let Some(top) = field_stack.last_mut()
                                        && !*top
                                    {
                                        *top = true;
                                        instr_fields = instr_fields.saturating_sub(1);
                                    }
                                }
                                "end" => {
                                    if let Some(in_result) = field_stack.pop()
                                        && !in_result
                                    {
                                        instr_fields = instr_fields.saturating_sub(1);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"p" if is_start && para_stack.len() == MAX_PARAGRAPH_DEPTH => {
                    extra_paragraphs += 1;
                    if let Some(p) = para_stack.last_mut()
                        && !p.text.is_empty()
                        && !p.text.ends_with(' ')
                    {
                        p.text.push_raw_char(' ');
                    }
                }
                b"p" if is_start => para_stack.push(DocxPara {
                    table_depth: tables.len(),
                    ..DocxPara::default()
                }),
                b"gridSpan" if table_nesting == tables.len() => {
                    if let Some(t) = tables.last_mut() {
                        t.span = attr_count(e, dec, b"val");
                    }
                }
                b"rPr" if is_start => in_rpr = true,
                b"t" if is_start => in_text = true,
                b"r" if is_start => run = TextStyle::default(),
                b"rStyle" if in_rpr => {
                    if let Some(id) = attr(e, dec, b"val") {
                        run = run.over(styles.resolve(&id).run);
                    }
                }
                b"b" | b"i" | b"u" | b"strike" | b"dstrike" if in_rpr => run.word(e, dec),
                b"pStyle" => {
                    if let Some(p) = para_stack.last_mut()
                        && let Some(id) = attr(e, dec, b"val")
                    {
                        p.style = styles.resolve(&id);
                    }
                }
                b"numPr" | b"ilvl" | b"numId" | b"outlineLvl" => {
                    if let Some(p) = para_stack.last_mut() {
                        p.style.property(e, dec);
                    }
                }
                b"hyperlink" if is_start && del_depth == 0 && instr_fields == 0 => {
                    if let Some(p) = para_stack.last_mut()
                        && let Some(id) = attr(e, dec, b"id")
                        && let Some(url) = targets.links.get(&id)
                    {
                        p.link = Link::begin_prepared(&mut p.text, url, &mut link_budget);
                    }
                }
                b"br" | b"cr" | b"tab"
                    if !in_rpr && del_depth == 0 && hidden_text_depth == 0 && instr_fields == 0 =>
                {
                    if let Some(p) = para_stack.last_mut() {
                        if e.local_name().as_ref() == b"tab" {
                            if attr(e, dec, b"pos").is_none() {
                                p.text.push_raw("    ");
                            }
                        } else if p.table_depth > 0 {
                            p.text.push_raw_char(' ');
                        } else {
                            p.text.push_raw("  \n");
                        }
                    }
                }
                b"tbl" if is_start => {
                    table_nesting += 1;
                    if table_nesting <= MAX_NESTED_TABLE_DEPTH {
                        tables.push(DocxTable {
                            rows: Vec::new(),
                            span: 1,
                            cut: false,
                        });
                    }
                }
                b"tr" if is_start && table_nesting == tables.len() => {
                    if let Some(t) = tables.last_mut() {
                        t.rows.push(Vec::new());
                    }
                }
                b"tc" if table_nesting == tables.len() => {
                    if let Some(t) = tables.last_mut() {
                        t.span = 1;
                        if let Some(row) = t.rows.last_mut() {
                            row.push(String::new());
                        }
                    }
                }
                b"blip" if del_depth == 0 => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == b"embed"
                            && let Ok(id) =
                                a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                            && let Some(member) = targets.images.get(id.as_ref())
                            && let Some(p) = extract_image(z, member, scratch, used_scratch)
                            && let Some(para) = para_stack.last_mut()
                        {
                            para.text.push_raw(&format!("![image]({})", p.display()));
                        }
                    }
                }
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                b"del" | b"moveFrom" => del_depth = del_depth.saturating_sub(1),
                b"delText" | b"instrText" | b"delInstrText" | b"fldData" => {
                    hidden_text_depth = hidden_text_depth.saturating_sub(1);
                }
                b"rPr" => in_rpr = false,
                b"r" => run = TextStyle::default(),
                b"t" => in_text = false,
                b"hyperlink" => {
                    if let Some(p) = para_stack.last_mut()
                        && let Some(link) = p.link.take()
                    {
                        link.finish(&mut p.text);
                    }
                }
                b"p" if extra_paragraphs > 0 => extra_paragraphs -= 1,
                b"p" => {
                    let Some(mut finished) = para_stack.pop() else {
                        continue;
                    };
                    let text = finished.text.finish().trim();
                    // Cells of a nested table, and text streamed in from tables
                    // nested past the depth cap, are nested content and capped;
                    // an ordinary top-level cell keeps all of its text.
                    let nested = tables.len() > 1 || table_nesting > tables.len();
                    if let Some(outer) = para_stack.last_mut()
                        && outer.table_depth == finished.table_depth
                    {
                        if !text.is_empty() {
                            if !outer.text.is_empty() {
                                outer.text.push_raw_char(' ');
                            }
                            outer.text.push_raw(text);
                        }
                    } else if finished.table_depth > 0
                        && let Some(t) = tables.last_mut()
                        && let Some(cell) = t.rows.last_mut().and_then(|r| r.last_mut())
                    {
                        if push_cell_text(cell, text, nested.then_some(MAX_NESTED_TABLE_BYTES)) {
                            t.cut = true;
                        }
                    } else if !text.is_empty() {
                        if let Some(heading) = finished.style.heading.filter(|n| *n > 0) {
                            list.break_block(&mut md);
                            md.push_str(&"#".repeat(heading.min(6)));
                            md.push(' ');
                            list.push(&mut md, text, None);
                        } else {
                            list.push(&mut md, text, finished.style.list(&numbering));
                        }
                    }
                }
                // A merged cell holds every grid column it covers, so the
                // cells after it stay under their own headers.
                b"tc" if table_nesting == tables.len() => {
                    if let Some(t) = tables.last_mut() {
                        if let Some(row) = t.rows.last_mut() {
                            row.extend(std::iter::repeat_n(
                                String::new(),
                                t.span.saturating_sub(1),
                            ));
                        }
                        t.span = 1;
                    }
                }
                b"tbl" => {
                    if table_nesting == tables.len()
                        && let Some(finished) = tables.pop()
                    {
                        let parent_is_top = tables.len() == 1;
                        if let Some(parent) = tables.last_mut()
                            && let Some(cell) = parent.rows.last_mut().and_then(|r| r.last_mut())
                        {
                            let flat = flatten_nested_table(&finished.rows);
                            // A top-level cell keeps its own text in full;
                            // only the nested table is capped.
                            let own = if parent_is_top { cell.len() } else { 0 };
                            let limit = own + MAX_NESTED_TABLE_BYTES;
                            let clipped = push_cell_text(cell, &flat, Some(limit));
                            parent.cut |= finished.cut || clipped;
                        } else {
                            list.break_block(&mut md);
                            push_table(&mut md, finished.rows, finished.cut);
                        }
                    }
                    table_nesting = table_nesting.saturating_sub(1);
                }
                _ => {}
            },
            Event::Text(_) | Event::GeneralRef(_) | Event::CData(_)
                if in_text && del_depth == 0 && hidden_text_depth == 0 && instr_fields == 0 =>
            {
                let value = match &ev {
                    Event::Text(t) => t.xml_content(CONTENT_XML_VERSION).ok(),
                    Event::CData(t) => t.decode().ok(),
                    Event::GeneralRef(r) => reference(r).map(std::borrow::Cow::Owned),
                    _ => None,
                };
                if let Some(text) = value
                    && let Some(para) = para_stack.last_mut()
                {
                    let style = if para.style.heading.unwrap_or(0) > 0 {
                        run
                    } else {
                        run.over(para.style.run)
                    };
                    para.text.push(style, &text);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    list.finish(&mut md);
    md
}

/// Space count on an ODF `<text:s/>` element (`text:c`, defaulting to 1 when
/// omitted and allowing explicit `0`). Capped so a crafted attribute cannot
/// allocate an unbounded string.
fn odt_space_count(e: &quick_xml::events::BytesStart<'_>, dec: quick_xml::Decoder) -> usize {
    for a in e.attributes().flatten() {
        if a.key.local_name().as_ref() == b"c"
            && let Ok(v) = a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
        {
            return v.trim().parse::<usize>().unwrap_or(1).min(64);
        }
    }
    1
}

#[derive(Default)]
struct OdtPara {
    text: StyledText,
    styles: Vec<TextStyle>,
    link: Option<Link>,
    heading: usize,
    in_table_cell: bool,
    deferred_blocks: Vec<String>,
}

#[derive(Default)]
struct OdtNote {
    citation: String,
    in_citation: bool,
    in_body: bool,
    para_stack: Vec<String>,
    body_paras: Vec<String>,
}

fn odt_to_md(
    xml: &str,
    z: &mut zip::ZipArchive<std::fs::File>,
    scratch: &mut dyn FnMut() -> Option<PathBuf>,
    used_scratch: &mut Option<PathBuf>,
) -> String {
    let mut md = String::new();
    let mut r = quick_xml::Reader::from_str(xml);
    let dec = r.decoder();
    // Stack of open paragraphs/headings so nested `<text:p>` elements (e.g.
    // inside `<draw:text-box>`) never clear or corrupt the enclosing paragraph
    // (#1146).
    let mut para_stack: Vec<OdtPara> = Vec::new();
    let mut note_stack: Vec<OdtNote> = Vec::new();
    let mut footnotes: Vec<(String, String)> = Vec::new();
    // Labels already given out, and the next number to try for a note whose
    // citation is empty or taken (at least one past the notes so far). The
    // counter only moves forward, so every note costs one set lookup plus
    // its share of a single upward walk, not a scan of every earlier note.
    let mut used_labels: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut next_label = 1usize;
    // Depth inside ignored subtrees (`text:tracked-changes`, `office:annotation`,
    // non-body metadata/style containers). Incremented only on `Event::Start`.
    let mut skip_depth = 0usize;
    let mut styles = Styles::default();
    styles.read_odt(&read_member(z, "styles.xml").unwrap_or_default());
    styles.read_odt(xml);
    let mut list = List::default();
    let mut levels: Vec<(u32, [bool; 9])> = Vec::new();
    let mut next_list_id = 1u32;
    let mut last_list_id: Option<u32> = None;
    let mut link_budget = MAX_DOC_BYTES as usize;
    let mut table: Option<Vec<Vec<String>>> = None;
    // How many paragraphs were open when the current table cell opened. A
    // paragraph opened at exactly that depth is the cell's own content and
    // joins the cell, even when the whole table sits in a text box anchored
    // inside an outer paragraph; a deeper one (a text box inside the cell's
    // paragraph) is not.
    let mut cell_para_depth: Option<usize> = None;
    // The open row's and cell's `number-*-repeated` counts.
    let mut row_repeat = 1usize;
    let mut cell_repeat = 1usize;
    let push_text = |text: &str, para_stack: &mut Vec<OdtPara>, note_stack: &mut Vec<OdtNote>| {
        if let Some(note) = note_stack.last_mut() {
            if note.in_citation {
                note.citation.push_str(text);
            } else if note.in_body {
                if note.para_stack.is_empty() {
                    note.para_stack.push(String::new());
                }
                if let Some(p) = note.para_stack.last_mut() {
                    p.push_str(&md_escape(text));
                }
            }
        } else if let Some(p) = para_stack.last_mut() {
            let style = p.styles.last().copied().unwrap_or_default();
            p.text.push(style, text);
        }
    };

    while let Ok(ev) = r.read_event() {
        let empty = matches!(&ev, Event::Empty(_));
        if skip_depth > 0 {
            match ev {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                Event::Eof => break,
                _ => {}
            }
            continue;
        }
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let local = e.local_name();
                let name = local.as_ref();
                // Skip whole non-live / non-body subtrees (`tracked-changes`,
                // review `annotation`s, `change-info`, styles, scripts, forms).
                if !empty
                    && matches!(
                        name,
                        b"tracked-changes"
                            | b"deletion"
                            | b"annotation"
                            | b"change-info"
                            | b"automatic-styles"
                            | b"font-face-decls"
                            | b"scripts"
                            | b"forms"
                    )
                {
                    skip_depth = 1;
                    continue;
                }
                if name == b"note" {
                    if !empty {
                        note_stack.push(OdtNote::default());
                    }
                    continue;
                }
                if let Some(note) = note_stack.last_mut() {
                    match name {
                        b"note-citation" if !empty => note.in_citation = true,
                        b"note-body" if !empty => note.in_body = true,
                        b"p" | b"h" if !empty && note.in_body => {
                            note.para_stack.push(String::new());
                        }
                        b"tab" if note.in_body => {
                            if let Some(p) = note.para_stack.last_mut() {
                                p.push(' ');
                            }
                        }
                        b"line-break" if note.in_body => {
                            if let Some(p) = note.para_stack.last_mut() {
                                p.push(' ');
                            }
                        }
                        b"s" if note.in_body => {
                            if let Some(p) = note.para_stack.last_mut() {
                                let n = odt_space_count(e, dec);
                                p.extend(std::iter::repeat_n(' ', n));
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                match name {
                    b"table" if !empty => {
                        table = Some(Vec::new());
                        cell_para_depth = None;
                    }
                    b"table-row" => {
                        if let Some(t) = table.as_mut() {
                            t.push(Vec::new());
                            row_repeat = attr_count(e, dec, b"number-rows-repeated");
                            if empty {
                                repeat_last(t, row_repeat);
                            }
                        }
                    }
                    // A spanned cell is followed by a covered cell for each
                    // column it covers, so a covered cell is an empty one and
                    // the span itself needs no padding.
                    b"table-cell" | b"covered-table-cell" => {
                        if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                            row.push(String::new());
                            cell_repeat = attr_count(e, dec, b"number-columns-repeated");
                            if empty {
                                repeat_last(row, cell_repeat);
                            } else {
                                cell_para_depth = Some(para_stack.len());
                            }
                        }
                    }
                    b"h" if !empty => {
                        let mut level = 1usize;
                        for a in e.attributes().flatten() {
                            if a.key.local_name().as_ref() == b"outline-level"
                                && let Ok(v) =
                                    a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                            {
                                level = v.parse().unwrap_or(1);
                            }
                        }
                        let in_table_cell = cell_para_depth == Some(para_stack.len());
                        let style = attr(e, dec, b"style-name").map(|id| styles.resolve(&id).run);
                        para_stack.push(OdtPara {
                            styles: style.into_iter().collect(),
                            heading: level,
                            in_table_cell,
                            ..Default::default()
                        });
                    }
                    b"p" if !empty => {
                        let in_table_cell = cell_para_depth == Some(para_stack.len());
                        let style = attr(e, dec, b"style-name").map(|id| styles.resolve(&id).run);
                        para_stack.push(OdtPara {
                            styles: style.into_iter().collect(),
                            in_table_cell,
                            ..Default::default()
                        });
                    }
                    b"span" if !empty => {
                        if let Some(p) = para_stack.last_mut() {
                            let base = p.styles.last().copied().unwrap_or_default();
                            let run = attr(e, dec, b"style-name")
                                .map_or(base, |id| styles.resolve(&id).run.over(base));
                            p.styles.push(run);
                        }
                    }
                    b"a" if !empty => {
                        if let Some(p) = para_stack.last_mut()
                            && let Some(href) = attr(e, dec, b"href")
                        {
                            p.link = Link::begin(&mut p.text, &href, &mut link_budget);
                        }
                    }
                    b"tab" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push_raw("    ");
                        }
                    }
                    b"line-break" => {
                        if let Some(p) = para_stack.last_mut() {
                            if p.in_table_cell {
                                p.text.push_raw_char(' ');
                            } else {
                                p.text.push_raw("  \n");
                            }
                        }
                    }
                    b"s" => {
                        if let Some(p) = para_stack.last_mut() {
                            let n = odt_space_count(e, dec);
                            let style = p.styles.last().copied().unwrap_or_default();
                            let spaces = " ".repeat(n);
                            p.text.push(style, &spaces);
                        }
                    }
                    b"list" if !empty => {
                        let id = if let Some(&(parent_id, _)) = levels.last() {
                            parent_id
                        } else if attr(e, dec, b"continue-numbering").as_deref() == Some("true")
                            && let Some(prev) = last_list_id
                        {
                            prev
                        } else {
                            let id = next_list_id;
                            next_list_id = next_list_id.saturating_add(1);
                            id
                        };
                        let kinds = attr(e, dec, b"style-name").map_or_else(
                            || levels.last().map_or([false; 9], |l| l.1),
                            |name| styles.list_levels(&name),
                        );
                        levels.push((id, kinds));
                    }
                    b"image" => {
                        for a in e.attributes().flatten() {
                            if a.key.local_name().as_ref() == b"href"
                                && let Ok(v) =
                                    a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                                && let Some(p) = extract_image(z, v.as_ref(), scratch, used_scratch)
                            {
                                let img = format!("![image]({})", p.display());
                                if let Some(para) = para_stack.last_mut() {
                                    para.text.push_raw(&img);
                                } else {
                                    list.break_block(&mut md);
                                    md.push_str(&img);
                                    md.push_str("\n\n");
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let local = e.local_name();
                let name = local.as_ref();
                if !note_stack.is_empty() {
                    match name {
                        b"note" => {
                            if let Some(mut finished) = note_stack.pop() {
                                for leftover in finished.para_stack.drain(..) {
                                    let t = leftover.trim();
                                    if !t.is_empty() {
                                        finished.body_paras.push(t.to_string());
                                    }
                                }
                                let body = finished.body_paras.join(" ");
                                if !body.is_empty() {
                                    let cleaned: String = finished
                                        .citation
                                        .trim()
                                        .chars()
                                        .filter(|c| !c.is_whitespace() && *c != '[' && *c != ']')
                                        .collect();
                                    let label =
                                        if !cleaned.is_empty() && !used_labels.contains(&cleaned) {
                                            cleaned
                                        } else {
                                            next_label = next_label.max(footnotes.len() + 1);
                                            while used_labels.contains(&next_label.to_string()) {
                                                next_label += 1;
                                            }
                                            let n = next_label;
                                            next_label += 1;
                                            n.to_string()
                                        };
                                    used_labels.insert(label.clone());
                                    // Plain, escaped `[label]` text: the preview's
                                    // renderer has no footnote syntax, so `[^1]`
                                    // would turn into a link and hide the note.
                                    let marker = md_escape(&format!("[{label}]"));
                                    if let Some(parent_note) = note_stack.last_mut() {
                                        if let Some(p) = parent_note.para_stack.last_mut() {
                                            p.push_str(&marker);
                                        }
                                    } else if let Some(p) = para_stack.last_mut() {
                                        p.text.push_raw(&marker);
                                    }
                                    footnotes.push((label, body));
                                }
                            }
                        }
                        b"note-citation" => {
                            if let Some(note) = note_stack.last_mut() {
                                note.in_citation = false;
                            }
                        }
                        b"note-body" => {
                            if let Some(note) = note_stack.last_mut() {
                                note.in_body = false;
                            }
                        }
                        b"p" | b"h" => {
                            if let Some(note) = note_stack.last_mut()
                                && note.in_body
                                && let Some(p) = note.para_stack.pop()
                            {
                                let t = p.trim();
                                if !t.is_empty() {
                                    note.body_paras.push(t.to_string());
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                match name {
                    b"span" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.styles.pop();
                        }
                    }
                    b"a" => {
                        if let Some(p) = para_stack.last_mut()
                            && let Some(link) = p.link.take()
                        {
                            link.finish(&mut p.text);
                        }
                    }
                    b"table" => {
                        if let Some(rows) = table.take() {
                            // A table in a text box anchored inside a paragraph
                            // follows that paragraph's text, like the text box's
                            // other paragraphs.
                            if let Some(parent) = para_stack.last_mut() {
                                let mut block = String::new();
                                push_table(&mut block, rows, false);
                                if !block.is_empty() {
                                    parent.deferred_blocks.push(block);
                                }
                            } else {
                                list.break_block(&mut md);
                                push_table(&mut md, rows, false);
                            }
                        }
                        cell_para_depth = None;
                    }
                    b"table-row" => {
                        if let Some(t) = table.as_mut() {
                            repeat_last(t, row_repeat);
                        }
                        row_repeat = 1;
                    }
                    b"table-cell" | b"covered-table-cell" => {
                        if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                            repeat_last(row, cell_repeat);
                        }
                        cell_repeat = 1;
                        cell_para_depth = None;
                    }
                    b"h" | b"p" => {
                        let Some(mut finished) = para_stack.pop() else {
                            continue;
                        };
                        let text = finished.text.finish().trim();
                        // Text inside a table cell joins that cell (#1225), checked
                        // first so a table in a text box inside an outer paragraph
                        // keeps its rows and columns.
                        if finished.in_table_cell
                            && let Some(cell) = table
                                .as_mut()
                                .and_then(|t| t.last_mut())
                                .and_then(|r| r.last_mut())
                        {
                            if !text.is_empty() {
                                if !cell.is_empty() {
                                    cell.push(' ');
                                }
                                cell.push_str(text);
                            }
                            for block in finished.deferred_blocks {
                                let t = block.trim();
                                if !t.is_empty() {
                                    if !cell.is_empty() {
                                        cell.push(' ');
                                    }
                                    cell.push_str(&t.replace('\n', " "));
                                }
                            }
                        } else if !para_stack.is_empty() {
                            // Nested paragraph (e.g. inside `<draw:text-box>`):
                            // queue it after the enclosing paragraph instead of
                            // overwriting the outer buffer (#1146).
                            if !text.is_empty() {
                                let mut block = String::new();
                                if finished.heading > 0 {
                                    block.push_str(&"#".repeat(finished.heading.clamp(1, 6)));
                                    block.push(' ');
                                }
                                block.push_str(text);
                                block.push_str("\n\n");
                                if let Some(parent) = para_stack.last_mut() {
                                    parent.deferred_blocks.push(block);
                                    parent.deferred_blocks.extend(finished.deferred_blocks);
                                }
                            } else if let Some(parent) = para_stack.last_mut() {
                                parent.deferred_blocks.extend(finished.deferred_blocks);
                            }
                        } else {
                            if !text.is_empty() {
                                if finished.heading > 0 {
                                    list.break_block(&mut md);
                                    md.push_str(&"#".repeat(finished.heading.clamp(1, 6)));
                                    md.push(' ');
                                    list.push(&mut md, text, None);
                                } else {
                                    let item = levels.last().map(|&(id, kinds)| {
                                        let depth = (levels.len() - 1).min(8);
                                        ListItem {
                                            depth,
                                            id,
                                            ordered: kinds[depth],
                                            start: 1,
                                        }
                                    });
                                    list.push(&mut md, text, item);
                                }
                            }
                            for block in finished.deferred_blocks {
                                md.push_str(&block);
                            }
                        }
                    }
                    b"list" => {
                        if let Some((id, _)) = levels.pop()
                            && levels.is_empty()
                        {
                            last_list_id = Some(id);
                            list.finish(&mut md);
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let Ok(text) = t.xml_content(CONTENT_XML_VERSION) {
                    push_text(&text, &mut para_stack, &mut note_stack);
                }
            }
            Event::GeneralRef(r) => {
                if let Some(text) = reference(r) {
                    push_text(&text, &mut para_stack, &mut note_stack);
                }
            }
            Event::CData(c) => {
                if let Ok(text) = std::str::from_utf8(c.as_ref()) {
                    push_text(text, &mut para_stack, &mut note_stack);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    // Notes go under a rule as ordinary visible paragraphs, `[label] text`,
    // since the preview renders plain markdown without footnote syntax. The
    // rule needs text above it: a leading `---` would open front matter.
    if !footnotes.is_empty() {
        if !md.is_empty() {
            md.push_str("---\n\n");
        }
        for (label, body) in footnotes {
            md.push_str(&md_escape(&format!("[{label}]")));
            md.push(' ');
            md.push_str(&body);
            md.push_str("\n\n");
        }
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_zip_entries(p: &Path, entries: &[(&str, &str)]) {
        let f = std::fs::File::create(p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in entries {
            z.start_file(*name, o).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    /// #995: docx honours explicit bold/italic OFF, resolves Title and
    /// localized headings through `styles.xml`, reads style-based and numbered
    /// lists with `numbering.xml` + nesting, preserves `<w:br/>` and `<w:tab/>`,
    /// and carries `<w:hyperlink>` targets from `document.xml.rels`.
    #[test]
    fn docx_handles_toggle_off_styled_lists_numbering_breaks_tabs_headings_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("review.docx");
        let styles = r#"<?xml version="1.0"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Title">
    <w:name w:val="Title"/>
    <w:rPr><w:b/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="berschrift1">
    <w:name w:val="heading 1"/>
    <w:pPr><w:outlineLvl w:val="0"/></w:pPr>
    <w:rPr><w:b/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Titre2">
    <w:name w:val="heading 2"/>
  </w:style>
  <w:style w:type="paragraph" w:styleId="CustomBoldPara">
    <w:name w:val="Custom Bold"/>
    <w:rPr><w:b/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="CustomItalicPara">
    <w:name w:val="Custom Italic"/>
    <w:rPr><w:i/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ListBullet">
    <w:name w:val="List Bullet"/>
    <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ListBullet2">
    <w:name w:val="List Bullet 2"/>
    <w:basedOn w:val="ListBullet"/>
    <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ListNumber">
    <w:name w:val="List Number"/>
    <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr>
  </w:style>
</w:styles>"#;
        let numbering = r#"<?xml version="1.0"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="10">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="20">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="10"/></w:num>
  <w:num w:numId="2"><w:abstractNumId w:val="20"/></w:num>
</w:numbering>"#;
        let rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/docs" TargetMode="External"/>
</Relationships>"#;
        let doc = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<w:body>
  <w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Q3 Pricing Review</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="berschrift1"/></w:pPr><w:r><w:t>Uebersicht</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="Titre2"/></w:pPr><w:r><w:t>Details</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListBullet"/></w:pPr><w:r><w:t>Top bullet</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListBullet2"/></w:pPr><w:r><w:t>Nested point</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListNumber"/></w:pPr><w:r><w:t>Clone the repo</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListNumber"/></w:pPr><w:r><w:t>Run the build</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListBullet2"/></w:pPr><w:r><w:t>Sub bullet under 2</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="ListNumber"/></w:pPr><w:r><w:t>Ship it</w:t></w:r></w:p>
  <w:p><w:pPr><w:pStyle w:val="CustomBoldPara"/></w:pPr>
    <w:r><w:t>inherited bold </w:t></w:r>
    <w:r><w:rPr><w:b w:val="0"/></w:rPr><w:t>explicit bold OFF</w:t></w:r>
  </w:p>
  <w:p><w:pPr><w:pStyle w:val="CustomItalicPara"/></w:pPr>
    <w:r><w:t>inherited italic </w:t></w:r>
    <w:r><w:rPr><w:i w:val="false"/></w:rPr><w:t>explicit italic OFF</w:t></w:r>
  </w:p>
  <w:p><w:r><w:t>line one</w:t><w:br/><w:t>line two</w:t></w:r></w:p>
  <w:p><w:r><w:t>Tab</w:t><w:tab/><w:t>separated</w:t><w:tab/><w:t>values</w:t></w:r></w:p>
  <w:p>
    <w:r><w:t>See the </w:t></w:r>
    <w:hyperlink r:id="rId9"><w:r><w:t>online docs</w:t></w:r></w:hyperlink>
    <w:r><w:t> for details.</w:t></w:r>
  </w:p>
</w:body></w:document>"#;
        write_zip_entries(
            &p,
            &[
                ("word/document.xml", doc),
                ("word/styles.xml", styles),
                ("word/numbering.xml", numbering),
                ("word/_rels/document.xml.rels", rels),
            ],
        );
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("# Q3 Pricing Review\n"), "Title heading: {md}");
        assert!(md.contains("# Uebersicht\n"), "German heading: {md}");
        assert!(md.contains("## Details\n"), "French heading 2: {md}");
        assert!(md.contains("- Top bullet\n"), "style bullet: {md}");
        assert!(md.contains("  - Nested point\n"), "nested bullet: {md}");
        assert!(md.contains("1. Clone the repo\n"), "ordered 1: {md}");
        assert!(md.contains("2. Run the build\n"), "ordered 2: {md}");
        assert!(
            md.contains("   - Sub bullet under 2\n"),
            "nested bullet under ordered item: {md}"
        );
        assert!(md.contains("3. Ship it\n"), "ordered 3: {md}");
        assert!(
            md.contains("**inherited bold** explicit bold OFF"),
            "explicit bold OFF must override style bold: {md}"
        );
        assert!(
            md.contains("*inherited italic* explicit italic OFF"),
            "explicit italic OFF must override style italic: {md}"
        );
        assert!(
            !md.contains("**explicit bold OFF**"),
            "w:b val=0 must not be bold: {md}"
        );
        assert!(
            !md.contains("*explicit italic OFF*"),
            "w:i val=false must not be italic: {md}"
        );
        assert!(
            md.contains("line one  \nline two"),
            "w:br emits hard line break: {md}"
        );
        assert!(
            md.contains("Tab    separated    values"),
            "w:tab separates columns: {md}"
        );
        assert!(
            md.contains("See the [online docs](https://example.com/docs) for details."),
            "hyperlink URL preserved: {md}"
        );

        // End-to-end check through croft's markdown preview renderer: hard
        // breaks split into separate rendered lines and links are recorded.
        let mut registry = crate::highlight::LangRegistry::new();
        let (lines, _, _, _, links) = crate::markdown::render_markdown_mapped(
            &md,
            crate::theme::Theme::default(),
            &mut registry,
            Some(tmp.path()),
            crate::markdown::BlockOutputs::default(),
        );
        assert!(
            links
                .links
                .iter()
                .any(|l| l.dest == "https://example.com/docs"),
            "rendered markdown preview exposes docx hyperlink"
        );
        let plain_lines: Vec<String> = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert!(
            plain_lines.iter().any(|l| l.trim() == "line one")
                && plain_lines.iter().any(|l| l.trim() == "line two"),
            "w:br must render on separate lines: {plain_lines:?}"
        );
    }

    /// #995: ODT preserves `<text:line-break/>`, `<text:tab/>`, `<text:s>`,
    /// automatic/named bold+italic styles, hyperlinks, and nested ordered lists.
    #[test]
    fn odt_handles_line_breaks_tabs_spaces_automatic_styles_links_and_lists() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("notes.odt");
        let styles = r#"<?xml version="1.0"?>
<office:document-styles xmlns:office="o" xmlns:style="s" xmlns:fo="f" xmlns:text="t">
  <office:styles>
    <style:style style:name="EmphBase">
      <style:text-properties fo:font-style="italic"/>
    </style:style>
    <text:list-style style:name="LNum">
      <text:list-level-style-number text:level="1"/>
    </text:list-style>
  </office:styles>
</office:document-styles>"#;
        let content = r#"<?xml version="1.0"?>
<office:document-content xmlns:office="o" xmlns:text="t" xmlns:style="s" xmlns:fo="f" xmlns:xlink="x">
  <office:automatic-styles>
    <style:style style:name="T1"><style:text-properties fo:font-weight="bold"/></style:style>
    <style:style style:name="T2" style:parent-style-name="EmphBase"><style:text-properties fo:font-weight="bold"/></style:style>
    <style:style style:name="TPlain" style:parent-style-name="T1"><style:text-properties fo:font-weight="normal"/></style:style>
  </office:automatic-styles>
  <office:body><office:text>
    <text:h text:outline-level="1">Meeting notes</text:h>
    <text:p>Attendees: <text:span text:style-name="T1">Ada</text:span>, <text:span text:style-name="T2">Grace</text:span>, <text:span text:style-name="TPlain">Alan</text:span></text:p>
    <text:p>Address:<text:line-break/>Main St 1<text:line-break/>Berlin</text:p>
    <text:p>Col A<text:tab/>Col B<text:s text:c="4"/>end</text:p>
    <text:p>Read <text:a xlink:href="https://example.org/spec">the spec</text:a>.</text:p>
    <text:list text:style-name="LNum">
      <text:list-item><text:p>First step</text:p></text:list-item>
      <text:list-item><text:p>Second step</text:p></text:list-item>
    </text:list>
  </office:text></office:body>
</office:document-content>"#;
        write_zip_entries(&p, &[("styles.xml", styles), ("content.xml", content)]);
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("# Meeting notes\n"), "{md}");
        assert!(
            md.contains("Attendees: **Ada**, ***Grace***, Alan"),
            "automatic styles + explicit normal override: {md}"
        );
        assert!(
            md.contains("Address:  \nMain St 1  \nBerlin"),
            "ODT line breaks: {md}"
        );
        assert!(
            md.contains("Col A    Col B    end"),
            "ODT tab and text:s spaces: {md}"
        );
        assert!(
            md.contains("Read [the spec](https://example.org/spec)."),
            "ODT hyperlink: {md}"
        );
        assert!(
            md.contains("1. First step\n2. Second step\n"),
            "ODT ordered list style: {md}"
        );
    }

    /// #995: a cyclic style chain terminates, a direct off wins, and the
    /// link label survives when its destination is unsafe to open.
    #[test]
    fn document_style_cycles_direct_run_toggles_and_unsafe_links() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("styles.docx");
        let styles = r#"<w:styles>
        <w:style w:styleId="a"><w:basedOn w:val="b"/></w:style>
        <w:style w:styleId="b"><w:basedOn w:val="a"/><w:rPr><w:u/><w:strike/></w:rPr></w:style>
        </w:styles>"#;
        let doc = r#"<w:document><w:p><w:pPr><w:pStyle w:val="a"/></w:pPr>
        <w:r><w:t>before</w:t></w:r>
        <w:r><w:rPr><w:u w:val="none"/><w:strike w:val="off"/></w:rPr><w:t> after</w:t></w:r>
        </w:p><w:p><w:hyperlink r:id="bad"><w:r><w:t>stay &amp; read</w:t></w:r></w:hyperlink></w:p>
        </w:document>"#;
        let rels = r#"<Relationships><Relationship Id="bad" Type="r/hyperlink" Target="file:///tmp/untrusted"/></Relationships>"#;
        write_zip_entries(
            &path,
            &[
                ("word/styles.xml", styles),
                ("word/document.xml", doc),
                ("word/_rels/document.xml.rels", rels),
            ],
        );
        let md = to_markdown(&path, tmp.path()).unwrap();
        assert!(md.contains("<u>~~before~~</u> after"), "{md}");
        assert!(md.contains("stay & read") && !md.contains("file:"), "{md}");
        let lines = crate::markdown::render_markdown(
            &md,
            crate::theme::Theme::default(),
            &mut crate::highlight::LangRegistry::new(),
        );
        use ratatui::style::Modifier;
        let spans: Vec<_> = lines.iter().flat_map(|line| &line.spans).collect();
        let style = spans
            .iter()
            .find(|s| s.content.contains("before"))
            .unwrap()
            .style;
        assert!(
            style
                .add_modifier
                .contains(Modifier::UNDERLINED | Modifier::CROSSED_OUT)
        );
        let style = spans
            .iter()
            .find(|s| s.content.contains("after"))
            .unwrap()
            .style;
        assert!(
            !style
                .add_modifier
                .intersects(Modifier::UNDERLINED | Modifier::CROSSED_OUT)
        );
    }

    /// #1979 review: one wide row and many empty ones would be padded into
    /// rows times columns cells. The table stops at the cell budget and says
    /// so, rather than growing with that product.
    #[test]
    fn a_table_past_the_cell_budget_is_cut_with_a_note() {
        let wide = vec![String::from("x"); 2_000];
        let mut rows = vec![wide];
        rows.extend(std::iter::repeat_n(vec![String::from("y")], 5_000));
        let mut md = String::new();
        push_table(&mut md, rows, false);
        let written = md.lines().filter(|l| l.starts_with('|')).count();
        assert_eq!(
            written,
            MAX_TABLE_CELLS / 2_000 + 1,
            "rows plus the --- rule"
        );
        assert!(md.ends_with("*The rest of this table is too large to preview.*\n\n"));

        let mut small = String::new();
        push_table(&mut small, vec![vec!["a".into(), "b".into()]], false);
        assert_eq!(small, "|a|b|\n|---|---|\n\n", "a small table has no note");
    }
    use std::io::Write as _;

    fn docx_fixture(p: &Path) {
        let f = std::fs::File::create(p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Title Here</w:t></w:r></w:p>
<w:p><w:r><w:t>plain </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>item one</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>h1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>h2</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    #[test]
    fn docx_walks_headings_emphasis_lists_and_tables_into_markdown() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("d.docx");
        docx_fixture(&p);
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("# Title Here"), "{md}");
        assert!(md.contains("plain **bold**"), "{md}");
        assert!(md.contains("- item one"), "{md}");
        assert!(md.contains("|h1|h2|"), "{md}");
        assert!(md.contains("|a|b|"), "{md}");
    }

    /// A document whose FILE size clears the listing cap is refused before
    /// `ZipArchive::new` runs, so the crafted many-member layout cannot put
    /// its central directory through the constructor (#506). The fixture is
    /// a valid docx -- it holds a real `word/document.xml` -- so what the
    /// cap refuses is the size, not the shape.
    #[test]
    fn a_document_past_the_listing_cap_is_refused_before_the_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("big.docx");
        docx_fixture(&p);
        // Pad past the cap without building a real many-member archive:
        // the gate reads the file's length, which is what a crafted
        // central directory inflates.
        let f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.set_len(MAX_DOC_LISTING_BYTES + 1).unwrap();
        // Both bounds, so the refusal can only be the NEW cap. Past the
        // listing cap says the gate under test should fire; still under
        // `MAX_DOC_BYTES` says the old gate cannot be what fired instead.
        // Without the second, raising the listing cap above 50 MB would
        // leave this test green while the old bound did the work -- passing
        // for a reason it does not claim.
        let len = std::fs::metadata(&p).unwrap().len();
        assert!(len > MAX_DOC_LISTING_BYTES, "fixture clears the new cap");
        assert!(
            len <= MAX_DOC_BYTES,
            "and stays under the old one, so only the new cap can refuse it"
        );
        assert!(
            to_markdown(&p, tmp.path()).is_none(),
            "a file past the listing cap must not reach the parse"
        );
        // And the same fixture under the cap still opens, so the refusal
        // above is the size and not the padding.
        let q = tmp.path().join("small.docx");
        docx_fixture(&q);
        assert!(
            std::fs::metadata(&q).unwrap().len() <= MAX_DOC_LISTING_BYTES,
            "fixture premise: the unpadded document is under the cap"
        );
        assert!(to_markdown(&q, tmp.path()).is_some(), "under the cap opens");
    }

    /// An over-cap document does NOT reach the archive route, and that is
    /// why the size refusal has to be named here (#506).
    /// `archive::kind_from_ext` claims `.zip`/`.jar`/`.whl` and not
    /// `.docx`/`.odt`, so the cascade's archive branch is skipped and the
    /// file would otherwise fall to hex with no reason shown. Pinning the
    /// premise here means a later widening of `kind_from_ext` fails this
    /// test rather than silently making the message redundant.
    #[test]
    fn an_over_cap_document_needs_its_own_refusal_because_the_archive_route_skips_it() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("big.docx");
        docx_fixture(&p);
        let f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.set_len(MAX_DOC_LISTING_BYTES + 1).unwrap();

        assert!(
            to_markdown(&p, tmp.path()).is_none(),
            "the preview declines"
        );
        assert!(
            crate::archive::kind_from_ext(&p).is_none(),
            "premise: the archive route does not claim a .docx, so it cannot \
             supply the refusal reason on this path"
        );
        // Control: the same call DOES claim a plain zip, so the assertion
        // above is about .docx and not a broken call.
        assert!(
            crate::archive::kind_from_ext(&tmp.path().join("x.zip")).is_some(),
            "control: kind_from_ext claims a .zip"
        );
        assert!(
            is_past_listing_cap(&p),
            "so the size refusal must be named by the doc path itself"
        );
    }

    /// The listing cap must stay the tighter of the two (#506). A
    /// `const` block rather than a runtime test: both are compile-time
    /// constants, so an assertion on them has a constant value, which
    /// clippy rejects and which would never have run as a check anyway --
    /// it fails the BUILD if the relationship is ever inverted, which is
    /// strictly earlier than a test could.
    ///
    /// The equality to `archive::ZIP_LIST_CAP` that stood here is gone
    /// deliberately: `MAX_DOC_LISTING_BYTES` is now defined AS that
    /// constant, so asserting they match compares a thing to itself and
    /// can never fail. The alias is what enforces it.
    const _: () = assert!(
        MAX_DOC_LISTING_BYTES < MAX_DOC_BYTES,
        "the pre-parse cap must be tighter than the decompressed-member cap"
    );

    #[test]
    fn odt_walks_headings_and_paragraphs() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("d.odt");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("content.xml", o).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
<office:document-content xmlns:office="o" xmlns:text="t">
<office:body><office:text>
<text:h text:outline-level="2">Sub Head</text:h>
<text:p>body words</text:p>
<text:list><text:list-item><text:p>li</text:p></text:list-item></text:list>
</office:text></office:body></office:document-content>"#,
        )
        .unwrap();
        z.finish().unwrap();
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("## Sub Head"), "{md}");
        assert!(md.contains("body words"), "{md}");
        assert!(md.contains("- li"), "{md}");
    }

    fn odt_fixture(p: &Path, body: &str) {
        let f = std::fs::File::create(p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("content.xml", o).unwrap();
        let xml = format!(
            r#"<?xml version="1.0"?>
<office:document-content xmlns:office="o" xmlns:text="t" xmlns:table="b">
<office:body><office:text>{body}</office:text></office:body></office:document-content>"#
        );
        z.write_all(xml.as_bytes()).unwrap();
        z.finish().unwrap();
    }

    fn odt_row(cells: &[&str]) -> String {
        let cells: String = cells
            .iter()
            .map(|c| format!("<table:table-cell><text:p>{c}</text:p></table:table-cell>"))
            .collect();
        format!("<table:table-row>{cells}</table:table-row>")
    }

    /// #1225: an .odt table is a table, not one paragraph per cell, and the
    /// text around it stays paragraphs.
    #[test]
    fn odt_tables_render_as_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("budget.odt");
        let rows = [
            odt_row(&["Region", "Q1", "Q2"]),
            odt_row(&["North", "10", "12"]),
            odt_row(&["South", "8", "9"]),
        ]
        .concat();
        odt_fixture(
            &p,
            &format!(
                "<text:p>before</text:p><table:table>{rows}</table:table><text:p>after</text:p>"
            ),
        );
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert_eq!(
            md,
            "before\n\n|Region|Q1|Q2|\n|---|---|---|\n|North|10|12|\n|South|8|9|\n\nafter\n\n"
        );
    }

    /// #1225: a spanned .odt cell is followed by covered cells, which hold
    /// their columns, so the next cell stays under its own header.
    #[test]
    fn odt_spanned_cells_keep_the_row_under_its_columns() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("t.odt");
        let total = "<table:table-row>\
<table:table-cell table:number-columns-spanned=\"2\"><text:p>Total Q2</text:p></table:table-cell>\
<table:covered-table-cell/>\
<table:table-cell><text:p>21</text:p></table:table-cell></table:table-row>";
        let rows = [odt_row(&["Region", "Q1", "Q2"]), total.to_string()].concat();
        odt_fixture(&p, &format!("<table:table>{rows}</table:table>"));
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("|Total Q2||21|"), "{md}");
    }

    /// #1225: LibreOffice writes runs of equal cells once with a repeat
    /// count. A repeated cell fills its columns; the trailing run of empty
    /// cells a whole-width row ends in does not widen the table.
    #[test]
    fn odt_repeated_cells_fill_their_columns_without_widening_the_table() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("t.odt");
        let row = "<table:table-row>\
<table:table-cell table:number-columns-repeated=\"2\"><text:p>x</text:p></table:table-cell>\
<table:table-cell><text:p>y</text:p></table:table-cell>\
<table:table-cell table:number-columns-repeated=\"1021\"/></table:table-row>\
<table:table-row table:number-rows-repeated=\"1048572\">\
<table:table-cell table:number-columns-repeated=\"1024\"/></table:table-row>";
        odt_fixture(&p, &format!("<table:table>{row}</table:table>"));
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert_eq!(md, "|x|x|y|\n|---|---|---|\n\n");
    }

    /// #1146: footnotes, annotations, tracked deletions, tabs, line breaks,
    /// repeated spaces, and nested text boxes must not lose outer heading or
    /// paragraph text or leak deleted/comment metadata.
    #[test]
    fn odt_preserves_text_around_footnotes_comments_deletions_and_whitespace() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("report.odt");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("content.xml", o).unwrap();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
  xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
  xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
  xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  office:version="1.2">
<office:body><office:text>
<text:tracked-changes><text:changed-region text:id="ct1"><text:deletion>
  <office:change-info><dc:creator>Bob</dc:creator></office:change-info>
  <text:p>Clause 4 is removed.</text:p>
</text:deletion></text:changed-region></text:tracked-changes>
<text:h text:outline-level="1">Quarterly results<text:note text:id="n1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>Draft.</text:p></text:note-body></text:note></text:h>
<text:p>Revenue grew 12% in Q3<text:note text:id="n2" text:note-class="footnote"><text:note-citation>2</text:note-citation><text:note-body><text:p>Unaudited figures.</text:p></text:note-body></text:note> and margins held.</text:p>
<text:p>The board approved the plan<office:annotation><dc:creator>Ann</dc:creator><dc:date>2026-09-30T10:00:00</dc:date><text:p>Check with legal</text:p></office:annotation> on Monday.</text:p>
<text:p>Owner<text:tab/>Alice<text:line-break/>Due<text:tab/>Friday</text:p>
<text:p>Keep<text:s text:c="3"/>gaps<text:s/>here.<draw:frame><draw:text-box><text:p>Side callout.</text:p></draw:text-box></draw:frame></text:p>
<text:p/>
<text:p>END</text:p>
</office:text></office:body></office:document-content>"#;
        z.write_all(xml.as_bytes()).unwrap();
        z.finish().unwrap();

        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("# Quarterly results\\[1\\]"), "{md}");
        assert!(
            md.contains("Revenue grew 12% in Q3\\[2\\] and margins held."),
            "{md}"
        );
        assert!(
            md.contains("The board approved the plan on Monday."),
            "{md}"
        );
        assert!(md.contains("Owner    Alice  \nDue    Friday"), "{md}");
        assert!(!md.contains("OwnerAliceDueFriday"), "{md}");
        assert!(md.contains("Keep   gaps here."), "{md}");
        assert!(md.contains("Side callout."), "{md}");
        assert!(md.contains("END"), "{md}");
        assert!(md.contains("\\[1\\] Draft."), "{md}");
        assert!(md.contains("\\[2\\] Unaudited figures."), "{md}");
        assert!(!md.contains("Clause 4 is removed."), "{md}");
        assert!(!md.contains("Ann"), "{md}");
        assert!(!md.contains("Bob"), "{md}");
        assert!(!md.contains("Check with legal"), "{md}");

        // What the preview shows, not just the markdown handed to it: the
        // markers and the note text are both on screen.
        let shown = rendered(&md);
        assert!(
            shown.iter().any(|l| l == "Quarterly results[1]"),
            "{shown:?}"
        );
        assert!(
            shown
                .iter()
                .any(|l| l == "Revenue grew 12% in Q3[2] and margins held."),
            "{shown:?}"
        );
        assert!(shown.iter().any(|l| l == "[1] Draft."), "{shown:?}");
        assert!(
            shown.iter().any(|l| l == "[2] Unaudited figures."),
            "{shown:?}"
        );
    }

    /// The preview's lines as plain text, through the same markdown renderer
    /// `open_doc_preview` uses.
    fn rendered(md: &str) -> Vec<String> {
        crate::markdown::render_markdown(
            md,
            crate::theme::Theme::default(),
            &mut crate::highlight::LangRegistry::new(),
        )
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .map(|l| l.trim_end().to_string())
        .collect()
    }

    /// #1146 review: a table in a text box anchored inside a paragraph keeps
    /// its rows and columns, and lands after that paragraph's own text.
    #[test]
    fn odt_table_in_a_text_box_inside_a_paragraph_stays_a_table() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("boxed.odt");
        let rows = [odt_row(&["Region", "Q1"]), odt_row(&["North", "10"])].concat();
        odt_fixture(
            &p,
            &format!(
                "<text:p>See figures<draw:frame xmlns:draw=\"d\"><draw:text-box>\
<table:table>{rows}</table:table></draw:text-box></draw:frame> below.</text:p>\
<text:p>after</text:p>"
            ),
        );
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert_eq!(
            md,
            "See figures below.\n\n|Region|Q1|\n|---|---|\n|North|10|\n\nafter\n\n"
        );
    }

    /// #1146 review: a text box inside a table cell's paragraph still joins
    /// that cell, after the cell's own text, rather than becoming a cell of
    /// its own or leaving the table.
    #[test]
    fn odt_text_box_inside_a_cell_paragraph_joins_that_cell() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("cellbox.odt");
        let cell = "<table:table-cell><text:p>North<draw:frame xmlns:draw=\"d\"><draw:text-box>\
<text:p>boxed</text:p></draw:text-box></draw:frame></text:p></table:table-cell>\
<table:table-cell><text:p>10</text:p></table:table-cell>";
        let rows = format!(
            "{}<table:table-row>{cell}</table:table-row>",
            odt_row(&["Region", "Q1"])
        );
        odt_fixture(&p, &format!("<table:table>{rows}</table:table>"));
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert_eq!(md, "|Region|Q1|\n|---|---|\n|North boxed|10|\n\n");
    }

    /// #1146 review: repeated or empty note citations still get labels of
    /// their own, numbered past the ones already in use.
    #[test]
    fn odt_repeated_and_empty_note_citations_get_distinct_labels() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("notes.odt");
        let note = |cite: &str, body: &str| {
            format!(
                "<text:note><text:note-citation>{cite}</text:note-citation>\
<text:note-body><text:p>{body}</text:p></text:note-body></text:note>"
            )
        };
        let body = format!(
            "<text:p>a{}b{}c{}d{}</text:p>",
            note("2", "first"),
            note("2", "second"),
            note("", "third"),
            note("*", "fourth"),
        );
        odt_fixture(&p, &body);
        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert_eq!(
            md,
            "a\\[2\\]b\\[3\\]c\\[4\\]d\\[\\*\\]\n\n---\n\n\
\\[2\\] first\n\n\\[3\\] second\n\n\\[4\\] third\n\n\\[\\*\\] fourth\n\n"
        );
    }

    /// #1225: a .docx cell merged across two columns (`gridSpan`) holds both,
    /// so the cell after it stays under its own header.
    #[test]
    fn a_merged_docx_cell_keeps_the_rest_of_its_row_under_its_columns() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("budget.docx");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        let cell = |v: &str| format!("<w:tc><w:p><w:r><w:t>{v}</w:t></w:r></w:p></w:tc>");
        let row = |cells: &[&str]| {
            format!(
                "<w:tr>{}</w:tr>",
                cells.iter().map(|c| cell(c)).collect::<String>()
            )
        };
        let total = "<w:tr><w:tc><w:tcPr><w:gridSpan w:val=\"2\"/></w:tcPr>\
<w:p><w:r><w:t>Total Q2</w:t></w:r></w:p></w:tc>\
<w:tc><w:p><w:r><w:t>21</w:t></w:r></w:p></w:tc></w:tr>";
        let xml = format!(
            r#"<w:document xmlns:w="x"><w:body><w:tbl>{}{}{}</w:tbl></w:body></w:document>"#,
            row(&["Region", "Q1", "Q2"]),
            row(&["North", "10", "12"]),
            total
        );
        z.write_all(xml.as_bytes()).unwrap();
        z.finish().unwrap();
        let md = to_markdown(&p, tmp.path()).unwrap();
        assert!(md.contains("|Region|Q1|Q2|"), "{md}");
        assert!(md.contains("|Total Q2||21|"), "21 stays under Q2: {md}");
        // Negative: an unmerged row is untouched.
        assert!(md.contains("|North|10|12|"), "{md}");
    }

    #[test]
    fn literal_metacharacters_stay_text_not_structure() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("d.docx");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(
            br#"<w:document xmlns:w="x"><w:body>
<w:p><w:r><w:t># not a heading</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>a|b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#,
        )
        .unwrap();
        z.finish().unwrap();
        let md = to_markdown(&p, tmp.path()).unwrap();
        assert!(md.contains("\\# not a heading"), "{md}");
        assert!(md.contains("a\\|b"), "pipes stay inside the cell: {md}");
    }

    #[test]
    fn a_plain_zip_is_not_a_document() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x.zip");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("readme.txt", o).unwrap();
        z.write_all(b"x").unwrap();
        z.finish().unwrap();
        assert!(to_markdown(&p, tmp.path()).is_none());
    }

    #[test]
    fn malformed_fields_and_deep_text_boxes_keep_visible_text() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested.docx");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        z.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        let xml = format!(
            r#"<w:document xmlns:w="urn:w"><w:body>
            <w:p><w:fldChar w:fldCharType="begin"/><w:instrText>hidden</w:instrText><w:t>Before</w:t></w:p>
            <w:p><w:fldChar w:fldCharType="begin"/><w:t>code</w:t><w:fldChar w:fldCharType="separate"/><w:t>Result</w:t><w:fldChar w:fldCharType="end"/></w:p>
            {}<w:r><w:t>Inside</w:t></w:r>{}
            <w:p><w:t>After</w:t></w:p></w:body></w:document>"#,
            "<w:p>".repeat(256),
            "</w:p>".repeat(256)
        );
        z.write_all(xml.as_bytes()).unwrap();
        z.finish().unwrap();
        let text = to_markdown(&path, tmp.path()).expect("recognised");
        for word in ["Before", "Result", "Inside", "After"] {
            assert_eq!(text.matches(word).count(), 1, "{text}");
        }
        assert!(!text.contains("hidden") && !text.contains("code"));
    }

    /// #1145: `.docx` preview omits tracked deletions (`<w:del>` /
    /// `<w:delText>`), skips field instruction codes (`<w:instrText>` and text
    /// before `separate`) while keeping field results, and preserves all outer
    /// cells when a table contains a nested table.
    #[test]
    fn docx_skips_tracked_deletions_and_field_codes_and_preserves_nested_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("contract.docx");
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        let xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Outer A1</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner X</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Inner Y</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t></w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Outer A2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Outer B2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
            r#"<w:p><w:pPr><w:rPr><w:del/></w:rPr></w:pPr>"#,
            r#"<w:r><w:t xml:space="preserve">Tracked: </w:t></w:r>"#,
            r#"<w:ins w:id="1" w:author="a"><w:r><w:t>INSERTED-TEXT</w:t></w:r></w:ins>"#,
            r#"<w:del w:id="2" w:author="a"><w:r><w:delText>DELETED-TEXT</w:delText></w:r></w:del></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Page </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>3</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> of contents: </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText>TOC \o "1-3" \h \z \u</w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>Section 1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        z.write_all(xml.as_bytes()).unwrap();
        z.finish().unwrap();

        let md = to_markdown(&p, tmp.path()).expect("recognised");
        assert!(md.contains("|Outer A1|Inner X \u{00b7} Inner Y|"), "{md}");
        assert!(md.contains("|Outer A2|Outer B2|"), "{md}");
        assert!(md.contains("Tracked: INSERTED-TEXT"), "{md}");
        assert!(!md.contains("DELETED-TEXT"), "deleted text leaked: {md}");
        assert!(md.contains("Page 3 of contents: Section 1"), "{md}");
        assert!(!md.contains("PAGE"), "PAGE field code leaked: {md}");
        assert!(!md.contains("TOC"), "TOC field code leaked: {md}");

        // Text-box table nested inside an anchor paragraph keeps its table
        // structure, and deep table/field nesting stays bounded (#3040 review).
        let p2 = tmp.path().join("textbox_and_deep.docx");
        let f2 = std::fs::File::create(&p2).unwrap();
        let mut z2 = zip::ZipWriter::new(f2);
        z2.start_file("word/document.xml", o).unwrap();
        let mut xml2 = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        xml2.push_str(
            r#"<w:p><w:r><w:t>Anchor text</w:t></w:r><w:r><w:drawing><w:txbxContent><w:tbl>"#,
        );
        xml2.push_str(
            r#"<w:tr><w:tc><w:p><w:r><w:t>BoxH1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>BoxH2</w:t></w:r></w:p></w:tc></w:tr>"#,
        );
        xml2.push_str(
            r#"<w:tr><w:tc><w:p><w:r><w:t>BoxV1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>BoxV2</w:t></w:r></w:p></w:tc></w:tr>"#,
        );
        xml2.push_str(r#"</w:tbl></w:txbxContent></w:drawing></w:r></w:p>"#);
        for _ in 0..40 {
            xml2.push_str(r#"<w:tbl><w:tr><w:tc>"#);
        }
        xml2.push_str(r#"<w:p><w:r><w:t>DeepCell</w:t></w:r></w:p>"#);
        for _ in 0..40 {
            xml2.push_str(r#"</w:tc></w:tr></w:tbl>"#);
        }
        xml2.push_str(r#"</w:body></w:document>"#);
        z2.write_all(xml2.as_bytes()).unwrap();
        z2.finish().unwrap();

        let md2 = to_markdown(&p2, tmp.path()).expect("recognised");
        assert!(md2.contains("|BoxH1|BoxH2|"), "text-box table lost: {md2}");
        assert!(
            md2.contains("|BoxV1|BoxV2|"),
            "text-box table row lost: {md2}"
        );
        assert!(md2.contains("Anchor text"), "anchor paragraph lost: {md2}");
        assert!(md2.contains("DeepCell"), "deeply nested cell lost: {md2}");
    }

    /// #3040 review: the nested-table byte cap applies to nested content only.
    /// An ordinary cell keeps every paragraph however long it is, and when a
    /// nested table is clipped the preview marks the cut and says so under the
    /// table instead of dropping text silently.
    #[test]
    fn docx_caps_only_nested_table_text_and_reports_the_clip() {
        const NOTE: &str = "*The rest of this table is too large to preview.*";
        let tmp = tempfile::tempdir().unwrap();
        let long = "a".repeat(MAX_NESTED_TABLE_BYTES + 1024);
        let render = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("word/document.xml", o).unwrap();
            z.write_all(
                format!(
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
                )
                .as_bytes(),
            )
            .unwrap();
            z.finish().unwrap();
            to_markdown(&p, tmp.path()).expect("recognised")
        };
        let para = |t: &str| format!("<w:p><w:r><w:t>{t}</w:t></w:r></w:p>");

        // An ordinary top-level cell: the paragraph after a 65 KiB one stays.
        let md = render(
            "plain.docx",
            &format!(
                "<w:tbl><w:tr><w:tc>{}{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>",
                para(&long),
                para("TailText"),
                para("Next"),
            ),
        );
        assert!(
            md.contains(&format!("|{long} TailText|Next|")),
            "cell text lost"
        );
        assert!(
            !md.contains('\u{2026}') && !md.contains(NOTE),
            "nothing was cut"
        );

        // A nested table past the cap is clipped, marked, and reported, while
        // the outer cell's own text and the other rows stay whole.
        let md = render(
            "nested.docx",
            &format!(
                "<w:tbl><w:tr><w:tc>{}</w:tc><w:tc><w:tbl><w:tr><w:tc>{}{}</w:tc></w:tr></w:tbl>{}</w:tc></w:tr>\
                 <w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>",
                para("Outer"),
                para(&long),
                para("NestedTail"),
                para("OwnTail"),
                para("R2A"),
                para("R2B"),
            ),
        );
        assert!(md.starts_with("|Outer|"), "outer cell lost");
        assert!(md.contains("\u{2026} OwnTail|"), "clip not marked");
        assert!(
            !md.contains("NestedTail"),
            "text past the cap must be dropped"
        );
        assert!(md.contains("|R2A|R2B|"), "later rows lost");
        assert!(md.contains(NOTE), "clipped nested table not reported");
    }

    #[cfg(unix)]
    #[test]
    fn extract_image_refuses_planted_dangling_symlink_and_symlinked_scratch() {
        use std::hash::{Hash as _, Hasher as _};
        // Build a minimal 1x1 PNG.
        let mut png = Vec::new();
        {
            let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        png.hash(&mut h);
        let expected_name = format!("doc-{:016x}.png", h.finish());

        let tmp = tempfile::tempdir().unwrap();
        let doc = tmp.path().join("img.docx");
        {
            let f = std::fs::File::create(&doc).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("word/document.xml", o).unwrap();
            z.write_all(
                br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><w:body><w:p><w:r><w:drawing><a:blip r:embed="rId1"/></w:drawing></w:r></w:p></w:body></w:document>"#,
            )
            .unwrap();
            z.start_file("word/_rels/document.xml.rels", o).unwrap();
            z.write_all(
                br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="media/image1.png"/></Relationships>"#,
            )
            .unwrap();
            z.start_file("word/media/image1.png", o).unwrap();
            z.write_all(&png).unwrap();
            z.finish().unwrap();
        }

        // Case 1: planted dangling symlink at the predicted hash name is refused.
        let scratch = tmp.path().join("scratch-1");
        std::fs::create_dir(&scratch).unwrap();
        let victim = tmp.path().join("victim.txt");
        std::os::unix::fs::symlink(&victim, scratch.join(&expected_name)).unwrap();
        let md = to_markdown(&doc, &scratch).unwrap();
        assert!(
            !victim.exists(),
            "dangling symlink target must not be created"
        );
        assert!(
            !md.contains(&expected_name),
            "refused image must not appear: {md}"
        );

        // Case 2: symlinked scratch directory is refused.
        let real_target = tmp.path().join("real-target");
        std::fs::create_dir(&real_target).unwrap();
        let sym_scratch = tmp.path().join("sym-scratch");
        std::os::unix::fs::symlink(&real_target, &sym_scratch).unwrap();
        let md2 = to_markdown(&doc, &sym_scratch).unwrap();
        assert!(
            !real_target.join(&expected_name).exists(),
            "symlinked scratch dir must not be written through"
        );
        assert!(!md2.contains(&expected_name), "{md2}");

        // Control: clean scratch directory extracts safely with mode 0600.
        let clean = tmp.path().join("clean");
        let md3 = to_markdown(&doc, &clean).unwrap();
        let extracted = clean.join(&expected_name);
        assert!(
            extracted.is_file(),
            "control extraction must succeed: {md3}"
        );
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::symlink_metadata(&extracted)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn styled_entities_coalesce_and_word_lists_preserve_and_separate_numbering() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. ODT bold span with character entity `R&amp;D` and adjacent bold
        // spans emit one `**...**` marker pair instead of `**R****&****D**`.
        let odt = tmp.path().join("entities.odt");
        write_zip_entries(
            &odt,
            &[(
                "content.xml",
                r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
                    xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"
                    xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"
                    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
                    <office:automatic-styles>
                      <style:style style:name="B" style:family="text">
                        <style:text-properties fo:font-weight="bold"/>
                      </style:style>
                    </office:automatic-styles>
                    <office:body><office:text>
                      <text:p><text:span text:style-name="B">R&amp;D</text:span> <text:span text:style-name="B">foo</text:span><text:span text:style-name="B">bar</text:span></text:p>
                    </office:text></office:body>
                  </office:document-content>"#,
            )],
        );
        let odt_md = to_markdown(&odt, tmp.path()).unwrap();
        assert!(odt_md.contains("**R&D**"), "got: {odt_md}");
        assert!(odt_md.contains("**foobar**"), "got: {odt_md}");
        assert!(!odt_md.contains("****"), "split delimiters: {odt_md}");

        // 2. Word list continues numbering across an interrupting paragraph,
        // heading, and table, while an adjacent list with a different numId
        // renders as a separate list starting back at 1.
        let docx = tmp.path().join("lists.docx");
        let numbering = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:abstractNum w:abstractNumId="0">
              <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="0"/></w:num>
          </w:numbering>"#;
        let doc_xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Step one</w:t></w:r></w:p>
              <w:p><w:r><w:t>Explanatory note</w:t></w:r></w:p>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Step two</w:t></w:r></w:p>
              <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Step three</w:t></w:r></w:p>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>Proc B one</w:t></w:r></w:p>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>Proc B two</w:t></w:r></w:p>
            </w:body>
          </w:document>"#;
        write_zip_entries(
            &docx,
            &[
                ("word/document.xml", doc_xml),
                ("word/numbering.xml", numbering),
            ],
        );
        let md = to_markdown(&docx, tmp.path()).unwrap();
        assert!(md.contains("1. Step one\n"), "{md}");
        assert!(md.contains("2. Step two\n"), "{md}");
        assert!(md.contains("3. Step three\n"), "{md}");
        assert!(md.contains("1. Proc B one\n"), "{md}");
        assert!(md.contains("2. Proc B two\n"), "{md}");

        // Render through markdown to confirm separate lists actually restart
        // at 1 instead of continuing as 4 and 5.
        let theme = crate::theme::Theme::default();
        let mut reg = crate::highlight::LangRegistry::new();
        let (lines, ..) = crate::markdown::render_markdown_mapped_at_width(
            &md,
            theme,
            &mut reg,
            None,
            crate::markdown::BlockOutputs::new(),
            Some(80),
        );
        let rendered: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let joined = rendered.join("\n");
        assert!(joined.contains("1. Step one"), "{joined}");
        assert!(joined.contains("2. Step two"), "{joined}");
        assert!(joined.contains("3. Step three"), "{joined}");
        assert!(joined.contains("1. Proc B one"), "{joined}");
        assert!(joined.contains("2. Proc B two"), "{joined}");
        assert!(
            !joined.contains("4. Proc B one") && !joined.contains("<!--"),
            "{joined}"
        );

        // 3. Repeated links past the URL budget short-circuit without escaping
        // every reference.
        let long_url = format!("https://example.com/{}", "a b(c)".repeat(500));
        let mut budget = 100usize;
        let mut st = StyledText::default();
        assert!(Link::begin(&mut st, &long_url, &mut budget).is_none());
        assert_eq!(budget, 100);
        let safe = sanitize_link_url(&long_url, 10_000).unwrap();
        let mut small = safe.len();
        let first = Link::begin_prepared(&mut st, &safe, &mut small).unwrap();
        st.push(TextStyle::default(), "First");
        first.finish(&mut st);
        assert_eq!(small, 0);
        assert!(Link::begin_prepared(&mut st, &safe, &mut small).is_none());
    }
}

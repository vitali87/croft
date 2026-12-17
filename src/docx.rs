//! docx / odt read-only rich-text preview (#181): both formats are
//! zip + XML. The walker emits MARKDOWN from the document XML -
//! headings, emphasis, lists, tables, and embedded images (extracted
//! into the session scratch directory) - and the proven markdown
//! builder turns that into the preview's (lines, images) state, so
//! styling, wrapping, and the inline-image overlay all reuse. Nothing
//! edits or saves; fidelity is document STRUCTURE, not layout.

use quick_xml::events::Event;
use std::io::Read as _;
use std::path::{Path, PathBuf};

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

/// Map r:embed relationship ids to media member names.
fn rel_targets(rels: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let mut r = quick_xml::Reader::from_str(rels);
    let dec = r.decoder();
    loop {
        match r.read_event() {
            Ok(Event::Empty(e)) | Ok(Event::Start(e))
                if e.local_name().as_ref() == b"Relationship" =>
            {
                let mut id = None;
                let mut target = None;
                for a in e.attributes().flatten() {
                    match a.key.local_name().as_ref() {
                        b"Id" => {
                            id = a
                                .decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                                .ok()
                                .map(|v| v.into_owned())
                        }
                        b"Target" => {
                            target = a
                                .decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                                .ok()
                                .map(|v| v.into_owned())
                        }
                        _ => {}
                    }
                }
                if let (Some(id), Some(t)) = (id, target) {
                    out.insert(id, format!("word/{}", t.trim_start_matches("./")));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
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

fn docx_to_md(
    xml: &str,
    rels: &str,
    z: &mut zip::ZipArchive<std::fs::File>,
    scratch: &mut dyn FnMut() -> Option<PathBuf>,
    used_scratch: &mut Option<PathBuf>,
) -> String {
    let targets = rel_targets(rels);
    let mut md = String::new();
    let mut r = quick_xml::Reader::from_str(xml);
    let dec = r.decoder();
    let mut para = String::new();
    let mut heading = 0usize;
    let mut listed = false;
    let mut bold = false;
    let mut italic = false;
    let mut in_rpr = false;
    let mut table: Option<Vec<Vec<String>>> = None;
    // How many grid columns the open cell covers (`<w:gridSpan>`, #1225).
    let mut span = 1usize;
    while let Ok(ev) = r.read_event() {
        match &ev {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"p" => {
                    para.clear();
                    heading = 0;
                    listed = false;
                }
                b"gridSpan" => span = attr_count(e, dec, b"val"),
                b"rPr" => in_rpr = true,
                b"b" if in_rpr => bold = true,
                b"i" if in_rpr => italic = true,
                b"pStyle" => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == b"val"
                            && let Ok(v) =
                                a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                            && let Some(n) = v.strip_prefix("Heading")
                        {
                            heading = n.parse().unwrap_or(0);
                        }
                    }
                }
                b"numPr" => listed = true,
                b"tbl" => table = Some(Vec::new()),
                b"tr" => {
                    if let Some(t) = table.as_mut() {
                        t.push(Vec::new());
                    }
                }
                b"tc" => {
                    span = 1;
                    if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(String::new());
                    }
                }
                b"blip" => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == b"embed"
                            && let Ok(id) =
                                a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                            && let Some(member) = targets.get(id.as_ref())
                            && let Some(p) = extract_image(z, member, scratch, used_scratch)
                        {
                            para.push_str(&format!("![image]({})", p.display()));
                        }
                    }
                }
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                b"rPr" => in_rpr = false,
                b"r" => {
                    bold = false;
                    italic = false;
                }
                b"p" => {
                    let text = para.trim();
                    if let Some(row) = table
                        .as_mut()
                        .and_then(|t| t.last_mut())
                        .and_then(|r| r.last_mut())
                    {
                        if !text.is_empty() {
                            if !row.is_empty() {
                                row.push(' ');
                            }
                            row.push_str(text);
                        }
                    } else if !text.is_empty() {
                        if heading > 0 {
                            md.push_str(&"#".repeat(heading.min(6)));
                            md.push(' ');
                        } else if listed {
                            md.push_str("- ");
                        }
                        md.push_str(text);
                        md.push_str("\n\n");
                    }
                    para.clear();
                }
                // A merged cell holds every grid column it covers, so the
                // cells after it stay under their own headers.
                b"tc" => {
                    if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                        row.extend(std::iter::repeat_n(String::new(), span - 1));
                    }
                    span = 1;
                }
                b"tbl" => {
                    if let Some(rows) = table.take() {
                        push_table(&mut md, rows, false);
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                if let Ok(text) = t.xml_content(CONTENT_XML_VERSION) {
                    let text = md_escape(&text);
                    let styled = if bold && italic {
                        format!("***{text}***")
                    } else if bold {
                        format!("**{text}**")
                    } else if italic {
                        format!("*{text}*")
                    } else {
                        text
                    };
                    para.push_str(&styled);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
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
    text: String,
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
    let mut list_depth = 0usize;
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
            p.text.push_str(&md_escape(text));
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
                        para_stack.push(OdtPara {
                            heading: level,
                            in_table_cell,
                            ..Default::default()
                        });
                    }
                    b"p" if !empty => {
                        let in_table_cell = cell_para_depth == Some(para_stack.len());
                        para_stack.push(OdtPara {
                            in_table_cell,
                            ..Default::default()
                        });
                    }
                    b"tab" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push(' ');
                        }
                    }
                    b"line-break" => {
                        if let Some(p) = para_stack.last_mut() {
                            if p.in_table_cell {
                                p.text.push(' ');
                            } else {
                                p.text.push_str("  \n");
                            }
                        }
                    }
                    b"s" => {
                        if let Some(p) = para_stack.last_mut() {
                            let n = odt_space_count(e, dec);
                            p.text.extend(std::iter::repeat_n(' ', n));
                        }
                    }
                    b"list" if !empty => list_depth += 1,
                    b"image" => {
                        for a in e.attributes().flatten() {
                            if a.key.local_name().as_ref() == b"href"
                                && let Ok(v) =
                                    a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
                                && let Some(p) = extract_image(z, v.as_ref(), scratch, used_scratch)
                            {
                                let img = format!("![image]({})", p.display());
                                if let Some(para) = para_stack.last_mut() {
                                    para.text.push_str(&img);
                                } else {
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
                                        p.text.push_str(&marker);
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
                        let Some(finished) = para_stack.pop() else {
                            continue;
                        };
                        let text = finished.text.trim();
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
                                    md.push_str(&"#".repeat(finished.heading.clamp(1, 6)));
                                    md.push(' ');
                                } else if list_depth > 0 {
                                    md.push_str("- ");
                                }
                                md.push_str(text);
                                md.push_str("\n\n");
                            }
                            for block in finished.deferred_blocks {
                                md.push_str(&block);
                            }
                        }
                    }
                    b"list" => list_depth = list_depth.saturating_sub(1),
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let Ok(text) = t.xml_content(CONTENT_XML_VERSION) {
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
        assert!(md.contains("Owner Alice  \nDue Friday"), "{md}");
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
}

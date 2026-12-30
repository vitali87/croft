use std::path::Path;

mod history;
mod table_edits;
pub use history::StructureEdit;

/// A program's edited cell as hot exit keeps it (#1593): `(table name, row, col,
/// value)`. The table goes by its name, so a reorder since the backup does not
/// put the value in another one.
pub use crate::session_state::SheetCellEdit;

pub const CSV_BYTES_CAP: u64 = 25 * 1024 * 1024;

/// A sheet refused at a deliberate size cap (the file's bytes, or the cells
/// its grid would hold), not one that failed to parse: the open reports it
/// instead of falling through to the text editor, which would get around the
/// cap. It travels inside the `io::Error`, so callers tell the two apart by
/// type ([`is_size_refusal`]).
#[derive(Debug)]
pub struct PastSheetCap(String);

impl std::fmt::Display for PastSheetCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PastSheetCap {}

/// A [`PastSheetCap`] refusal saying `message`.
pub fn past_sheet_cap(message: String) -> std::io::Error {
    std::io::Error::other(PastSheetCap(message))
}

/// Whether a sheet open was refused for its size rather than failing to
/// parse: one of this module's caps ([`PastSheetCap`]). An error from the
/// workbook readers that only says "too large", such as the zip reader's
/// "Archive header is too large" for a damaged archive, is a parse failure,
/// and the file falls through to the hex viewer like any other unreadable
/// workbook (#2709).
pub fn is_size_refusal(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<PastSheetCap>())
}
const MAX_COL_DISPLAY_W: u16 = 40;
const MIN_COL_DISPLAY_W: u16 = 3;

/// Source format the spreadsheet view was loaded from. Drives the small
/// header-line label and the parser dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetKind {
    Csv,
    Tsv,
    /// Tables from an extension's program (#3095), a page at a time. It saves
    /// their cells too, if it can.
    Program,
}

impl SheetKind {
    pub fn label(self) -> &'static str {
        match self {
            SheetKind::Csv => "CSV",
            SheetKind::Tsv => "TSV",
            SheetKind::Program => "TABLE",
        }
    }

    /// Whether the grid holds one page of a longer table, with the rest
    /// fetched as the reader gets there.
    pub fn paged(self) -> bool {
        self == SheetKind::Program
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetView {
    pub kind: SheetKind,
    /// Delimiter byte used when reading and saving CSV/TSV (`b','`, `b';'`,
    /// `b'\t'`, `b'|'`, #1003). `b','` for non-delimited formats.
    pub delim: u8,
    /// Optional Excel `sep=<ch>` header line preserved verbatim across saves
    /// (#1003).
    pub sep_header: Option<String>,
    /// Whether the CSV/TSV file started with a UTF-8 BOM (`\xef\xbb\xbf`),
    /// stripped for parsing so cell (0, 0) stays clean and re-emitted on save
    /// (#1003).
    pub has_utf8_bom: bool,
    /// Raw file size on disk, for the header line.
    pub source_byte_size: u64,
    /// One entry per worksheet (single entry for CSV/TSV).
    pub sheets: Vec<SheetData>,
    pub current_sheet: usize,
    /// Unsaved cell/row/column changes (#177). Mirrored into the
    /// editor's dirty flag so tab dots, close guards, and the FS-sync
    /// conflict contract all behave exactly like text tabs.
    pub dirty: bool,
    /// The in-grid cell editor when a cell is being typed into.
    pub editing: Option<CellEdit>,
    /// Cells the user edited since the last save (#178): (sheet, body
    /// row, col), for a program's save, which writes exactly these. CSV saves
    /// ignore it (whole-file serialisation).
    pub cell_edits: Vec<(usize, usize, usize)>,
    /// Frame-truth layout for mouse hit-testing, written by the render.
    pub grid: SheetGridLayout,
    /// Paging state (#182/#201) of a [`SheetKind::paged`] view: per-sheet
    /// (table name, page). Empty for every other kind.
    pub table_pages: Vec<(String, usize)>,
    /// The extension program a [`SheetKind::Program`] view is read by.
    pub program: Option<TableProgram>,
    history: history::History,
}

impl SheetView {
    /// Commit the cell being typed into at the current sheet's caret: the
    /// value goes in the cell, a program's cell joins `cell_edits` and the view turns
    /// dirty. Every commit (Enter, Tab, a click elsewhere, a save) goes
    /// through here, so none can skip the record a save by cell writes from
    /// (#1140, #1141). Returns the committed cell, or None with no edit open.
    pub fn commit_edit(&mut self) -> Option<(usize, usize)> {
        let edit = self.editing.take()?;
        if self.kind == SheetKind::Program {
            // What a program shows may not be all the file holds, so a cell left as
            // it was is not written.
            let data = self.sheets.get(self.current_sheet)?;
            let cell = (data.cur_row, data.cur_col);
            if data.cell_value(cell.0, cell.1) == edit.value {
                return Some(cell);
            }
        }
        self.edit_cell(edit.value)
    }

    /// Whether the grid takes edits: CSV and TSV, and a table whose
    /// program saves it.
    pub fn editable(&self) -> bool {
        match (self.kind, &self.program) {
            (SheetKind::Csv | SheetKind::Tsv, _) => true,
            (SheetKind::Program, Some(program)) => {
                program.editable.get(self.current_sheet) == Some(&true)
            }
            _ => false,
        }
    }
}

/// What a view keeps about the extension program that reads it (#3095).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableProgram {
    /// The viewer that opened the file, `<extension id>/<viewer id>`.
    pub key: String,
    /// What was allowed to run when it did: a program that replaced it does not
    /// answer for this view.
    pub approval: String,
    /// How many rows a full page holds.
    pub page_rows: usize,
    /// What the reader sees for each table, by its place in the view.
    pub labels: Vec<String>,
    /// The file changed on disk, and nobody has asked for its tables since.
    pub stale: bool,
    /// The file changed on disk since these tables were read, whether or not
    /// they were asked for again.
    pub behind: bool,
    /// Which tables have no page yet, by their place in the view: each is asked
    /// for as the reader comes to it.
    pub unread: Vec<bool>,
    /// The number of the request this view is waiting for.
    pub waiting: Option<u64>,
    /// Which tables the program saves edited cells of, by their place in the view.
    pub editable: Vec<bool>,
    /// Where each table starts in the file, if the program says so.
    pub starts: Vec<Option<(usize, usize)>>,
    /// How many rows and columns each table has, if the program says so.
    pub sizes: Vec<Option<(usize, usize)>>,
    /// The unsaved cells that are on no page shown.
    pub kept: Vec<crate::ext_proto::EditedCell>,
    /// What the program wanted confirmed before it saves.
    pub confirm: Option<ConfirmSave>,
}

/// The cells a program was to save when it had something to confirm, and the
/// file's stamp then: a yes is about nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmSave {
    pub cells: Vec<crate::ext_proto::EditedCell>,
    pub stamp: Option<(std::time::SystemTime, u64)>,
}

/// In-grid cell input state (#177): plain value + char cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEdit {
    pub value: String,
    pub cursor: usize,
}

/// Geometry of the last painted grid frame (mouse hit-testing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SheetGridLayout {
    pub data_top: u16,
    pub data_rows: u16,
    pub body_x: u16,
    pub body_w: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetData {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Pre-computed display widths in cells (clamped to
    /// `[MIN_COL_DISPLAY_W..=MAX_COL_DISPLAY_W]`). Stored so render can lay
    /// out columns without re-walking every row each frame.
    pub col_widths: Vec<u16>,
    pub scroll_row: usize,
    pub scroll_col: usize,
    /// Selected cell (#177): body-row and column indices. Arrow keys
    /// move it; the viewport follows.
    pub cur_row: usize,
    pub cur_col: usize,
    /// Rows of the source above this batch (#1222): a SQLite page holds
    /// rows `row_base + 1 ..` of its table, and is numbered so. 0 elsewhere.
    pub row_base: usize,
    /// Bumped by every edit of the data (#1593), so hot exit, which backs
    /// up only what changed since its last write, sees a grid change
    /// without comparing the cells.
    pub revision: u64,
    /// `(row, col)` of the cells holding SQL NULL (#1002), drawn as a
    /// dimmed `NULL` rather than as the empty string they store. Only a
    /// SQLite page has any, and its rows never move: sorting and row edits
    /// are CSV/TSV only.
    pub null_cells: std::collections::HashSet<(usize, usize)>,
    /// `(row, col)` of the cells a program shows in a display form (`21%`,
    /// `$1,234.50`; #1004), with what the file stores for each (`0.21`).
    /// Editing starts from it, so committing a cell as it was keeps the
    /// number and its format. Empty elsewhere.
    pub raw_values: std::collections::HashMap<(usize, usize), String>,
}

impl SheetData {
    pub fn col_count(&self) -> usize {
        self.col_widths.len()
    }
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

/// Assemble a SheetData from parts (one of a program's tables).
pub fn sheet_data_from_parts(
    name: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
) -> SheetData {
    let col_widths = compute_col_widths((!headers.is_empty()).then_some(&headers), &rows);
    SheetData {
        name,
        headers,
        rows,
        col_widths,
        scroll_row: 0,
        scroll_col: 0,
        cur_row: 0,
        cur_col: 0,
        row_base: 0,
        revision: 0,
        null_cells: Default::default(),
        raw_values: Default::default(),
    }
}

/// Assemble a view over pre-built sheets (a program's tables).
pub fn view_from_sheets(
    kind: SheetKind,
    source_byte_size: u64,
    sheets: Vec<SheetData>,
) -> SheetView {
    SheetView {
        kind,
        delim: if kind == SheetKind::Tsv { b'\t' } else { b',' },
        sep_header: None,
        has_utf8_bom: false,
        source_byte_size,
        sheets,
        current_sheet: 0,
        dirty: false,
        editing: None,
        cell_edits: Vec::new(),
        grid: SheetGridLayout::default(),
        table_pages: Vec::new(),
        program: None,
        history: history::History::default(),
    }
}

pub fn extension_is_sheet(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "csv" | "tsv")
}

pub fn sheet_kind_from_ext(ext: &str) -> Option<SheetKind> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "csv" => SheetKind::Csv,
        "tsv" => SheetKind::Tsv,
        _ => return None,
    })
}

/// Whether the zip at `path` is an Excel workbook, whatever its name.
pub fn is_workbook(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    zip::ZipArchive::new(std::io::BufReader::new(file)).is_ok_and(|zip| {
        zip.file_names().flatten().any(|name| {
            ["xl/workbook.xml", "xl/workbook.bin"]
                .iter()
                .any(|part| name.eq_ignore_ascii_case(part))
        })
    })
}

pub fn open_sheet(path: &Path) -> std::io::Result<SheetView> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let kind = sheet_kind_from_ext(ext)
        .ok_or_else(|| std::io::Error::other("unsupported sheet extension"))?;
    open_sheet_with_kind(path, kind)
}

/// Open with an explicit kind, bypassing the extension: the content
/// router (#174) lands extensionless / misnamed workbooks here.
pub fn open_sheet_with_kind(path: &Path, kind: SheetKind) -> std::io::Result<SheetView> {
    let meta = std::fs::metadata(path)?;
    match kind {
        SheetKind::Csv | SheetKind::Tsv => {
            if meta.len() > CSV_BYTES_CAP {
                return Err(past_sheet_cap(format!(
                    "CSV/TSV too large ({} bytes)",
                    meta.len()
                )));
            }
            let bytes = std::fs::read(path)?;
            let (has_utf8_bom, delim, sep_header, parse_bytes) =
                detect_delimited_format(&bytes, kind);
            let sheet = parse_grid_records(parse_bytes, delim, "Sheet1", kind == SheetKind::Csv)
                .map_err(|e| std::io::Error::other(format!("CSV parse: {e}")))?;
            Ok(SheetView {
                kind,
                delim,
                sep_header,
                has_utf8_bom,
                source_byte_size: meta.len(),
                sheets: vec![sheet],
                current_sheet: 0,
                dirty: false,
                editing: None,
                cell_edits: Vec::new(),
                grid: SheetGridLayout::default(),
                table_pages: Vec::new(),
                program: None,
                history: history::History::default(),
            })
        }
        SheetKind::Program => Err(std::io::Error::other(
            "an extension's tables come from its program, not the sheet parser",
        )),
    }
}

/// Parse an Excel `sep=<ch>` (or `"sep=<ch>"`) first-line directive (#1003).
/// Returns `(delimiter, raw_first_line_without_eol, remaining_bytes)` when the
/// first line is a valid directive naming a single ASCII delimiter byte.
pub(crate) fn parse_sep_directive(bytes: &[u8]) -> Option<(u8, String, &[u8])> {
    let line_end = bytes
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(bytes.len());
    let raw_line = std::str::from_utf8(&bytes[..line_end]).ok()?;
    let trimmed = raw_line.trim_matches(' ');
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    if !unquoted.as_bytes().get(..4)?.eq_ignore_ascii_case(b"sep=") {
        return None;
    }
    let spec = &unquoted[4..];
    let delim = match spec {
        "," => b',',
        ";" => b';',
        "\t" | "\\t" => b'\t',
        "|" => b'|',
        ":" => b':',
        _ => return None,
    };
    let rest_start = if bytes.get(line_end..line_end + 2) == Some(b"\r\n") {
        line_end + 2
    } else if matches!(bytes.get(line_end), Some(b'\n' | b'\r')) {
        line_end + 1
    } else {
        line_end
    };
    Some((delim, raw_line.to_string(), &bytes[rest_start..]))
}

/// Detect UTF-8 BOM, delimiter, optional Excel `sep=` directive, and the body
/// slice to parse for a delimited grid (#1003).
pub fn detect_delimited_format(bytes: &[u8], kind: SheetKind) -> (bool, u8, Option<String>, &[u8]) {
    let (has_utf8_bom, body) = match bytes.strip_prefix(b"\xef\xbb\xbf") {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let (delim, sep_header, parse_bytes) = if matches!(kind, SheetKind::Tsv) {
        (b'\t', None, body)
    } else if let Some((d, hdr, rest)) = parse_sep_directive(body) {
        (d, Some(hdr), rest)
    } else {
        (sniff_delimiter(body), None, body)
    };
    (has_utf8_bom, delim, sep_header, parse_bytes)
}

/// Sniff the most consistent column delimiter for a CSV file (#1003): picks
/// among `,`, `;`, `\t`, and `|` by scanning up to the first 20 logical records
/// per candidate (opening quoted fields only at field boundaries so literal
/// quotes inside unquoted fields never suppress record breaks). Defaults to `,`
/// when no candidate appears or on a tie (preserving comma priority).
pub fn sniff_delimiter(bytes: &[u8]) -> u8 {
    const CANDIDATES: &[(u8, u8)] = &[(b',', 3), (b';', 2), (b'\t', 1), (b'|', 0)];
    const MAX_SAMPLE_BYTES: usize = 64 * 1024;
    const MAX_SAMPLE_ROWS: usize = 20;

    let sample = &bytes[..bytes.len().min(MAX_SAMPLE_BYTES)];
    type DelimScore = (bool, bool, usize, usize, u8);
    let mut best: Option<(DelimScore, u8)> = None;

    for &(cand, tie_prio) in CANDIDATES {
        let mut rows: Vec<usize> = Vec::new();
        let mut delim_count = 0usize;
        let mut has_content = false;
        let mut in_quotes = false;
        let mut at_field_start = true;
        let mut i = 0usize;
        while i < sample.len() && rows.len() < MAX_SAMPLE_ROWS {
            let b = sample[i];
            if in_quotes {
                if b == b'"' {
                    if sample.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    in_quotes = false;
                }
                has_content = true;
                i += 1;
                continue;
            }
            if b == b'"' && at_field_start {
                in_quotes = true;
                at_field_start = false;
                has_content = true;
            } else if b == cand {
                delim_count += 1;
                at_field_start = true;
                has_content = true;
            } else if b == b'\r' || b == b'\n' {
                if b == b'\r' && sample.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                if has_content {
                    rows.push(delim_count);
                    delim_count = 0;
                    has_content = false;
                }
                at_field_start = true;
            } else {
                at_field_start = false;
                has_content = true;
            }
            i += 1;
        }
        // Do not score a row cut short at the sampling boundary.
        if has_content
            && rows.len() < MAX_SAMPLE_ROWS
            && !in_quotes
            && (sample.len() == bytes.len() || rows.is_empty())
        {
            rows.push(delim_count);
        }
        if rows.is_empty() {
            continue;
        }

        let total_rows = rows.len();
        let mut freq: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        let mut non_zero_rows = 0usize;
        let mut min_c = usize::MAX;
        let mut max_c = 0usize;
        for c in rows {
            min_c = min_c.min(c);
            max_c = max_c.max(c);
            if c > 0 {
                non_zero_rows += 1;
                *freq.entry(c).or_insert(0) += 1;
            }
        }
        if non_zero_rows == 0 {
            continue;
        }
        let consistent = total_rows >= 2 && min_c > 0 && min_c == max_c;
        let all_nonzero = non_zero_rows == total_rows;
        let (modal_count, modal_freq) = freq
            .into_iter()
            .max_by_key(|&(count, f)| (f, count))
            .unwrap_or((0, 0));
        let score = (consistent, all_nonzero, modal_freq, modal_count, tie_prio);
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, cand));
        }
    }
    best.map_or(b',', |(_, cand)| cand)
}

#[cfg(test)]
pub fn parse_delimited(bytes: &[u8], delim: u8, sheet_name: &str) -> Result<SheetData, csv::Error> {
    parse_grid_records(bytes, delim, sheet_name, delim != b'\t')
}

/// Read the quoting convention of the file type. A tab-delimited CSV still
/// supports quoted newlines, unlike a plain .tsv export.
pub fn parse_grid_records(
    bytes: &[u8],
    delim: u8,
    sheet_name: &str,
    quoting: bool,
) -> Result<SheetData, csv::Error> {
    // TSV has no quoting (#1136): `psql`, `mysql -B` and `cut` write a `"`
    // as a plain character, and reading one as a quote swallowed every row
    // after a cell that started with it.
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .quoting(quoting)
        .from_reader(bytes);
    let mut rows: Vec<Vec<String>> = Vec::new();
    // The reader skips blank lines, so a single-column file lost every
    // empty value on the first save. They come back as empty rows. A
    // record's position is where the reader started looking for it, before
    // the blank lines it skipped, so those are the line breaks it opens with.
    for record in reader.records() {
        let r = record?;
        let start = r.position().map_or(0, |p| p.byte() as usize);
        let mut rest = bytes.get(start..).unwrap_or_default();
        // After a CRLF record the reader stops past the `\r`, so the `\n`
        // it starts on still belongs to that record's terminator.
        if start > 0 && bytes[start - 1] == b'\r' {
            rest = rest.strip_prefix(b"\n").unwrap_or(rest);
        }
        let mut blanks = 0usize;
        while let Some(tail) = rest
            .strip_prefix(b"\r\n")
            .or_else(|| rest.strip_prefix(b"\n"))
        {
            rest = tail;
            blanks += 1;
        }
        // Not before the first record, which becomes the header row.
        if !rows.is_empty() {
            rows.extend(std::iter::repeat_n(Vec::new(), blanks));
        }
        rows.push(r.iter().map(|s| s.to_string()).collect());
    }
    let (headers, body) = split_header(rows);
    let col_widths = compute_col_widths(headers.as_ref(), &body);
    Ok(SheetData {
        name: sheet_name.to_string(),
        headers: headers.unwrap_or_default(),
        rows: body,
        col_widths,
        scroll_row: 0,
        scroll_col: 0,
        cur_row: 0,
        cur_col: 0,
        row_base: 0,
        revision: 0,
        null_cells: Default::default(),
        raw_values: Default::default(),
    })
}

impl SheetData {
    /// Sort the body rows by column `col` (#578, a sortable results
    /// table): ascending, or descending when they already are ascending,
    /// so sorting the same column again reverses it. Cells that read as
    /// numbers compare as numbers and come before the rest, which compare
    /// as text without case. The sort is stable, and the cursor stays on
    /// the row it was on. Returns whether the order is now ascending.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn sort_by_column(&mut self, col: usize) -> bool {
        self.sort_with_order(col).0
    }

    fn sort_with_order(&mut self, col: usize) -> (bool, Vec<usize>) {
        self.revision += 1;
        // Numbers sort before text. Comparing a mixed pair as text instead
        // made the order cyclic (2 < 10 < "1a" < 2), and the standard sort
        // panics on a comparator that is not a total order (#1134). Each
        // cell is parsed and lowercased once, not on every comparison.
        enum Key {
            Num(f64),
            Text(String),
        }
        fn cmp(a: &Key, b: &Key) -> std::cmp::Ordering {
            use std::cmp::Ordering::{Greater, Less};
            match (a, b) {
                (Key::Num(x), Key::Num(y)) => x.total_cmp(y),
                (Key::Num(_), Key::Text(_)) => Less,
                (Key::Text(_), Key::Num(_)) => Greater,
                (Key::Text(a), Key::Text(b)) => a.cmp(b),
            }
        }
        let keys: Vec<Key> = self
            .rows
            .iter()
            .map(|r| {
                let cell = r.get(col).map_or("", String::as_str);
                match cell.trim().parse::<f64>() {
                    Ok(x) => Key::Num(x),
                    Err(_) => Key::Text(cell.to_lowercase()),
                }
            })
            .collect();
        let ascending = !keys.windows(2).all(|w| cmp(&w[0], &w[1]).is_le());
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&i, &j| {
            let o = cmp(&keys[i], &keys[j]);
            if ascending { o } else { o.reverse() }
        });
        let cursor = order.iter().position(|&i| i == self.cur_row);
        let mut old: Vec<Option<Vec<String>>> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect();
        self.rows = order.iter().filter_map(|&i| old[i].take()).collect();
        if let Some(c) = cursor {
            self.cur_row = c;
        }
        (ascending, order)
    }

    /// Overwrite one body cell (#177), growing a short row (the csv
    /// reader is `flexible`, so ragged rows are real) and refreshing the
    /// column widths so the grid re-lays-out immediately.
    pub fn set_cell(&mut self, row: usize, col: usize, value: String) {
        self.revision += 1;
        // A formatted cell set to the number it already holds keeps showing
        // its format (#1004); any other value replaces both.
        if self.raw_values.get(&(row, col)) == Some(&value) {
            return;
        }
        self.raw_values.remove(&(row, col));
        self.null_cells.remove(&(row, col));
        let Some(r) = self.rows.get_mut(row) else {
            return;
        };
        if r.len() <= col {
            r.resize(col + 1, String::new());
        }
        r[col] = value;
        self.recompute_widths();
    }

    /// Overwrite many cells at once (#1125), each `(row, col, value)` with
    /// `None` as the row for the header row: one revision bump and one
    /// pass over the sheet for the column widths, where `set_cell` per
    /// cell would re-measure the whole sheet for each. A row or column
    /// outside the grid is left alone.
    pub fn set_cells(&mut self, cells: Vec<(Option<usize>, usize, String)>) {
        if cells.is_empty() {
            return;
        }
        self.revision += 1;
        for (row, col, value) in cells {
            let target = match row {
                None => Some(&mut self.headers),
                Some(r) => self.rows.get_mut(r),
            };
            if let Some(cell) = target.and_then(|r| r.get_mut(col)) {
                if let Some(r) = row {
                    self.raw_values.remove(&(r, col));
                    self.null_cells.remove(&(r, col));
                }
                *cell = value;
            }
        }
        self.recompute_widths();
    }

    pub fn cell(&self, row: usize, col: usize) -> &str {
        self.rows
            .get(row)
            .and_then(|r| r.get(col))
            .map(String::as_str)
            .unwrap_or("")
    }

    /// The cell's value as the file holds it: the number behind a date or a
    /// number format (#1004), the shown text for every other cell. The cell
    /// editor starts from it, and a save writes it.
    pub fn cell_value(&self, row: usize, col: usize) -> &str {
        self.raw_values
            .get(&(row, col))
            .map_or_else(|| self.cell(row, col), String::as_str)
    }

    pub fn insert_row(&mut self, at: usize) {
        self.revision += 1;
        let cols = self.col_count().max(1);
        let at = at.min(self.rows.len());
        self.rows.insert(at, vec![String::new(); cols]);
        self.recompute_widths();
    }

    pub fn delete_row(&mut self, at: usize) -> bool {
        self.revision += 1;
        if at >= self.rows.len() {
            return false;
        }
        self.rows.remove(at);
        self.recompute_widths();
        true
    }

    pub fn insert_col(&mut self, at: usize) {
        self.revision += 1;
        // A fully EMPTY sheet gains its header cell too (#193 review):
        // without one, the first saved body row would be re-read as the
        // header on reopen and vanish from the editable grid.
        if self.headers.is_empty() && self.rows.is_empty() {
            self.headers.push(String::new());
            self.recompute_widths();
            return;
        }
        if !self.headers.is_empty() {
            let hat = at.min(self.headers.len());
            self.headers.insert(hat, String::new());
        }
        for r in &mut self.rows {
            let rat = at.min(r.len());
            r.insert(rat, String::new());
        }
        self.recompute_widths();
    }

    pub fn delete_col(&mut self, at: usize) -> bool {
        self.revision += 1;
        if at >= self.col_count() {
            return false;
        }
        if at < self.headers.len() {
            self.headers.remove(at);
        }
        for r in &mut self.rows {
            if at < r.len() {
                r.remove(at);
            }
        }
        self.recompute_widths();
        true
    }

    fn recompute_widths(&mut self) {
        let headers = (!self.headers.is_empty()).then_some(&self.headers);
        self.col_widths = compute_col_widths(headers, &self.rows);
    }
}

/// Serialize the sheet back to delimited bytes: the header row first
/// (it is the file's own row 0, split off at parse), then the body, with
/// the delimiter the file was READ with. `crlf` keeps a CRLF file CRLF:
/// rewritten with LF, editing one cell made the whole file a diff.
///
/// `original` is the file as it is on disk (empty for a new file). A row
/// whose values match one of its records goes back as that record's own
/// bytes, so an edit changes its own line only, whatever quoting the file
/// was written with (#1375). A changed or new row is quoted the way the
/// file is: every field (R `write.csv`, Python `QUOTE_ALL`), every field
/// but numbers (`QUOTE_NONNUMERIC`), or only where csv needs it.
#[cfg(test)]
pub fn serialize_delimited(data: &SheetData, delim: u8, crlf: bool, original: &[u8]) -> Vec<u8> {
    serialize_delimited_with_meta(data, delim, crlf, original, false, None, delim != b'\t')
}

/// Serialize a grid preserving a leading UTF-8 BOM and/or Excel `sep=`
/// directive line (#1003) while still keeping untouched records byte-identical
/// (#1375).
pub fn serialize_delimited_with_meta(
    data: &SheetData,
    delim: u8,
    crlf: bool,
    original: &[u8],
    has_utf8_bom: bool,
    sep_header: Option<&str>,
    quoting: bool,
) -> Vec<u8> {
    let orig_has_bom = original.starts_with(b"\xef\xbb\xbf");
    let orig_no_bom = original.strip_prefix(b"\xef\xbb\xbf").unwrap_or(original);
    let orig_body = if sep_header.is_some()
        && let Some((d, _, body)) = parse_sep_directive(orig_no_bom)
        && d == delim
    {
        body
    } else {
        orig_no_bom
    };
    let records = raw_records(orig_body, delim, quoting);
    // The file's record terminator, read from its first record rather than
    // its first `\n`, which may sit inside a quoted field.
    let terminator: &[u8] = match records.first() {
        Some(r) if !r.term.is_empty() => &orig_body[r.term.clone()],
        _ if crlf => b"\r\n",
        _ => b"\n",
    };
    // Never quoted for TSV, as it was read (#1136).
    let quote_style = if !quoting {
        csv::QuoteStyle::Never
    } else {
        file_quote_style(&records, orig_body, delim)
    };
    // Record indexes by values, in file order. A row takes the record at
    // its own position when that one has its values, so of two equal rows
    // written differently each keeps its own bytes; a moved row (a sort)
    // takes the first one left.
    let mut unchanged: std::collections::HashMap<&[String], Vec<usize>> =
        std::collections::HashMap::new();
    for (i, r) in records.iter().enumerate() {
        unchanged.entry(r.fields.as_slice()).or_default().push(i);
    }
    let mut out = Vec::new();
    if has_utf8_bom || orig_has_bom {
        out.extend_from_slice(b"\xef\xbb\xbf");
    }
    if orig_body.len() < orig_no_bom.len() {
        // Excel's directive may use a different line ending from the data.
        let directive = &orig_no_bom[..orig_no_bom.len() - orig_body.len()];
        out.extend_from_slice(directive);
        if !directive.ends_with(b"\n") && !directive.ends_with(b"\r") && !data.headers.is_empty() {
            out.extend_from_slice(terminator);
        }
    } else if let Some(hdr) = sep_header {
        out.extend_from_slice(hdr.as_bytes());
        out.extend_from_slice(terminator);
    }
    let mut at = 0usize;
    let mut write = |record: &[String]| {
        // A row with no fields is a blank line the file had (see
        // `parse_delimited`); the writer would emit `""` for it instead.
        if record.is_empty() {
            out.extend_from_slice(terminator);
            return;
        }
        let pos = at;
        at += 1;
        let reused = unchanged.get_mut(record).and_then(|q| {
            let k = q.iter().position(|&i| i == pos).unwrap_or(0);
            (!q.is_empty()).then(|| q.remove(k))
        });
        if let Some(i) = reused {
            let r = &records[i];
            out.extend_from_slice(&orig_body[r.span.clone()]);
            // Its own line ending; none only for the file's last line.
            out.extend_from_slice(if r.term.is_empty() {
                terminator
            } else {
                &orig_body[r.term.clone()]
            });
            return;
        }
        let mut w = csv::WriterBuilder::new()
            .delimiter(delim)
            .flexible(true)
            .terminator(if terminator == b"\r\n" {
                csv::Terminator::CRLF
            } else {
                csv::Terminator::Any(terminator[0])
            })
            .quote_style(quote_style)
            .from_writer(&mut out);
        let _ = w.write_record(record);
        let _ = w.flush();
    };
    if !data.headers.is_empty() {
        write(&data.headers);
    }
    for r in &data.rows {
        write(r);
    }
    // A file that ended without a line ending still does, unless its last
    // row is a blank line, which is nothing but its line ending.
    let unterminated = orig_body
        .last()
        .is_some_and(|b| !matches!(b, b'\r' | b'\n'));
    if unterminated && data.rows.last().is_none_or(|r| !r.is_empty()) {
        let cut = if out.ends_with(b"\r\n") {
            2
        } else {
            usize::from(matches!(out.last(), Some(b'\r' | b'\n')))
        };
        out.truncate(out.len() - cut);
    }
    out
}

/// One record of a delimited file as it is on disk (#1375).
struct RawRecord {
    /// Its values, as the grid shows them.
    fields: Vec<String>,
    /// Its bytes, line ending and blank lines around it left out.
    span: std::ops::Range<usize>,
    /// Its line ending: `\r\n`, `\n`, `\r`, or empty at the end of a file
    /// with none.
    term: std::ops::Range<usize>,
}

/// Every record of a delimited file with the bytes it was read from (#1375).
/// Read as [`parse_delimited`] reads, so a record's values are the ones the
/// grid shows. A file that does not parse yields none.
fn raw_records(bytes: &[u8], delim: u8, quoting: bool) -> Vec<RawRecord> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .quoting(quoting)
        .from_reader(bytes);
    let mut out: Vec<RawRecord> = Vec::new();
    for record in reader.records() {
        let Ok(r) = record else {
            return Vec::new();
        };
        // Where the reader began looking for this record: the end of the
        // previous one, line ending included.
        let at = r.position().map_or(0, |p| p.byte() as usize);
        if let Some(prev) = out.last_mut() {
            prev.span.end = at;
        }
        // Past the blank lines (and a CRLF's `\n`) the reader skipped.
        let mut start = at;
        while matches!(bytes.get(start), Some(b'\r' | b'\n')) {
            start += 1;
        }
        out.push(RawRecord {
            fields: r.iter().map(str::to_string).collect(),
            span: start..bytes.len(),
            term: 0..0,
        });
    }
    for r in &mut out {
        let span = &mut r.span;
        while span.end > span.start && matches!(bytes[span.end - 1], b'\r' | b'\n') {
            span.end -= 1;
        }
        let rest = &bytes[span.end..];
        let len = if rest.starts_with(b"\r\n") {
            2
        } else {
            usize::from(matches!(rest.first(), Some(b'\r' | b'\n')))
        };
        r.term = span.end..span.end + len;
    }
    out
}

/// The quoting a delimited file was written with, read from its records:
/// every field quoted, or exactly the fields that are not numbers, or
/// neither (quote where needed). A number is what the csv writer's
/// `NonNumeric` style takes as one, so that style writes such a file back.
fn file_quote_style(records: &[RawRecord], bytes: &[u8], delim: u8) -> csv::QuoteStyle {
    let is_number = |s: &str| s.parse::<f64>().is_ok() || s.parse::<i128>().is_ok();
    let (mut quoted, mut bare_numbers, mut bare_other) = (0usize, 0usize, 0usize);
    for RawRecord { fields, span, .. } in records {
        let raw = &bytes[span.clone()];
        // The reader drops a UTF-8 BOM from the first value; a quote after
        // it still opens that field.
        let raw = if span.start == 0 {
            raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw)
        } else {
            raw
        };
        let flags = quoted_fields(raw, delim);
        if flags.len() != fields.len() {
            return csv::QuoteStyle::Necessary;
        }
        for (field, was_quoted) in fields.iter().zip(flags) {
            match (was_quoted, is_number(field)) {
                (true, _) => quoted += 1,
                (false, true) => bare_numbers += 1,
                (false, false) => bare_other += 1,
            }
        }
    }
    match (quoted, bare_numbers, bare_other) {
        (1.., 0, 0) => csv::QuoteStyle::Always,
        (1.., 1.., 0) => csv::QuoteStyle::NonNumeric,
        _ => csv::QuoteStyle::Necessary,
    }
}

/// For each field of one raw record, whether it was written in quotes.
fn quoted_fields(raw: &[u8], delim: u8) -> Vec<bool> {
    let mut flags = Vec::new();
    let mut i = 0;
    loop {
        let quoted = raw.get(i) == Some(&b'"');
        flags.push(quoted);
        if quoted {
            // Past the closing quote; `""` inside is an escaped quote.
            i += 1;
            while i < raw.len() {
                if raw[i] == b'"' {
                    if raw.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
        }
        match raw[i.min(raw.len())..].iter().position(|&b| b == delim) {
            Some(off) => i += off + 1,
            None => return flags,
        }
    }
}

/// A file written beside the one it is to replace. Dropped before that, it is
/// deleted.
pub struct StagedFile {
    at: std::path::PathBuf,
    path: std::path::PathBuf,
}

impl StagedFile {
    /// Copy `from` beside `path`, with the permissions of the file there.
    pub fn new(path: &Path, from: &mut impl std::io::Read) -> Result<Self, String> {
        stage_file(path, from)
    }

    /// Put it in its place.
    pub fn put(self) -> Result<(), String> {
        // Once it is there, dropping this finds nothing to delete.
        std::fs::rename(&self.at, &self.path).map_err(|e| e.to_string())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.at);
    }
}

fn stage_file(path: &Path, from: &mut impl std::io::Read) -> Result<StagedFile, String> {
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let orig_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut created = None;
    for attempt in 0u32..64 {
        let candidate = parent.join(format!(".{base_name}.croft-tmp-{pid}-{nanos}-{attempt}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let (at, mut file) =
        created.ok_or_else(|| "could not make a temporary file beside it".to_string())?;
    let path = path.to_path_buf();
    let staged = StagedFile { at, path };

    let write_res = (|| -> std::io::Result<()> {
        if let Some(perms) = orig_perms {
            file.set_permissions(perms)?;
        }
        std::io::copy(from, &mut file)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    write_res.map_err(|e| e.to_string())?;
    Ok(staged)
}

/// 1-based column index to A1 letters (1 -> A, 27 -> AA).
pub fn column_letters(mut col: u32) -> String {
    let mut s = String::new();
    while col > 0 {
        let rem = ((col - 1) % 26) as u8;
        s.insert(0, (b'A' + rem) as char);
        col = (col - 1) / 26;
    }
    s
}

pub fn split_header(mut rows: Vec<Vec<String>>) -> (Option<Vec<String>>, Vec<Vec<String>>) {
    if rows.is_empty() {
        return (None, Vec::new());
    }
    let header = rows.remove(0);
    (Some(header), rows)
}

fn compute_col_widths(headers: Option<&Vec<String>>, rows: &[Vec<String>]) -> Vec<u16> {
    let header_cols = headers.map(|h| h.len()).unwrap_or(0);
    let max_cols = rows
        .iter()
        .map(|r| r.len())
        .max()
        .unwrap_or(0)
        .max(header_cols);
    let mut widths = vec![MIN_COL_DISPLAY_W; max_cols];
    if let Some(h) = headers {
        for (i, cell) in h.iter().enumerate() {
            widths[i] = widths[i].max(display_width(cell));
        }
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i >= widths.len() {
                continue;
            }
            widths[i] = widths[i].max(display_width(cell));
        }
    }
    for w in widths.iter_mut() {
        *w = (*w).clamp(MIN_COL_DISPLAY_W, MAX_COL_DISPLAY_W);
    }
    widths
}

/// The columns a grid body `body_w` wide shows from `scroll_col`: each one's
/// index, x offset and drawn width, with a one-column gap after each. The
/// renderer and mouse hit-testing both lay out with this, so a click lands
/// on the cell drawn under it. A first column wider than the whole body is
/// drawn clipped to it rather than left out: a narrow pane never shows an
/// empty grid because one value is long (a 20-character CJK value is 40
/// columns wide).
pub fn visible_columns(widths: &[u16], scroll_col: usize, body_w: u16) -> Vec<(usize, u16, u16)> {
    let mut out = Vec::new();
    let mut x_off = 0u16;
    for (c, &w) in widths.iter().enumerate().skip(scroll_col) {
        if x_off.saturating_add(w).saturating_add(1) > body_w {
            if out.is_empty() && body_w > 0 {
                out.push((c, 0, body_w));
            }
            break;
        }
        out.push((c, x_off, w));
        x_off += w + 1;
    }
    out
}

/// Screen columns a cell's text needs, capped at the widest a column gets.
/// Counted the way the grid draws it (#1138): CJK, Hangul and emoji take
/// two columns, so a count of chars gave `서울특별시` half its width and the
/// next column painted over it.
fn display_width(s: &str) -> u16 {
    use unicode_segmentation::UnicodeSegmentation;
    let mut w = 0;
    for g in s.graphemes(true) {
        w += grapheme_width(g);
        if w >= MAX_COL_DISPLAY_W as usize {
            break;
        }
    }
    w.min(MAX_COL_DISPLAY_W as usize) as u16
}

/// Columns one grapheme of a cell takes in the grid. A control character
/// is drawn as one visible glyph (`⏎`, `→`, `␀`), so it is one column each;
/// anything else is as wide as the terminal draws it.
pub fn grapheme_width(g: &str) -> usize {
    if g.contains(char::is_control) {
        g.chars().count()
    } else {
        unicode_width::UnicodeWidthStr::width(g)
    }
}

/// Columns `s` takes in the grid: [`grapheme_width`] summed.
pub fn text_width(s: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).map(grapheme_width).sum()
}

/// A float as a spreadsheet shows a number with no format of its own:
/// positional while that reads well, exponent notation for the very small
/// and the very large (#1143). Positional `1e-50` is 52 characters, cut at
/// the column width to a row of zeros that reads as zero.
pub fn format_float(f: f64) -> String {
    let a = f.abs();
    if f.fract() == 0.0 && a < 1e15 {
        format!("{}", f as i64)
    } else if f.is_finite() && a != 0.0 && !(1e-4..1e15).contains(&a) {
        format!("{f:e}")
    } else {
        format!("{f}")
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Visible column layout clipping, cell display-width capping, and A1
    /// column letter rollover.
    #[test]
    fn column_layout_and_width_helpers() {
        assert_eq!(
            visible_columns(&[5, 8, 4], 0, 19),
            vec![(0, 0, 5), (1, 6, 8)]
        );
        // Only the first visible column clips to body width; later wide columns wait for scroll.
        assert_eq!(visible_columns(&[40, 5], 0, 30), vec![(0, 0, 30)]);
        assert_eq!(visible_columns(&[3, 40], 1, 30), vec![(1, 0, 30)]);
        assert_eq!(visible_columns(&[5, 40], 0, 30), vec![(0, 0, 5)]);
        assert!(visible_columns(&[5], 0, 0).is_empty());

        // 39 narrow columns then a wide glyph would be 41; clamps at MAX_COL_DISPLAY_W.
        let s = format!("{}表", "x".repeat(MAX_COL_DISPLAY_W as usize - 1));
        assert_eq!(display_width(&s), MAX_COL_DISPLAY_W);
        assert_eq!(display_width("表表"), 4);

        for (col, letters) in [(1, "A"), (26, "Z"), (27, "AA"), (52, "AZ")] {
            assert_eq!(column_letters(col), letters, "col {col}");
        }
    }

    /// The 30 house numbers from #1134: plain numbers mixed with `65a`-style
    /// values, which made the old comparator cyclic and the sort panic.
    const HOUSES: [&str; 30] = [
        "109", "114", "34", "63", "101", "62", "115", "65a", "97b", "117", "91", "116a", "94b",
        "61", "46", "79", "27", "62", "67", "104", "118b", "91", "86", "79", "112", "94", "112a",
        "31", "19", "58b",
    ];

    fn sheet_of(values: &[&str]) -> SheetData {
        let mut csv = String::from("name,house\n");
        for (i, v) in values.iter().enumerate() {
            csv.push_str(&format!("p{i},{v}\n"));
        }
        parse_delimited(csv.as_bytes(), b',', "s").unwrap()
    }

    fn column(d: &SheetData, c: usize) -> Vec<String> {
        d.rows.iter().map(|r| r[c].clone()).collect()
    }

    /// Sorting orders numbers numerically (including negative and scientific),
    /// orders text case-insensitively, toggles direction while keeping cursor
    /// and headers, and handles mixed number/text columns without cycling (#1134).
    #[test]
    fn sorting_handles_numeric_text_toggling_and_mixed_kinds() {
        let mut d = parse_delimited(b"name,count\nb,10\nA,9\nc,100\n", b',', "s").unwrap();
        d.cur_row = 2; // on "c"
        assert!(d.sort_by_column(1), "ascending first");
        assert_eq!(column(&d, 1), ["9", "10", "100"], "as numbers, not text");
        assert_eq!(d.rows[d.cur_row][0], "c", "the cursor keeps its row");
        assert!(!d.sort_by_column(1), "again: descending");
        assert_eq!(column(&d, 1), ["100", "10", "9"]);
        assert!(d.sort_by_column(0));
        assert_eq!(column(&d, 0), ["A", "b", "c"], "text without case");
        assert_eq!(d.headers, ["name", "count"], "the header stays put");

        let mut nums_only = sheet_of(&["10", "-2.5", "9", "1e3"]);
        nums_only.sort_by_column(1);
        assert_eq!(column(&nums_only, 1), ["-2.5", "9", "10", "1e3"]);

        // Mixed numeric and `65a`-style values (#1134): numbers first, then text.
        let mut mixed = sheet_of(&HOUSES);
        assert!(mixed.sort_by_column(1));
        let got = column(&mixed, 1);
        let nums: Vec<f64> = got.iter().map_while(|v| v.parse().ok()).collect();
        assert!(
            nums.windows(2).all(|w| w[0] <= w[1]),
            "numbers ascend: {got:?}"
        );
        let rest = &got[nums.len()..];
        assert!(
            rest.iter().all(|v| v.parse::<f64>().is_err()),
            "numbers first: {got:?}"
        );
        assert!(
            rest.windows(2)
                .all(|w| w[0].to_lowercase() <= w[1].to_lowercase())
        );
        assert_eq!(got.len(), HOUSES.len(), "no row lost");
        assert!(!mixed.sort_by_column(1));
        let mut rev = column(&mixed, 1);
        rev.reverse();
        assert_eq!(rev, got);
    }

    /// #1125 (review): a batch of cell updates, header row included, bumps
    /// the revision once and lays the columns out for the new text.
    #[test]
    fn set_cells_updates_header_and_body_in_one_revision() {
        let mut s = super::sheet_data_from_parts(
            String::from("S"),
            vec![String::from("a"), String::from("1")],
            vec![vec![String::from("b"), String::from("2")]],
        );
        let before = s.revision;
        s.set_cells(vec![
            (None, 1, String::from("=SUM(B2:B9999)")),
            (Some(0), 1, String::from("=B1")),
            (Some(5), 0, String::from("outside")),
            (Some(0), 7, String::from("outside")),
        ]);
        assert_eq!(s.revision, before + 1);
        assert_eq!(s.headers, ["a", "=SUM(B2:B9999)"]);
        assert_eq!(s.rows, [["b", "=B1"]]);
        assert!(s.col_widths[1] as usize >= "=SUM(B2:B9999)".len());
    }

    /// CSV parsing handles headers, quoted commas/newlines, ragged rows, column
    /// width clamping, and empty inputs.
    #[test]
    fn parse_delimited_handles_headers_quoting_ragged_rows_widths_and_empty() {
        let basic =
            parse_delimited(b"name,age,city\nAlice,30,NYC\nBob,25,SFO\n", b',', "Sheet1").unwrap();
        assert_eq!(basic.headers, vec!["name", "age", "city"]);
        assert_eq!(basic.rows.len(), 2);
        assert_eq!(basic.rows[0], vec!["Alice", "30", "NYC"]);
        assert_eq!(basic.col_widths.len(), 3);
        assert!(basic.col_widths[0] >= "Alice".len() as u16);

        // Quoted fields with embedded commas and newlines round-trip cleanly.
        let quoted = parse_delimited(b"a,b\n\"x,y\",\"two\nlines\"\n", b',', "S").unwrap();
        assert_eq!(
            quoted.rows,
            vec![vec!["x,y".to_string(), "two\nlines".to_string()]]
        );
        assert_eq!(
            serialize_delimited(&quoted, b',', false, b""),
            b"a,b\n\"x,y\",\"two\nlines\"\n".to_vec()
        );

        // Flexible mode tolerates ragged short rows.
        let ragged = parse_delimited(b"a,b,c\nshort\nx,y,z\n", b',', "Sheet1").unwrap();
        assert_eq!(ragged.rows, vec![vec!["short"], vec!["x", "y", "z"]]);

        // Column widths clamp to MAX_COL_DISPLAY_W.
        let wide_csv = format!("a,b\n{},2\n", "x".repeat(200));
        let wide = parse_delimited(wide_csv.as_bytes(), b',', "Sheet1").unwrap();
        assert_eq!(wide.col_widths[0], MAX_COL_DISPLAY_W);

        // Empty CSV produces an empty sheet.
        let empty = parse_delimited(b"", b',', "Sheet1").unwrap();
        assert!(empty.headers.is_empty());
        assert!(empty.rows.is_empty());
        assert!(empty.col_widths.is_empty());
    }

    /// Cell edits, row/column insertions and deletions, and growing an empty
    /// sheet keep headers, widths, and round-trip serialization consistent (#193).
    #[test]
    fn sheet_row_col_and_cell_edits_keep_structure_and_round_trip() {
        let mut ragged = parse_delimited(b"a,b,c\n1,2\n", b',', "S").unwrap();
        ragged.set_cell(0, 2, String::from("x,y"));
        assert_eq!(ragged.cell(0, 2), "x,y", "short row grew to hold the cell");
        assert_eq!(
            String::from_utf8(serialize_delimited(&ragged, b',', false, b"")).unwrap(),
            "a,b,c\n1,2,\"x,y\"\n",
            "delimiter-bearing cells are quoted, header row survives"
        );

        let mut d = parse_delimited(b"a,b\n1,2\n3,4\n", b',', "S").unwrap();
        d.insert_row(1);
        assert_eq!(d.rows.len(), 3);
        assert_eq!(d.cell(1, 0), "");
        assert!(d.delete_row(1));
        d.insert_col(1);
        assert_eq!(d.headers, vec!["a", "", "b"]);
        assert_eq!(d.cell(0, 2), "2");
        assert_eq!(d.col_count(), 3);
        assert!(d.delete_col(1));
        assert_eq!(d.headers, vec!["a", "b"]);
        assert_eq!(d.cell(1, 1), "4");
        assert!(!d.delete_col(9), "out of range refuses");
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, b"")).unwrap(),
            "a,b\n1,2\n3,4\n"
        );

        // #193 review: on an empty sheet, insert col + row, edit, save, reopen
        // without the body row being swallowed as the header.
        let mut empty = parse_delimited(b"", b',', "S").unwrap();
        empty.insert_col(0);
        assert_eq!(empty.headers, vec![String::new()], "the header cell exists");
        empty.insert_row(0);
        empty.set_cell(0, 0, String::from("v"));
        let out = serialize_delimited(&empty, b',', false, b"");
        let again = parse_delimited(&out, b',', "S").unwrap();
        assert_eq!(again.rows.len(), 1, "the body row survives the reopen");
        assert_eq!(again.cell(0, 0), "v");
    }

    /// Blank lines, leading blank lines before headers, and CRLF endings
    /// survive delimited round-trip saves.
    #[test]
    fn delimited_blank_lines_and_crlf_round_trip() {
        let src = b"name\nann\n\nbob\n\n\n\"x\ny\"\n";
        let d = parse_delimited(src, b',', "S").unwrap();
        assert_eq!(d.rows.len(), 6, "{:?}", d.rows);
        let out = serialize_delimited(&d, b',', false, b"");
        assert_eq!(out, src.to_vec(), "{}", String::from_utf8_lossy(&out));

        let lead = parse_delimited(b"\n\nh\n1\n", b',', "S").unwrap();
        assert_eq!(lead.headers, vec!["h"]);

        let crlf = b"a,b\r\n1,2\r\n\r\n3,4\r\n";
        let d = parse_delimited(crlf, b',', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b',', true, b""), crlf.to_vec());
    }

    /// The #1136 repro: TSV as `psql`, `mysql -B` and `cut` write it, with
    /// `"` as a plain character.
    const PRODUCTS_TSV: &[u8] = b"sku\tname\tsize\tqty\nA1\tDeluxe widget\t5\"\t10\nA2\t\"Pro\" ruler\t12in\t4\nA3\t\"12 inch ruler\t12in\t7\nA4\tnut\tM6\t100\nA5\tbolt\tM6\t50\n";

    /// TSV treats quotes as plain characters, rewrites only edited cells, and
    /// round-trips plain/blank rows byte-for-byte (#1136).
    #[test]
    fn tsv_treats_quotes_as_plain_text_and_round_trips_edits() {
        let mut d = parse_delimited(PRODUCTS_TSV, b'\t', "S").unwrap();
        let skus: Vec<&str> = d.rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(skus, vec!["A1", "A2", "A3", "A4", "A5"]);
        assert_eq!(d.cell(1, 1), "\"Pro\" ruler");
        assert_eq!(d.cell(2, 1), "\"12 inch ruler");

        d.set_cell(0, 3, String::from("12"));
        let out = serialize_delimited(&d, b'\t', false, b"");
        let want = String::from_utf8(PRODUCTS_TSV.to_vec())
            .unwrap()
            .replacen("5\"\t10", "5\"\t12", 1);
        assert_eq!(String::from_utf8(out).unwrap(), want);

        let plain = b"h1\th2\n1\t2\n\n3\t\n";
        let d = parse_delimited(plain, b'\t', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b'\t', false, b""), plain.to_vec());
    }

    /// #1375: the repro, R `write.csv` / Python `QUOTE_ALL` style.
    const QUOTED_CSV: &[u8] = b"\"id\",\"name\",\"city\",\"score\"\n\"1\",\"Ada\",\"London\",\"91\"\n\"2\",\"Grace\",\"New York\",\"88\"\n\"3\",\"Linus\",\"Helsinki\",\"79\"\n";

    fn changed_lines(before: &[u8], after: &[u8]) -> Vec<(usize, String)> {
        let before = String::from_utf8_lossy(before);
        let after = String::from_utf8_lossy(after);
        let (b, a): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        assert_eq!(b.len(), a.len(), "line count changed:\n{after}");
        a.iter()
            .zip(&b)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, (a, _))| (i, a.to_string()))
            .collect()
    }

    /// CSV saves preserve QUOTE_ALL, QUOTE_NONNUMERIC, minimal, and mixed
    /// quoting styles across edits, row insertions, sorts, and UTF-8 BOMs (#1375).
    #[test]
    fn csv_save_preserves_quoting_style_on_edits_inserts_and_sorts() {
        // QUOTE_ALL edit changes only that line and keeps quotes.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.set_cell(0, 3, String::from("95"));
        let out = serialize_delimited(&d, b',', false, QUOTED_CSV);
        assert_eq!(
            changed_lines(QUOTED_CSV, &out),
            vec![(1, String::from("\"1\",\"Ada\",\"London\",\"95\""))]
        );

        // QUOTE_NONNUMERIC keeps numbers bare and text quoted.
        let nonnum = b"\"id\",\"name\",\"score\"\n1,\"Ada\",91\n2,\"Grace\",88.5\n";
        let mut d = parse_delimited(nonnum, b',', "S").unwrap();
        d.set_cell(1, 1, String::from("Grace H"));
        let out = serialize_delimited(&d, b',', false, nonnum);
        assert_eq!(
            changed_lines(nonnum, &out),
            vec![(2, String::from("2,\"Grace H\",88.5"))]
        );

        // Row inserted into QUOTE_ALL is quoted, including empty cells.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.insert_row(3);
        d.set_cell(3, 1, String::from("Ken"));
        let out = String::from_utf8(serialize_delimited(&d, b',', false, QUOTED_CSV)).unwrap();
        assert!(
            out.starts_with(std::str::from_utf8(QUOTED_CSV).unwrap()),
            "{out}"
        );
        assert!(out.ends_with("\"\",\"Ken\",\"\",\"\"\n"), "{out}");

        // Sorted rows keep their original bytes.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.sort_by_column(3);
        let out = String::from_utf8(serialize_delimited(&d, b',', false, QUOTED_CSV)).unwrap();
        assert_eq!(
            out,
            "\"id\",\"name\",\"city\",\"score\"\n\"3\",\"Linus\",\"Helsinki\",\"79\"\n\"2\",\"Grace\",\"New York\",\"88\"\n\"1\",\"Ada\",\"London\",\"91\"\n"
        );

        // Unquoted CSV quotes only cells that require it.
        let unquoted = b"id,name,city\n1,Ada,London\n2,Grace,Paris\n";
        let mut d = parse_delimited(unquoted, b',', "S").unwrap();
        d.set_cell(0, 2, String::from("London, UK"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, unquoted)).unwrap(),
            "id,name,city\n1,Ada,\"London, UK\"\n2,Grace,Paris\n"
        );

        // Mixed quoting (R bare NA) preserves untouched lines and quotes edits minimally.
        let mixed = b"\"id\",\"name\",\"score\"\n1,\"Ada\",NA\n2,\"Grace\",88\n";
        let mut d = parse_delimited(mixed, b',', "S").unwrap();
        d.set_cell(1, 2, String::from("90"));
        let out = serialize_delimited(&d, b',', false, mixed);
        assert_eq!(
            changed_lines(mixed, &out),
            vec![(2, String::from("2,Grace,90"))]
        );

        // UTF-8 BOM before a QUOTE_ALL header does not hide QUOTE_ALL detection.
        let mut bom = b"\xEF\xBB\xBF".to_vec();
        bom.extend_from_slice(QUOTED_CSV);
        let mut d = parse_delimited(&bom, b',', "S").unwrap();
        d.set_cell(0, 3, String::from("95"));
        let out = serialize_delimited(&d, b',', false, &bom);
        assert!(out.starts_with(&bom[..3]), "the BOM stays");
        assert_eq!(
            changed_lines(&bom, &out),
            vec![(1, String::from("\"1\",\"Ada\",\"London\",\"95\""))]
        );
    }

    /// Untouched CSV rows keep their exact original bytes, spacing, quoting,
    /// per-record line endings, and CRLF detection across quoted newlines (#1375).
    #[test]
    fn csv_save_preserves_untouched_bytes_and_line_endings() {
        let spaced = b"\"a\" ,b\r\n\"1\",2\r\n";
        let d = parse_delimited(spaced, b',', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b',', true, spaced), spaced.to_vec());

        // Of two equal rows written differently, the untouched one keeps its bytes.
        let equal = b"h\n\"x\"\nx\n";
        let mut d = parse_delimited(equal, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("y"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, equal)).unwrap(),
            "h\ny\nx\n"
        );

        // Missing final newline and mixed per-record line endings survive.
        let no_eof = b"h\na\nb";
        let mut d = parse_delimited(no_eof, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("z"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, no_eof)).unwrap(),
            "h\nz\nb"
        );
        let mixed_eol = b"h\r\na\nb\r\n";
        let mut d = parse_delimited(mixed_eol, b',', "S").unwrap();
        d.set_cell(1, 0, String::from("c"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', true, mixed_eol)).unwrap(),
            "h\r\na\nc\r\n"
        );

        // A quoted LF inside the first field must not override CRLF record endings.
        let quoted_lf = b"\"first\nsecond\",b\r\n1,2\r\n";
        let mut d = parse_delimited(quoted_lf, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("3"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, quoted_lf)).unwrap(),
            "\"first\nsecond\",b\r\n3,2\r\n"
        );
    }

    /// #1003: European semicolon CSVs (with decimal commas and UTF-8 BOM),
    /// pipe-delimited CSVs, and Excel `sep=;` headers sniff the right
    /// delimiter and preserve BOM, `sep=`, and delimiter across edits and save.
    #[test]
    fn csv_sniffs_semicolon_pipe_and_sep_directive_and_preserves_them_on_save() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Semicolon CSV with UTF-8 BOM and European decimal commas.
        let euro = dir.path().join("euro.csv");
        let euro_src = b"\xef\xbb\xbfid;name;amount\n1;M\xc3\xbcller;1.234,56\n2;Dupont;99,90\n";
        std::fs::write(&euro, euro_src).unwrap();
        let mut view = super::open_sheet(&euro).unwrap();
        assert_eq!(view.delim, b';');
        assert!(view.has_utf8_bom);
        assert_eq!(view.sheets[0].headers, vec!["id", "name", "amount"]);
        assert_eq!(view.sheets[0].rows[0], vec!["1", "Müller", "1.234,56"]);
        assert_eq!(view.sheets[0].rows[1], vec!["2", "Dupont", "99,90"]);

        // Edit row 1 and verify save keeps `;`, UTF-8 BOM, and untouched row 0.
        view.sheets[0].set_cell(1, 2, String::from("100,00"));
        let saved = super::serialize_delimited_with_meta(
            &view.sheets[0],
            view.delim,
            false,
            euro_src,
            view.has_utf8_bom,
            view.sep_header.as_deref(),
            true,
        );
        assert!(saved.starts_with(b"\xef\xbb\xbf"), "UTF-8 BOM preserved");
        assert_eq!(
            String::from_utf8(saved).unwrap(),
            "\u{feff}id;name;amount\n1;Müller;1.234,56\n2;Dupont;100,00\n"
        );

        // 2. Excel `sep=;` directive overrides sniffing even on 1-column data.
        let sep = dir.path().join("excel.csv");
        let sep_src = b"sep=;\r\na;b,c\r\n1;2,3\r\n";
        std::fs::write(&sep, sep_src).unwrap();
        let sep_view = super::open_sheet(&sep).unwrap();
        assert_eq!(sep_view.delim, b';');
        assert_eq!(sep_view.sep_header.as_deref(), Some("sep=;"));
        assert_eq!(sep_view.sheets[0].headers, vec!["a", "b,c"]);
        assert_eq!(sep_view.sheets[0].rows[0], vec!["1", "2,3"]);
        let sep_saved = super::serialize_delimited_with_meta(
            &sep_view.sheets[0],
            sep_view.delim,
            true,
            sep_src,
            sep_view.has_utf8_bom,
            sep_view.sep_header.as_deref(),
            true,
        );
        assert_eq!(sep_saved, sep_src, "sep=; round-trips byte-identical");

        let tabs = b"id\tnote\n1\t\"a\tb\nc\"\n2\tok\n";
        std::fs::write(&sep, tabs).unwrap();
        let mut view = super::open_sheet(&sep).unwrap();
        assert_eq!(view.delim, b'\t');
        assert_eq!(view.sheets[0].cell(0, 1), "a\tb\nc");
        view.sheets[0].set_cell(1, 1, "a\nb".into());
        assert_eq!(
            super::serialize_delimited_with_meta(
                &view.sheets[0],
                view.delim,
                false,
                tabs,
                false,
                None,
                true
            ),
            b"id\tnote\n1\t\"a\tb\nc\"\n2\t\"a\nb\"\n"
        );

        let mixed = b"\xef\xbb\xbf\"SEP=;\"\r\na;b,c\n1;2,3\n";
        std::fs::write(&sep, mixed).unwrap();
        let view = super::open_sheet(&sep).unwrap();
        assert_eq!(
            super::serialize_delimited_with_meta(
                &view.sheets[0],
                view.delim,
                false,
                mixed,
                view.has_utf8_bom,
                view.sep_header.as_deref(),
                true,
            ),
            mixed
        );
        assert!(super::parse_sep_directive("工場;時刻\n".as_bytes()).is_none());
        assert_eq!(
            super::parse_sep_directive(b"sep=\t\nx\ty").unwrap().0,
            b'\t'
        );
        assert_eq!(
            super::sniff_delimiter(b"id;note\n1;\"a,b\nc,d\"\n2;\"k\"\";l\"\n"),
            b';'
        );

        // 3. Pipe delimiter and quoted commas don't fool the sniffer.
        assert_eq!(
            super::sniff_delimiter(b"id|note\n1|\"a,b,c\"\n2|\"d,e,f\"\n"),
            b'|'
        );
        assert_eq!(super::sniff_delimiter(b"a,b\n1,\"x;y\"\n2,\"p;q\"\n"), b',');
        // Literal quote inside an unquoted field does not open quoting.
        assert_eq!(
            super::sniff_delimiter(b"item;Length (\");Price\nBolt;12;1,23\nNut;13;2,34\n"),
            b';'
        );
    }
}

//! What the Word and ODF readers (`examples/word_document`) both need to write a
//! document as Markdown: the size caps, escaping, and pipe tables.

/// Source cap: these parse fully in memory. This bounds the DECOMPRESSED
/// bytes a member may yield, which is why it is generous.
pub const MAX_DOC_BYTES: u64 = 50 * 1024 * 1024;

/// Escape markdown metacharacters in document text (#200 review): the
/// walker SYNTHESISES markdown, so literal #, -, *, _, |, etc. in the
/// document must not become structure.
pub fn md_escape(text: &str) -> String {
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
pub fn is_md_meta(c: char) -> bool {
    matches!(
        c,
        '\\' | '`' | '*' | '_' | '#' | '|' | '[' | ']' | '<' | '>' | '~'
    )
}

/// The most cells a previewed table is written with, rows times columns.
///
/// Every row is padded to the widest one, so the cells written are not the
/// cells the document holds: one wide row and many empty ones multiply. A
/// real table sits far below this; a crafted one of a few megabytes could
/// otherwise ask for trillions of cells (#1979 review).
pub const MAX_TABLE_CELLS: usize = 100_000;

/// Write `rows` as a pipe table, header first. Trailing columns and rows
/// with nothing in them are dropped, so padding never widens the table.
/// Past [`MAX_TABLE_CELLS`], or when the caller already dropped some of the
/// table (`cut`), the rest is left out and a note under the table says so.
pub fn push_table(md: &mut String, mut rows: Vec<Vec<String>>, mut cut: bool) {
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

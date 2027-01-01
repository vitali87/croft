//! `croft plot` (#361): numbers or CSV on stdin in, a chart in the pane out.
//!
//! The pane already renders inline images at their output row (iTerm2,
//! Kitty, sixel), and `svg.rs` rasterises SVG through resvg, so a chart is
//! an SVG drawn in the theme's colours, rasterised, and emitted with the
//! same escape the previews use. On a host with no image protocol the same
//! data renders as a Unicode braille (line, spark) or block (bar,
//! histogram) chart, so the command never prints nothing.
//!
//! Input is auto-detected: whitespace-, comma- or tab-separated columns,
//! or JSON lines of flat objects. A header row is recognised when its
//! fields are not numbers. `--x` names the label column, `--y` the series;
//! without them every numeric column is a series and the first non-numeric
//! column, if any, labels the points.

mod interactive;
pub use interactive::interactive_option;

use std::fmt::Write as _;

/// One plotted series.
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub name: String,
    pub values: Vec<f64>,
}

/// Parsed input: optional per-point labels plus one or more series of equal
/// length (short series are padded with NaN, which never plots).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dataset {
    pub labels: Option<Vec<String>>,
    pub series: Vec<Series>,
}

impl Dataset {
    pub fn len(&self) -> usize {
        self.series
            .iter()
            .map(|s| s.values.len())
            .max()
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Finite min and max across every series (None when nothing is finite).
    fn range(&self) -> Option<(f64, f64)> {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for v in self.series.iter().flat_map(|s| s.values.iter()) {
            if v.is_finite() {
                lo = lo.min(*v);
                hi = hi.max(*v);
            }
        }
        (lo <= hi).then_some((lo, hi))
    }
}

/// The chart shapes on offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Line,
    Bar,
    Spark,
    Hist,
}

impl std::str::FromStr for ChartKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "line" => Ok(Self::Line),
            "bar" | "bars" => Ok(Self::Bar),
            "spark" | "sparkline" => Ok(Self::Spark),
            "hist" | "histogram" => Ok(Self::Hist),
            other => Err(format!(
                "unknown chart type {other:?}: expected line, bar, spark or hist"
            )),
        }
    }
}

/// Colours the chart is drawn in, taken from the active theme by the CLI.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub background: (u8, u8, u8),
    pub foreground: (u8, u8, u8),
    pub grid: (u8, u8, u8),
    pub series: [(u8, u8, u8); 6],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            background: (0x1e, 0x1e, 0x1e),
            foreground: (0xcc, 0xcc, 0xcc),
            grid: (0x3a, 0x3f, 0x4b),
            series: [
                (0x4e, 0x9a, 0xff),
                (0x8c, 0xc2, 0x65),
                (0xe0, 0x9a, 0x4e),
                (0xd4, 0x6a, 0xc1),
                (0x2d, 0xd4, 0xbf),
                (0xff, 0x45, 0x4d),
            ],
        }
    }
}

fn hex(c: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

fn parse_number(field: &str) -> Option<f64> {
    let t = field.trim().trim_matches('"');
    if t.is_empty() {
        return None;
    }
    let t = t.strip_suffix('%').unwrap_or(t);
    // A thousands separator is only ever in thousands position: groups of
    // three after a leading group of one to three digits. Anything else
    // with a comma ("1,2,3") is several fields, never one number.
    let cleaned = strip_thousands(t)?;
    cleaned.parse::<f64>().ok()
}

fn strip_thousands(t: &str) -> Option<String> {
    let sep = if t.contains(',') {
        ','
    } else if t.contains('_') {
        '_'
    } else {
        return Some(t.to_string());
    };
    let (sign, body) = match t.strip_prefix('-') {
        Some(b) => ("-", b),
        None => ("", t.strip_prefix('+').unwrap_or(t)),
    };
    let (int, frac) = match body.find('.') {
        Some(i) => (&body[..i], Some(&body[i..])),
        None => (body, None),
    };
    let mut groups = int.split(sep);
    let first = groups.next()?;
    // The leading group is 1-3 digits with no leading zero: "0,100" is a
    // decimal comma or two fields, never one hundred.
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut groups = groups.peekable();
    // A leading zero before a separator ("0,100", "01,000") is never a
    // thousands grouping.
    if first.starts_with('0') && groups.peek().is_some() {
        return None;
    }
    let mut out = format!("{sign}{first}");
    for g in groups {
        if g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push_str(g);
    }
    if let Some(f) = frac {
        if f.contains(sep) {
            return None;
        }
        out.push_str(f);
    }
    Some(out)
}

/// One line's fields under `delim`; a comma-separated line honours quoted
/// fields, so a CSV with spaces or commas inside quotes still splits right.
fn split_line(line: &str, delim: Delim) -> Vec<String> {
    match delim {
        Delim::Tab => line.split('\t').map(|s| s.trim().to_string()).collect(),
        Delim::Comma => {
            // Quoted fields may hold commas: a small state machine rather
            // than a `csv` reader per line keeps the 10k-row budget.
            let mut out = Vec::new();
            let mut cur = String::new();
            let mut quoted = false;
            for c in line.chars() {
                match c {
                    '"' => quoted = !quoted,
                    ',' if !quoted => out.push(std::mem::take(&mut cur).trim().to_string()),
                    _ => cur.push(c),
                }
            }
            out.push(cur.trim().to_string());
            out
        }
        Delim::Space => line.split_whitespace().map(str::to_string).collect(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Delim {
    Tab,
    Comma,
    Space,
}

/// The delimiter, chosen over the first few lines rather than the first
/// alone: the one that splits the most sampled lines into several fields
/// (tabs, then commas, then runs of whitespace), the first line breaking
/// ties. A CSV whose first row is one column still reads as a CSV; a
/// whitespace file with one stray comma stays whitespace-separated.
fn detect_delim(lines: &[&str]) -> Delim {
    let sample: Vec<&str> = lines.iter().take(8).copied().collect();
    let splits = |d: Delim| sample.iter().filter(|l| split_line(l, d).len() > 1).count();
    let first_splits = |d: Delim| sample.first().is_some_and(|l| split_line(l, d).len() > 1);
    let mut best = Delim::Space;
    let mut best_score = (0usize, false);
    for d in [Delim::Tab, Delim::Comma, Delim::Space] {
        let score = (splits(d), first_splits(d));
        if score > best_score {
            best = d;
            best_score = score;
        }
    }
    best
}

/// A live window can lose its header and every populated cell in a
/// column. Keep the initial schema separate from the rotating samples.
#[derive(Default)]
pub struct LiveColumns {
    delimiter: Option<Delim>,
    headers: Vec<String>,
    series: Vec<usize>,
    label: Option<usize>,
}

impl LiveColumns {
    /// Delay only a possible header. Numeric samples and JSON are ready
    /// immediately, including when the producer leaves the pipe open.
    pub fn needs_lookahead(first: &str) -> bool {
        !first.trim_start().starts_with('{')
            && split_line(first, detect_delim(&[first]))
                .iter()
                .any(|f| !f.is_empty() && parse_number(f).is_none())
    }

    /// A mixed row such as "Jan,10" is data, but "time,2020" followed
    /// by "1,10" names columns. Use the same transition as the static
    /// parser, plus explicit names and all-text headers for sparse data.
    pub fn take_header(&mut self, first: &str, next: &str, x: Option<&str>, y: &[String]) -> bool {
        let delim = detect_delim(&[first, next]);
        let fields = split_line(first, delim);
        let named = x
            .into_iter()
            .chain(y.iter().map(String::as_str))
            .any(|name| {
                name.trim().parse::<usize>().is_err()
                    && fields.iter().any(|f| f.eq_ignore_ascii_case(name.trim()))
            });
        if named
            || fields.iter().all(|f| parse_number(f).is_none())
            || header_transition(&fields, &split_line(next, delim))
        {
            self.delimiter = Some(delim);
            self.headers = fields;
            return true;
        }
        false
    }

    /// Parse a bounded window using the first window's column order.
    pub fn parse(
        &mut self,
        input: &str,
        x: Option<&str>,
        y: &[String],
        max_cells: usize,
    ) -> Result<Dataset, String> {
        parse_table(input, x, y, max_cells, Some(self))
    }
}

fn header_transition(first: &[String], next: &[String]) -> bool {
    first
        .iter()
        .any(|f| !f.is_empty() && parse_number(f).is_none())
        && next
            .iter()
            .zip(first)
            .any(|(v, h)| parse_number(v).is_some() && parse_number(h).is_none())
}

/// Parse stdin's text into a dataset. `x` names (or 0-based indexes) the
/// label column; `y` names the series columns, in order. Errors name what
/// was expected, since a bad pipe should say so rather than draw a blank.
pub fn parse(input: &str, x: Option<&str>, y: &[String]) -> Result<Dataset, String> {
    parse_bounded(input, x, y, usize::MAX)
}

/// Like `parse`, with a ceiling on the rectangular table before padding.
/// A single wide row or many disjoint JSON keys can otherwise turn a short
/// pipe into a very large matrix even when only one column was requested.
pub fn parse_bounded(
    input: &str,
    x: Option<&str>,
    y: &[String],
    max_cells: usize,
) -> Result<Dataset, String> {
    parse_table(input, x, y, max_cells, None)
}

fn parse_table(
    input: &str,
    x: Option<&str>,
    y: &[String],
    max_cells: usize,
    live: Option<&mut LiveColumns>,
) -> Result<Dataset, String> {
    let lines: Vec<&str> = input
        .lines()
        .map(|l| if live.is_some() { l } else { l.trim_end() })
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect();
    let Some(first) = lines.first() else {
        return Err(String::from(
            "no input: pipe numbers, CSV/TSV, or JSON lines into croft plot",
        ));
    };

    let check_width = |width: usize| {
        if width.saturating_mul(lines.len()) > max_cells {
            Err(format!(
                "Input table exceeds {max_cells} cells after padding"
            ))
        } else {
            Ok(())
        }
    };
    check_width(1)?;

    // JSON lines: one flat object per line.
    let (headers, rows): (Vec<String>, Vec<Vec<String>>) = if first.trim_start().starts_with('{') {
        let mut headers = live.as_ref().map(|c| c.headers.clone()).unwrap_or_default();
        check_width(headers.len())?;
        let mut rows: Vec<Vec<String>> = Vec::new();
        for l in &lines {
            let v: serde_json::Value =
                serde_json::from_str(l).map_err(|e| format!("bad JSON line {l:?}: {e}"))?;
            let Some(obj) = v.as_object() else {
                return Err(format!("JSON line is not an object: {l:?}"));
            };
            for k in obj.keys() {
                if !headers.iter().any(|h| h == k) {
                    check_width(headers.len() + 1)?;
                    headers.push(k.clone());
                }
            }
            rows.push(
                headers
                    .iter()
                    .map(|h| match obj.get(h) {
                        Some(serde_json::Value::String(s)) => s.clone(),
                        Some(serde_json::Value::Null) | None => String::new(),
                        Some(other) => other.to_string(),
                    })
                    .collect(),
            );
        }
        // Earlier rows may predate a key that appears later: pad.
        for r in &mut rows {
            r.resize(headers.len(), String::new());
        }
        (headers, rows)
    } else {
        let delim = live
            .as_ref()
            .and_then(|c| c.delimiter)
            .unwrap_or_else(|| detect_delim(&lines));
        let mut rows: Vec<Vec<String>> = lines.iter().map(|l| split_line(l, delim)).collect();
        let width = rows
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0)
            .max(live.as_ref().map_or(0, |c| c.headers.len()));
        check_width(width)?;
        for r in &mut rows {
            r.resize(width, String::new());
        }
        if let Some(state) = live.as_ref().filter(|s| !s.headers.is_empty()) {
            let mut headers = state.headers.clone();
            headers.resize_with(width, String::new);
            (headers, rows)
        } else if live.is_none() && rows.len() > 1 && header_transition(&rows[0], &rows[1]) {
            let first_row = rows[0].clone();
            rows.remove(0);
            (first_row, rows)
        } else {
            let headers = (0..width)
                .map(|i| {
                    if width == 1 {
                        String::from("value")
                    } else {
                        format!("col{}", i + 1)
                    }
                })
                .collect();
            (headers, rows)
        }
    };

    let column = |name: &str| -> Result<usize, String> {
        if let Some(i) = headers
            .iter()
            .position(|h| h.eq_ignore_ascii_case(name.trim()))
        {
            return Ok(i);
        }
        if let Ok(i) = name.trim().parse::<usize>()
            && i < headers.len()
        {
            return Ok(i);
        }
        Err(format!(
            "no column {name:?}; the input has: {}",
            headers.join(", ")
        ))
    };
    // A column with no value in any row (a trailing or leading delimiter on
    // every line) holds no data: it is neither a series nor the labels
    // (#1165). `.all()` over its non-empty cells would be vacuously true.
    let empty = |i: usize| rows.iter().all(|r| r[i].is_empty());
    let numeric = |i: usize| {
        !empty(i)
            && rows
                .iter()
                .filter(|r| !r[i].is_empty())
                .all(|r| parse_number(&r[i]).is_some())
    };

    let established = live.as_ref().filter(|s| !s.series.is_empty());
    let x_col = if let Some(schema) = established {
        schema.label
    } else if let Some(name) = x {
        Some(column(name)?)
    } else {
        (0..headers.len()).find(|&i| !empty(i) && !numeric(i))
    };
    // Unlike a trailing delimiter, a named empty live field may contain
    // measurements in the next sample. Keep its place with a null gap.
    let live_field = |i: usize| {
        live.as_ref().is_some_and(|s| {
            !headers[i].is_empty() && (!s.headers.is_empty() || first.trim_start().starts_with('{'))
        }) && empty(i)
    };
    let y_cols: Vec<usize> = if let Some(schema) = established {
        schema.series.clone()
    } else if y.is_empty() {
        (0..headers.len())
            .filter(|&i| Some(i) != x_col && (numeric(i) || live_field(i)))
            .collect()
    } else {
        y.iter().map(|n| column(n)).collect::<Result<Vec<_>, _>>()?
    };
    if (established.is_some() || !y.is_empty())
        && let Some(&bad) = y_cols
            .iter()
            .find(|&&i| !(numeric(i) || live.is_some() && empty(i)))
    {
        return Err(format!(
            "column {:?} is not numeric; the input has: {}",
            headers[bad],
            headers.join(", ")
        ));
    }
    if y_cols.is_empty() {
        return Err(format!(
            "no numeric column to plot; the input has: {}",
            headers.join(", ")
        ));
    }
    if let Some(state) = live
        && state.series.is_empty()
    {
        state.headers.clone_from(&headers);
        state.series.clone_from(&y_cols);
        state.label = x_col;
        if !first.trim_start().starts_with('{') && state.delimiter.is_none() {
            state.delimiter = Some(detect_delim(&lines));
        }
    }
    let series = y_cols
        .iter()
        .map(|&i| Series {
            name: headers[i].clone(),
            values: rows
                .iter()
                .map(|r| parse_number(&r[i]).unwrap_or(f64::NAN))
                .collect(),
        })
        .collect();
    let labels = x_col.map(|i| rows.iter().map(|r| r[i].clone()).collect());
    Ok(Dataset { labels, series })
}

/// Histogram of the first series: `bins` equal-width buckets over its range.
pub fn histogram(ds: &Dataset, bins: usize) -> Dataset {
    let Some(s) = ds.series.first() else {
        return Dataset::default();
    };
    let finite: Vec<f64> = s.values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return Dataset::default();
    }
    let (lo, hi) = finite
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| {
            (l.min(*v), h.max(*v))
        });
    // Constant data is one bin; inventing neighbours would label values
    // that were never there.
    let bins = if hi > lo { bins.max(1) } else { 1 };
    let width = if hi > lo {
        (hi - lo) / bins as f64
    } else {
        1.0
    };
    let mut counts = vec![0f64; bins];
    for v in &finite {
        let i = (((v - lo) / width) as usize).min(bins - 1);
        counts[i] += 1.0;
    }
    let edges: Vec<f64> = (0..bins).map(|i| lo + width * i as f64).collect();
    let labels = format_axis(&edges);
    Dataset {
        labels: Some(labels),
        series: vec![Series {
            name: format!("count of {}", s.name),
            values: counts,
        }],
    }
}

/// A short human number: integers stay integers, large magnitudes get a k/M/G
/// or scientific suffix, and small magnitudes keep enough precision (or
/// scientific notation below 1e-3) so values below 0.005 do not collapse to
/// `"0.00"`, while staying within seven characters.
pub fn format_num(v: f64) -> String {
    if !v.is_finite() {
        return String::from("-");
    }
    let a = v.abs();
    if a == 0.0 {
        return String::from("0");
    }
    // Band edges sit where the rounded lower band would print the next
    // unit ("1000.0k"), so no label ever exceeds seven characters.
    if a >= 999_950_000_000.0 {
        format!("{v:.1e}")
    } else if a >= 999_950_000.0 {
        format!("{:.1}G", v / 1_000_000_000.0)
    } else if a >= 999_950.0 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if a >= 10_000.0 {
        format!("{:.1}k", v / 1_000.0)
    } else if v.fract() == 0.0 {
        format!("{v:.0}")
    } else if a >= 0.1 {
        format!("{v:.2}")
    } else if a >= 0.01 {
        format!("{v:.3}")
    } else if a >= 0.001 {
        format!("{v:.4}")
    } else {
        format!("{v:.1e}")
    }
}

/// Format a sequence of axis ticks or histogram bin edges so adjacent distinct
/// values never collapse to identical labels. Keeps [`format_num`] when it
/// already separates every distinct adjacent pair; otherwise steps up decimal
/// or scientific precision uniformly across the axis.
pub fn format_axis(values: &[f64]) -> Vec<String> {
    let initial: Vec<String> = values.iter().map(|&v| format_num(v)).collect();
    let has_collision = |labels: &[String]| {
        values.windows(2).zip(labels.windows(2)).any(|(vs, ls)| {
            vs[0].is_finite() && vs[1].is_finite() && vs[0] != vs[1] && ls[0] == ls[1]
        })
    };
    if !has_collision(&initial) {
        return initial;
    }
    let max_abs = values
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(f64::abs)
        .fold(0.0f64, f64::max);
    let fmt_fixed = |v: f64, p: usize| {
        if !v.is_finite() {
            String::from("-")
        } else if v == 0.0 {
            String::from("0")
        } else {
            format!("{v:.p$}")
        }
    };
    let fmt_sci = |v: f64, p: usize| {
        if !v.is_finite() {
            String::from("-")
        } else if v == 0.0 {
            String::from("0")
        } else {
            format!("{v:.p$e}")
        }
    };
    if (0.001..1_000_000_000.0).contains(&max_abs) {
        for p in 3..=6 {
            let candidate: Vec<String> = values.iter().map(|&v| fmt_fixed(v, p)).collect();
            if !has_collision(&candidate) {
                return candidate;
            }
        }
    }
    let mut best = initial;
    for p in 2..=6 {
        let candidate: Vec<String> = values.iter().map(|&v| fmt_sci(v, p)).collect();
        best = candidate;
        if !has_collision(&best) {
            return best;
        }
    }
    best
}

/// The dataset as drawn: a histogram bins the first series, a spark or
/// line plots as-is, a bar chart plots as-is with labels.
fn prepared(ds: &Dataset, kind: ChartKind) -> Dataset {
    match kind {
        ChartKind::Hist => {
            let n = ds.series.first().map_or(0, |s| s.values.len());
            histogram(ds, ((n as f64).sqrt().ceil() as usize).clamp(1, 40))
        }
        _ => ds.clone(),
    }
}

/// The half-open row range bucket `i` of `slots` covers when `n` rows are
/// squeezed into `slots` bars. One place for the arithmetic, so the bar a
/// bucket averages and the label it wears can never name different rows.
/// Every row lands in exactly one bucket and no bucket is empty while
/// `slots <= n`; with more slots than rows, buckets past the last row
/// repeat it rather than come back empty.
fn bucket_range(i: usize, n: usize, slots: usize) -> (usize, usize) {
    debug_assert!(slots > 0, "a bucket range needs at least one slot");
    let a = i * n / slots;
    let b = ((i + 1) * n / slots).max(a + 1);
    (a, b)
}

/// Bucket a long series down to at most `slots` points (mean per bucket),
/// so a 10k-row line is a few hundred segments rather than ten thousand.
fn downsample(values: &[f64], slots: usize) -> Vec<f64> {
    if values.len() <= slots || slots == 0 {
        return values.to_vec();
    }
    (0..slots)
        .map(|i| {
            let (a, b) = bucket_range(i, values.len(), slots);
            let bucket: Vec<f64> = values[a..b]
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .collect();
            if bucket.is_empty() {
                f64::NAN
            } else {
                bucket.iter().sum::<f64>() / bucket.len() as f64
            }
        })
        .collect()
}

/// Draw the chart as SVG, `w` x `h` pixels, in `palette`'s colours.
pub fn svg(
    ds: &Dataset,
    kind: ChartKind,
    title: Option<&str>,
    w: u32,
    h: u32,
    palette: &Palette,
) -> String {
    let ds = prepared(ds, kind);
    let (w, h) = (w.max(80) as f64, h.max(20) as f64);
    let mut out = String::new();
    let _ = write!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="sans-serif" font-size="12">"#
    );
    let _ = write!(
        out,
        r#"<rect width="{w}" height="{h}" fill="{}"/>"#,
        hex(palette.background)
    );
    let fg = hex(palette.foreground);
    // A one-row spark has no room for a title.
    let title = title.filter(|_| h >= 40.0);
    let top = if title.is_some() { 24.0 } else { 8.0 };
    if let Some(t) = title {
        let _ = write!(
            out,
            r#"<text x="{}" y="16" text-anchor="middle" fill="{fg}" font-weight="bold">{}</text>"#,
            w / 2.0,
            escape(t)
        );
    }
    let Some((lo, hi)) = ds.range() else {
        let _ = write!(
            out,
            r#"<text x="{}" y="{}" text-anchor="middle" fill="{fg}">no data</text></svg>"#,
            w / 2.0,
            h / 2.0
        );
        return out;
    };
    let (lo, hi) = match kind {
        // Bars and histograms grow from zero, or the tallest bar is a lie.
        ChartKind::Bar | ChartKind::Hist => (lo.min(0.0), hi.max(0.0)),
        _ => (lo, hi),
    };
    let span = if hi > lo { hi - lo } else { 1.0 };
    let tick_vals: [f64; 5] = std::array::from_fn(|i| lo + span * i as f64 / 4.0);
    let tick_labels = format_axis(&tick_vals);
    let right = (w - 12.0).max(1.0);
    let max_label_chars = tick_labels.iter().map(String::len).max().unwrap_or(0);
    let desired_left = if max_label_chars > 7 {
        (max_label_chars as f64 * 6.5 + 8.0).max(48.0)
    } else {
        48.0
    };
    // Keep a positive plotting width even on narrow SVGs with wide axis labels
    // so polylines never invert or run outside the viewBox.
    let max_left = if right > 20.0 {
        right - 20.0
    } else {
        (right - 1.0).max(0.0)
    };
    let left = desired_left.min(max_left);
    let pad_b = if ds.labels.is_some() && kind != ChartKind::Spark {
        22.0
    } else {
        10.0
    };
    // A height too small for the axis padding yields the padding, not the
    // plot: a negative plot height would invert every y and draw the whole
    // chart above the viewBox.
    let bottom = (h - pad_b).max(top + 1.0);
    let plot_h = bottom - top;
    let y_of = |v: f64| bottom - (v - lo) / span * plot_h;
    // Gridlines and axis labels.
    for (v, label) in tick_vals.into_iter().zip(tick_labels.iter()) {
        let y = y_of(v);
        let _ = write!(
            out,
            r#"<line x1="{left}" y1="{y:.1}" x2="{right}" y2="{y:.1}" stroke="{}" stroke-width="1"/>"#,
            hex(palette.grid)
        );
        let _ = write!(
            out,
            r#"<text x="{}" y="{:.1}" text-anchor="end" fill="{fg}" font-size="10">{}</text>"#,
            left - 4.0,
            y + 3.5,
            label
        );
    }
    let n = ds.len();
    match kind {
        ChartKind::Line | ChartKind::Spark => {
            let slots = ((right - left) as usize).max(2);
            for (si, s) in ds.series.iter().enumerate() {
                let vals = downsample(&s.values, slots);
                let m = vals.len().max(1);
                let colour = hex(palette.series[si % palette.series.len()]);
                let mut points = String::new();
                for (i, v) in vals.iter().enumerate() {
                    if !v.is_finite() {
                        continue;
                    }
                    let x = if m == 1 {
                        left
                    } else {
                        left + (right - left) * i as f64 / (m - 1) as f64
                    };
                    let _ = write!(points, "{x:.1},{:.1} ", y_of(*v));
                }
                let _ = write!(
                    out,
                    r#"<polyline points="{}" fill="none" stroke="{colour}" stroke-width="2" stroke-linejoin="round"/>"#,
                    points.trim_end()
                );
                // One legend line per series, stacked from the top. A chart
                // too short for the WHOLE legend shows none of it: a legend
                // naming only the first few series would have a reader map
                // colours to the wrong names, and a line below the viewBox
                // is clipped away.
                let legend_y = top + 12.0 + 12.0 * si as f64;
                let last_legend_y = top + 12.0 + 12.0 * (ds.series.len() - 1) as f64;
                if ds.series.len() > 1 && last_legend_y <= bottom {
                    let _ = write!(
                        out,
                        r#"<text x="{}" y="{}" fill="{colour}" font-size="10">{}</text>"#,
                        left + 6.0,
                        legend_y,
                        escape(&s.name)
                    );
                }
            }
        }
        ChartKind::Bar | ChartKind::Hist => {
            // One bar per pixel column at most: 10k rows bucket to the
            // width like the line path, and the labels follow the buckets.
            let slots = ((right - left) as usize).max(2);
            // A group has to be wide enough to hold one bar per series. When
            // it is not, `bar_w`'s 1px floor makes the group's bars wider than
            // the group itself, and every series after the first is drawn over
            // the FOLLOWING group's x positions. Fewer, wider groups is the
            // honest answer: the chart already buckets to fit the width, and
            // this is the same bucketing with the series count taken into
            // account.
            let per_group = ds.series.len().max(1);
            let shown = n.min(slots / per_group).max(1);
            debug_assert!(shown <= n, "buckets never outnumber rows");
            // A bucket's bar is the mean of its rows, so its label names the
            // rows it covers: one label for a single row, `first…last` for
            // several - unless the rows share a label, when repeating it
            // says nothing.
            let labels = ds.labels.as_ref().map(|labels| {
                (0..shown)
                    .map(|i| {
                        let (start, end) = bucket_range(i, n, shown);
                        let first = labels.get(start).cloned().unwrap_or_default();
                        let last_row = end - 1;
                        let last = labels.get(last_row).cloned().unwrap_or_default();
                        if last_row > start && last != first {
                            format!("{first}\u{2026}{last}")
                        } else {
                            first
                        }
                    })
                    .collect::<Vec<_>>()
            });
            let groups = shown.max(1) as f64;
            let group_w = (right - left) / groups;
            let bar_w = (group_w * 0.8 / ds.series.len().max(1) as f64).max(1.0);
            let zero = y_of(0.0);
            for (si, s) in ds.series.iter().enumerate() {
                let colour = hex(palette.series[si % palette.series.len()]);
                let vals = downsample(&s.values, shown);
                for (i, v) in vals.iter().enumerate() {
                    if !v.is_finite() {
                        continue;
                    }
                    let x = left + group_w * i as f64 + group_w * 0.1 + bar_w * si as f64;
                    let y = y_of(*v);
                    // An exact zero still draws one pixel, as the text
                    // chart's zero bar keeps one unit.
                    let (y0, hh) = if y < zero {
                        (y, (zero - y).max(1.0))
                    } else {
                        (y0_floor(zero, y), (y - zero).max(1.0))
                    };
                    let _ = write!(
                        out,
                        r#"<rect x="{x:.1}" y="{y0:.1}" width="{bar_w:.1}" height="{hh:.1}" fill="{colour}"/>"#
                    );
                }
            }
            if let Some(labels) = &labels {
                // At most one label per ~40px so they never overlap.
                let every = ((40.0 / group_w).ceil() as usize).max(1);
                for (i, l) in labels.iter().enumerate().step_by(every) {
                    let x = left + group_w * (i as f64 + 0.5);
                    let _ = write!(
                        out,
                        r#"<text x="{x:.1}" y="{}" text-anchor="middle" fill="{fg}" font-size="10">{}</text>"#,
                        h - 8.0,
                        escape(l)
                    );
                }
            }
        }
    }
    out.push_str("</svg>");
    out
}

/// Columns a glyph occupies: 2 for the East Asian wide and emoji ranges,
/// else 1 (zero-width combining marks are rare in labels and rounded up).
fn display_width(c: char) -> usize {
    let u = c as u32;
    // 2E80..A4CF sweeps in a few narrow blocks (Yijing, Lisu, Vai): the
    // over-approximation pads a little too much, which never misaligns a
    // bar the way under-padding would.
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE30..=0xFE4F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x1F300..=0x1FAFF).contains(&u)
        || (0x20000..=0x3FFFD).contains(&u)
    {
        2
    } else {
        1
    }
}

/// The longest prefix of `s` at most `budget` columns wide, with its width
/// in columns. Measured by [`display_width`], so a wide glyph never pushes a
/// label past the cells it was given.
fn clip_to_width(s: &str, budget: usize) -> (String, usize) {
    let mut short = String::new();
    let mut width = 0;
    // A label is data: a control character in it (ESC, BEL) would reach
    // the terminal as a command, so it is dropped. TAB becomes a space, as
    // in a saved terminal transcript, so the words it parts stay apart.
    let shown = s.chars().map(|c| if c == '\t' { ' ' } else { c });
    for c in shown.filter(|c| !c.is_control()) {
        let cw = display_width(c);
        if width + cw > budget {
            break;
        }
        short.push(c);
        width += cw;
    }
    (short, width)
}

/// Where a bar that grows from `zero` starts: at `zero` when it has
/// height, one pixel above it when the value is exactly zero.
fn y0_floor(zero: f64, y: f64) -> f64 {
    if y > zero { zero } else { zero - 1.0 }
}

/// Text-node escaping only: every escaped value lands between tags, never
/// in an attribute, so quotes need no treatment here.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

const BRAILLE_BASE: u32 = 0x2800;
// Braille dot bit for (column 0..2, row 0..4) within one cell.
const DOT_BITS: [[u32; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// All series sharing a braille cell keep their dots. The last series
/// through the cell sets the single foreground colour terminals support.
#[derive(Clone, Copy, Default)]
struct LineCell {
    dots: u8,
    colour: u8,
}

/// ANSI SGR foreground codes for distinguishing multiple series in TTY text
/// line charts (#996).
const ANSI_SERIES_COLORS: [&str; 6] = [
    "\x1b[36m", // cyan
    "\x1b[33m", // yellow
    "\x1b[32m", // green
    "\x1b[35m", // magenta
    "\x1b[34m", // blue
    "\x1b[31m", // red
];

/// Strip a shared leading prefix from bar-chart x-axis labels when at least
/// one label exceeds `budget` columns (e.g. `2026-09-01`..`2026-09-07` ->
/// prefix `"2026-09-"` and bar labels `"01"`..`"07"`), so every bar displays
/// its distinguishing suffix instead of repeating the same truncated prefix
/// (#996).
fn strip_bar_common_prefix(labels: &[String], budget: usize) -> (Option<String>, Vec<String>) {
    let clean: Vec<String> = labels
        .iter()
        .map(|l| clip_to_width(l, usize::MAX).0)
        .collect();
    if clean.len() < 2
        || !clean
            .iter()
            .any(|l| l.chars().map(display_width).sum::<usize>() > budget)
    {
        return (None, clean);
    }
    let first: Vec<char> = clean[0].chars().collect();
    let mut common_len = first.len();
    for label in &clean[1..] {
        let matched = first
            .iter()
            .zip(label.chars())
            .take_while(|(a, b)| **a == *b)
            .count();
        common_len = common_len.min(matched);
    }
    // Keep at least one distinguishing character on every bar label.
    let min_label_chars = clean.iter().map(|l| l.chars().count()).min().unwrap_or(0);
    common_len = common_len.min(min_label_chars.saturating_sub(1));
    if common_len == 0 {
        return (None, clean);
    }
    // Prefer cutting right after a separator (`-`, `_`, `/`, `:`, `.`, ` `) so
    // dates and IDs split cleanly (`2026-09-` | `01`, `item-` | `001`). Fall
    // back to a raw prefix only when at least 3 leading chars are identical.
    let sep_cut = (1..=common_len)
        .rev()
        .find(|&n| matches!(first[n - 1], '-' | '_' | '/' | ':' | '.' | ' '));
    let cut = match sep_cut {
        Some(n)
            if first[n..common_len]
                .iter()
                .copied()
                .map(display_width)
                .sum::<usize>()
                < budget =>
        {
            n
        }
        _ if common_len >= 3 => common_len,
        Some(n) => n,
        None => return (None, clean),
    };
    let prefix: String = first[..cut].iter().collect();
    let stripped: Vec<String> = clean
        .iter()
        .map(|l| l.chars().skip(cut).collect())
        .collect();
    (Some(prefix), stripped)
}

/// Keep ranges readable on a shared axis even in a pipe. Wrap at series
/// boundaries and omit a range when only its name fits the terminal.
fn line_legend(out: &mut String, ds: &Dataset, cols: usize, span: f64, colour: bool) {
    let mut used = 0;
    let mut skewed = false;
    for (i, series) in ds.series.iter().enumerate() {
        let (lo, hi) = series
            .values
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(v), hi.max(v))
            });
        let range = if lo.is_finite() {
            skewed |= hi - lo < span * 0.2;
            let ends = format_axis(&[lo, hi]);
            if ends[0] == ends[1] {
                format!(" ({})", ends[0])
            } else {
                format!(" ({}..{})", ends[0], ends[1])
            }
        } else {
            String::from(" (no data)")
        };
        let swatch = if colour { 2 } else { 0 };
        let (name, width) = clip_to_width(&series.name, cols - swatch);
        let range = if width + swatch + range.len() <= cols {
            range.as_str()
        } else {
            ""
        };
        let entry_width = width + swatch + range.len();
        if used > 0 {
            if used + 3 + entry_width > cols {
                out.push('\n');
                used = 0;
            } else {
                out.push_str(" · ");
                used += 3;
            }
        }
        if colour {
            out.push_str(ANSI_SERIES_COLORS[i % ANSI_SERIES_COLORS.len()]);
            out.push_str("━\x1b[0m ");
        }
        out.push_str(&name);
        out.push_str(range);
        used += entry_width;
    }
    if skewed {
        let warning = if cols >= 15 {
            "[shared y-axis]"
        } else {
            "shared y"
        };
        out.push(if used + 1 + warning.len() > cols {
            '\n'
        } else {
            ' '
        });
        out.push_str(warning);
    }
    out.push('\n');
}

/// The chart as plain text (no ANSI escapes), `cols` wide and `rows` tall (the
/// spark is one row): braille dots for line and spark, block bars for bar and
/// histogram.
#[cfg(any(test, feature = "test-hooks"))]
pub fn text(ds: &Dataset, kind: ChartKind, title: Option<&str>, cols: u16, rows: u16) -> String {
    text_styled(ds, kind, title, cols, rows, false)
}

/// Render the chart as text, optionally using ANSI foreground colours to distinguish
/// multiple series in TTY output (#996).
pub fn text_styled(
    ds: &Dataset,
    kind: ChartKind,
    title: Option<&str>,
    cols: u16,
    rows: u16,
    ansi_color: bool,
) -> String {
    let ds = prepared(ds, kind);
    let cols = cols.max(8) as usize;
    let rows = rows.max(1) as usize;
    let mut out = String::new();
    if let Some(t) = title {
        out.push_str(t);
        out.push('\n');
    }
    let Some((lo, hi)) = ds.range() else {
        out.push_str("no data\n");
        return out;
    };
    match kind {
        ChartKind::Spark => {
            let span = if hi > lo { hi - lo } else { 1.0 };
            let s = &ds.series[0];
            let vals = downsample(&s.values, cols);
            for v in vals {
                // A finite value always shows at least the smallest block:
                // the minimum is a point, not a gap.
                let level = if v.is_finite() {
                    1 + (((v - lo) / span) * 7.0).round().clamp(0.0, 7.0) as usize
                } else {
                    0
                };
                out.push(BLOCKS[level]);
            }
            out.push('\n');
        }
        ChartKind::Line => {
            let y_labels = format_axis(&[hi, lo]);
            let label_w = y_labels[0].len().max(y_labels[1].len()) + 1;
            let plot_cols = cols.saturating_sub(label_w).max(4);
            let span = if hi > lo { hi - lo } else { 1.0 };
            let (dw, dh) = (plot_cols * 2, rows * 4);
            let mut grid = vec![vec![LineCell::default(); plot_cols]; rows];
            let multi = ds.series.len() > 1;
            for (si, s) in ds.series.iter().enumerate() {
                let vals = downsample(&s.values, dw);
                let m = vals.len().max(1);
                let mut prev: Option<(usize, usize)> = None;
                for (i, v) in vals.iter().enumerate() {
                    if !v.is_finite() {
                        prev = None;
                        continue;
                    }
                    let x = if m == 1 { 0 } else { i * (dw - 1) / (m - 1) };
                    let y = ((hi - v) / span * (dh - 1) as f64).round() as usize;
                    // Joined to the previous point across however many dot
                    // columns lie between them: with fewer points than
                    // columns, filling only this point's own column left a
                    // row of disconnected ticks (#847).
                    draw_segment(&mut grid, si, prev.unwrap_or((x, y)), (x, y));
                    prev = Some((x, y));
                }
            }
            let use_color = ansi_color && multi;
            for (r, row) in grid.iter().enumerate() {
                let label = if r == 0 {
                    y_labels[0].as_str()
                } else if r + 1 == rows {
                    y_labels[1].as_str()
                } else {
                    ""
                };
                let _ = write!(out, "{label:>w$} ", w = label_w - 1);
                let mut active_color: Option<usize> = None;
                for cell in row {
                    let ch = char::from_u32(BRAILLE_BASE + u32::from(cell.dots)).unwrap_or(' ');
                    if use_color {
                        let want = (cell.dots != 0).then_some(usize::from(cell.colour));
                        if want != active_color {
                            match want {
                                Some(si) => {
                                    out.push_str(ANSI_SERIES_COLORS[si % ANSI_SERIES_COLORS.len()])
                                }
                                None => out.push_str("\x1b[0m"),
                            }
                            active_color = want;
                        }
                    }
                    out.push(ch);
                }
                if active_color.is_some() {
                    out.push_str("\x1b[0m");
                }
                out.push('\n');
            }
            // The first and last `--x` labels under the ends of the line, as
            // the bar chart labels its bars: without them `--x date` changed
            // nothing here (#847). The line spans the full width, so the
            // first label starts at its left end and the last ends at its
            // right.
            if let Some(labels) = &ds.labels
                && let Some(first) = labels.first()
            {
                let _ = write!(out, "{:>w$} ", "", w = label_w - 1);
                let last = labels.last().filter(|_| labels.len() > 1);
                // Up to half the row is kept for the last label, the first
                // takes the rest, and the last then grows into whatever the
                // first left over. One space always parts them.
                let last_w = last.map_or(0, |l| clip_to_width(l, (plot_cols - 1) / 2).1);
                let (first, first_w) =
                    clip_to_width(first, plot_cols - usize::from(last.is_some()) - last_w);
                let (last, last_w) = match last {
                    Some(l) => clip_to_width(l, plot_cols - 1 - first_w),
                    None => (String::new(), 0),
                };
                out.push_str(&first);
                let mut cursor = first_w;
                // Keep both endpoints and add the label of a central sample
                // only when its whole text fits at the sample's position.
                if labels.len() >= 3 {
                    let mid = labels.len() / 2;
                    let x = mid * (plot_cols - 1) / (labels.len() - 1);
                    let (label, width) = clip_to_width(&labels[mid], usize::MAX);
                    let left = x.saturating_sub(width / 2);
                    if left > first_w && left + width < plot_cols - last_w {
                        out.push_str(&" ".repeat(left - first_w));
                        out.push_str(&label);
                        cursor = left + width;
                    }
                }
                out.push_str(&" ".repeat(plot_cols - last_w - cursor));
                out.push_str(&last);
                out.push('\n');
            }
            if multi {
                line_legend(&mut out, &ds, cols, hi - lo, use_color);
            }
        }
        ChartKind::Bar | ChartKind::Hist => {
            let (lo, hi) = (lo.min(0.0), hi.max(0.0));
            let span = if hi > lo { hi - lo } else { 1.0 };
            let s = &ds.series[0];
            let n = s.values.len().max(1);
            let y_labels = format_axis(&[hi, lo]);
            let label_w = y_labels[0].len().max(y_labels[1].len()) + 1;
            let plot_cols = cols.saturating_sub(label_w).max(4);
            // Bar plus its gap must fit `n` times, or the labels row is
            // dropped for a partial view.
            let bar_w = (plot_cols / n).saturating_sub(1).clamp(1, 6);
            let gap = usize::from(bar_w > 1);
            let shown = n.min(plot_cols / (bar_w + gap).max(1)).max(1);
            let vals = downsample(&s.values, shown);
            // Bars grow from ZERO, as the SVG's do: a negative value hangs
            // down from the zero row, and an exact zero still shows one
            // unit so it reads as a point rather than a gap.
            let units = (rows * 8) as isize;
            let zero_units = (((0.0 - lo) / span) * units as f64).round() as isize;
            let spans: Vec<Option<(isize, isize)>> = vals
                .iter()
                .map(|v| {
                    if !v.is_finite() {
                        return None;
                    }
                    let mut level = (((v - lo) / span) * units as f64).round() as isize;
                    if level == zero_units {
                        level += if zero_units >= units { -1 } else { 1 };
                    }
                    Some((level.min(zero_units), level.max(zero_units)))
                })
                .collect();
            for r in 0..rows {
                let label = if r == 0 {
                    y_labels[0].as_str()
                } else if r + 1 == rows {
                    y_labels[1].as_str()
                } else {
                    ""
                };
                let _ = write!(out, "{label:>w$} ", w = label_w - 1);
                let floor = ((rows - 1 - r) * 8) as isize;
                for sp in &spans {
                    let fill = match sp {
                        Some((from, to)) => {
                            ((to - floor).clamp(0, 8) - (from - floor).clamp(0, 8)) as usize
                        }
                        None => 0,
                    };
                    for _ in 0..bar_w {
                        out.push(BLOCKS[fill]);
                    }
                    for _ in 0..gap {
                        out.push(' ');
                    }
                }
                out.push('\n');
            }
            if let Some(labels) = &ds.labels
                && shown == n
            {
                let cell = bar_w + gap;
                let budget = cell.saturating_sub(gap).max(1);
                let hist_clipped = kind == ChartKind::Hist
                    && labels
                        .iter()
                        .take(shown)
                        .any(|l| l.chars().map(display_width).sum::<usize>() > budget);
                let _ = write!(out, "{:>w$} ", "", w = label_w - 1);
                if hist_clipped && let Some(first) = labels.first() {
                    // Histogram x-axis labels are numeric bin edges: clipping
                    // every narrow bin to 1-2 columns collapses small numbers
                    // to `"0. 0. 0."`. When per-bar cells are too narrow, show
                    // the untruncated range ends under the histogram instead.
                    let axis_cols = (shown * cell).saturating_sub(gap).clamp(2, plot_cols);
                    let last = labels.last().filter(|_| labels.len() > 1);
                    let last_w = last.map_or(0, |l| clip_to_width(l, (axis_cols - 1) / 2).1);
                    let (first, first_w) =
                        clip_to_width(first, axis_cols - usize::from(last.is_some()) - last_w);
                    let (last, last_w) = match last {
                        Some(l) => clip_to_width(l, axis_cols - 1 - first_w),
                        None => (String::new(), 0),
                    };
                    out.push_str(&first);
                    for _ in first_w..axis_cols - last_w {
                        out.push(' ');
                    }
                    out.push_str(&last);
                } else {
                    let shown_labels = &labels[..shown.min(labels.len())];
                    let (stripped_prefix, bar_labels) =
                        strip_bar_common_prefix(shown_labels, budget);
                    for l in &bar_labels {
                        // Wide glyphs (CJK, emoji) take two columns: truncate and
                        // pad by display width so labels stay under their bars.
                        let (short, width) = clip_to_width(l, budget);
                        out.push_str(&short);
                        for _ in width..cell {
                            out.push(' ');
                        }
                    }
                    if let Some(prefix) = stripped_prefix {
                        out.push('\n');
                        let hint = format!("prefix: {prefix}…");
                        out.push_str(&clip_to_width(&hint, cols).0);
                    }
                }
                out.push('\n');
            }
        }
    }
    // The text bar and spark paths draw ds.series[0] only, while the SVG
    // draws every series. Default `--y` selection makes every numeric column
    // a series, and this path is what a non-TTY, a `--text` run, or a
    // terminal without an inline image protocol gets, so silently charting
    // one column of six is the common case rather than an exotic one.
    // Naming what was left out is cheaper than a second chart layout and
    // stops the output from being quietly wrong.
    if matches!(kind, ChartKind::Bar | ChartKind::Hist | ChartKind::Spark) && ds.series.len() > 1 {
        let shown = clip_to_width(&ds.series[0].name, cols).0;
        let rest = ds.series.len() - 1;
        out.push_str(&format!(
            "(showing {shown}; {rest} more series {} not drawn in text mode)\n",
            if rest == 1 { "is" } else { "are" }
        ));
    }
    out
}

/// Light every braille dot on the straight segment from `a` to `b`, both
/// `(x, y)` in dot coordinates and both lit (Bresenham). A point with no
/// predecessor is the segment from itself to itself, and two points in one
/// column are a vertical run.
fn draw_segment(
    grid: &mut [Vec<LineCell>],
    series_idx: usize,
    a: (usize, usize),
    b: (usize, usize),
) {
    let (mut x, mut y) = (a.0 as isize, a.1 as isize);
    let (x1, y1) = (b.0 as isize, b.1 as isize);
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = ((x1 - x).signum(), (y1 - y).signum());
    let mut err = dx + dy;
    loop {
        let (cx, cy) = (x as usize, y as usize);
        let cell = &mut grid[cy / 4][cx / 2];
        cell.dots |= DOT_BITS[cx % 2][cy % 4] as u8;
        cell.colour = (series_idx % ANSI_SERIES_COLORS.len()) as u8;
        if (x, y) == (x1, y1) {
            return;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ds(input: &str) -> Dataset {
        parse(input, None, &[]).unwrap()
    }

    /// Review finding: with several series and many rows, a group could be
    /// narrower than the bars it hosts, so every series after the first was
    /// drawn over the FOLLOWING group's x positions.
    #[test]
    fn grouped_bars_never_overflow_their_group() {
        // Six series and far more rows than a narrow chart has columns.
        let mut input = String::from("a,b,c,d,e,f\n");
        for i in 0..500 {
            input.push_str(&format!("{i},{i},{i},{i},{i},{i}\n"));
        }
        let d = ds(&input);
        assert_eq!(d.series.len(), 6);

        let out = svg(&d, ChartKind::Bar, None, 320, 200, &Palette::default());

        // Collect (x, width) for every rect, then drop the ones that are
        // chart furniture rather than bars. Measuring "the widest rect" alone
        // picked up the 320px background and compared bars against it, which
        // is the wrong object: the test failed while the code was right.
        let rects: Vec<(f64, f64)> = out
            .split("<rect")
            .skip(1)
            .filter_map(|r| {
                let x = r
                    .split("x=\"")
                    .nth(1)?
                    .split('"')
                    .next()?
                    .parse::<f64>()
                    .ok()?;
                let w = r
                    .split("width=\"")
                    .nth(1)?
                    .split('"')
                    .next()?
                    .parse::<f64>()
                    .ok()?;
                Some((x, w))
            })
            .collect();
        let bars: Vec<(f64, f64)> = rects.iter().copied().filter(|(_, w)| *w < 100.0).collect();
        assert!(bars.len() > 10, "the chart drew bars: {} found", bars.len());

        // The defect's signature is two bars sharing an x: when a group is
        // narrower than its bars, series `si` of group `i` lands on exactly
        // the column of series 0 of group `i + si`. Comparing consecutive
        // gaps against the bar width does NOT see that, because the
        // overlapping bars are one width apart like every other pair; the
        // first version of this test made that comparison and passed against
        // the bug.
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (x, _) in &bars {
            *seen.entry(format!("{x:.3}")).or_default() += 1;
        }
        let shared: Vec<_> = seen.iter().filter(|(_, n)| **n > 1).collect();
        assert!(
            shared.is_empty(),
            "{} x positions carry more than one bar, so bars from different \
             groups are painted over each other: {:?}",
            shared.len(),
            shared.iter().take(3).collect::<Vec<_>>()
        );
    }

    /// Number parsing accepts thousands separators only in valid 3-digit groups, and
    /// delimiter voting handles mixed tabs/commas/spaces, single-column first rows,
    /// and stray commas without misreading fields as numbers.
    #[test]
    fn parse_number_and_detect_delim_handle_separators_and_mixed_inputs() {
        for (input, expected) in [
            ("1,200", Some(1200.0)),
            ("1,234,567.5", Some(1234567.5)),
            ("-1_000", Some(-1000.0)),
            ("12%", Some(12.0)),
            ("1,2,3", None),
            ("+1,000", Some(1000.0)),
            ("0,100", None),
            ("0.5", Some(0.5)),
            ("1,,,2", None),
            ("1_0_0", None),
        ] {
            assert_eq!(parse_number(input), expected, "{input}");
        }

        struct DelimCase<'a> {
            lines: &'a [&'a str],
            expected: Delim,
        }
        for case in [
            DelimCase {
                lines: &["a\tb,c", "1\t2,3"],
                expected: Delim::Tab,
            },
            DelimCase {
                lines: &[],
                expected: Delim::Space,
            },
            DelimCase {
                lines: &["header", "1\t2", "3\t4"],
                expected: Delim::Tab,
            },
            DelimCase {
                lines: &["1,2", "3 4", "5 6"],
                expected: Delim::Space,
            },
        ] {
            assert_eq!(detect_delim(case.lines), case.expected, "{:?}", case.lines);
        }

        // A CSV whose first row is one column still splits on commas.
        let d = ds("10\n1,2\n3,4\n");
        assert_eq!(d.series.len(), 2, "{d:?}");
        assert_eq!(d.series[0].values, [10.0, 1.0, 3.0]);
        assert!(d.series[1].values[0].is_nan());
        assert_eq!(d.series[1].values[1..], [2.0, 4.0]);

        let err = parse("k,a\nx,1\ny,2\n", None, &["k".into()]).unwrap_err();
        assert!(err.contains("\"k\" is not numeric"), "{err}");

        // A whitespace file with one stray comma stays whitespace-separated.
        let d = ds("1 2\n3,4\n");
        assert_eq!(
            d.labels.as_deref(),
            Some(&[String::from("1"), String::from("3,4")][..]),
            "{d:?}"
        );
        assert_eq!(d.series.len(), 1, "{d:?}");
        assert_eq!(d.series[0].values[0], 2.0);
        let d = ds("1 2\n3 4\n5,6\n");
        assert_eq!(&d.series[0].values[..2], [2.0, 4.0], "{d:?}");
        assert!(
            d.series[0].values[2].is_nan(),
            "the stray line is one unparseable field"
        );
    }

    /// `parse` auto-detects plain numbers, CSV (with headers and quoted thousands),
    /// TSV, whitespace, and JSON lines, skips all-empty delimiter columns (#1165),
    /// resolves `--x`/`--y` by name or 0-based index, and reports clear errors.
    #[test]
    fn parse_handles_csv_tsv_whitespace_jsonl_empty_cols_and_xy_selection() {
        let plain = ds("1\n2\n3.5\n");
        assert_eq!(plain.labels, None);
        assert_eq!(plain.series.len(), 1);
        assert_eq!(plain.series[0].values, [1.0, 2.0, 3.5]);
        assert_eq!(plain.series[0].name, "value");

        let csv = ds("month,sales,returns\nJan,10,1\nFeb,\"1,200\",2\nMar,30,3\n");
        assert_eq!(
            csv.labels.as_deref(),
            Some(&["Jan".to_string(), "Feb".into(), "Mar".into()][..])
        );
        assert_eq!(csv.series.len(), 2, "{csv:?}");
        assert_eq!(csv.series[0].name, "sales");
        assert_eq!(
            csv.series[0].values,
            [10.0, 1200.0, 30.0],
            "quoted thousands parse"
        );
        assert_eq!(csv.series[1].values, [1.0, 2.0, 3.0]);

        let tsv = ds("a\tb\n1\t2\n3\t4\n");
        assert_eq!(tsv.series.len(), 2);
        assert_eq!(tsv.series[1].values, [2.0, 4.0]);

        let ws = ds("1 2\n3 4\n");
        assert_eq!(ws.series[0].name, "col1");
        assert_eq!(ws.series[1].values, [2.0, 4.0]);

        let jsonl = ds("{\"t\":\"a\",\"v\":1}\n{\"t\":\"b\",\"v\":2,\"w\":5}\n");
        assert_eq!(jsonl.labels.as_ref().map(Vec::len), Some(2));
        assert_eq!(
            jsonl
                .series
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["v", "w"]
        );
        assert!(
            jsonl.series[1].values[0].is_nan(),
            "a key missing on an earlier row pads with NaN"
        );

        // #1165: leading and trailing empty columns are neither series nor labels.
        let leading = ds(",month,revenue\n,Jan,120\n,Feb,340\n,Mar,210\n");
        assert_eq!(
            leading.labels.as_deref(),
            Some(&["Jan".to_string(), "Feb".into(), "Mar".into()][..])
        );
        assert_eq!(leading.series.len(), 1, "{leading:?}");
        assert_eq!(leading.series[0].name, "revenue");
        assert_eq!(leading.series[0].values, [120.0, 340.0, 210.0]);
        let trailing = ds("revenue,\n120,\n340,\n");
        assert_eq!(trailing.labels, None);
        assert_eq!(trailing.series.len(), 1, "{trailing:?}");
        assert_eq!(trailing.series[0].name, "revenue");
        let err = parse("a,b\n1,\n2,\n", None, &["b".into()]).unwrap_err();
        assert!(err.contains("column \"b\" is not numeric"), "{err}");

        // Explicit --x and --y by column name or 0-based index, plus error paths.
        let by_name = parse("k,a,b\nx,1,2\ny,3,4\n", Some("k"), &["b".into()]).unwrap();
        assert_eq!(by_name.series.len(), 1);
        assert_eq!(by_name.series[0].name, "b");
        assert_eq!(by_name.series[0].values, [2.0, 4.0]);
        let by_idx = parse("1,2\n3,4\n", None, &["1".into()]).unwrap();
        assert_eq!(
            by_idx.series[0].values,
            [2.0, 4.0],
            "a bare index is a column"
        );
        let err = parse("a,b\n1,2\n", None, &["zz".into()]).unwrap_err();
        assert!(
            err.contains("no column \"zz\"") && err.contains("a, b"),
            "{err}"
        );
        let err = parse("a,b\nx,y\n", None, &[]).unwrap_err();
        assert!(err.contains("no numeric column"), "{err}");
        assert!(parse("\n\n", None, &[]).unwrap_err().contains("no input"));
    }

    /// `ChartKind`, histogram binning, `format_num`, and `format_axis` keep small
    /// magnitudes, narrow histograms, tight ranges, and narrow wide-tick SVGs distinct
    /// and inside the viewBox.
    #[test]
    fn chart_kind_histogram_and_axis_formatting_keep_distinct_labels() {
        assert_eq!("bar".parse::<ChartKind>(), Ok(ChartKind::Bar));
        assert_eq!("Sparkline".parse::<ChartKind>(), Ok(ChartKind::Spark));
        assert!(
            "pie"
                .parse::<ChartKind>()
                .unwrap_err()
                .contains("expected line, bar")
        );

        let h = histogram(&ds("1\n1\n2\n9\n10\n"), 3);
        assert_eq!(h.series[0].values, [3.0, 0.0, 2.0]);
        assert_eq!(h.labels.as_ref().map(Vec::len), Some(3));
        let flat = histogram(&ds("5\n5\n5\n5\n"), 4);
        assert_eq!(flat.series[0].values, [4.0], "constant data is one bin");
        assert_eq!(flat.labels.as_deref(), Some(&[String::from("5")][..]));

        for (v, expected) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1500.0, "1500"),
            (12345.0, "12.3k"),
            (2.5, "2.50"),
            (999_999.0, "1.0M"),
            (2.5e9, "2.5G"),
            (0.0012, "0.0012"),
            (0.0045, "0.0045"),
            (-0.0012, "-0.0012"),
            (0.00031, "3.1e-4"),
            (1.2e-6, "1.2e-6"),
        ] {
            let formatted = format_num(v);
            assert_eq!(formatted, expected, "v={v}");
            assert!(formatted.len() <= 7, "v={v} -> {formatted}");
        }
        assert!(format_num(1e20).len() <= 7, "{}", format_num(1e20));
        assert!(format_num(-0.00031).len() <= 7);

        let small = ds("0.0012\n0.0034\n0.0021\n0.0045\n0.0018\n");
        let line = text(&small, ChartKind::Line, None, 40, 6);
        let rows: Vec<&str> = line.lines().collect();
        assert!(
            rows[0].trim_start().starts_with("0.0045"),
            "top y label should not collapse to 0.00: {rows:?}"
        );
        assert!(
            rows[5].trim_start().starts_with("0.0012"),
            "bottom y label should not collapse to 0.00: {rows:?}"
        );
        let bar = text(&small, ChartKind::Bar, None, 40, 6);
        let bar_top = bar.lines().next().unwrap();
        assert!(
            bar_top.trim_start().starts_with("0.0045"),
            "bar top label: {bar_top:?}"
        );

        let lat_input: String = (0..200)
            .map(|i| format!("{:.5}\n", 0.001 + (i as f64 / 199.0) * 0.004))
            .collect();
        let lat = ds(&lat_input);
        let h = histogram(&lat, 15);
        let h_labels = h.labels.as_ref().unwrap();
        assert_eq!(h_labels.len(), 15);
        assert!(
            h_labels.windows(2).all(|w| w[0] != w[1]),
            "histogram bin labels should be pairwise distinct: {h_labels:?}"
        );
        let hist_text = text(&lat, ChartKind::Hist, None, 50, 6);
        let axis_line = hist_text.lines().last().unwrap();
        assert!(
            !axis_line.contains("0. 0."),
            "narrow histogram must not truncate bin labels to repeated 0.: {axis_line:?}"
        );
        assert!(
            axis_line.contains(&h_labels[0]) && axis_line.contains(h_labels.last().unwrap()),
            "histogram axis should show distinct range ends ({} .. {}): {axis_line:?}",
            h_labels[0],
            h_labels.last().unwrap()
        );

        let tight = ds("1.0001\n1.0005\n1.0009\n");
        let svg_out = svg(&tight, ChartKind::Line, None, 400, 200, &Palette::default());
        assert!(
            svg_out.contains(">1.0001<") && svg_out.contains(">1.0009<"),
            "tight SVG axis should disambiguate ticks: {svg_out}"
        );

        let wide_ticks = ds("123456.1\n123456.2\n");
        let narrow_svg = svg(
            &wide_ticks,
            ChartKind::Line,
            None,
            80,
            100,
            &Palette::default(),
        );
        let pts_start = narrow_svg.find("points=\"").unwrap() + "points=\"".len();
        let pts_end = pts_start + narrow_svg[pts_start..].find('"').unwrap();
        let xs: Vec<f64> = narrow_svg[pts_start..pts_end]
            .split_whitespace()
            .map(|pair| pair.split(',').next().unwrap().parse::<f64>().unwrap())
            .collect();
        assert_eq!(xs.len(), 2, "expected 2 plotted points: {xs:?}");
        assert!(
            xs[0] < xs[1] && xs[0] >= 0.0 && xs[1] <= 80.0,
            "narrow SVG polyline must stay monotonic and inside viewBox: {xs:?}"
        );
    }

    /// `bucket_range` partitions rows contiguously without gaps when downsampling
    /// and stays non-empty even when slots outnumber rows.
    #[test]
    fn bucket_ranges_tile_rows_and_stay_non_empty() {
        for (n, slots) in [(1081usize, 540usize), (1000, 540), (7, 3), (5, 5)] {
            let mut next = 0;
            for i in 0..slots {
                let (a, b) = bucket_range(i, n, slots);
                assert_eq!(
                    a, next,
                    "bucket {i} of {n}/{slots} starts where the last ended"
                );
                assert!(b > a, "bucket {i} of {n}/{slots} is not empty");
                next = b;
            }
            assert_eq!(next, n, "{n}/{slots}: the last bucket ends at the last row");
        }
        for i in 0..7 {
            let (a, b) = bucket_range(i, 3, 7);
            assert!(b > a, "bucket {i} of 3/7 is empty");
            assert!(a < 3, "bucket {i} of 3/7 starts past the last row");
        }
    }

    /// SVG output escapes titles, applies palette colours, draws 1px zero bars,
    /// drops titles on 20px sparks, shows `no data` for NaN-only series, and buckets
    /// bar labels into ranges while deduplicating identical-label buckets.
    #[test]
    fn svg_renders_palette_zero_bars_sparks_and_bucketed_labels() {
        let p = Palette::default();
        let d = ds("month,sales\nJan,10\nFeb,30\nMar,20\n");
        let line = svg(&d, ChartKind::Line, Some("Sales & more"), 600, 300, &p);
        assert!(line.starts_with("<svg") && line.ends_with("</svg>"));
        assert!(line.contains("<polyline"), "{line}");
        assert!(line.contains("Sales &amp; more"), "the title is escaped");
        assert!(line.contains(&hex(p.series[0])) && line.contains(&hex(p.background)));

        let bar = svg(&d, ChartKind::Bar, None, 600, 300, &p);
        assert_eq!(
            bar.matches("<rect").count(),
            4,
            "background plus one bar per point: {bar}"
        );
        assert!(
            bar.contains(">Jan<") && bar.contains(">Mar<"),
            "bars are labelled from the x column"
        );

        let nan_only = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![f64::NAN],
            }],
        };
        assert!(svg(&nan_only, ChartKind::Line, None, 200, 100, &p).contains("no data"));
        assert!(
            !nan_only.is_empty() && nan_only.len() == 1,
            "a NaN-only series has a length but no range"
        );

        let zeros = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![0.0, 0.0, 0.0],
            }],
        };
        let out = svg(&zeros, ChartKind::Bar, None, 600, 300, &p);
        let heights: Vec<&str> = out
            .split("<rect")
            .skip(2)
            .filter_map(|r| {
                r.split("height=\"")
                    .nth(1)
                    .and_then(|h| h.split('"').next())
            })
            .collect();
        assert_eq!(
            heights,
            ["1.0", "1.0", "1.0"],
            "an exact zero still draws a pixel: {out}"
        );

        let spark = svg(&ds("1\n2\n3\n"), ChartKind::Spark, Some("t"), 600, 20, &p);
        assert!(
            spark.contains(r#"height="20""#),
            "the floor is 20px, not 40: {spark}"
        );
        assert!(!spark.contains(">t<"), "no room for a title on one row");
        let titled = svg(&ds("1\n2\n3\n"), ChartKind::Line, Some("t"), 600, 40, &p);
        assert!(titled.contains(">t<"));

        let input: String = (0..1000).map(|i| format!("l{i},{i}\n")).collect();
        let many = ds(&format!("label,v\n{input}"));
        let out = svg(&many, ChartKind::Bar, None, 600, 300, &p);
        assert!(
            out.matches("<rect").count() < 1000,
            "bars bucket to the width"
        );
        assert!(
            out.contains(">l0<"),
            "a one-row bucket keeps its label: {out}"
        );
        assert!(
            out.contains("\u{2026}l"),
            "a two-row bucket is labelled by its range: {out}"
        );

        let same_input: String = (0..1000).map(|i| format!("x,{i}\n")).collect();
        let same = svg(
            &ds(&format!("label,v\n{same_input}")),
            ChartKind::Bar,
            None,
            600,
            300,
            &p,
        );
        assert!(same.contains(">x<"), "the shared label survives: {same}");
        assert!(!same.contains("x\u{2026}x"), "no `x…x`: {same}");
    }

    /// Tiny SVG heights clamp all y coordinates inside `0..=h` across every chart kind,
    /// and multi-series legends render either whole or not at all.
    #[test]
    fn svg_keeps_tiny_heights_in_viewbox_and_omits_partial_legends() {
        let p = Palette::default();
        let two = ds("label,a,b\nx,1,2\ny,3,4\nz,2,1\n");
        let kinds = [
            ChartKind::Bar,
            ChartKind::Line,
            ChartKind::Spark,
            ChartKind::Hist,
        ];
        for kind in kinds {
            for (title, h) in [(None, 20u32), (Some("t"), 40)] {
                let out = svg(&two, kind, title, 600, h, &p);
                let mut ys: Vec<f64> = out
                    .split([' ', '/'])
                    .filter_map(|a| {
                        a.strip_prefix("y=\"")
                            .or_else(|| a.strip_prefix("y1=\""))
                            .or_else(|| a.strip_prefix("y2=\""))
                            .and_then(|v| v.trim_end_matches('"').parse().ok())
                    })
                    .collect();
                for pts in out.split("points=\"").skip(1) {
                    let pts = pts.split('"').next().unwrap_or("");
                    ys.extend(
                        pts.split_whitespace()
                            .filter_map(|pair| pair.split(',').nth(1)?.parse::<f64>().ok()),
                    );
                }
                assert!(
                    !ys.is_empty(),
                    "{kind:?} h={h}: no y coordinates parsed: {out}"
                );
                for (i, y) in ys.iter().enumerate() {
                    assert!(
                        *y >= 0.0 && *y <= f64::from(h),
                        "{kind:?} h={h}: y[{i}]={y} escaped the viewBox: {ys:?}"
                    );
                }
            }
        }
        let tall_two = svg(&two, ChartKind::Line, None, 600, 200, &p);
        assert!(
            tall_two.contains(">a<") && tall_two.contains(">b<"),
            "legend at 200px: {tall_two}"
        );

        let header = (0..10)
            .map(|i| format!("s{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let row = |r: usize| {
            (0..10)
                .map(|i| (r + i).to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let ten = ds(&format!("{header}\n{}\n{}\n{}\n", row(1), row(2), row(3)));
        let short = svg(&ten, ChartKind::Line, None, 600, 120, &p);
        assert_eq!(
            short.matches("<polyline").count(),
            10,
            "every series is drawn: {short}"
        );
        assert!(
            (0..10).all(|i| !short.contains(&format!(">s{i}<"))),
            "no partial legend at 120px: {short}"
        );
        let tall = svg(&ten, ChartKind::Line, None, 600, 300, &p);
        assert!(
            (0..10).all(|i| tall.contains(&format!(">s{i}<"))),
            "the whole legend at 300px: {tall}"
        );
    }

    /// Text fallback renders braille lines, single-row label-free sparks (#847),
    /// zero-anchored positive/negative/zero bars, NaN `no data`, and an omission
    /// note when multi-series bar charts draw only the first series.
    #[test]
    fn text_charts_draw_braille_spark_zero_bars_and_omission_note() {
        let d = ds("month,sales\nJan,10\nFeb,30\nMar,20\n");
        let line = text(&d, ChartKind::Line, None, 30, 4);
        let rows: Vec<&str> = line.lines().collect();
        assert_eq!(rows.len(), 5, "four chart rows and the labels: {rows:?}");
        assert!(rows[0].trim_start().starts_with("30"), "{rows:?}");
        assert!(rows[3].trim_start().starts_with("10"), "{rows:?}");
        assert!(
            rows[4].contains("Jan") && rows[4].contains("Mar"),
            "{rows:?}"
        );
        assert!(line.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));

        // #847: spark stays a single row of blocks with no labels row.
        let spark = text(&d, ChartKind::Spark, None, 10, 1);
        assert_eq!(spark, "▁█▅\n");

        let bar = text(&d, ChartKind::Bar, Some("t"), 20, 3);
        let rows: Vec<&str> = bar.lines().collect();
        assert_eq!(rows[0], "t");
        assert!(rows[1].contains('█') || rows[2].contains('█'), "{bar}");
        assert!(
            rows.last().unwrap().contains("Jan") && rows.last().unwrap().contains("Mar"),
            "{bar}"
        );

        let nan_only = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![f64::NAN],
            }],
        };
        assert!(text(&nan_only, ChartKind::Line, None, 20, 3).contains("no data"));

        // Multi-series bar text names what was drawn and how many series were omitted.
        let multi = ds("cpu,mem,disk\n1,2,3\n4,5,6\n");
        assert_eq!(multi.series.len(), 3);
        let out = text(&multi, ChartKind::Bar, None, 40, 8);
        assert!(
            out.contains("cpu") && out.contains("2 more series"),
            "the note must name what was drawn and how many were not: {out}"
        );
        let one = ds("cpu\n1\n4\n");
        assert!(
            !text(&one, ChartKind::Bar, None, 40, 8).contains("more series"),
            "a single-series chart drops nothing"
        );

        // Bars grow from zero: negative bars hang down from the top zero row.
        let neg = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![-1.0, -5.0, -3.0],
            }],
        };
        let rows: Vec<String> = text(&neg, ChartKind::Bar, None, 30, 5)
            .lines()
            .map(str::to_string)
            .collect();
        let ink = |col: usize| {
            rows.iter()
                .filter(|r| r.chars().nth(col).is_some_and(|c| c != ' '))
                .count()
        };
        let mut starts: Vec<usize> = Vec::new();
        let mut prev = ' ';
        for (i, c) in rows[0].chars().enumerate() {
            if c != ' ' && prev == ' ' {
                starts.push(i);
            }
            prev = c;
        }
        let starts: Vec<usize> = starts.into_iter().skip(1).collect();
        assert_eq!(starts.len(), 3, "three bars on the zero row: {rows:?}");
        let (a, b, c) = (ink(starts[0]), ink(starts[1]), ink(starts[2]));
        assert!(
            b > c && c > a,
            "-5 out-draws -3 out-draws -1: a={a} b={b} c={c}\n{}",
            rows.join("\n")
        );
        assert!(
            rows[0].trim_start().starts_with('0'),
            "zero is the top label: {rows:?}"
        );

        let mixed = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![-5.0, 0.0, 5.0],
            }],
        };
        let t = text(&mixed, ChartKind::Bar, None, 30, 4);
        let zero_col_has_ink = t
            .lines()
            .any(|r| r.chars().nth(10).is_some_and(|c| "▁▂▃▄▅▆▇█".contains(c)));
        assert!(zero_col_has_ink, "an exact zero still shows a mark:\n{t}");
    }

    /// Which dot columns of a text line chart have any dot lit, read back
    /// from the braille it printed (the axis labels are not braille).
    fn lit_dot_columns(chart: &str) -> Vec<bool> {
        let rows: Vec<Vec<u32>> = chart
            .lines()
            .map(|r| {
                r.chars()
                    .filter(|c| ('\u{2800}'..='\u{28ff}').contains(c))
                    .map(|c| c as u32 - BRAILLE_BASE)
                    .collect()
            })
            .filter(|cells: &Vec<u32>| !cells.is_empty())
            .collect();
        let cells = rows.first().map_or(0, Vec::len);
        (0..cells * 2)
            .map(|x| {
                let column: u32 = DOT_BITS[x % 2].iter().sum();
                rows.iter().any(|r| r[x / 2] & column != 0)
            })
            .collect()
    }

    /// #847: braille line segments join sparse rising, falling, and flat points across
    /// columns, leave gaps across NaN values, and never connect distinct series.
    #[test]
    fn text_line_joins_points_leaves_nan_gaps_and_isolates_series() {
        let chart = text(&ds("1\n2\n3\n4\n5\n"), ChartKind::Line, None, 60, 8);
        let lit = lit_dot_columns(&chart);
        assert!(lit.len() > 100, "chart is wide enough to show it: {chart}");
        assert!(
            lit.iter().all(|&l| l),
            "every dot column from first to last is lit:\n{chart}"
        );

        for input in ["5\n4\n1\n", "3\n3\n3\n"] {
            let chart = text(&ds(input), ChartKind::Line, None, 40, 6);
            assert!(
                lit_dot_columns(&chart).iter().all(|&l| l),
                "{input:?} is joined:\n{chart}"
            );
        }

        let gapped = Dataset {
            labels: None,
            series: vec![Series {
                name: "v".into(),
                values: vec![1.0, 2.0, f64::NAN, 4.0, 5.0],
            }],
        };
        let chart = text(&gapped, ChartKind::Line, None, 40, 6);
        assert!(
            lit_dot_columns(&chart).iter().any(|&l| !l),
            "the NaN leaves a gap:\n{chart}"
        );

        let two = text(
            &ds("low,high\n0,10\n0,10\n0,10\n"),
            ChartKind::Line,
            None,
            30,
            4,
        );
        let rows: Vec<&str> = two.lines().collect();
        assert!(rows[4].contains("low") && rows[4].contains("high"), "{two}");
        for middle in &rows[1..3] {
            assert!(
                middle
                    .chars()
                    .filter(|c| ('\u{2800}'..='\u{28ff}').contains(c))
                    .all(|c| c == '\u{2800}'),
                "no segment crosses between the series:\n{two}"
            );
        }
    }

    /// #847: text labels align line ends (once for single points, omitted when unlabelled),
    /// clip long and wide CJK glyphs by display width on line and bar charts, strip
    /// terminal control characters, and expand tabs to spaces.
    #[test]
    fn text_labels_align_ends_handle_wide_glyphs_and_sanitise_controls() {
        let dated = "date,amount\n2026-01-01,5\n2026-01-02,9\n2026-01-03,2\n2026-01-04,7\n\
                     2026-01-05,4\n2026-01-06,8\n2026-01-07,3\n";
        let d = parse(dated, Some("date"), &["amount".to_string()]).unwrap();
        let chart = text(&d, ChartKind::Line, None, 60, 8);
        let rows: Vec<&str> = chart.lines().collect();
        assert_eq!(rows.len(), 9, "eight chart rows and the labels: {chart}");
        let labels = rows[8];
        let plot_start = rows[0]
            .find(|c: char| ('\u{2800}'..='\u{28ff}').contains(&c))
            .unwrap();
        assert_eq!(labels.find("2026-01-01"), Some(plot_start), "{chart}");
        assert!(labels.ends_with("2026-01-07"), "{chart}");
        assert_eq!(labels.chars().count(), rows[0].chars().count(), "{chart}");

        let long = "k,v\nthe-very-first-label-of-all,1\nthe-very-last-label-of-all,2\n";
        let chart = text(&ds(long), ChartKind::Line, None, 20, 3);
        let rows: Vec<&str> = chart.lines().collect();
        let labels = rows.last().unwrap();
        assert_eq!(labels.chars().count(), rows[0].chars().count(), "{chart}");
        let words: Vec<&str> = labels.split_whitespace().collect();
        assert_eq!(words.len(), 2, "a space parts the two labels:\n{chart}");
        assert!(
            "the-very-first-label-of-all".starts_with(words[0])
                && "the-very-last-label-of-all".starts_with(words[1])
                && words.iter().all(|w| w.len() >= 4),
            "each label is a readable prefix:\n{chart}"
        );

        let bare = text(&ds("1\n2\n3\n"), ChartKind::Line, None, 20, 3);
        assert_eq!(bare.lines().count(), 3, "{bare}");

        let single = text(&ds("k,v\nonly,5\n"), ChartKind::Line, None, 30, 3);
        let single_labels = single.lines().last().unwrap();
        assert_eq!(single_labels.matches("only").count(), 1, "{single}");
        assert_eq!(single_labels.trim(), "only", "{single}");

        // Wide glyphs clip by display width on both line and bar charts.
        let width = |r: &str| r.chars().map(display_width).sum::<usize>();
        let wide_line = ds("k,v\n日本語の最初のラベル,1\n中,2\n最後の日本語ラベル,3\n");
        for cols in 1..=30 {
            let chart = text(&wide_line, ChartKind::Line, None, cols, 3);
            let rows: Vec<&str> = chart.lines().collect();
            assert_eq!(rows.len(), 4, "{chart}");
            assert!(
                width(rows[3]) <= width(rows[0]),
                "{cols} cols: labels row wider than chart:\n{chart}"
            );
        }
        let wide_bar = text(&ds("k,v\n日本語,2\nααα,1\n"), ChartKind::Bar, None, 20, 2);
        let brows: Vec<&str> = wide_bar.lines().collect();
        let bwidths: Vec<usize> = brows.iter().copied().map(width).collect();
        assert!(
            bwidths.iter().all(|w| *w == bwidths[0]),
            "every bar row shares display width: {brows:?}"
        );

        // Control characters are stripped while printable text, Unicode, and tabs survive.
        for (input, kind, shown) in [
            (
                "k,v\n\u{1b}[2Jfirst,1\nlast\u{7},2\n",
                ChartKind::Line,
                ["[2Jfirst", "last"],
            ),
            (
                "k,v\n\u{1b}]0;x\u{7}a,1\nb\u{1b}[31m,2\n",
                ChartKind::Bar,
                ["]0;xa", "b[31m"],
            ),
        ] {
            let chart = text(&ds(input), kind, None, 40, 4);
            assert!(
                !chart.chars().any(|c| c.is_control() && c != '\n'),
                "{kind:?} wrote a control character: {chart:?}"
            );
            let labels = chart.lines().last().unwrap();
            assert!(
                shown.iter().all(|s| labels.contains(s)),
                "{kind:?} keeps the rest of each label: {chart:?}"
            );
        }

        let unicode_tab = "k,v\ncafé№,1\nend\t½,2\n";
        for kind in [ChartKind::Line, ChartKind::Bar] {
            let chart = text(&ds(unicode_tab), kind, None, 40, 4);
            let rows: Vec<&str> = chart.lines().collect();
            let labels = rows.last().unwrap();
            assert!(
                labels.contains("café№") && labels.contains("end ½"),
                "{kind:?}: TAB is a space, other chars kept: {chart}"
            );
            if kind == ChartKind::Line {
                assert_eq!(labels.chars().count(), rows[0].chars().count(), "{chart}");
            }
        }
    }

    /// #996: multi-series text line charts print a legend with each series's
    /// range (flagging shared-axis scale skew) and per-series ANSI colours when
    /// enabled; bar charts strip shared prefixes like `2026-09-` so every bar
    /// keeps its distinguishing suffix instead of repeating `2026-0`.
    #[test]
    fn text_charts_distinguish_multi_series_and_strip_shared_bar_prefix() {
        let week = concat!(
            "date,orders,revenue\n",
            "2026-09-01,120,2400.5\n",
            "2026-09-02,135,2710\n",
            "2026-09-03,98,1960.25\n",
            "2026-09-04,160,3200\n",
            "2026-09-05,171,3421.9\n",
            "2026-09-06,90,1800\n",
            "2026-09-07,150,3000\n",
        );
        let d = parse(
            week,
            Some("date"),
            &[String::from("orders"), String::from("revenue")],
        )
        .unwrap();
        let plain = text(&d, ChartKind::Line, None, 50, 6);
        assert!(
            plain.contains("2026-09-01")
                && plain.contains("2026-09-04")
                && plain.contains("2026-09-07"),
            "x-axis ends must be shown:\n{plain}"
        );
        assert!(
            plain.contains("orders")
                && plain.contains("revenue")
                && plain.contains("[shared y-axis]"),
            "legend must list both series and note mismatched scale:\n{plain}"
        );
        assert!(
            !plain.contains('\x1b'),
            "plain text() must emit no ANSI escapes"
        );

        let colored = text_styled(&d, ChartKind::Line, None, 50, 6, true);
        assert!(
            colored.contains("\x1b[36m") && colored.contains("\x1b[33m"),
            "TTY styled multi-series chart must colour each series:\n{colored:?}"
        );

        let bar_ds = parse(week, Some("date"), &[String::from("revenue")]).unwrap();
        let bar = text(&bar_ds, ChartKind::Bar, None, 60, 7);
        let bar_lines: Vec<&str> = bar.lines().collect();
        let label_row = bar_lines[bar_lines.len() - 2];
        let prefix_row = bar_lines[bar_lines.len() - 1];
        for day in ["01", "02", "03", "04", "05", "06", "07"] {
            assert!(
                label_row.contains(day),
                "bar label row must show distinct day {day}: {label_row:?}\n{bar}"
            );
        }
        assert!(
            !label_row.contains("2026-0"),
            "bar labels must not all collapse to 2026-0: {label_row:?}"
        );
        assert!(
            prefix_row.contains("2026-09-"),
            "shared prefix must be noted below bar labels: {prefix_row:?}"
        );
        let mut names = d.clone();
        names.series[0].name = "年別の注文数\x1b[2J\x07".into();
        for width in 12..=60 {
            for coloured in [false, true] {
                let mut chart = text_styled(&names, ChartKind::Line, None, width, 4, coloured);
                for code in ANSI_SERIES_COLORS.into_iter().chain(["\x1b[0m"]) {
                    chart = chart.replace(code, "");
                }
                for row in chart.lines() {
                    assert!(!row.chars().any(char::is_control), "{row:?}");
                    assert!(
                        row.chars().map(display_width).sum::<usize>() <= width as usize,
                        "{width}: {row}"
                    );
                }
            }
        }
        let ids = ds("id,n\nitem-0000001,1\nitem-0000002,2\n");
        let bars = text(&ids, ChartKind::Bar, None, 17, 2);
        let labels = bars.lines().nth(2).unwrap();
        assert!(labels.contains('1') && labels.contains('2'), "{bars}");
    }

    /// The acceptance budget: 10k rows parse and render as text and SVG well
    /// inside 50 ms of CPU on any machine that can build croft (this is a
    /// generous multiple; the point is the algorithm is linear).
    #[test]
    fn ten_thousand_rows_render_quickly() {
        let input: String = (0..10_000)
            .map(|i| format!("{}\n", (i as f64 / 10.0).sin()))
            .collect();
        let start = std::time::Instant::now();
        let d = ds(&input);
        let s = svg(&d, ChartKind::Line, None, 800, 300, &Palette::default());
        let t = text(&d, ChartKind::Line, None, 80, 20);
        assert_eq!(d.len(), 10_000);
        assert!(
            s.matches(',').count() < 2_000,
            "the line is downsampled to the pixel width"
        );
        let bars = svg(&d, ChartKind::Bar, None, 800, 300, &Palette::default());
        assert!(
            bars.matches("<rect").count() < 2_000,
            "bars bucket to the width too"
        );
        assert!(!t.is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_millis(500),
            "10k rows took {:?}",
            start.elapsed()
        );
    }
}

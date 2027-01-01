//! Capture a bounded copy of the loaded grid, including unsaved edits. No
//! reader is reopened, no formula is evaluated and no extra pages are fetched.
use super::{App, Editor, Kind, MAX_SOURCE, filename};
use crate::plot::{Dataset, Series};
use crate::sheet::{SheetData, SheetView, column_letters};
use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(super) struct Chart {
    shape: &'static str,
    labels: Option<usize>,
    only: Option<usize>,
}

pub(super) struct Snapshot {
    title: String,
    labels: Vec<String>,
    columns: Vec<Column>,
}

struct Column {
    index: usize,
    name: String,
    cells: Vec<String>,
}

const SHAPES: [(&str, &str); 7] = [
    ("line", "Line"),
    ("bar", "Bar"),
    ("area", "Area"),
    ("scatter", "Scatter"),
    ("dashboard", "Dashboard"),
    ("heatmap", "Heatmap"),
    ("candlestick", "Candlestick"),
];

fn grid(editor: &Editor) -> Result<(&SheetView, &SheetData)> {
    let view = editor
        .sheet
        .as_ref()
        .context("Open a spreadsheet or table first")?;
    let sheet = view
        .sheets
        .get(view.current_sheet)
        .context("No worksheet selected")?;
    ensure!(
        sheet.col_count() > 0 && sheet.row_count() > 0,
        "No data rows to chart"
    );
    ensure!(
        sheet.col_count().saturating_mul(sheet.row_count()) <= 250_000,
        "Chart up to 250,000 cells at once · use croft plot for a subset"
    );
    ensure!(
        sheet.col_count() <= 1024,
        "Chart up to 1,024 columns at once · use croft plot for a subset"
    );
    Ok((view, sheet))
}

fn short(text: &str, limit: usize) -> String {
    text.chars()
        .take(limit)
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn heading(sheet: &SheetData, col: usize) -> String {
    let label = sheet
        .headers
        .get(col)
        .map(|s| short(s, 60))
        .unwrap_or_default();
    if label.is_empty() {
        column_letters((col + 1) as u32)
    } else {
        label
    }
}

fn purpose(editor: &Editor, view: &SheetView, sheet: &SheetData) -> ListPurpose {
    ListPurpose::SheetChart {
        tab_id: editor.tab_id,
        edit_seq: editor.edit_seq,
        sheet: view.current_sheet,
        row_base: sheet.row_base,
        revision: sheet.revision,
        column: sheet.cur_col,
    }
}

impl App {
    pub(in crate::app) fn choose_sheet_chart(&mut self) {
        let (view, sheet) = match grid(&self.editor) {
            Ok(pair) => pair,
            Err(e) => {
                self.status = e.to_string();
                return;
            }
        };
        if view.editing.is_some() {
            self.status = "Finish editing the cell with Enter or Esc before charting".into();
            return;
        }
        let column = sheet.cur_col;
        let current = heading(sheet, column);
        let mut rows = Vec::new();
        if sheet.col_count() > 1 {
            rows.extend(SHAPES.map(|(shape, name)| ListRow {
                id: shape.into(),
                label: format!("{name} · label by {current}"),
            }));
        }
        for (id, label) in [
            ("rows-line", "Line by row · all numeric columns".to_owned()),
            ("rows-bar", "Bar by row · all numeric columns".to_owned()),
            ("only", format!("Line by row · {current} only")),
            ("hist", format!("Histogram · {current} only")),
        ] {
            rows.push(ListRow {
                id: id.into(),
                label,
            });
        }
        self.open_list_picker(
            ListPicker::new(
                purpose(&self.editor, view, sheet),
                "Chart columns · current page",
                rows,
            ),
            "No chart choices",
        );
    }

    pub(in crate::app) fn open_sheet_chart(&mut self, choice: ListPurpose, id: &str) {
        let Ok((view, sheet)) = grid(&self.editor) else {
            self.status = "The table changed. Choose a chart again".into();
            return;
        };
        if choice != purpose(&self.editor, view, sheet) || view.editing.is_some() {
            self.status = "The table changed. Choose a chart again".into();
            return;
        }
        let column = sheet.cur_col;
        let Some(path) = self.editor.path.clone() else {
            self.status = "This table has no source path".into();
            return;
        };
        let (shape, labels, only) = match id {
            "rows-line" => ("line", None, None),
            "rows-bar" => ("bar", None, None),
            "only" => ("line", None, Some(column)),
            "hist" => ("hist", None, Some(column)),
            _ => {
                let Some((shape, _)) = SHAPES.into_iter().find(|(s, _)| *s == id) else {
                    return;
                };
                (shape, Some(column), None)
            }
        };
        let title = format!("Chart · {}", filename(&path));
        self.preview_document(
            path,
            title,
            Kind::Sheet(Chart {
                shape,
                labels,
                only,
            }),
        );
    }
}

impl Chart {
    pub(super) fn capture(self, editor: &Editor) -> Result<Snapshot> {
        let (view, sheet) = grid(editor)?;
        ensure!(
            self.labels
                .or(self.only)
                .is_none_or(|c| c < sheet.col_count()),
            "Chart column no longer exists"
        );
        let rows = sheet.row_count();
        let mut remaining = MAX_SOURCE;
        let mut budget = |s: &str| -> Result<()> {
            remaining = remaining
                .checked_sub(s.len())
                .context("Chart data is limited to 8 MiB")?;
            Ok(())
        };
        let mut labels = Vec::with_capacity(rows);
        let mut columns = Vec::new();
        for i in 0..rows {
            let label = match self.labels {
                Some(c) => short(sheet.cell(i, c), 128),
                None => sheet.row_base.saturating_add(i + 1).to_string(),
            };
            budget(&label)?;
            labels.push(label);
        }
        for c in 0..sheet.col_count() {
            if self.labels == Some(c) || self.only.is_some_and(|n| n != c) {
                continue;
            }
            let mut values = Vec::with_capacity(rows);
            for r in 0..rows {
                let raw = if sheet.null_cells.contains(&(r, c)) {
                    ""
                } else {
                    sheet.cell_value(r, c)
                };
                budget(raw)?;
                values.push(raw.to_owned());
            }
            let name = heading(sheet, c);
            budget(&name)?;
            columns.push(Column {
                index: c,
                name,
                cells: values,
            });
        }
        // Extension grids already include page information in the sheet name.
        let name = view
            .program
            .as_ref()
            .and_then(|program| program.labels.get(view.current_sheet))
            .unwrap_or(&sheet.name);
        let title = format!(
            "{} · rows {}–{}",
            short(name, 24),
            sheet.row_base.saturating_add(1),
            sheet.row_base.saturating_add(rows)
        );
        Ok(Snapshot {
            title,
            labels,
            columns,
        })
    }
}

impl Snapshot {
    pub(super) fn render(self, chart: Chart) -> Result<Value> {
        let (indices, mut series): (Vec<_>, Vec<_>) = self
            .columns
            .into_iter()
            .filter_map(|col| Some((col.index, Series::from_cells(col.name, &col.cells)?)))
            .unzip();
        // ECharts selects series by name. If two names collide, qualify all
        // legend entries so a literal header like "B · Sales" cannot collide.
        let mut seen = std::collections::HashSet::new();
        if chart.shape != "candlestick" && series.iter().any(|s| !seen.insert(&s.name)) {
            for (s, col) in series.iter_mut().zip(indices) {
                s.name = format!("{} · {}", column_letters((col + 1) as u32), s.name);
            }
        }
        ensure!(
            !series.is_empty(),
            "No numeric values to chart · choose another column or plot by row"
        );
        let data = Dataset {
            labels: Some(self.labels),
            series,
        };
        let option = crate::plot::interactive_option(chart.shape, Some(&self.title), data)?;
        ensure!(
            serde_json::to_vec(&option)?.len() <= MAX_SOURCE,
            "Chart option exceeds 8 MiB"
        );
        Ok(json!({"chart":option}))
    }
}

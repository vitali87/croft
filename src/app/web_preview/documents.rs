//! Interactive documents use the same split, input and lifecycle as a URL.
//! Capture the approved buffer, build away from the UI thread, and publish only
//! the latest result while both tabs still exist.
mod api;
mod assets;
mod compare;
mod data;
mod grid;
mod libraries;
pub(super) use libraries::bundle_files;
mod mail;
mod markdown;
mod notebook;

use super::*;
use crate::jobs::{Job, Poll, Start};
use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
use anyhow::ensure;
use std::time::Instant;

const MAX_SOURCE: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Document {
    pub(super) title: String,
    pub(super) spec: Option<Arc<Value>>,
    source: Option<Binding>,
}

impl Document {
    pub(super) fn standalone(title: String, spec: Option<Value>) -> Source {
        Source::Document(Box::new(Self {
            title,
            spec: spec.map(Arc::new),
            source: None,
        }))
    }
}

#[derive(Clone)]
enum Binding {
    Tab(Buffer),
    Compare(compare::Target),
}

#[derive(Clone)]
struct Buffer {
    tab_id: u64,
    path: PathBuf,
    revision: Revision,
    kind: Kind,
}

// Edits to a grid have their own revision. A page turn need not edit text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    text: u64,
    sheet: Option<(usize, usize, u64)>,
}

impl Revision {
    fn of(editor: &Editor) -> Self {
        let sheet = editor.sheet.as_ref().and_then(|view| {
            let data = view.sheets.get(view.current_sheet)?;
            Some((view.current_sheet, data.row_base, data.revision))
        });
        Self {
            text: editor.edit_seq,
            sheet,
        }
    }
}

#[derive(Clone)]
enum Kind {
    Sheet(grid::Chart),
    Notebook(notebook::Cell),
    Html,
    InlineHtml,
    Chart,
    Data(data::Format),
    Api,
    Markdown,
    Mail,
    Mermaid,
    Svg,
    Image,
}

type Build = Job<Result<(Kind, Value)>>;

#[derive(Default)]
pub(super) struct Render {
    job: Option<(Revision, Build)>,
    comparison: Option<Job<Result<Value>>>,
    debounce: Option<(Revision, Instant)>,
    pub(super) refresh: bool,
}

impl Render {
    pub(super) fn new() -> Self {
        Self {
            refresh: true,
            ..Self::default()
        }
    }
}

impl Kind {
    fn file(path: &std::path::Path) -> Option<Self> {
        Some(
            match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
                "html" | "htm" => Self::Html,
                "eml" => Self::Mail,
                "json"
                    if path
                        .file_stem()?
                        .to_str()?
                        .rsplit('.')
                        .next()
                        .is_some_and(|stem| {
                            stem.eq_ignore_ascii_case("chart")
                                || stem.eq_ignore_ascii_case("echarts")
                        }) =>
                {
                    Self::Chart
                }
                "json" => Self::Data(data::Format::Json),
                "jsonc" => Self::Data(data::Format::Comments),
                "jsonl" | "ndjson" => Self::Data(data::Format::Lines),
                "yaml" | "yml" | "openapi" => Self::Api,
                "md" | "markdown" | "mdown" | "mdx" => Self::Markdown,
                "mmd" | "mermaid" => Self::Mermaid,
                "svg" => Self::Svg,
                "gif" | "png" | "apng" | "webp" | "jpeg" | "jpg" | "bmp" | "avif" => Self::Image,
                _ => return None,
            },
        )
    }
}

impl App {
    pub(in crate::app) fn interactive_file(&mut self) {
        if self.editor.sheet.is_some() {
            return self.choose_sheet_chart();
        }
        if self.is_notebook_view() {
            return self.interactive_cell();
        }
        let visual = self.editor.navigator_visual.is_some();
        let Some(path) = self
            .editor
            .path
            .as_ref()
            .filter(|_| !self.editor.scratch || visual)
        else {
            self.status = "Open a file before starting an interactive preview".into();
            return;
        };
        match Kind::file(path) {
            Some(Kind::Image | Kind::Mail | Kind::Data(data::Format::Comments | data::Format::Lines)) => {
                self.approve_preview(self.editor.tab_id, self.editor.edit_seq, path.clone(), None)
            }
            Some(_) => {
                self.confirm_document(None, format!("Trust {} and its updates?", filename(path)))
            }
            None => {
                self.status =
                    "Open JSON, Markdown, Mermaid, HTML, email, OpenAPI, ECharts, SVG, an image or a notebook to preview"
                        .into()
            }
        }
    }

    pub(in crate::app) fn interactive_cell(&mut self) {
        let Some(md) = self.editor.markdown_preview.as_ref().filter(|m| m.notebook) else {
            self.status = "Select a cell in a Jupyter notebook first".into();
            return;
        };
        let idx = md.notebook_selected;
        self.confirm_document(
            Some(idx),
            format!("Trust output from cell {} and its reruns?", idx + 1),
        );
    }

    fn confirm_document(&mut self, cell: Option<usize>, title: String) {
        let Some(path) = self.editor.path.clone() else {
            self.status = "Open a source file first".into();
            return;
        };
        self.open_input_prompt(
            InputPrompt::confirm(
                InputPurpose::TrustPreview {
                    tab_id: self.editor.tab_id,
                    revision: self.editor.edit_seq,
                    path,
                    cell,
                },
                title,
                "Enter to trust and preview · Esc to cancel",
            )
            .with_details(vec![
                "This content can run JavaScript and make network requests.".into(),
                if cell.is_some() {
                    "Updates run until you close the preview or its source.".into()
                } else if self.editor.scratch {
                    "Review the source first. Esc keeps the code without running it.".into()
                } else {
                    "Updates can include scripts, CSS and images in this folder.".into()
                },
            ]),
        );
    }

    pub(in crate::app) fn approve_preview(
        &mut self,
        tab_id: u64,
        revision: u64,
        path: PathBuf,
        cell: Option<usize>,
    ) {
        let current = self
            .editor
            .markdown_preview
            .as_ref()
            .filter(|m| m.notebook)
            .map(|m| m.notebook_selected);
        if self.editor.tab_id != tab_id
            || self.editor.edit_seq != revision
            || self.editor.path.as_ref() != Some(&path)
            || current != cell
        {
            self.status = "Source changed. Review it and open the preview again".into();
            return;
        }
        let (kind, title) = match cell {
            Some(idx) => (
                Kind::Notebook(notebook::Cell::Index(idx)),
                format!("Cell {} · {}", idx + 1, filename(&path)),
            ),
            None => {
                let Some(kind) = Kind::file(&path) else {
                    return;
                };
                let kind = if self.editor.scratch && matches!(kind, Kind::Html) {
                    Kind::InlineHtml
                } else {
                    kind
                };
                (kind, format!("Preview · {}", filename(&path)))
            }
        };
        self.preview_document(path, title, kind);
    }

    fn preview_document(&mut self, path: PathBuf, title: String, kind: Kind) {
        self.open_web_view(Source::Document(Box::new(Document {
            title,
            spec: None,
            source: Some(Binding::Tab(Buffer {
                tab_id: self.editor.tab_id,
                path,
                revision: Revision::of(&self.editor),
                kind,
            })),
        })));
        self.poll_documents();
    }

    pub(super) fn poll_documents(&mut self) -> bool {
        let mut changed = false;
        for p in &mut self.web_previews {
            let Source::Document(doc) = &mut p.source else {
                continue;
            };
            if p.panel.is_some() {
                continue;
            }
            let Some(binding) = &mut doc.source else {
                if std::mem::take(&mut p.render.refresh) {
                    p.open_spec();
                    changed = true;
                }
                continue;
            };
            let result = match binding {
                Binding::Compare(target) => p.render.poll_compare(target),
                Binding::Tab(buffer) => {
                    let tab = self
                        .editor_layout
                        .all_groups(&self.editor)
                        .flat_map(|g| g.iter_tabs())
                        .find(|t| {
                            t.tab_id == buffer.tab_id && t.path.as_ref() == Some(&buffer.path)
                        });
                    let Some(tab) = tab else {
                        doc.source = None;
                        p.render = Render::default();
                        continue;
                    };
                    p.render.poll(buffer, tab)
                }
            };
            match result {
                Ok(Some(spec)) => {
                    doc.spec = Some(Arc::new(spec));
                    p.open_spec();
                    changed = true;
                }
                Ok(None) => {}
                Err(e) => {
                    self.status = format!("Preview · {e}");
                    // An invalid initial selection must never transfer trust to a
                    // new occupant of the same index on the next edit.
                    let data = matches!(
                        binding,
                        Binding::Compare(_)
                            | Binding::Tab(Buffer {
                                kind: Kind::Sheet(_) | Kind::Data(_),
                                ..
                            })
                    );
                    if doc.spec.is_none()
                        && matches!(
                            binding,
                            Binding::Tab(Buffer {
                                kind: Kind::Notebook(_),
                                ..
                            })
                        )
                    {
                        doc.source = None;
                    }
                    // Superseded measurements and response values can be
                    // misleading. Clear them even on a temporary syntax error.
                    if doc.spec.is_none() || data {
                        let message = escape(&e.to_string());
                        let html = format!(
                            r#"<!doctype html><meta charset="utf-8"><style>body{{font:16px system-ui;background:white;color:#743520;padding:1em}}</style><p>{message}</p>"#
                        );
                        doc.spec = Some(Arc::new(json!({"html":html})));
                        p.open_spec();
                    }
                    changed = true;
                }
            }
        }
        changed
    }
}

fn filename(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect()
}

impl Render {
    fn poll(&mut self, source: &mut Buffer, editor: &Editor) -> Result<Option<Value>> {
        let revision = Revision::of(editor);
        if let Some((seq, job)) = self.job.as_ref() {
            let built = match job.poll() {
                Poll::Pending => return Ok(None),
                Poll::Done(result) => result,
                Poll::Died => Err(anyhow::anyhow!("Could not render document")),
            };
            let fresh = *seq == revision;
            self.job = None;
            let (kind, spec) = built?;
            source.kind = kind;
            if fresh {
                return Ok(Some(spec));
            }
        }
        if !self.refresh {
            if revision == source.revision {
                return Ok(None);
            }
            match self.debounce {
                Some((seq, since))
                    if seq == revision && since.elapsed() >= Duration::from_millis(180) => {}
                Some((seq, _)) if seq == revision => return Ok(None),
                _ => {
                    self.debounce = Some((revision, Instant::now()));
                    return Ok(None);
                }
            }
        }
        self.refresh = false;
        self.debounce = None;
        source.revision = revision;
        if let Kind::Sheet(chart) = source.kind {
            let snapshot = chart.capture(editor)?;
            self.job = Some((
                revision,
                Job::spawn("chart sheet", Start::Now, move || {
                    Ok((Kind::Sheet(chart), snapshot.render(chart)?))
                })?,
            ));
            return Ok(None);
        }
        let mut remaining = MAX_SOURCE;
        for line in &editor.lines {
            remaining = remaining
                .checked_sub(line.len() + 1)
                .context("Interactive documents are limited to 8 MiB")?;
        }
        let text = editor.lines.join("\n");
        let mut kind = source.kind.clone();
        let path = source.path.clone();
        let original_svg = matches!(kind, Kind::Svg) && editor.image.is_some();
        self.job = Some((
            revision,
            Job::spawn("render document", Start::Now, move || {
                let spec = match &mut kind {
                    Kind::Sheet(_) => unreachable!("captured from the grid above"),
                    Kind::Notebook(cell) => notebook::output(&text, cell)?,
                    Kind::Markdown => markdown::page(&path, &text, false),
                    Kind::Mermaid => markdown::page(&path, &text, true),
                    Kind::Api => api::page(&text)?,
                    Kind::Data(format) => data::page(&text, *format)?,
                    Kind::Chart => json!({"chart":crate::view_ipc::chart_option(text.as_bytes())?}),
                    Kind::Mail => mail::page(&text)?,
                    // Generated HTML never gets a workspace folder to embed from.
                    Kind::InlineHtml => json!({"html":text}),
                    Kind::Html => json!({"html":assets::embed(&path,&text)}),
                    Kind::Svg => {
                        // The static viewer stores a raster, not the original
                        // markup. A text tab may have unsaved edits instead.
                        let svg = if original_svg {
                            assets::read_text(&path)?
                        } else {
                            text
                        };
                        json!({"svg":svg})
                    }
                    Kind::Image => {
                        ensure!(path.is_absolute() && path.is_file(), "Image not found");
                        json!({"image":path.to_str().context("Image path needs UTF-8")?})
                    }
                };
                Ok((kind, spec))
            })?,
        ));
        Ok(None)
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Only the two compiled resources may run on a data viewer. Hash the exact
/// bytes embedded in the page, excluding the untrusted data block.
fn viewer_policy(style: &'static str, controls: &'static str) -> String {
    use base64::Engine as _;
    use ring::digest::{SHA256, digest};
    let hash = |text: &str| {
        base64::engine::general_purpose::STANDARD.encode(digest(&SHA256, text.as_bytes()).as_ref())
    };
    format!(
        "default-src 'none'; script-src 'sha256-{}'; style-src 'sha256-{}'; base-uri 'none'; form-action 'none'",
        hash(controls),
        hash(style)
    )
}

fn script_value(value: &Value) -> String {
    value.to_string().replace('<', r"\u003c")
}

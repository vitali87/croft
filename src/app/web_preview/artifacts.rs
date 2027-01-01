//! Generated source stays inert until the reader chooses a block, reviews
//! its own scratch buffer and explicitly trusts that buffer and its edits.
use super::*;
use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_REPLY: usize = 1024 * 1024;
const MAX_EXCERPT: usize = 64 * 1024;
const MAX_BLOCKS: usize = 8;
const REQUESTS: [(&str, &str, &str); 3] = [
    (
        "mermaid",
        "Architecture diagram",
        "Draw the components and dependencies in this code as a Mermaid flowchart.",
    ),
    (
        "echarts",
        "Benchmark comparison",
        "Compare the supplied benchmark values as an ECharts JSON option with units, named series and tooltips. Do not invent measurements.",
    ),
    (
        "html",
        "Interactive explanation",
        "Explain the selected material with a self-contained interactive HTML example and inline CSS and JavaScript.",
    ),
];

#[derive(Default)]
pub(in crate::app) struct Visualizations {
    reply: Vec<Artifact>,
    local: Vec<Artifact>,
}

struct Artifact {
    id: u64,
    label: &'static str,
    suffix: &'static str,
    source: String,
}

impl Visualizations {
    fn clear(&mut self) {
        self.reply.clear();
        self.local.clear();
    }

    pub(in crate::app) fn receive(&mut self, text: &str) -> bool {
        let blocks = artifacts(text);
        if blocks.is_empty() {
            return false;
        }
        self.reply = blocks;
        true
    }
}

fn artifacts(text: &str) -> Vec<Artifact> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if text.len() > MAX_REPLY {
        return Vec::new();
    }
    Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, span)| {
            let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = event else {
                return None;
            };
            let (label, suffix) = match info
                .split_whitespace()
                .next()?
                .to_ascii_lowercase()
                .as_str()
            {
                "html" => ("HTML", "html"),
                "mermaid" => ("Mermaid", "mmd"),
                "echarts" => ("ECharts", "echarts.json"),
                _ => return None,
            };
            // Markdown accepts EOF as an implicit closing fence. An incomplete
            // answer must not become an executable artifact.
            let (start, rest) = text[span].trim().split_once('\n')?;
            let delimiter = start.chars().next()?;
            let width = start.chars().take_while(|c| *c == delimiter).count();
            let (body, end) = rest.rsplit_once('\n')?;
            let end = end.trim();
            if width < 3
                || end.len() < width
                || !end.chars().all(|c| c == delimiter)
                || body.trim().is_empty()
            {
                return None;
            }
            Some(Artifact {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                label,
                suffix,
                source: body.to_owned(),
            })
        })
        .take(MAX_BLOCKS)
        .collect()
}

impl App {
    pub(in crate::app) fn clear_navigator_visuals(&mut self) {
        self.pair.visuals.clear();
        // Unsent excerpts must never reach a replacement provider.
        if self
            .input_prompt
            .as_ref()
            .is_some_and(|p| matches!(p.purpose, InputPurpose::NavigatorVisualization { .. }))
        {
            self.close_input_prompt();
        }
        if self
            .list_picker
            .as_ref()
            .is_some_and(|p| matches!(p.purpose, ListPurpose::NavigatorVisualizations))
        {
            self.close_list_picker();
        }
    }

    pub(in crate::app) fn visualize_navigator(&mut self) {
        let blocks = if self.editor.selection_rows().is_some() {
            artifacts(&self.editor.selection_text())
        } else if self
            .editor
            .path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "md" | "markdown" | "mdown" | "mdx"
                )
            })
            && self.editor.lines.iter().map(|l| l.len() + 1).sum::<usize>() <= MAX_REPLY
        {
            artifacts(&self.editor.lines.join("\n"))
        } else {
            Vec::new()
        };
        let gallery = &mut self.pair.visuals;
        gallery.local = blocks;
        let mut rows = Vec::new();
        for (origin, items) in [
            ("Navigator reply", &gallery.reply),
            ("Editor", &gallery.local),
        ] {
            for (index, block) in items.iter().enumerate() {
                rows.push(ListRow {
                    id: block.id.to_string(),
                    label: format!("Review {} · {origin} · {}", block.label, index + 1),
                });
            }
        }
        if self.pair.host.is_some() {
            rows.extend(REQUESTS.iter().map(|(format, name, _)| ListRow {
                id: (*format).to_string(),
                label: format!("Ask Navigator · {name}"),
            }));
        }
        if rows.is_empty() {
            self.status = "Run croft pair or select a fenced HTML, Mermaid or ECharts block".into();
            return;
        }
        self.open_list_picker(
            ListPicker::new(
                ListPurpose::NavigatorVisualizations,
                "Navigator · Visualize",
                rows,
            ),
            "No visualizations",
        );
    }

    pub(in crate::app) fn choose_visualization(&mut self, id: &str) {
        if let Some(&(language, name, task)) = REQUESTS.iter().find(|(format, _, _)| *format == id)
        {
            let selected = self.editor.selection_rows().is_some();
            let source = if selected {
                self.editor.selection_text()
            } else if self.editor.lines.iter().map(|l| l.len() + 1).sum::<usize>()
                <= MAX_EXCERPT + 1
            {
                self.editor.lines.join("\n")
            } else {
                self.status = "Select up to 64 KiB to visualize".into();
                return;
            };
            if source.trim().is_empty() || source.len() > MAX_EXCERPT {
                self.status = "Select up to 64 KiB of text to visualize".into();
                return;
            }
            let scope = if selected {
                "selection"
            } else {
                "entire buffer"
            };
            self.open_input_prompt(
                InputPrompt::new(
                    InputPurpose::NavigatorVisualization {
                        language,
                        tab_id: self.editor.tab_id,
                        revision: self.editor.edit_seq,
                        excerpt: source.into(),
                    },
                    format!("{name} · send {scope} to Navigator"),
                    "Describe the visual",
                )
                .with_value(task.to_owned())
                .with_hint("Enter sends a read-only request · Esc cancels"),
            );
            return;
        }
        let gallery = &self.pair.visuals;
        let Some(block) = id.parse::<u64>().ok().and_then(|key| {
            gallery
                .reply
                .iter()
                .chain(&gallery.local)
                .find(|v| v.id == key)
        }) else {
            self.status = "The visualization changed. Choose it again".into();
            return;
        };
        let existing =
            self.web_tab_position(|tab| tab.scratch && tab.navigator_visual == Some(block.id));
        if let Some((group, at)) = existing {
            self.select_web_tab(group, at);
        } else {
            // open_text_buffer replaces a tab with a matching label. Even
            // an unrelated unsaved file may already use this display name.
            let label = |suffix: &str| {
                self.scratch_buffer_path(&format!(
                    "Visualization-{}{suffix}.{}",
                    block.id, block.suffix
                ))
            };
            let mut path = label("");
            let mut n = 1;
            while self.editor.find_any_tab_with_path(&path).is_some() {
                n += 1;
                path = label(&format!("-{n}"));
            }
            if let Err(e) = self.editor.open_text_buffer(&path, &block.source) {
                self.status = format!("Cannot show the visualization source · {e}");
                return;
            }
            self.editor.navigator_visual = Some(block.id);
        }
        self.focus_pane(Pane::Editor);
        self.interactive_file();
    }

    pub(in crate::app) fn submit_visualization(
        &mut self,
        language: &str,
        tab: u64,
        revision: u64,
        excerpt: &str,
        task: &str,
    ) {
        if self.editor.tab_id != tab || self.editor.edit_seq != revision {
            self.close_input_prompt();
            self.status = "Source changed. Choose the text to visualize again".into();
            return;
        }
        let Some(host) = &self.pair.host else {
            self.status = "Navigator is not active".into();
            return;
        };
        match host.send_visualization(language, task, excerpt) {
            Ok(()) => {
                self.close_input_prompt();
                self.pair.turn_origin = None;
                self.pair.thinking.clear();
                self.status = "Navigator is preparing a visualization".into();
            }
            Err(e) => self.status = format!("Cannot ask Navigator · {e}"),
        }
    }
}

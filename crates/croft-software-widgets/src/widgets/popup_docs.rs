//! Small, inert Markdown documents supplied by a language server (#1027).
//! A popup has no preview controls. A link shows its label, images show
//! their alt text and code is highlighted without looking up interpreters.

use crate::highlight::{self, LangKind, LangRegistry};
use crate::theme::{Theme, tones};
use lsp_types::{MarkupContent, MarkupKind};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

#[derive(Clone, Debug)]
pub(super) enum Row {
    Body(Line<'static>),
    Rule,
}

impl Row {
    /// Rules are sized after placement. They never set the natural width.
    pub(super) fn line(&self, theme: Theme, width: u16) -> Line<'static> {
        match self {
            Self::Body(line) => line.clone(),
            Self::Rule => {
                let rim = tones(theme).map_or_else(|| theme.ui(Color::DarkGray), |t| t.rim());
                Line::styled(
                    "─".repeat(width.saturating_sub(1).max(1) as usize),
                    Style::default().fg(rim),
                )
            }
        }
    }
}

pub(super) fn parse(doc: &MarkupContent, theme: Theme, fallback: Option<LangKind>) -> Vec<Row> {
    let prose = tones(theme).map_or_else(
        || theme.ui(Color::Rgb(0xb0, 0xb8, 0xc8)),
        super::hover_popup::prose_ink,
    );
    let base = Style::default().fg(prose);
    if doc.kind == MarkupKind::PlainText {
        return doc
            .value
            .trim_end()
            .lines()
            .map(|l| Row::Body(Line::styled(l.to_string(), base)))
            .collect();
    }
    let mut out = Document {
        theme,
        ..Document::default()
    };
    let mut styles = vec![base];
    let mut lists = Vec::new();
    let mut block = None;
    let mut code = String::new();
    for event in Parser::new_ext(&doc.value, Options::ENABLE_STRIKETHROUGH) {
        let style = *styles.last().unwrap();
        match event {
            Event::Start(tag) => {
                styles.push(match tag {
                    Tag::Heading { .. } | Tag::Strong => style.add_modifier(Modifier::BOLD),
                    Tag::Emphasis => style.add_modifier(Modifier::ITALIC),
                    Tag::Strikethrough => style.add_modifier(Modifier::CROSSED_OUT),
                    Tag::Link { .. } => style.fg(theme.accent()).add_modifier(Modifier::UNDERLINED),
                    Tag::CodeBlock(kind) => {
                        block = Some(match kind {
                            CodeBlockKind::Fenced(info) if !info.trim().is_empty() => {
                                highlight::lang_for_fence(&info)
                            }
                            _ => fallback,
                        });
                        style
                    }
                    Tag::List(start) => {
                        lists.push(start);
                        style
                    }
                    Tag::Item => {
                        let pad = "  ".repeat(lists.len().saturating_sub(1).min(8));
                        let marker = match lists.last_mut() {
                            Some(Some(n)) => {
                                let s = format!("{n}.");
                                *n = n.saturating_add(1);
                                s
                            }
                            _ => "•".to_string(),
                        };
                        out.text(&format!("{pad}{marker} "), style);
                        style
                    }
                    _ => style,
                });
            }
            Event::End(tag) => {
                styles.pop();
                match tag {
                    TagEnd::CodeBlock => {
                        out.code(&code, block.take().flatten());
                        code.clear();
                    }
                    TagEnd::List(_) => {
                        lists.pop();
                        out.gap = lists.is_empty();
                    }
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item => {
                        out.flush();
                        out.gap = lists.is_empty();
                    }
                    _ => {}
                }
            }
            Event::Text(text) if block.is_some() => code.push_str(&text),
            Event::Text(text) => out.text(&text, style),
            Event::Code(text) => {
                out.text(&text, style.fg(theme.accent()).add_modifier(Modifier::BOLD))
            }
            Event::SoftBreak | Event::HardBreak => out.flush(),
            Event::Rule => out.rule(),
            Event::InlineHtml(html) | Event::Html(html) => {
                if matches!(&*html, "<br>" | "<br/>" | "<br />") {
                    out.flush();
                } else {
                    // Generic types such as Vec<T> can be parsed as HTML.
                    for line in html.lines() {
                        out.text(line, style);
                    }
                    if html.ends_with('\n') {
                        out.flush();
                    }
                }
            }
            _ => {}
        }
    }
    out.flush();
    out.rows
}

#[derive(Default)]
struct Document {
    theme: Theme,
    rows: Vec<Row>,
    spans: Vec<Span<'static>>,
    gap: bool,
    header: bool,
    registry: Option<LangRegistry>,
    highlighted: usize,
}

impl Document {
    fn flush(&mut self) {
        if !self.spans.is_empty() {
            self.rows
                .push(Row::Body(Line::from(std::mem::take(&mut self.spans))));
        }
    }

    fn rule(&mut self) {
        self.flush();
        if !matches!(self.rows.last(), Some(Row::Rule)) {
            self.rows.push(Row::Rule);
        }
        self.gap = false;
        self.header = false;
    }

    fn gap(&mut self) {
        if self.gap && matches!(self.rows.last(), Some(Row::Body(_))) {
            self.rows.push(Row::Body(Line::default()));
        }
        self.gap = false;
    }

    fn text(&mut self, text: &str, style: Style) {
        if self.header {
            self.rule();
        }
        self.gap();
        self.spans.push(Span::styled(text.to_string(), style));
    }

    fn code(&mut self, code: &str, lang: Option<LangKind>) {
        self.flush();
        if self.header
            && let [Row::Body(first)] = self.rows.as_mut_slice()
            && super::hover_popup::is_path_line(&first.to_string())
            && let Some(t) = tones(self.theme)
        {
            *first = Line::styled(first.to_string(), Style::default().fg(t.muted()));
        }
        self.header |= self.rows.is_empty();
        self.gap();
        let fg = tones(self.theme)
            .map_or_else(|| self.theme.ui(Color::Rgb(0xd0, 0xd6, 0xe0)), |t| t.text());
        // A server can return a whole source file. Keep the synchronous
        // grammar work bounded even in a very long hover.
        self.highlighted = self.highlighted.saturating_add(code.len());
        let spans = if let Some(kind) = lang
            && self.highlighted <= 16 * 1024
        {
            let starts = highlight::compute_line_starts(code.as_bytes());
            highlight::highlight_text(
                self.registry.get_or_insert_with(LangRegistry::new),
                kind,
                code.as_bytes(),
                &starts,
            )
        } else {
            Vec::new()
        };
        for (i, line) in code.lines().enumerate() {
            let ranges = spans.get(i).map_or(&[][..], Vec::as_slice);
            self.rows
                .push(Row::Body(Line::from(crate::markdown::code_line_spans(
                    line, ranges, fg,
                ))));
        }
        self.gap = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(kind: MarkupKind, input: &str) -> Vec<String> {
        let theme = Theme::default();
        parse(
            &MarkupContent {
                kind,
                value: input.to_string(),
            },
            theme,
            None,
        )
        .iter()
        .map(|r| r.line(theme, 9).to_string())
        .collect()
    }

    /// The protocol's format is authoritative, including literal backticks
    /// in plain docs and explicit rules in Markdown.
    #[test]
    fn markdown_controls_are_local_to_their_document() {
        let text = "```rust\nfn new()\n```\n\n---\n\nSee [this](command:run) for `\\.js` and \\.js";
        assert_eq!(
            lines(MarkupKind::Markdown, text),
            ["fn new()", "────────", "See this for \\.js and .js"]
        );
        assert_eq!(
            lines(MarkupKind::PlainText, text),
            text.lines().collect::<Vec<_>>()
        );
        assert_eq!(
            lines(MarkupKind::Markdown, "A.\n\n\n\n~~~py\nx = 1\n~~~\n\n"),
            ["A.", "", "x = 1"]
        );
        assert_eq!(
            lines(MarkupKind::Markdown, "- **first**\n- *second*\n\nEnd."),
            ["• first", "• second", "", "End."]
        );
        assert!(lines(MarkupKind::Markdown, "").is_empty());
    }
}

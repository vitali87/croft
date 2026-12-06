//! Painting the SARIF viewer tab: a header, the tab strip with level chips
//! and the filter box, the grouped result list beside a details pane, and a
//! key hint row. Frame truth for the list is written back into the view so
//! mouse clicks hit the rows the user sees.

use super::semantics::{BaselineState, Level, SuppressionState};
use super::view::{DetailTab, Row, SarifView, Tab};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use std::path::Path;

/// VS Code's `problemsErrorIcon` / `WarningIcon` / `InfoIcon` foregrounds.
pub fn level_color(level: Level) -> Color {
    match level {
        Level::Error => Color::Rgb(0xf1, 0x4c, 0x4c),
        Level::Warning => Color::Rgb(0xcc, 0xa7, 0x00),
        Level::Note => Color::Rgb(0x37, 0x94, 0xff),
        Level::None => Color::Rgb(0x8b, 0x94, 0x9e),
    }
}

pub fn level_glyph(level: Level) -> &'static str {
    match level {
        Level::Error => "●",
        Level::Warning => "▲",
        Level::Note => "◆",
        Level::None => "○",
    }
}

pub(crate) fn baseline_label(b: BaselineState) -> &'static str {
    match b {
        BaselineState::New => "new",
        BaselineState::Unchanged => "unchanged",
        BaselineState::Updated => "updated",
        BaselineState::Absent => "absent",
        BaselineState::Unspecified => "no baseline",
    }
}

pub(crate) fn suppression_label(s: SuppressionState) -> &'static str {
    match s {
        SuppressionState::Unknown | SuppressionState::NotSuppressed => "not suppressed",
        SuppressionState::UnderReview => "suppression under review",
        SuppressionState::Suppressed => "suppressed",
    }
}

pub fn render(
    view: &mut SarifView,
    path: Option<&Path>,
    inner: Rect,
    buf: &mut Buffer,
    bg: Color,
    theme: crate::theme::Theme,
) {
    let bg_style = Style::default().bg(bg);
    for y in inner.y..inner.y + inner.height {
        for x in inner.x..inner.x + inner.width {
            buf[(x, y)].set_style(bg_style);
            buf[(x, y)].set_symbol(" ");
        }
    }
    view.rows_top = 0;
    view.rows_visible = 0;
    view.list_width = 0;
    view.details_visible = false;
    view.details_rows_visible = 0;
    if inner.height < 5 || inner.width < 30 {
        return;
    }
    let w = inner.width as usize;
    let text = Style::default().fg(theme.ui(Color::Gray)).bg(bg);
    let dim = Style::default().fg(Color::DarkGray).bg(bg);

    // Header.
    let name = path
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("(sarif)"));
    let n = view.entries.len();
    let tools = view.tools().join(", ");
    let header = format!(
        " {name} · {} · {n} result{} ",
        if tools.is_empty() { "SARIF" } else { &tools },
        if n == 1 { "" } else { "s" }
    );
    buf.set_stringn(
        inner.x,
        inner.y,
        &header,
        w,
        Style::default()
            .fg(Color::White)
            .bg(theme.ui(Color::Rgb(0x09, 0x4d, 0x77)))
            .add_modifier(Modifier::BOLD),
    );

    // Tab strip, level chips, filter box.
    let bar_y = inner.y + 1;
    let mut x = inner.x + 1;
    for (tab, label) in [
        (Tab::Locations, "Locations"),
        (Tab::Rules, "Rules"),
        (Tab::Logs, "Logs"),
        (Tab::Run, "Run"),
    ] {
        let style = if view.tab == tab {
            Style::default()
                .fg(theme.accent_contrast_fg())
                .bg(theme.accent())
                .add_modifier(Modifier::BOLD)
        } else {
            text
        };
        let cell = format!(" {label} ");
        if (x - inner.x) as usize + cell.chars().count() >= w {
            break;
        }
        buf.set_stringn(x, bar_y, &cell, w, style);
        x += cell.chars().count() as u16 + 1;
    }
    x += 1;
    for (level, count) in view.level_counts() {
        let hidden = view.filters.hidden_levels.contains(&level);
        let chip = format!("{} {count} ", level_glyph(level));
        if (x - inner.x) as usize + chip.chars().count() >= w {
            break;
        }
        let style = if hidden {
            dim.add_modifier(Modifier::CROSSED_OUT)
        } else {
            Style::default().fg(level_color(level)).bg(bg)
        };
        buf.set_stringn(x, bar_y, &chip, w, style);
        x += chip.chars().count() as u16 + 1;
    }
    let absent = view.absent_count();
    if absent > 0 {
        let chip = format!("· {absent} absent ");
        if (x - inner.x) as usize + chip.chars().count() < w {
            buf.set_stringn(x, bar_y, &chip, w, dim);
            x += chip.chars().count() as u16;
        }
    }
    let filter = if view.editing_query {
        let at = crate::line_edit::byte_of(&view.query_text, view.query_caret());
        format!("/ {}▏{}", &view.query_text[..at], &view.query_text[at..])
    } else if view.query_text.is_empty() {
        String::from("/ filter")
    } else {
        format!("/ {}", view.query_text)
    };
    let used = (x - inner.x) as usize;
    if used + 4 < w {
        let style = if view.editing_query || !view.query_text.is_empty() {
            text.add_modifier(Modifier::BOLD)
        } else {
            dim
        };
        buf.set_stringn(x + 1, bar_y, &filter, w - used - 1, style);
    }

    // Body: list, with details beside it when wide enough, or stacked below on
    // narrower viewports when height allows (#1093).
    enum DetailPane {
        Side { divider_x: u16, x: u16, w: usize },
        Below { divider_y: u16, y: u16, h: u16 },
        Hidden,
    }
    let body_top = inner.y + 2;
    let body_h = inner.height - 3;
    let (list_w, list_h, detail_pane) = if view.tab == Tab::Run {
        // Run lists tool/invocation facts with no selectable results; keep the
        // full body height and width so notifications are never clipped.
        (inner.width, body_h, DetailPane::Hidden)
    } else if inner.width >= 90 {
        let lw = inner.width * 58 / 100;
        let divider_x = inner.x + lw;
        let x = divider_x + 2;
        let dw = (inner.x + inner.width).saturating_sub(x) as usize;
        if dw >= 10 && body_h >= 2 {
            (
                lw,
                body_h,
                DetailPane::Side {
                    divider_x,
                    x,
                    w: dw,
                },
            )
        } else {
            (inner.width, body_h, DetailPane::Hidden)
        }
    } else if body_h >= 9 {
        let lh = (body_h - 1) / 2;
        let divider_y = body_top + lh;
        let dh = body_h - lh - 1;
        (
            inner.width,
            lh,
            DetailPane::Below {
                divider_y,
                y: divider_y + 1,
                h: dh,
            },
        )
    } else {
        (inner.width, body_h, DetailPane::Hidden)
    };
    view.rows_top = body_top;
    view.rows_visible = list_h;
    view.list_x = inner.x;
    view.list_width = list_w;
    view.details_visible = !matches!(detail_pane, DetailPane::Hidden);
    view.details_rows_visible = match detail_pane {
        DetailPane::Side { .. } => body_h,
        DetailPane::Below { h, .. } => h,
        DetailPane::Hidden => 0,
    };

    // The Run tab lists facts, not results: nothing to select or click.
    let rows = if view.tab == Tab::Run {
        view.rows_visible = 0;
        Vec::new()
    } else {
        view.rows()
    };
    if !rows.is_empty() {
        view.selected = view.selected.min(rows.len() - 1);
    }
    let visible = list_h as usize;
    if view.selected < view.scroll {
        view.scroll = view.selected;
    } else if view.selected >= view.scroll + visible {
        view.scroll = view.selected + 1 - visible;
    }
    view.scroll = view
        .scroll
        .min(rows.len().saturating_sub(visible.min(rows.len())));

    if view.tab == Tab::Run {
        for (i, line) in view.run_lines().into_iter().take(visible).enumerate() {
            let style = if line.starts_with("  ") {
                text
            } else {
                text.add_modifier(Modifier::BOLD)
            };
            buf.set_stringn(
                inner.x + 1,
                body_top + i as u16,
                &line,
                (list_w as usize).saturating_sub(1),
                style,
            );
        }
    } else if rows.is_empty() {
        let msg = if view.entries.is_empty() {
            " No results in this log."
        } else {
            " No results match the filters · x: clear filters"
        };
        buf.set_stringn(inner.x, body_top, msg, list_w as usize, dim);
    }
    for (r, row) in rows.iter().enumerate().skip(view.scroll).take(visible) {
        let y = body_top + (r - view.scroll) as u16;
        let selected = r == view.selected;
        let sel_style = Style::default()
            .fg(theme.accent_contrast_fg())
            .bg(theme.accent());
        match row {
            Row::Group {
                label,
                count,
                collapsed,
                ..
            } => {
                let chevron = if *collapsed {
                    crate::icons::CHEVRON_CLOSED
                } else {
                    crate::icons::CHEVRON_OPEN
                };
                let count_s = format!(" {count} ");
                let label_w = (list_w as usize).saturating_sub(count_s.len() + 3);
                let line = format!("{chevron} {label:<label_w$}{count_s}");
                let style = if selected {
                    sel_style.add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(theme.ui(Color::White))
                        .bg(bg)
                        .add_modifier(Modifier::BOLD)
                };
                buf.set_stringn(inner.x, y, &line, list_w as usize, style);
            }
            Row::Item { entry } => {
                let e = &view.entries[*entry];
                let pos = if e.line > 0 {
                    format!("{}:{}", e.line, e.column.max(1))
                } else {
                    String::from("—")
                };
                let base = if selected {
                    sel_style
                } else if e.fixed {
                    dim.add_modifier(Modifier::CROSSED_OUT)
                } else {
                    text
                };
                buf.set_stringn(inner.x, y, "   ", list_w as usize, base);
                let glyph_style = if selected {
                    sel_style
                } else {
                    Style::default().fg(level_color(e.level)).bg(bg)
                };
                buf.set_stringn(inner.x + 2, y, level_glyph(e.level), 1, glyph_style);
                let mut cells = String::new();
                for col in &view.columns {
                    let w = col.width();
                    let cell: String = col.cell(e).chars().take(w).collect();
                    cells.push_str(&format!("{cell:<w$} "));
                }
                let lead = format!(" {pos:<8} {cells}");
                let rest = format!("{lead}{}", e.message);
                let rest_w = (list_w as usize).saturating_sub(3);
                let padded = format!("{rest:<rest_w$}");
                buf.set_stringn(inner.x + 3, y, &padded, rest_w, base);
                // The filter's words, marked where the message shows them.
                if !view.query_text.is_empty() {
                    use unicode_width::UnicodeWidthStr;
                    let q = super::view::parse_query(&view.query_text);
                    let lead_w = lead.width();
                    for (a, b) in super::view::highlight_ranges(&q, &e.message) {
                        let x0 = lead_w + e.message[..a].width();
                        let x1 = (lead_w + e.message[..b].width()).min(rest_w);
                        for x in x0..x1 {
                            if let Some(cell) = buf.cell_mut((inner.x + 3 + x as u16, y)) {
                                cell.set_style(
                                    Style::default()
                                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    match detail_pane {
        DetailPane::Side { divider_x, x, w } => {
            for y in body_top..body_top + body_h {
                buf.set_stringn(divider_x, y, "│", 1, dim);
            }
            render_details(view, x, body_top, w, body_h, buf, text, dim, bg, theme);
        }
        DetailPane::Below { divider_y, y, h } => {
            buf.set_stringn(inner.x, divider_y, "─".repeat(w), w, dim);
            render_details(
                view,
                inner.x + 1,
                y,
                w.saturating_sub(2),
                h,
                buf,
                text,
                dim,
                bg,
                theme,
            );
        }
        DetailPane::Hidden => {}
    }

    let hint = if view.editing_query {
        " type to filter · terms AND · a|b OR · -x exclude · rule: file: level: tag: tool: msg: cwe: · Enter done · Esc clear "
    } else if view.details_visible {
        " ↑↓ move · Enter open · Space preview · / filter · Tab view · f fix · o add log · b baseline · E export · X dismiss alert · s sort · C columns · 1-4 levels · u suppressed · a absent · K non-problems · W close added logs · x clear · ←→ fold · d/D details tab · [ ] scroll details · n/N next/prev step · L follow link "
    } else {
        " ↑↓ move · Enter open · / filter · Tab view · f fix · o add log · b baseline · E export · X dismiss alert · s sort · C columns · 1-4 levels · u suppressed · a absent · K non-problems · W close added logs · x clear · ←→ fold · n/N next/prev step · L follow link "
    };
    buf.set_stringn(
        inner.x,
        inner.y + inner.height - 1,
        format!("{hint:<w$}"),
        w,
        Style::default()
            .fg(theme.ui(Color::Gray))
            .bg(theme.ui(Color::Rgb(0x07, 0x33, 0x55))),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_details(
    view: &mut SarifView,
    x: u16,
    top: u16,
    w: usize,
    h: u16,
    buf: &mut Buffer,
    text: Style,
    dim: Style,
    bg: Color,
    theme: crate::theme::Theme,
) {
    if w < 10 || h < 2 {
        return;
    }
    if let Some(p) = view.current_preview().cloned() {
        render_preview(&p, x, top, w, h, buf, text, dim, theme);
        return;
    }
    let tab = view.detail_tab;
    let cursor = view.nav_cursor;
    let raw = if tab == DetailTab::Raw {
        view.raw().map(str::to_string)
    } else {
        None
    };
    let fix_lines = if tab == DetailTab::Fix {
        view.fix_preview()
    } else {
        Vec::new()
    };
    let Some(d) = view.details() else {
        buf.set_stringn(x, top, "Select a result to see its details.", w, dim);
        return;
    };
    let steps: usize = d.threads.iter().map(|t| t.steps.len()).sum();
    let frames: usize = d.stacks.iter().map(|s| s.frames.len()).sum();
    // Tab strip.
    let mut tx = x;
    for t in [
        DetailTab::Info,
        DetailTab::Steps,
        DetailTab::Stacks,
        DetailTab::Raw,
        DetailTab::Fix,
    ] {
        let label = match t {
            DetailTab::Steps => format!(" Steps {steps} "),
            DetailTab::Stacks => format!(" Stacks {frames} "),
            other => format!(" {} ", other.label()),
        };
        let style = if t == tab {
            Style::default()
                .fg(theme.accent_contrast_fg())
                .bg(theme.accent())
                .add_modifier(Modifier::BOLD)
        } else {
            text
        };
        if (tx - x) as usize + label.chars().count() > w {
            break;
        }
        buf.set_stringn(tx, top, &label, w, style);
        tx += label.chars().count() as u16 + 1;
    }
    let at = |l: &super::details::LocRef| -> String {
        if l.line > 0 {
            format!("{}:{}:{}", l.label, l.line, l.column.max(1))
        } else {
            l.label.clone()
        }
    };
    let mut lines: Vec<(String, Style)> = Vec::new();
    let sel = Style::default()
        .fg(theme.accent_contrast_fg())
        .bg(theme.accent());
    match tab {
        DetailTab::Info => {
            let rule = if d.rule_name.is_empty() {
                d.rule_id.clone()
            } else {
                format!("{} · {}", d.rule_id, d.rule_name)
            };
            lines.push((rule, text.add_modifier(Modifier::BOLD)));
            lines.push((
                format!(
                    "{} · {} · {}",
                    d.level.as_str(),
                    baseline_label(d.baseline),
                    suppression_label(d.suppression)
                ),
                Style::default().fg(level_color(d.level)).bg(bg),
            ));
            if let Some(j) = &d.justification {
                lines.push((format!("justification: {j}"), dim));
            }
            lines.push((String::new(), text));
            let message: String = d
                .message
                .iter()
                .map(|s| match s {
                    super::semantics::Segment::Text(t) => t.clone(),
                    super::semantics::Segment::LocationLink { text, .. } => format!("[{text}]"),
                    super::semantics::Segment::UriLink { text, uri } => format!("{text} <{uri}>"),
                })
                .collect();
            match &d.message_markdown {
                Some(md) => push_markdown(&mut lines, md, w, text, dim),
                None => {
                    for l in wrap(&message, w) {
                        lines.push((l, text));
                    }
                }
            }
            lines.push((String::new(), text));
            for l in &d.locations {
                lines.push((format!("at {}", at(l)), text));
            }
            for l in &d.related {
                let id = l.id.map(|i| format!("[{i}] ")).unwrap_or_default();
                let msg = if l.message.is_empty() {
                    String::new()
                } else {
                    format!("  {}", l.message)
                };
                lines.push((format!("↳ {id}{}{msg}", at(l)), text));
            }
            if !d.description.is_empty() {
                lines.push((String::new(), text));
                if d.description_markdown {
                    push_markdown(&mut lines, &d.description, w, dim, dim);
                } else {
                    for l in wrap(&d.description, w) {
                        lines.push((l, dim));
                    }
                }
            }
            if !d.help.is_empty() {
                lines.push((String::new(), text));
                lines.push(("help".to_string(), text.add_modifier(Modifier::BOLD)));
                if d.help_markdown {
                    push_markdown(&mut lines, &d.help, w, text, dim);
                } else {
                    for l in wrap(&d.help, w) {
                        lines.push((l, text));
                    }
                }
            }
            if let Some(u) = &d.help_uri {
                lines.push((u.clone(), dim));
            }
            if !d.taxa.is_empty() {
                lines.push((String::new(), text));
                lines.push(("taxa".to_string(), text.add_modifier(Modifier::BOLD)));
                for t in &d.taxa {
                    for l in wrap(t, w) {
                        lines.push((l, text));
                    }
                }
            }
            if !d.properties.is_empty() || !d.fingerprints.is_empty() {
                lines.push((String::new(), text));
            }
            for (k, val) in d.properties.iter().chain(d.fingerprints.iter()) {
                lines.push((format!("{k} = {val}"), dim));
            }
            if let Some(g) = &d.guid {
                lines.push((format!("guid = {g}"), dim));
            }
            if let Some(r) = d.rank {
                lines.push((format!("rank = {r}"), dim));
            }
            if let Some(n) = d.occurrence_count {
                lines.push((format!("occurrences = {n}"), dim));
            }
        }
        DetailTab::Steps => {
            if d.threads.is_empty() {
                lines.push(("No analysis steps in this result.".to_string(), dim));
            }
            let mut n = 0usize;
            for t in &d.threads {
                let head = if t.message.is_empty() {
                    t.label.clone()
                } else {
                    format!("{} · {}", t.label, t.message)
                };
                lines.push((head, text.add_modifier(Modifier::BOLD)));
                for s in &t.steps {
                    let mark = match s.importance.as_str() {
                        "essential" => "●",
                        "unimportant" => "·",
                        _ => "○",
                    };
                    let loc = s.location.as_ref().map(&at).unwrap_or_default();
                    let state = if s.state.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "  [{}]",
                            s.state
                                .iter()
                                .map(|(k, v)| format!("{k} = {v}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    let line = format!(
                        "{:>3}. {}{mark} {}  {loc}{state}",
                        n + 1,
                        "  ".repeat(s.depth),
                        s.message
                    );
                    let style = if cursor == Some(n) { sel } else { text };
                    if s.location.is_some() {
                        n += 1;
                    }
                    lines.push((line, style));
                }
            }
        }
        DetailTab::Stacks => {
            if d.stacks.is_empty() {
                lines.push(("No stacks in this result.".to_string(), dim));
            }
            let mut n = 0usize;
            for (i, s) in d.stacks.iter().enumerate() {
                let head = if s.message.is_empty() {
                    format!("Stack {}", i + 1)
                } else {
                    s.message.clone()
                };
                lines.push((head, text.add_modifier(Modifier::BOLD)));
                for f in &s.frames {
                    let loc = f.location.as_ref().map(&at).unwrap_or_default();
                    let module = if f.module.is_empty() {
                        String::new()
                    } else {
                        format!("  ({})", f.module)
                    };
                    let style = if cursor == Some(n) { sel } else { text };
                    if f.location.is_some() {
                        n += 1;
                    }
                    lines.push((format!("  {}  {loc}{module}", f.text), style));
                }
            }
        }
        DetailTab::Fix => {
            for l in fix_lines {
                let style = if l.starts_with("+ ") {
                    Style::default().fg(Color::Rgb(0x5d, 0xbb, 0x85)).bg(bg)
                } else if l.starts_with("- ") {
                    Style::default().fg(Color::Rgb(0xf1, 0x4c, 0x4c)).bg(bg)
                } else if l.starts_with("Fix ") {
                    text.add_modifier(Modifier::BOLD)
                } else {
                    text
                };
                lines.push((l, style));
            }
        }
        DetailTab::Raw => match raw {
            Some(json) => {
                for l in json.lines() {
                    lines.push((l.to_string(), text));
                }
            }
            None => lines.push((
                "The result could not be read back from the log.".to_string(),
                dim,
            )),
        },
    }
    let rows = (h - 1) as usize;
    let scroll = view.detail_scroll.min(lines.len().saturating_sub(rows));
    view.detail_scroll = scroll;
    for (i, (line, style)) in lines.into_iter().skip(scroll).take(rows).enumerate() {
        buf.set_stringn(x, top + 1 + i as u16, &line, w, style);
    }
}

/// Markdown laid out for the details pane: headings bold, code dim.
fn push_markdown(lines: &mut Vec<(String, Style)>, md: &str, w: usize, text: Style, dim: Style) {
    use super::md::LineKind;
    for (l, kind) in super::md::lines(md, w) {
        let style = match kind {
            LineKind::Text => text,
            LineKind::Heading => text.add_modifier(Modifier::BOLD),
            LineKind::Code => dim,
        };
        lines.push((l, style));
    }
}

/// Space's source preview (#577): the file, then its numbered lines with
/// the result's line marked.
#[allow(clippy::too_many_arguments)]
fn render_preview(
    p: &super::view::SourcePreview,
    x: u16,
    top: u16,
    w: usize,
    h: u16,
    buf: &mut Buffer,
    text: Style,
    dim: Style,
    theme: crate::theme::Theme,
) {
    buf.set_stringn(
        x,
        top,
        format!("Preview · {} · Space closes", p.title),
        w,
        text.add_modifier(Modifier::BOLD),
    );
    let digits = (p.first + p.lines.len()).to_string().len();
    let mark = Style::default()
        .fg(theme.accent_contrast_fg())
        .bg(theme.accent());
    let rows = (h - 1) as usize;
    // Center the visible slice on `p.target` when the pane is shorter than the
    // cached preview window (e.g. stacked below the list on a narrow viewport).
    let start = if p.lines.len() <= rows || p.target < p.first {
        0
    } else {
        let target_idx = (p.target - p.first).min(p.lines.len() - 1);
        target_idx
            .saturating_sub(rows / 2)
            .min(p.lines.len().saturating_sub(rows))
    };
    for (i, line) in p.lines.iter().skip(start).take(rows).enumerate() {
        let n = p.first + start + i;
        let row = top + 1 + i as u16;
        let style = if n == p.target { mark } else { text };
        let gutter = format!("{n:>digits$} ");
        buf.set_stringn(x, row, &gutter, w, if n == p.target { mark } else { dim });
        let gw = gutter.chars().count();
        if w > gw {
            let body = format!("{:<width$}", line.replace('\t', "    "), width = w - gw);
            buf.set_stringn(x + gw as u16, row, &body, w - gw, style);
        }
    }
}

/// Greedy word wrap to `width` columns; a word longer than a line is split.
pub(crate) fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in s.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let need = line.chars().count() + usize::from(!line.is_empty()) + word.chars().count();
            if need > width && !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            while line.chars().count() > width {
                let head: String = line.chars().take(width).collect();
                let tail: String = line.chars().skip(width).collect();
                out.push(head);
                line = tail;
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_on_words_and_splits_long_ones() {
        assert_eq!(wrap("aa bb cc", 5), vec!["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("one\ntwo", 10), vec!["one", "two"]);
    }
}

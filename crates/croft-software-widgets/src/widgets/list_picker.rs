//! A generic single-choice list picker for Source Control operations that
//! act on one item out of a list git already owns: apply/pop/drop a stash,
//! delete a tag, remove a remote, push to a remote. The user filters by
//! typing, navigates with the arrows, and Enter selects.
//!
//! Distinct from [`crate::widgets::branch_picker`], which adds a
//! "create new branch" affordance. This picker only ever selects an
//! existing row, so it stays a thin list. The App tags it with a
//! [`ListPurpose`] and reads back the chosen row's `id`.

use crate::widgets::picker_colours;
use crate::widgets::picker_query;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};

/// The tag operation for which the user is choosing a remote (#1582).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagAction {
    Push,
    Delete,
}

/// Why the picker is open, so the App dispatches the right git op on Enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListPurpose {
    /// A page's select menu. The row id identifies a TGK choice.
    WebMenu {
        id: u64,
    },
    /// Visualization templates and complete code blocks in the current reply.
    NavigatorVisualizations,
    /// A panel declared in an enabled extension manifest.
    ExtensionWebview,
    /// Chart the same sheet and column the picker described.
    SheetChart {
        tab_id: u64,
        edit_seq: u64,
        sheet: usize,
        row_base: usize,
        revision: u64,
        column: usize,
    },
    /// Components from one user-chosen Storybook index.
    Storybook,
    /// Source Control: Review Pull Request (#365): the open PRs, `id` the
    /// PR's URL, or [`PR_BY_NUMBER`] for the typed-number prompt.
    ReviewPullRequest,
    /// Agents: Review a Changed File (#345): the agent lanes' files, `id`
    /// an index into the App's pending lane picks.
    AgentLaneFile,
    StashApply,
    StashPop,
    StashDrop,
    /// A stash whose changes to open (#1581).
    StashView,
    /// A branch switch local changes blocked (#925): `id` is `stash`
    /// (Stash & Checkout) or `migrate` (Migrate Changes).
    BlockedSwitch,
    RemoveRemote,
    DeleteTag,
    /// A tag on the push remote to delete there (#1582); each row's id is
    /// `<remote>\t<tag>`, a tab being no part of a ref name.
    DeleteRemoteTag,
    TagRemote(TagAction),
    PushToRemote,
    /// LSP Quick Fix: the rows are the code actions at the cursor; the App
    /// reads back the chosen row's `id` as an index into its pending actions.
    CodeAction,
    /// Merge-conflict resolution: the rows are Accept Current / Incoming /
    /// Both for the conflict block at the cursor; `id` names the resolution.
    MergeConflict,
    /// Change Color Presentation (#254): the rows are the server's
    /// alternative spellings of the color at the cursor; `id` is an index
    /// into the App's pending presentation edits.
    ColorPresentation,
    /// Auto-detected project tasks (Tasks: Run Task): the rows are the
    /// commands discovered from the workspace's manifests; `id` is an
    /// index into the App's discovered-task list.
    RunTask,
    /// Debug: Select and Start Debugging — the launch.json configurations and
    /// compounds, plus the synthesized zero-config entry. `id` is `active` for
    /// "Debug active file", `compound:<index>` into the App's discovered
    /// compounds, or a bare index into its discovered-config list. Compounds
    /// carry their own id prefix so the two index spaces cannot collide.
    DebugConfig,
    /// Debug: Add Configuration… (#250), first step: the adapter, `id` a
    /// type from `dap::configs::DRAFT_TYPES`.
    DebugConfigType,
    /// Second step: `id` is `launch` or `attach`.
    DebugConfigRequest,
    /// Debug: Step Into Target (#1543): the calls on the paused line, `id`
    /// the adapter's `targetId`, bound to `inspection` so a stale picker
    /// cannot step a newer stop.
    StepInTarget {
        inspection: u64,
    },
    /// The searchable Settings hub (Preferences: Open Settings). Rows toggle a
    /// boolean setting (`id` = `toggle:<field>`), open a typed setting
    /// (`setting:<key>`), or run a follow-up command
    /// (`id` = `cmd:<command_id>`, e.g. open a JSON file or the theme picker).
    Settings,
    /// A choice in Settings (UI). The row id holds the JSON string, empty for unset.
    SettingChoice,
    /// Preferences: Open Keyboard Shortcuts (#612): one row per command,
    /// `id` = `kb:<command id>`; choosing one records its new chord.
    KeyboardShortcuts,
    /// Profiles: Switch Profile (#618). `id` is `profile:<name>`,
    /// `profile:` for the default, or an action (`new`, `workspace`,
    /// `workspace-clear`).
    Profiles,
    /// Review: Submit Review (#366): the verdict, `id` = `COMMENT`,
    /// `APPROVE` or `REQUEST_CHANGES`.
    ReviewVerdict,
    /// Source Control: Export Comments to Pull Request (#368): a `post` row,
    /// then one row per comment to be posted.
    ExportComments,
    /// Multiplayer session roster (Session: Participants): the rows are the
    /// clients attached to this session's host; `id` is the participant id.
    /// Enter opens the per-participant action picker.
    SessionParticipant,
    /// Action on one participant: `id` is `grant:<id>` / `revoke:<id>` /
    /// `kick:<id>`, applied through the session host's control channel.
    SessionParticipantAction,
    /// Confirm whether `Ctrl+Z` / Undo after a multi-file workspace edit
    /// (Rename Symbol / code action) reverts all affected files or only the
    /// active file (#990). `id` is `all` or `one`.
    WorkspaceUndo(u64),
    /// Confirm whether `Ctrl+Shift+Z` / Redo after a workspace undo reapplies
    /// all affected files or only the active file (#990). `id` is `all` or `one`.
    WorkspaceRedo(u64),
    /// `"processId": "${command:pickProcess}"` (#250): the rows are the
    /// user's processes; `id` is the pid the parked attach launches against.
    AttachProcess,
    /// GitHub code scanning (#577): the rows are the repository's recent
    /// analyses; `id` is the analysis id, opened as a SARIF log.
    CodeScanningAnalysis,
    /// Why a code scanning alert is dismissed: `id` is `<alert>:<reason>`,
    /// the reason an index into `DismissReason::ALL`.
    DismissAlert,
    /// A result set of a CodeQL query run (#578): `id` is its CSV.
    CodeqlResultSet,
    /// What to model a Model Editor endpoint as (#578): `id` is
    /// `<endpoint>:<choice>` or `<endpoint>:remove`.
    CodeqlModel,
    /// The databases checklist of "Run Query on Multiple Databases"
    /// (#578): `id` is a database's index, or `run`.
    CodeqlMultiDb,
    /// Output: Select Channel… (#852): the OUTPUT channels, `id` the
    /// channel's name.
    OutputChannel,
    /// Bookmarks: View Bookmarks: every bookmark in the open files; `id` is
    /// an index into the App's pending bookmark targets.
    Bookmark,
    /// Where to add a CodeQL database from (#578): `id` is an index into
    /// the App's database sources.
    CodeqlDbSource,
    /// The CodeQL database to make the current one (#578): `id` is its
    /// index in the database list.
    CodeqlDatabase,
    /// View: Set Panel Alignment… (#852): `id` is `left`, `center`,
    /// `right` or `justify`.
    PanelAlignment,
    /// View: Set Quick Input Position… (#852): `id` is `top` or `center`.
    QuickInputPosition,
    /// A `pickString` input a launch or task asks for (#1424); `id` the
    /// chosen value.
    LaunchInput,
    /// A language server's `window/showMessageRequest` (#1599): the rows
    /// are its actions, `id` an index into them; Esc answers no action.
    ServerQuestion,
    /// Python: Select Interpreter (#1373): discovered Python environments for
    /// the workspace, plus "Enter interpreter path…" and optional auto reset.
    PythonInterpreter,
    /// Missing ipykernel in a notebook's Python. Switch interpreter or
    /// explicitly install into the environment shown (#1376).
    NotebookSetup,
    /// Notebook: Select Kernel (#1377): the installed kernelspecs, `id`
    /// the kernel's name.
    NotebookKernel,
    /// Navigator: Choose Model: the endpoint's chat models; `id` is the model id.
    NavigatorModel,
    /// HTTP: Switch Environment (#924): `id` the named environment of the
    /// `.http` env files, or empty for none.
    HttpEnvironment,
    /// The tab strip's "all open tabs" button: every tab of the group, `id`
    /// its index.
    OpenTab,
    /// Preferences: Color Theme (#1036): every registered theme grouped into
    /// Dark / Light / High Contrast, `id` the theme's stable id. Moving the
    /// highlight previews the theme live without persisting; Enter / click
    /// commits it; Esc / click outside / focus loss restores the original.
    ColorTheme,
    /// Change Language Mode (#1066): Plain Text plus every selectable grammar,
    /// `id` its VS Code language id (`plaintext`, `shellscript`, `python`, …).
    LanguageMode,
    /// File: Open Recent… (#1498): recently opened workspace folders and
    /// files, `id` an index into `App::pending_recent`.
    OpenRecent,
}

/// The Review Pull Request row that asks for a number or URL instead.
pub const PR_BY_NUMBER: &str = "#by-number";

/// One selectable row: a stable `id` the App acts on (a stash index, a
/// remote/tag name) and the `label` shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRow {
    pub id: String,
    pub label: String,
}

pub struct ListPicker {
    pub purpose: ListPurpose,
    pub title: String,
    pub rows: Vec<ListRow>,
    pub query: String,
    pub cursor: usize,
    pub selected: usize,
    pub scroll: usize,
    pub last_rect: Rect,
    /// The rows the last render drew the list in, for the click test: two
    /// below the top edge on a boxed theme, three (under the rule) on a
    /// `surfaces` one.
    pub last_list: Rect,
    /// Optional section header for each row in `rows` (same length as `rows`
    /// when used, empty otherwise). Consecutive matched rows sharing a group
    /// sit under one non-selectable header row (#1036).
    pub groups: Vec<&'static str>,
    /// Per visible display row from the last render: `Some(match_idx)` for a
    /// selectable item, `None` for a non-selectable group header (#1036).
    last_display_map: Vec<Option<usize>>,
    /// Where the terminal's caret goes in the query, set by a `surfaces`
    /// theme's render (which draws no caret of its own); `None` on a boxed
    /// theme, whose caret is a painted block.
    pub last_caret: Option<(u16, u16)>,
}

/// One visual row in the rendered list: either a non-selectable section header
/// or a matched item row.
enum DisplayRow {
    Header(&'static str),
    Item { match_idx: usize, row_idx: usize },
}

impl ListPicker {
    pub fn new(purpose: ListPurpose, title: impl Into<String>, rows: Vec<ListRow>) -> Self {
        Self {
            purpose,
            title: title.into(),
            rows,
            query: String::new(),
            cursor: 0,
            selected: 0,
            scroll: 0,
            last_rect: Rect::default(),
            last_list: Rect::default(),
            groups: Vec::new(),
            last_display_map: Vec::new(),
            last_caret: None,
        }
    }

    /// Attach a section header label to each row (`groups.len() == rows.len()`)
    /// so the list groups matched rows under non-selectable headings (#1036).
    pub fn with_groups(mut self, groups: Vec<&'static str>) -> Self {
        self.groups = groups;
        self
    }

    /// Indices of rows whose label (or group heading / theme id) matches the
    /// query (case-insensitive substring); an empty query matches everything.
    fn matches(&self) -> Vec<usize> {
        let needle = self.query.trim().to_lowercase();
        let settings = self.purpose == ListPurpose::Settings && !needle.is_empty();
        let key = settings.then(|| needle.replace(['.', ' '], "_"));
        let mut matches: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(i, r)| {
                needle.is_empty()
                    || r.label.to_lowercase().contains(&needle)
                    || key.as_ref().is_some_and(|key| {
                        (r.id.starts_with("setting:") || r.id.starts_with("toggle:"))
                            && r.id.contains(key)
                    })
                    || self
                        .groups
                        .get(*i)
                        .is_some_and(|g| g.to_lowercase().contains(&needle))
                    || (self.purpose == ListPurpose::ColorTheme
                        && r.id.to_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect();
        if settings {
            // A setting's title outranks a mention in someone else's help.
            matches.sort_by_key(|&i| !self.rows[i].label.to_lowercase().starts_with(&needle));
        }
        matches
    }

    /// Build the visual display rows for `matches`, inserting a non-selectable
    /// header row whenever a matched item starts a new group.
    fn display_rows(&self, matches: &[usize]) -> Vec<DisplayRow> {
        if self.groups.is_empty() {
            return matches
                .iter()
                .enumerate()
                .map(|(match_idx, &row_idx)| DisplayRow::Item { match_idx, row_idx })
                .collect();
        }
        let mut out = Vec::with_capacity(matches.len() + 3);
        let mut last_group: Option<&'static str> = None;
        for (match_idx, &row_idx) in matches.iter().enumerate() {
            if let Some(&group) = self.groups.get(row_idx)
                && last_group != Some(group)
            {
                out.push(DisplayRow::Header(group));
                last_group = Some(group);
            }
            out.push(DisplayRow::Item { match_idx, row_idx });
        }
        out
    }

    /// Adjust `self.scroll` so the selected item (and its immediate group
    /// header when moving up to the top of a group) stays in `visible` rows.
    fn sync_scroll_for_display(&mut self, display: &[DisplayRow], visible: usize) {
        if display.is_empty() || visible == 0 {
            self.scroll = 0;
            return;
        }
        let sel_vis = display
            .iter()
            .position(
                |d| matches!(d, DisplayRow::Item { match_idx, .. } if *match_idx == self.selected),
            )
            .unwrap_or(0);
        if sel_vis >= self.scroll + visible {
            self.scroll = sel_vis + 1 - visible;
        }
        if sel_vis < self.scroll {
            self.scroll = sel_vis;
        }
        if self.scroll > 0
            && sel_vis == self.scroll
            && matches!(display.get(self.scroll - 1), Some(DisplayRow::Header(_)))
        {
            self.scroll -= 1;
        }
        let max_scroll = display.len().saturating_sub(visible);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    pub fn visible_count(&self) -> usize {
        self.matches().len()
    }

    /// The row Enter would act on, if any.
    pub fn selected_row(&self) -> Option<&ListRow> {
        self.matches().get(self.selected).map(|i| &self.rows[*i])
    }

    pub fn push_char(&mut self, c: char) {
        picker_query::insert(&mut self.query, &mut self.cursor, c);
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn pop_char(&mut self) {
        if !picker_query::backspace(&mut self.query, &mut self.cursor) {
            return;
        }
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn move_cursor_left(&mut self) {
        picker_query::left(&mut self.cursor);
    }

    pub fn move_cursor_right(&mut self) {
        picker_query::right(&self.query, &mut self.cursor);
    }

    pub fn select_next(&mut self) {
        let count = self.visible_count();
        if count > 0 && self.selected + 1 < count {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Home: the first matched row.
    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    /// End: the last matched row.
    pub fn select_last(&mut self) {
        self.selected = self.visible_count().saturating_sub(1);
    }

    /// Restore a saved filter query, caret, selection, and scroll offset after
    /// rebuilding the picker's rows (e.g. toggling a row in the Settings hub).
    /// Prefers the row with `preferred_id` if it still matches the filter;
    /// otherwise clamps `fallback_selected` into the remaining matches.
    pub fn restore_view(
        &mut self,
        query: String,
        cursor: usize,
        preferred_id: &str,
        fallback_selected: usize,
        scroll: usize,
    ) {
        self.cursor = cursor.min(picker_query::char_count(&query));
        self.query = query;
        let matches = self.matches();
        if matches.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        self.selected = matches
            .iter()
            .position(|&row_idx| self.rows[row_idx].id == preferred_id)
            .unwrap_or_else(|| fallback_selected.min(matches.len() - 1));
        self.scroll = scroll.min(self.selected);
    }

    /// The matched-row index at screen row `y`, if `y` lands on a visible row.
    /// The renderer records the rows it drew the list in (`last_list`), so
    /// this and it stay in lock-step whatever the theme's anatomy. Used to
    /// map a mouse click to a selectable row.
    pub fn row_index_at(&self, y: u16) -> Option<usize> {
        let list = self.last_list;
        if y < list.y || y - list.y >= list.height {
            return None;
        }
        let offset = (y - list.y) as usize;
        if !self.last_display_map.is_empty() {
            return self.last_display_map.get(offset).copied().flatten();
        }
        let idx = self.scroll + offset;
        (idx < self.visible_count()).then_some(idx)
    }
}

/// Draw the picker over `screen`. `backdrop` lets a `surfaces` theme dim
/// what is behind the card (the App withholds it where inline images would
/// not dim with the text).
pub fn render_list_picker(
    picker: &mut ListPicker,
    screen: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    backdrop: bool,
) {
    if let Some(t) = crate::theme::tones(theme) {
        render_picker_card(picker, screen, buf, theme, t, backdrop);
        return;
    }
    picker.last_caret = None;
    let width = (screen.width.saturating_mul(6) / 10)
        .clamp(36, 96)
        .min(screen.width);
    let height = (screen.height.saturating_mul(6) / 10)
        .max(8)
        .min(screen.height);
    let rect = Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 4,
        width,
        height,
    };
    picker.last_rect = rect;
    // The top border, then the prompt row; the list runs to the bottom
    // border.
    picker.last_list = Rect {
        x: rect.x + 1,
        y: rect.y.saturating_add(2),
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(3),
    };
    Widget::render(Clear, rect, buf);
    let title = Span::styled(
        if picker.purpose == ListPurpose::KeyboardShortcuts {
            format!(" {} — Enter record, Del reset, Esc close ", picker.title)
        } else {
            format!(
                " {} — Esc to close, ↑/↓ navigate, Enter select ",
                picker.title
            )
        },
        Style::default()
            .fg(theme.ui(Color::Rgb(0xff, 0xff, 0xff)))
            .add_modifier(Modifier::BOLD),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.ui(picker_colours::BORDER)))
        .title(title.clone())
        .style(Style::default().bg(theme.ui(picker_colours::BODY)));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    Widget::render(block, rect, buf);
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        buf.set_span(rect.x + 1, rect.y, &title, title.width() as u16);
    }
    let sel_bg = if theme.gradient() {
        let (r, g, b) = crate::gradient::POPUP_SEL_BG;
        Color::Rgb(r, g, b)
    } else {
        theme.ui(picker_colours::SELECTION)
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Prompt row.
    let cursor = picker.cursor.min(picker.query.chars().count());
    let before: String = picker.query.chars().take(cursor).collect();
    let at: String = picker.query.chars().skip(cursor).take(1).collect();
    let after: String = picker.query.chars().skip(cursor + 1).collect();
    let caret = if at.is_empty() { " ".to_string() } else { at };
    let qstyle = Style::default().fg(theme.ui(picker_colours::TEXT));
    let caret_style = Style::default()
        .fg(theme.ui(picker_colours::BODY))
        .bg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::SLOW_BLINK);
    Widget::render(
        Paragraph::new(Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.ui(picker_colours::PROMPT))),
            Span::styled(before, qstyle),
            Span::styled(caret, caret_style),
            Span::styled(after, qstyle),
        ])),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
        buf,
    );

    let list = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: inner.height.saturating_sub(1),
    };
    if list.height == 0 {
        return;
    }
    let matches = picker.matches();
    picker.last_display_map.clear();
    if matches.is_empty() {
        Widget::render(
            Paragraph::new(Line::from(Span::styled(
                "  (nothing to choose)",
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))),
            list,
            buf,
        );
        return;
    }
    let display = picker.display_rows(&matches);
    let visible = list.height as usize;
    picker.sync_scroll_for_display(&display, visible);
    let end = (picker.scroll + visible).min(display.len());
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(end - picker.scroll);
    let header_style = Style::default()
        .fg(theme.ui(picker_colours::DIM))
        .add_modifier(Modifier::BOLD);
    for d in &display[picker.scroll..end] {
        match *d {
            DisplayRow::Header(group) => {
                picker.last_display_map.push(None);
                lines.push(Line::from(Span::styled(format!("  {group}"), header_style)));
            }
            DisplayRow::Item { match_idx, row_idx } => {
                picker.last_display_map.push(Some(match_idx));
                let is_sel = match_idx == picker.selected;
                let style = if is_sel {
                    Style::default().bg(sel_bg).fg(theme.ui(Color::White))
                } else {
                    Style::default().fg(theme.ui(picker_colours::TEXT))
                };
                let prefix = if is_sel { "> " } else { "  " };
                lines.push(Line::from(vec![
                    Span::styled(prefix.to_string(), style),
                    Span::styled(picker.rows[row_idx].label.clone(), style),
                ]));
            }
        }
    }
    Widget::render(Paragraph::new(lines), list, buf);
}

/// The picker as a `surfaces` theme draws it: the shared quick-input card
/// ([`crate::widgets::quick_input`]) with no title on its edge. The title
/// ("Select a Remote", "Apply Stash") is what the empty field asks for, so
/// it is the placeholder, as in VS Code's quick picks; the rows carry the
/// query's matched characters in the accent.
fn render_picker_card(
    picker: &mut ListPicker,
    screen: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    t: crate::theme::Tones,
    backdrop: bool,
) {
    use crate::widgets::quick_input::{self as qi, Card, Input, Row};
    let width = (screen.width.saturating_mul(6) / 10).clamp(36, 96);
    let max_h = (screen.height.saturating_mul(6) / 10).max(8);
    let matches = picker.matches();
    let display = picker.display_rows(&matches);
    let total_items = matches.len();
    let total_display = display.len();
    let card = Card::layout(screen, width, max_h, total_display, false);
    picker.last_rect = card.rect;
    picker.last_list = card.list;
    picker.last_display_map.clear();
    if backdrop {
        crate::widgets::surface::dim_backdrop(buf, card.rect, theme);
    }
    let filtering = !picker.query.trim().is_empty();
    let count = qi::count_label(total_items, filtering, false, "item", "items");
    // The title is the placeholder, which any typed character hides (a
    // space included); from then on it rides beside the count and keeps
    // its cells, before the count itself where both do not fit, so a picker
    // whose title is its operation (Apply Stash vs Pop Stash) never stops
    // saying which it is.
    let titled = !picker.query.is_empty() && !picker.title.is_empty();
    let count = if titled {
        format!("{} \u{b7} {count}", picker.title)
    } else {
        count
    };
    picker.last_caret = qi::paint_card(
        buf,
        &card,
        theme,
        t,
        &Input {
            glyph: "\u{203a}",
            query: &picker.query,
            cursor: picker.cursor,
            anchor: None,
            placeholder: &picker.title,
            count: &count,
            verb: "select",
            keep: titled.then_some(picker.title.as_str()),
        },
    );
    let visible = card.list.height as usize;
    if visible == 0 {
        return;
    }
    if total_items == 0 {
        let empty = if picker.rows.is_empty() {
            "Nothing to choose"
        } else {
            "No matching items"
        };
        qi::paint_empty(buf, &card, t, empty);
        return;
    }
    picker.sync_scroll_for_display(&display, visible);
    let end = (picker.scroll + visible).min(total_display);
    let hit = qi::hit_style(t);
    let header_style = Style::default().fg(t.muted()).add_modifier(Modifier::BOLD);
    for (offset, d) in display[picker.scroll..end].iter().enumerate() {
        match *d {
            DisplayRow::Header(group) => {
                picker.last_display_map.push(None);
                qi::paint_row(
                    buf,
                    &card,
                    offset as u16,
                    t,
                    Row {
                        selected: false,
                        glyph: None,
                        label: vec![Span::styled(group.to_string(), header_style)],
                        trail: Vec::new(),
                    },
                );
            }
            DisplayRow::Item { match_idx, row_idx } => {
                picker.last_display_map.push(Some(match_idx));
                let label = &picker.rows[row_idx].label;
                let offsets = qi::match_offsets(label, &picker.query);
                let label = qi::highlighted(label, 0, &offsets, Style::default().fg(t.text()), hit);
                qi::paint_row(
                    buf,
                    &card,
                    offset as u16,
                    t,
                    Row {
                        selected: match_idx == picker.selected,
                        glyph: None,
                        label,
                        trail: Vec::new(),
                    },
                );
            }
        }
    }
    qi::paint_scroll_cue(buf, &card, t, total_display, picker.scroll);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<ListRow> {
        vec![
            ListRow {
                id: "0".into(),
                label: "stash@{0}: WIP on main".into(),
            },
            ListRow {
                id: "1".into(),
                label: "stash@{1}: WIP on feature".into(),
            },
        ]
    }

    #[test]
    fn selected_row_tracks_navigation() {
        let mut p = ListPicker::new(ListPurpose::StashApply, "Apply Stash", rows());
        assert_eq!(p.selected_row().map(|r| r.id.as_str()), Some("0"));
        p.select_next();
        assert_eq!(p.selected_row().map(|r| r.id.as_str()), Some("1"));
        p.select_prev();
        assert_eq!(p.selected_row().map(|r| r.id.as_str()), Some("0"));
    }

    #[test]
    fn typing_filters_rows_and_resets_selection() {
        let mut p = ListPicker::new(ListPurpose::StashDrop, "Drop Stash", rows());
        p.select_next();
        for c in "feature".chars() {
            p.push_char(c);
        }
        assert_eq!(p.visible_count(), 1);
        assert_eq!(p.selected, 0, "a filter edit resets the highlight");
        assert_eq!(p.selected_row().map(|r| r.id.as_str()), Some("1"));
    }

    fn rendered(theme: crate::theme::Theme) -> (ListPicker, Buffer) {
        let mut p = ListPicker::new(ListPurpose::CodeAction, "Quick Fix", rows());
        let screen = Rect::new(0, 0, 80, 30);
        let mut buf = Buffer::empty(screen);
        render_list_picker(&mut p, screen, &mut buf, theme, false);
        (p, buf)
    }

    /// The click test follows the rows the renderer drew: two below the
    /// top border on a boxed theme (border, prompt), three on Croft Loch
    /// (edge, prompt, rule).
    #[test]
    fn row_index_at_maps_click_y_to_the_row_under_the_pointer() {
        for (theme, first) in [
            (crate::theme::Theme::BLACK, 2),
            (crate::theme::Theme::from_id("loch"), 3),
        ] {
            let (p, buf) = rendered(theme);
            let top = p.last_rect.y + first;
            assert_eq!(p.row_index_at(top), Some(0), "first list row");
            assert_eq!(p.row_index_at(top + 1), Some(1), "second list row");
            assert_eq!(
                p.row_index_at(p.last_rect.y + 1),
                None,
                "the prompt row is not selectable"
            );
            assert_eq!(
                p.row_index_at(top + 2),
                None,
                "below the last row is nothing"
            );
            let row: String = (p.last_rect.x..p.last_rect.right())
                .map(|x| buf[(x, top)].symbol().to_string())
                .collect();
            assert!(row.contains("stash@{0}"), "{}: {row:?}", theme.id());
        }
    }

    /// Croft Loch: the title becomes the empty field's placeholder instead
    /// of a heading on the card's edge, and the selected row is the band
    /// with the accent bar on the edge.
    #[test]
    fn croft_loch_picker_asks_its_title_in_the_field() {
        let t = crate::theme::tones(crate::theme::Theme::from_id("loch")).unwrap();
        let (p, buf) = rendered(crate::theme::Theme::from_id("loch"));
        let r = p.last_rect;
        let line = |y: u16| -> String {
            (r.x..r.right())
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect()
        };
        assert!(!line(r.y).contains("Quick Fix"), "no title on the edge");
        assert!(
            line(r.y + 1).contains("\u{203a} Quick Fix"),
            "{:?}",
            line(r.y + 1)
        );
        assert_eq!(buf[(r.x + 4, r.y + 1)].fg, t.muted());
        assert_eq!(
            buf[(r.x, r.y + 3)].symbol(),
            crate::widgets::surface::ROW_BAR
        );
        assert_eq!(p.last_caret, Some((r.x + 4, r.y + 1)));
    }

    /// A Loch picker's title is its placeholder, so once the user types it
    /// moves beside the count: Pop Stash never reads like Apply Stash.
    #[test]
    fn croft_loch_picker_keeps_its_title_while_filtering() {
        let theme = crate::theme::Theme::from_id("loch");
        let mut p = ListPicker::new(ListPurpose::CodeAction, "Pop Stash", rows());
        for c in "stash".chars() {
            p.push_char(c);
        }
        let screen = Rect::new(0, 0, 80, 30);
        let mut buf = Buffer::empty(screen);
        render_list_picker(&mut p, screen, &mut buf, theme, false);
        let r = p.last_rect;
        let line: String = (r.x..r.right())
            .map(|x| buf[(x, r.y + 1)].symbol().to_string())
            .collect();
        assert!(line.contains("stash"), "{line:?}");
        assert!(line.contains("Pop Stash \u{b7} "), "{line:?}");
        // A query of spaces hides the placeholder too, and a query longer
        // than the field scrolls instead of pushing the title off the row.
        for query in ["  ", &"stash ".repeat(20)] {
            let mut p = ListPicker::new(ListPurpose::CodeAction, "Pop Stash", rows());
            for c in query.chars() {
                p.push_char(c);
            }
            let mut buf = Buffer::empty(screen);
            render_list_picker(&mut p, screen, &mut buf, theme, false);
            let r = p.last_rect;
            let line: String = (r.x..r.right())
                .map(|x| buf[(x, r.y + 1)].symbol().to_string())
                .collect();
            assert!(line.contains("Pop Stash \u{b7} "), "{query:?}: {line:?}");
            let (cx, cy) = p.last_caret.expect("the caret stays on the row");
            assert_eq!(cy, r.y + 1);
            let title_col = line[..line.find("Pop Stash").unwrap()].chars().count();
            assert!(
                usize::from(cx - r.x) < title_col,
                "the caret stays left of the title"
            );
        }
    }

    /// Where the title and the count do not both fit beside the query, the
    /// title wins: a 60-column terminal's narrowest card filtering a
    /// hundred stashes still says Pop Stash.
    #[test]
    fn croft_loch_picker_puts_its_title_before_the_count_when_narrow() {
        let theme = crate::theme::Theme::from_id("loch");
        let many: Vec<ListRow> = (0..100)
            .map(|i| ListRow {
                id: i.to_string(),
                label: format!("stash@{{{i}}}: WIP on feature"),
            })
            .collect();
        let mut p = ListPicker::new(ListPurpose::CodeAction, "Pop Stash", many);
        for c in "feature".chars() {
            p.push_char(c);
        }
        let screen = Rect::new(0, 0, 60, 30);
        let mut buf = Buffer::empty(screen);
        render_list_picker(&mut p, screen, &mut buf, theme, false);
        let r = p.last_rect;
        assert_eq!(r.width, 36, "the narrowest card");
        let line: String = (r.x..r.right())
            .map(|x| buf[(x, r.y + 1)].symbol().to_string())
            .collect();
        assert!(line.contains("feature"), "{line:?}");
        assert!(line.contains("Pop Stash"), "{line:?}");
        assert!(!line.contains("100"), "the count yields first: {line:?}");
    }

    #[test]
    fn navigation_is_bounded() {
        let mut p = ListPicker::new(ListPurpose::DeleteTag, "Delete Tag", rows());
        for _ in 0..5 {
            p.select_next();
        }
        assert_eq!(p.selected, 1);
        for _ in 0..5 {
            p.select_prev();
        }
        assert_eq!(p.selected, 0);
    }
}

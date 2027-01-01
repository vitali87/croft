//! A single-line text input modal for Source Control operations that need
//! a typed value: a clone URL, a new branch name, a remote name/URL, a tag
//! name. Croft's design rule keeps inputs in a visible popup (never the
//! status line), so every such prompt routes through this widget.
//!
//! The widget is pure: it owns the prompt text, the typed value, and the
//! caret. The App holds it inside `Option<InputPrompt>` with a `purpose`
//! tag so a single key/mouse/render path serves every prompt, and decides
//! what to do with the submitted string.
//!
//! A yes/no question ([`InputPrompt::confirm`]) uses the same box with no
//! field, so nothing typed can look like an answer the App then ignores.

use std::path::PathBuf;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};
use unicode_width::UnicodeWidthStr;

/// The four ways VS Code's Databases view adds a database (#578).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeqlDbSource {
    Folder,
    Archive,
    Url,
    Github,
}

/// Why an input prompt is open, so the App can route the submitted value
/// to the right git operation. Variants carry whatever context the second
/// step needs (e.g. the base ref a new branch forks from).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputPurpose {
    /// A new PNG chosen by the user for a single browser tab.
    BrowserSnapshot {
        tab_id: u64,
    },
    /// A prompt, confirmation or alert from the named page request.
    WebDialog {
        id: u64,
    },
    /// Approval covers this source revision, never a different tab or cell.
    TrustPreview {
        tab_id: u64,
        revision: u64,
        path: std::path::PathBuf,
        cell: Option<usize>,
    },
    /// Explicit scope and a read-only instruction for the active Navigator.
    NavigatorVisualization {
        language: &'static str,
        tab_id: u64,
        revision: u64,
        excerpt: std::sync::Arc<str>,
    },
    /// Allow one panel of this precise extension installation to run.
    ExtensionWebview {
        key: String,
        approval: String,
    },
    /// The loopback Storybook whose component index the user wants.
    Storybook,
    /// An explicit user navigation. None creates a separate browser tab.
    BrowserAddress {
        tab_id: Option<u64>,
    },
    /// Write the file a node of an extension's tree holds (#3095) to a folder,
    /// the typed value, as `name`.
    ExtractNode {
        /// The tree's file and program: another tab may be in front by the
        /// time this is answered.
        from: std::path::PathBuf,
        program: crate::markdown::ViewProgram,
        node: String,
        name: String,
    },
    /// Answer a Jupyter notebook kernel `input_request` (`input()`,
    /// `getpass()`, `pdb`, #972).
    NotebookInput {
        path: PathBuf,
        cell_id: String,
    },
    /// Name a new worktree lane (#348): the typed value becomes the branch
    /// `agent/<slug>` and a sibling directory beside the repo.
    NewWorktreeLane,
    /// The command to run across the fleet (#363).
    FleetCommand,
    /// The host to push the syncable config to now (#262).
    SyncConfigHost,
    /// The pull request to review (#365): a number, `#n`, or its URL.
    PullRequestNumber,
    /// Where to add a CodeQL database from (#578).
    CodeqlDatabase {
        source: CodeqlDbSource,
    },
    /// Confirm removing the CodeQL database at `path` (#578). Submitting
    /// (Enter) removes it; Esc keeps it. A Y/N confirm, with no value.
    CodeqlRemoveDatabase {
        path: PathBuf,
    },
    /// Confirm deleting the unused CodeQL databases at `paths` (#578), all
    /// copies in croft's cache. Submitting (Enter) deletes them; Esc keeps
    /// them. A Y/N confirm, with no value.
    CodeqlDeleteUnusedDatabases {
        paths: Vec<PathBuf>,
    },
    /// A new display name for the CodeQL database at `path` (#578).
    CodeqlRenameDatabase {
        path: PathBuf,
    },
    /// Confirm removing the query history entry whose run wrote `output`
    /// (#578). Submitting (Enter) removes it; Esc keeps it. A Y/N confirm,
    /// with no value.
    CodeqlRemoveHistory {
        output: PathBuf,
    },
    /// A label for the query history entry whose run wrote `output` (#578).
    CodeqlRenameHistory {
        output: PathBuf,
    },
    /// The name of a new CodeQL query to write into `dir` (#578), in
    /// `language` when it is known.
    CodeqlCreateQuery {
        dir: PathBuf,
        language: Option<String>,
    },
    /// The controller repository variant analysis runs from (#578):
    /// `owner/repo` or its GitHub URL.
    CodeqlControllerRepository,
    /// A repository to add for variant analysis (#578), into the list
    /// called `list` when there is one.
    CodeqlAddVariantRepo {
        list: Option<String>,
    },
    /// The name of a new variant analysis repository list (#578).
    CodeqlAddVariantList,
    /// A GitHub user or organisation to add for variant analysis (#578).
    CodeqlAddVariantOwner,
    /// The CodeQL packs to download from the registry (#578).
    CodeqlDownloadPacks,
    /// Where to copy the query results at `output` (#578).
    CodeqlExportResults {
        output: PathBuf,
    },
    /// CodeQL: Run Queries in Published Pack (#578): the pack reference.
    CodeqlRunPublishedPack,
    /// CodeQL: Run Variant Analysis with Published Pack (#578): the pack
    /// reference.
    CodeqlRunVariantPack,
    /// A GitHub Code Search query whose repositories go into the variant
    /// analysis list called `list` (#578).
    CodeqlVariantCodeSearch {
        list: String,
    },
    /// Where to export the results of remembered variant analysis `index`
    /// (#578): a folder, or `gist`.
    CodeqlExportVariantResults {
        index: usize,
    },
    /// A new name for the variant analysis list called `name` (#578).
    CodeqlRenameVariantList {
        name: String,
    },
    /// Confirm removing the variant analysis list called `name` (#578).
    /// Submitting (Enter) removes it; Esc keeps it. A Y/N confirm, with no
    /// value.
    CodeqlRemoveVariantList {
        name: String,
    },
    /// Where a SARIF result's file lives on this machine (#577): the value
    /// is a path; `uri` is the location the log named.
    SarifLocate {
        uri: String,
    },
    /// The kind of Model Editor model `choice` of endpoint `endpoint`
    /// (#578): `remote`, `command-injection`, `taint`, …
    CodeqlModelKind {
        endpoint: usize,
        choice: usize,
    },
    /// A missing SARIF file that can be downloaded from `host`, which is
    /// not yet trusted (#577). An empty value trusts `host` and downloads;
    /// a path locates the file instead, as [`InputPurpose::SarifLocate`].
    SarifTrustHost {
        uri: String,
        host: String,
        url: String,
    },
    /// Another SARIF log to merge into the open viewer (#577).
    SarifAddLog,
    /// The SARIF results list's optional columns, comma-separated (#577).
    SarifColumns,
    /// A baseline SARIF log to compare the open viewer against (#577).
    SarifBaseline,
    /// Where to write the SARIF viewer's visible results as CSV (#577).
    SarifExport,
    /// The optional comment for dismissing code scanning alert `number`
    /// with reason `reason` (an index into `DismissReason::ALL`).
    DismissAlertComment {
        number: u64,
        reason: usize,
    },
    /// A new value for the setting `key` (#612).
    SettingValue {
        key: String,
    },
    /// Find in a hex tab (#172): the typed value is hex byte pairs
    /// ("de ad be ef") or, when it does not parse as hex, literal ASCII.
    /// Submitting stores the query on the view and jumps to the first
    /// match at or after the cursor; F3 repeats it.
    HexFind,
    /// Emmet: Wrap with Abbreviation (#1557): the typed abbreviation wraps
    /// the selection.
    EmmetWrap,
    /// Emmet: Update Tag (#1557): the typed name replaces the enclosing
    /// element's.
    EmmetUpdateTag,
    /// Save the current folder set as a VS Code-compatible workspace
    /// file (#163): the typed value is the destination path.
    SaveWorkspaceAs,
    /// Confirm changing the folder list of the workspace file that exists
    /// at `dest` (#1012). Submitting (Enter) rewrites its `folders` and
    /// nothing else; Esc leaves it. A Y/N confirm, with no value.
    UpdateWorkspaceFile {
        dest: PathBuf,
    },
    CloneUrl,
    RenameBranch,
    CreateBranchFrom {
        base: String,
    },
    AddRemoteName,
    AddRemoteUrl {
        name: String,
    },
    CreateTag,
    /// Create Tag Here on a COMMITS row (#1627): the tag goes on `target`,
    /// the clicked commit, rather than on HEAD.
    CreateTagAt {
        target: String,
    },
    /// The optional message for tag `name` (#1582): one makes an annotated
    /// tag, none (Enter on a blank field) a lightweight one.
    CreateTagMessage {
        name: String,
    },
    /// Confirm deleting tag `name` from `remote` (#1582). Submitting (Enter)
    /// deletes it there; Esc keeps it. A Y/N confirm, with no value. `root` is
    /// the repository whose remote was listed: the deletion is dropped if
    /// Source Control has moved to another one by then.
    DeleteRemoteTag {
        root: std::path::PathBuf,
        remote: String,
        name: String,
    },
    /// Confirm force-deleting unmerged local branch `name` (`git branch -D`, #988).
    ForceDeleteBranch {
        root: std::path::PathBuf,
        name: String,
        tip: String,
    },
    /// Add a debugger watch expression (#112): submitting appends it to the
    /// App's watch list and re-evaluates at the current stop.
    AddWatch,
    /// Set a paused debugger variable's value via DAP `setVariable` /
    /// `setExpression` (#976).
    SetDebugVariable(crate::dap::session::VariableTarget),
    /// First-run consent for an extension-contributed viewer (#485 review):
    /// the same gate a sidecar passes, since both spawn a program from a
    /// manifest. Carries the viewer's key and the file, so allowing resumes
    /// the open the user asked for.
    ViewerConsent {
        key: String,
        path: std::path::PathBuf,
    },
    /// First-run consent to spawn an MCP sidecar: submitting confirms, then the
    /// command (`command_id`) proceeds to its argument prompt or runs.
    McpConsent {
        command_id: String,
    },
    /// Collect the single string argument for an MCP command before calling its
    /// tool. The submitted value fills the tool's declared argument.
    McpArg {
        command_id: String,
    },
    /// Collect a repeat count for "Macro: Replay N Times…" (#255). A value
    /// that is not a positive number is refused rather than silently
    /// replaying once.
    MacroReplayCount,
    /// The optional name for a stash (#1581), as VS Code's Git: Stash asks:
    /// one becomes `git stash push -m`, a blank field keeps git's own
    /// `WIP on <branch>: <commit>`.
    StashMessage {
        kind: crate::git::StashKind,
    },
    /// Offer the extension that shows the file just opened (#3095). Submitting
    /// adds it; Esc leaves the file as its bytes.
    AddViewer {
        id: String,
    },
    /// Confirm uninstalling an installed extension. Submitting (Enter) performs
    /// the removal; Esc keeps it. A Y/N confirm, with no value.
    ExtensionUninstall {
        id: String,
    },
    /// Confirm moving Explorer file-tree entries to the OS Trash. Submitting
    /// (Enter) trashes `paths`; Esc keeps them. A Y/N confirm, with no value:
    /// a prefilled `trash` read as type-to-confirm, yet any answer trashed
    /// (#855).
    TreeDelete {
        paths: Vec<PathBuf>,
    },
    /// Confirm undoing a multi-item Explorer file operation or restoring
    /// deleted files from Trash (#984). Submitting (Enter / Y) applies the
    /// undo on top of `App::explorer_undo`; Esc / N leaves the stack intact.
    ExplorerUndoConfirm {
        revision: u64,
    },
    /// A dirty buffer collided with an external write. Submitting (Enter)
    /// reloads `paths` from disk, discarding local edits; Esc keeps the edits.
    /// The value is a sentinel.
    ReloadConflict {
        paths: Vec<PathBuf>,
    },
    /// Instruction for the resident navigator (`croft pair`), scoped to the
    /// 0-based inclusive line `range` of `file`; `selection` carries the
    /// selected text when the scope came from a selection. Submitting sends
    /// the ask turn (the navigator may edit on it).
    AskNavigator {
        file: String,
        range: (usize, usize),
        selection: String,
    },
    /// One field of **Debug: Add Configuration…** (#250); the draft it
    /// fills is the App's.
    DebugConfigField {
        field: crate::dap::configs::DraftField,
    },
    /// A `${input:…}` a launch or task asks for (#1424); the question
    /// itself is the App's.
    LaunchInput,
    /// Go to Line, opened by clicking the status bar's `Ln X, Col Y`
    /// readout: the typed value is a one-based line number.
    GoToLine,
    /// Custom interpreter path entered via **Python: Select Interpreter** (#1373).
    PythonInterpreterPath,
}

pub struct InputPrompt {
    pub purpose: InputPurpose,
    pub title: String,
    pub placeholder: String,
    pub value: String,
    pub cursor: usize,
    pub last_rect: Rect,
    /// Whether Enter on an empty field submits (an optional field left
    /// blank) rather than waiting for a value.
    pub allow_blank: bool,
    /// The line under the field; `None` is the generic "Enter to confirm ·
    /// Esc to cancel".
    pub hint: Option<String>,
    /// Draw the value as dots (a `"password": true` input, #1424).
    pub masked: bool,
    /// The whole value is selected (#1601): a prefilled value opens this
    /// way, as VS Code's input boxes do, so typing or pasting replaces it
    /// and Backspace clears it, where before every key appended to it.
    pub selected: bool,
    /// A yes/no question with no field (#855): Enter or Y answers yes, Esc
    /// or N no, and typing goes nowhere. A sentinel value in an editable
    /// field read as type-to-confirm, yet `no` + Enter still went ahead.
    pub confirm: bool,
    /// What a confirm is about, in full, under its question: each goes on as
    /// many lines as it takes, where the question is cut to one.
    pub details: Vec<String>,
    /// The last frame had no room for all of `details`. A yes to what was not
    /// shown is no yes, so none is taken until it has.
    details_cut: bool,
    /// Where the terminal's caret goes in the field, set by a `surfaces`
    /// theme's render (which draws no caret of its own); `None` on a boxed
    /// theme, whose caret is a painted block, and for a confirm.
    pub last_caret: Option<(u16, u16)>,
}

impl InputPrompt {
    pub fn new(
        purpose: InputPurpose,
        title: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> Self {
        Self {
            purpose,
            title: title.into(),
            placeholder: placeholder.into(),
            value: String::new(),
            cursor: 0,
            last_rect: Rect::default(),
            allow_blank: false,
            hint: None,
            masked: false,
            selected: false,
            confirm: false,
            details: Vec::new(),
            details_cut: false,
            last_caret: None,
        }
    }

    /// A yes/no question (#855): `title` asks it and `hint` says which keys
    /// answer it. Submitting carries an empty value.
    pub fn confirm(
        purpose: InputPurpose,
        title: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            hint: Some(hint.into()),
            confirm: true,
            ..Self::new(purpose, title, "")
        }
    }

    /// Show `details` under a confirm's question.
    pub fn with_details(mut self, details: Vec<String>) -> Self {
        // None of them is on screen yet, and a key can come before the first frame.
        self.details_cut = !details.is_empty();
        self.details = details;
        self
    }

    /// The first `rows` of `lines`, the last saying so if there are more.
    fn fit_details(&mut self, mut lines: Vec<String>, rows: u16) -> Vec<String> {
        let rows = usize::from(rows);
        self.details_cut = lines.len() > rows;
        if self.details_cut {
            lines.truncate(rows);
            if let Some(last) = lines.last_mut() {
                *last = String::from("There is more: make the window larger to allow it");
            }
        }
        lines
    }

    /// The lines `details` takes when `room` cells wide.
    fn detail_lines(&self, room: u16) -> Vec<String> {
        use unicode_width::UnicodeWidthChar;
        let room = usize::from(room).max(2);
        let mut lines = Vec::new();
        for detail in &self.details {
            let mut line = String::new();
            for c in detail.chars() {
                if line.width() + c.width().unwrap_or(0) > room {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
            lines.push(line);
        }
        lines
    }

    /// How wide the box is on a screen `screen` cells wide: three fifths of
    /// it, or more when what it says needs more, up to 90 cells.
    fn box_width(&self, screen: u16) -> u16 {
        let said = [
            Some(&self.title),
            Some(&self.placeholder),
            self.hint.as_ref(),
        ];
        let widest = said.into_iter().flatten().map(|s| s.width()).max();
        // An edge and a cell of air on each side, and a cell more on each side
        // of a surface theme's field.
        let needed = u16::try_from(widest.unwrap_or(0) + 6).unwrap_or(u16::MAX);
        (screen.saturating_mul(6) / 10)
            .max(needed)
            .clamp(30, 90)
            .min(screen)
    }

    /// The line under the field on as many lines as it takes when `room` cells
    /// wide (#3306), or on one when the screen has fewer than that `free`.
    fn hint_lines(&self, room: u16, free: u16) -> Vec<String> {
        let hint = self
            .hint
            .as_deref()
            .unwrap_or("Enter to confirm · Esc to cancel");
        let lines = super::message_card::wrap(hint, usize::from(room));
        if lines.is_empty() || lines.len() > usize::from(free) {
            return vec![hint.to_string()];
        }
        lines
    }

    /// Say under the field what Enter and Esc do, when it is more than
    /// confirm and cancel.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Draw the typed value as dots.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Let Enter submit an empty field, for a value that is optional.
    pub fn allowing_blank(mut self) -> Self {
        self.allow_blank = true;
        self
    }

    /// Seed the field with an initial value (e.g. the current branch name
    /// for a rename), caret at the end.
    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self.cursor = self.value.chars().count();
        self.selected = !self.value.is_empty();
        self
    }

    /// Select the whole value (Ctrl+A), caret at its end.
    pub fn select_all(&mut self) {
        self.cursor = self.char_count();
        self.selected = !self.value.is_empty();
    }

    /// Drop a selected value, for the key about to replace or delete it.
    /// True when there was one.
    fn take_selection(&mut self) -> bool {
        if !std::mem::take(&mut self.selected) {
            return false;
        }
        self.value.clear();
        self.cursor = 0;
        true
    }

    /// Delete from the start of the value to the caret (Ctrl+U).
    pub fn clear_to_start(&mut self) {
        if self.take_selection() {
            return;
        }
        let at = self.byte_offset(self.cursor);
        self.value.replace_range(..at, "");
        self.cursor = 0;
    }

    /// Delete from the caret to the end of the value (Ctrl+K).
    pub fn clear_to_end(&mut self) {
        if self.take_selection() {
            return;
        }
        let at = self.byte_offset(self.cursor);
        self.value.truncate(at);
    }

    /// Delete the word before the caret (Ctrl+W, Alt/Ctrl+Backspace): the
    /// separators after it, then back to the previous space or path
    /// separator, so `/a/b/c.txt` goes to `/a/b/`.
    pub fn delete_word_back(&mut self) {
        if self.take_selection() {
            return;
        }
        let chars: Vec<char> = self.value.chars().collect();
        let is_sep = |c: char| c.is_whitespace() || c == '/' || c == '\\';
        let mut start = self.cursor.min(chars.len());
        while start > 0 && is_sep(chars[start - 1]) {
            start -= 1;
        }
        while start > 0 && !is_sep(chars[start - 1]) {
            start -= 1;
        }
        let (from, to) = (self.byte_offset(start), self.byte_offset(self.cursor));
        self.value.replace_range(from..to, "");
        self.cursor = start;
    }

    fn char_count(&self) -> usize {
        self.value.chars().count()
    }

    fn byte_offset(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.value.len())
    }

    /// Type `c` at the caret; a confirm has no field, so it takes none.
    pub fn push_char(&mut self, c: char) {
        if self.confirm || c == '\n' || c == '\r' {
            return;
        }
        self.take_selection();
        let at = self.byte_offset(self.cursor);
        self.value.insert(at, c);
        self.cursor += 1;
    }

    /// Insert `text` at the caret in one step (a paste): any selection goes,
    /// the whole string lands at one byte offset and the caret advances by its
    /// character count. Typing it char by char rescanned the value each time,
    /// quadratic for a large paste.
    pub fn push_str(&mut self, text: &str) {
        if self.confirm {
            return;
        }
        let text: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if text.is_empty() {
            return;
        }
        self.take_selection();
        let at = self.byte_offset(self.cursor);
        self.value.insert_str(at, &text);
        self.cursor += text.chars().count();
    }

    pub fn pop_char(&mut self) {
        if self.take_selection() || self.cursor == 0 {
            return;
        }
        let at = self.byte_offset(self.cursor - 1);
        self.value.remove(at);
        self.cursor -= 1;
    }

    pub fn delete_char(&mut self) {
        if self.take_selection() || self.cursor >= self.char_count() {
            return;
        }
        let at = self.byte_offset(self.cursor);
        self.value.remove(at);
    }

    /// Left on a selected value goes to its start, as in a text field.
    pub fn move_cursor_left(&mut self) {
        self.cursor = match std::mem::take(&mut self.selected) {
            true => 0,
            false => self.cursor.saturating_sub(1),
        };
    }

    /// Right on a selected value goes to its end.
    pub fn move_cursor_right(&mut self) {
        self.cursor = match std::mem::take(&mut self.selected) {
            true => self.char_count(),
            false => (self.cursor + 1).min(self.char_count()),
        };
    }

    pub fn move_cursor_home(&mut self) {
        self.selected = false;
        self.cursor = 0;
    }

    pub fn move_cursor_end(&mut self) {
        self.selected = false;
        self.cursor = self.char_count();
    }

    /// The trimmed submitted value, or `None` when blank (Enter on an empty
    /// field is a no-op the caller treats as "keep waiting"). A confirm's
    /// answer is always the empty value.
    pub fn submit_value(&self) -> Option<String> {
        if self.details_cut {
            return None;
        }
        // The kernel receives an exact line, including leading and trailing
        // spaces and an empty response.
        if matches!(
            self.purpose,
            InputPurpose::NotebookInput { .. } | InputPurpose::WebDialog { .. }
        ) {
            return Some(self.value.clone());
        }
        let v = self.value.trim();
        (self.allow_blank || self.confirm || !v.is_empty()).then(|| v.to_string())
    }
}

/// Where a field `width` cells wide starts showing `value` so the caret
/// at char `cursor` is in view (#1601): the chars skipped, and whether a
/// leading `…` takes the first cell to say so. Measured in terminal cells,
/// so wide (CJK) chars count as two.
pub fn field_scroll(value: &str, cursor: usize, width: usize) -> (usize, bool) {
    use unicode_width::UnicodeWidthChar;
    let cells: Vec<usize> = value.chars().map(|c| c.width().unwrap_or(0)).collect();
    let cursor = cursor.min(cells.len());
    // The caret's own cell: the char under it, or one blank past the end.
    let caret = cells.get(cursor).copied().unwrap_or(1).max(1);
    let before: usize = cells[..cursor].iter().sum();
    if width < 2 || before + caret <= width {
        return (0, false);
    }
    // `…`, then as many chars before the caret as fit, then the caret.
    let room = width.saturating_sub(1 + caret);
    let (mut skip, mut used) = (cursor, 0);
    while skip > 0 && used + cells[skip - 1] <= room {
        skip -= 1;
        used += cells[skip];
    }
    (skip, true)
}

pub fn render_input_prompt(
    prompt: &mut InputPrompt,
    screen: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
) {
    // Until they are drawn below.
    prompt.details_cut = !prompt.details.is_empty();
    if let Some(t) = crate::theme::tones(theme) {
        render_prompt_card(prompt, screen, buf, theme, t);
        return;
    }
    prompt.last_caret = None;
    let width = prompt.box_width(screen.width);
    // A confirm is the title, its details and one line of keys: it has no field.
    let details = prompt.detail_lines(width.saturating_sub(4));
    let detail_rows = u16::try_from(details.len()).unwrap_or(u16::MAX);
    let rest = if prompt.confirm {
        detail_rows.saturating_add(2)
    } else {
        4
    };
    let hint = prompt.hint_lines(width.saturating_sub(4), screen.height.saturating_sub(rest));
    let hint_rows = u16::try_from(hint.len()).unwrap_or(1);
    let height = rest.saturating_add(hint_rows);
    let rect = Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 3,
        width,
        height: height.min(screen.height),
    };
    prompt.last_rect = rect;
    Widget::render(Clear, rect, buf);
    let title = Span::styled(
        format!(" {} ", prompt.title),
        Style::default()
            .fg(theme.ui(Color::Rgb(0xff, 0xff, 0xff)))
            .add_modifier(Modifier::BOLD),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
        .title(title.clone())
        .style(Style::default().bg(theme.ui(Color::Rgb(0x16, 0x18, 0x1f))));
    let inner = Rect {
        x: rect.x + 2,
        y: rect.y + 1,
        width: rect.width.saturating_sub(4),
        height: rect.height.saturating_sub(2),
    };
    Widget::render(block, rect, buf);
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        // Clipped to the box like the block's own title: at full width it
        // ran past the border and the screen edge (#910).
        buf.set_span(rect.x + 1, rect.y, &title, rect.width.saturating_sub(2));
    }
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if prompt.confirm {
        let style = Style::default().fg(theme.ui(Color::Rgb(0xec, 0xef, 0xf4)));
        // The keys keep their line on a screen too low for all of it.
        let last = inner.bottom().saturating_sub(hint_rows).max(inner.y);
        let details = prompt.fit_details(details, last - inner.y);
        for (y, line) in (inner.y..last).zip(&details) {
            buf.set_stringn(inner.x, y, line, inner.width as usize, style);
        }
        for (y, line) in (last..inner.bottom()).zip(&hint) {
            buf.set_stringn(inner.x, y, line, inner.width as usize, style);
        }
        return;
    }

    // Value row with a blinking caret, or the placeholder when empty.
    let value_y = inner.y;
    if prompt.value.is_empty() {
        buf.set_stringn(
            inner.x,
            value_y,
            &prompt.placeholder,
            inner.width as usize,
            Style::default()
                .fg(theme.ui(Color::Rgb(0x6c, 0x7d, 0x9c)))
                .add_modifier(Modifier::ITALIC),
        );
        prompt.last_caret = Some((inner.x, value_y));
    } else {
        let shown = if prompt.masked {
            "•".repeat(prompt.value.chars().count())
        } else {
            prompt.value.clone()
        };
        let cursor = prompt.cursor.min(shown.chars().count());
        // The field scrolls to keep the caret in view (#1601): a value wider
        // than the box, any real path, hid its end and the caret, which
        // starts there. A `…` marks the hidden start.
        let (skip, lead) = field_scroll(&shown, cursor, inner.width as usize);
        let before: String = shown.chars().skip(skip).take(cursor - skip).collect();
        let at: String = shown.chars().skip(cursor).take(1).collect();
        let after: String = shown.chars().skip(cursor + 1).collect();
        let mut value_style = Style::default().fg(theme.ui(Color::Rgb(0xec, 0xef, 0xf4)));
        if prompt.selected {
            value_style = value_style.bg(theme.ui(Color::Rgb(0x26, 0x4f, 0x78)));
        }
        // The terminal's own caret marks the position (`last_caret`): a
        // painted block on top of it, and the editor's caret still blinking
        // behind the box, were three carets for one field.
        let lead_cells = u16::from(lead);
        let caret_x = inner.x + lead_cells + u16::try_from(before.width()).unwrap_or(u16::MAX);
        prompt.last_caret = Some((caret_x.min(inner.right().saturating_sub(1)), value_y));
        let dim = Style::default().fg(theme.ui(Color::Rgb(0x6c, 0x7d, 0x9c)));
        let line = Line::from(vec![
            Span::styled(if lead { "\u{2026}" } else { "" }, dim),
            Span::styled(before, value_style),
            Span::styled(at, value_style),
            Span::styled(after, value_style),
        ]);
        Widget::render(
            Paragraph::new(line),
            Rect {
                x: inner.x,
                y: value_y,
                width: inner.width,
                height: 1,
            },
            buf,
        );
    }

    for (y, line) in (inner.y + 2..inner.bottom()).zip(&hint) {
        buf.set_stringn(
            inner.x,
            y,
            line,
            inner.width as usize,
            Style::default().fg(theme.ui(Color::Rgb(0x7a, 0x82, 0x90))),
        );
    }
}

/// The prompt as a `surfaces` theme draws it, in the quick inputs' idiom:
/// a card with no title on its edge; the question as its one strong label;
/// the value in a field lifted off the card, with the terminal's own caret;
/// and the keys in a footer on the chrome tone. A confirm has the question
/// and the footer only.
fn render_prompt_card(
    prompt: &mut InputPrompt,
    screen: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    t: crate::theme::Tones,
) {
    let width = prompt.box_width(screen.width);
    // Edge, question, field, footer, edge; a confirm has no field.
    let details = prompt.detail_lines(width.saturating_sub(4));
    let detail_rows = u16::try_from(details.len()).unwrap_or(u16::MAX);
    let rest = if prompt.confirm {
        detail_rows.saturating_add(3)
    } else {
        4
    };
    let hint = prompt.hint_lines(width.saturating_sub(4), screen.height.saturating_sub(rest));
    let hint_rows = u16::try_from(hint.len()).unwrap_or(1);
    let height = rest.saturating_add(hint_rows);
    let rect = Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 3,
        width,
        height: height.min(screen.height),
    };
    prompt.last_rect = rect;
    prompt.last_caret = None;
    if rect.width < 6 || rect.height < 3 || rect.intersection(buf.area) != rect {
        return;
    }
    Widget::render(Clear, rect, buf);
    buf.set_style(rect, Style::default().bg(t.raised()).fg(t.text()));
    let footer =
        (rect.height == height || !details.is_empty()).then(|| rect.bottom() - 1 - hint_rows);
    if let Some(fy) = footer {
        let tray = Rect {
            y: fy,
            height: hint_rows + 1,
            ..rect
        };
        buf.set_style(tray, Style::default().bg(t.chrome()));
    }
    crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
    let (x0, end) = (rect.x + 2, rect.right() - 2);
    let room = usize::from(end - x0);
    let title_style = Style::default().fg(t.strong());
    let (cut, _) = buf.set_stringn(x0, rect.y + 1, &prompt.title, room, title_style);
    if prompt.title.width() > room {
        buf.set_string(cut.min(end - 1), rect.y + 1, "\u{2026}", title_style);
    }
    if let Some(fy) = footer {
        let key = Style::default().fg(t.text());
        let word = Style::default().fg(t.muted());
        if prompt.hint.is_some() {
            for (y, line) in (fy..).zip(&hint) {
                buf.set_stringn(x0, y, line, room, word);
            }
        } else {
            let keys = Line::from(vec![
                Span::styled("\u{21b5}", key),
                Span::styled(" confirm   ", word),
                Span::styled("esc", key),
                Span::styled(" cancel", word),
            ]);
            buf.set_line(x0, fy, &keys, end - x0);
        }
    }
    if prompt.confirm {
        let (top, end) = (rect.y + 2, rect.bottom() - 1 - hint_rows);
        let details = prompt.fit_details(details, end.saturating_sub(top));
        for (y, line) in (top..end).zip(&details) {
            buf.set_stringn(x0, y, line, room, Style::default().fg(t.text()));
        }
        return;
    }
    if rect.height < 4 {
        return;
    }
    // The field: a step lifted off the card, the text one cell in.
    let field_y = rect.y + 2;
    let well = crate::gradient::lerp_rgb(t.raised, t.lift, 0.06);
    let field = Rect {
        x: x0,
        y: field_y,
        width: end - x0,
        height: 1,
    };
    buf.set_style(field, Style::default().bg(crate::gradient::rgb_color(well)));
    let (tx, tw) = (x0 + 1, usize::from(field.width.saturating_sub(2)));
    if tw == 0 {
        return;
    }
    if prompt.value.is_empty() {
        buf.set_stringn(
            tx,
            field_y,
            &prompt.placeholder,
            tw,
            Style::default()
                .fg(t.muted())
                .add_modifier(Modifier::ITALIC),
        );
        prompt.last_caret = Some((tx, field_y));
        return;
    }
    let shown = if prompt.masked {
        "\u{2022}".repeat(prompt.value.chars().count())
    } else {
        prompt.value.clone()
    };
    let cursor = prompt.cursor.min(shown.chars().count());
    let (skip, lead) = field_scroll(&shown, cursor, tw);
    let mut x = tx;
    if lead {
        buf.set_string(x, field_y, "\u{2026}", Style::default().fg(t.faint()));
        x += 1;
    }
    let mut value_style = Style::default().fg(t.text());
    if prompt.selected {
        value_style = value_style.bg(t.band_on(well));
    }
    let visible: String = shown.chars().skip(skip).collect();
    let before: String = shown.chars().skip(skip).take(cursor - skip).collect();
    let limit = usize::from((tx + u16::try_from(tw).unwrap_or(0)).saturating_sub(x));
    buf.set_stringn(x, field_y, &visible, limit, value_style);
    let caret = x + u16::try_from(before.width()).unwrap_or(u16::MAX);
    prompt.last_caret = Some((caret.min(end - 1), field_y));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefilled(value: &str) -> InputPrompt {
        InputPrompt::new(InputPurpose::CreateTag, "Tag", "name").with_value(value)
    }

    /// A paste lands in one step, at the caret, replacing a selection, and
    /// leaves the caret after it in characters (not bytes).
    #[test]
    fn push_str_inserts_at_the_caret_in_one_step() {
        let mut p = prefilled("ab");
        p.cursor = 1;
        p.selected = false;
        p.push_str("中é\nx");
        assert_eq!(p.value, "a中éxb");
        assert_eq!(p.cursor, 4);
        // A selected value is replaced.
        let mut q = prefilled("old");
        q.select_all();
        q.push_str("new");
        assert_eq!((q.value.as_str(), q.cursor), ("new", 3));
    }

    fn value_row(p: &mut InputPrompt, width: u16) -> String {
        let screen = Rect::new(0, 0, width, 12);
        let mut buf = Buffer::empty(screen);
        render_input_prompt(p, screen, &mut buf, crate::theme::Theme::BLACK);
        let r = p.last_rect;
        (r.x + 2..r.x + r.width - 2)
            .map(|x| buf[(x, r.y + 1)].symbol().to_string())
            .collect()
    }

    fn trash_confirm() -> InputPrompt {
        InputPrompt::confirm(
            InputPurpose::TreeDelete { paths: Vec::new() },
            "Move 'scratch.py' to Trash?",
            "Enter or Y to trash · Esc or N to keep",
        )
    }

    fn loch_prompt(p: &mut InputPrompt) -> Buffer {
        let screen = Rect::new(0, 0, 80, 20);
        let mut buf = Buffer::empty(screen);
        render_input_prompt(p, screen, &mut buf, crate::theme::Theme::from_id("loch"));
        buf
    }

    fn line(buf: &Buffer, r: Rect, y: u16) -> String {
        (r.x..r.right())
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    /// #910: the gradient repaint must clip a long title to the box so it does
    /// not run past the border and screen edge.
    #[test]
    fn a_long_title_stays_inside_the_box_under_the_gradient_theme() {
        let mut p = InputPrompt::new(
            InputPurpose::CreateTag,
            format!(
                "{} changed on disk and you have unsaved edits.",
                "x/".repeat(60)
            ),
            "",
        );
        let screen = Rect::new(0, 0, 80, 20);
        let mut buf = Buffer::empty(screen);
        render_input_prompt(&mut p, screen, &mut buf, crate::theme::Theme::BLACK);
        let r = p.last_rect;
        for x in r.x + r.width..screen.width {
            assert_eq!(buf[(x, r.y)].symbol(), " ", "column {x} of the title row");
        }
    }

    /// #1601: a prefilled value opens selected with the caret at the end so
    /// typing, Backspace, Delete, or re-selecting via Ctrl+A replaces/clears it,
    /// while arrows deselect to edit in place and an empty prompt is unselected.
    #[test]
    fn prefilled_selection_and_whole_field_editing() {
        let mut p = prefilled("main");
        assert_eq!((p.value.as_str(), p.cursor, p.selected), ("main", 4, true));
        p.push_char('x');
        p.push_char('y');
        assert_eq!((p.value.as_str(), p.cursor), ("xy", 2));

        let mut p = prefilled("abc");
        p.pop_char();
        assert_eq!(p.value, "");
        let mut p = prefilled("abc");
        p.delete_char();
        assert_eq!(p.value, "");

        // Arrow keys deselect and preserve the value; Ctrl+A selects it again.
        let mut p = prefilled("abc");
        p.move_cursor_left();
        p.push_char('x');
        assert_eq!(p.value, "xabc");
        let mut p = prefilled("abc");
        p.move_cursor_end();
        assert!(!p.selected);
        p.push_char('d');
        assert_eq!(p.value, "abcd");
        p.select_all();
        p.push_char('z');
        assert_eq!(p.value, "z");

        // An empty prefill is not selected and types normally.
        let mut empty = InputPrompt::new(InputPurpose::CreateTag, "Tag", "name").with_value("");
        assert!(!empty.selected);
        empty.push_char('a');
        empty.push_char('b');
        empty.pop_char();
        assert_eq!(empty.value, "a");
    }

    /// #1601: mid-string cursor edits, Ctrl+U/Ctrl+K line clears, Ctrl+W word
    /// deletion stopping at spaces/path separators, and trimmed submission.
    #[test]
    fn cursor_line_word_editing_and_submit() {
        let mut p = InputPrompt::new(InputPurpose::CloneUrl, "Clone", "url");
        assert_eq!(p.submit_value(), None);
        for c in "abc".chars() {
            p.push_char(c);
        }
        p.move_cursor_left();
        p.push_char('X');
        assert_eq!((p.value.as_str(), p.cursor), ("abXc", 3));
        p.pop_char();
        assert_eq!((p.value.as_str(), p.cursor), ("abc", 2));
        p.delete_char();
        assert_eq!(p.value.as_str(), "ab");

        // Ctrl+U and Ctrl+K mid-string and on a selected value.
        let mut p = prefilled("abcdef");
        p.move_cursor_left();
        for _ in 0..3 {
            p.move_cursor_right();
        }
        p.clear_to_start();
        assert_eq!((p.value.as_str(), p.cursor), ("def", 0));
        p.move_cursor_right();
        p.clear_to_end();
        assert_eq!((p.value.as_str(), p.cursor), ("d", 1));
        let mut p = prefilled("abc");
        p.clear_to_start();
        assert_eq!(p.value, "", "a selected value clears whole");

        // Ctrl+W deletes back to path separators or whitespace.
        let mut p = prefilled("/a/b/c.txt");
        p.move_cursor_end();
        p.delete_word_back();
        assert_eq!(p.value, "/a/b/");
        p.delete_word_back();
        assert_eq!(p.value, "/a/");
        let mut p = prefilled("git tag v1");
        p.move_cursor_end();
        p.delete_word_back();
        assert_eq!(p.value, "git tag ");

        let mut sub = InputPrompt::new(InputPurpose::CreateTag, "Tag", "name");
        for c in "  v1  ".chars() {
            sub.push_char(c);
        }
        assert_eq!(sub.submit_value().as_deref(), Some("v1"));
    }

    /// #1601: values that fit draw whole, while long ASCII and wide-character
    /// values scroll by display width with a leading `…` keeping the caret in view.
    #[test]
    fn boxed_field_scrolling_for_short_long_and_wide_values() {
        let mut short = prefilled("v1.2.3");
        let row = value_row(&mut short, 50);
        assert!(row.starts_with("v1.2.3"), "{row}");

        let long = format!("/work/{}/end.code-workspace", "dir/".repeat(40));
        let mut p = prefilled(&long);
        let row = value_row(&mut p, 50);
        assert!(row.starts_with('\u{2026}'), "{row}");
        assert!(row.trim_end().ends_with("end.code-workspace"), "{row}");
        p.move_cursor_home();
        let row = value_row(&mut p, 50);
        assert!(row.starts_with("/work/dir/"), "{row}");

        let mut wide = prefilled(&"\u{4e2d}".repeat(20));
        let screen = Rect::new(0, 0, 50, 12);
        let mut buf = Buffer::empty(screen);
        render_input_prompt(&mut wide, screen, &mut buf, crate::theme::Theme::BLACK);
        let r = wide.last_rect;
        let (left, right) = (r.x + 2, r.x + r.width - 2);
        assert!(
            20 < right - left && right - left < 40,
            "field is {}",
            right - left
        );
        let (caret, cy) = p.last_caret.expect("terminal caret inside the field");
        assert_eq!(cy, r.y + 1);
        assert!((left..right).contains(&caret));
        assert_eq!(buf[(left, r.y + 1)].symbol(), "\u{2026}");
        wide.move_cursor_home();
        assert!(value_row(&mut wide, 50).starts_with('\u{4e2d}'));
    }

    /// #855: a confirm prompt ignores typed characters, submits `Some("")`, and
    /// renders only its question and key hints with no caret under both boxed
    /// and Croft Loch surface themes.
    #[test]
    fn confirm_prompt_rejects_input_and_renders_without_caret() {
        let mut p = trash_confirm();
        for c in "no".chars() {
            p.push_char(c);
        }
        assert_eq!(p.value, "");
        assert_eq!(p.submit_value().as_deref(), Some(""));

        let screen = Rect::new(0, 0, 80, 12);
        let mut buf = Buffer::empty(screen);
        render_input_prompt(&mut p, screen, &mut buf, crate::theme::Theme::BLACK);
        let r = p.last_rect;
        assert_eq!(r.height, 3, "the title and one line of keys");
        let row: String = (r.x + 2..r.x + r.width - 2)
            .map(|x| buf[(x, r.y + 1)].symbol().to_string())
            .collect();
        assert!(
            row.starts_with("Enter or Y to trash · Esc or N to keep"),
            "{row}"
        );
        let caret = (r.y..r.y + r.height).any(|y| {
            (r.x..r.x + r.width).any(|x| buf[(x, y)].modifier.contains(Modifier::SLOW_BLINK))
        });
        assert!(!caret, "a confirm has no caret");

        // Its details are shown whole, however long.
        let path = "~/.croft/extensions/sqlite/1.0.0-0123456789abcdef/bin/croft-sqlite";
        let mut p = trash_confirm().with_details(vec![path.into(), "serve --all".into()]);
        for theme in [
            crate::theme::Theme::BLACK,
            crate::theme::Theme::from_id("loch"),
        ] {
            let mut buf = Buffer::empty(screen);
            render_input_prompt(&mut p, screen, &mut buf, theme);
            let r = p.last_rect;
            let text: String = (r.y..r.bottom())
                .map(|y| {
                    (r.x + 2..r.right() - 2)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect();
            assert!(text.contains(path), "{text}");
            assert!(
                text.contains("serve --all") && text.contains("Enter or Y"),
                "{text}"
            );
        }

        // A yes is taken only once all of them were.
        for theme in [
            crate::theme::Theme::BLACK,
            crate::theme::Theme::from_id("loch"),
        ] {
            let mut p = trash_confirm().with_details(vec!["x".into(); 20]);
            assert_eq!(p.submit_value(), None, "before the first frame");
            for (height, answer) in [(12, None), (40, Some(""))] {
                let screen = Rect::new(0, 0, 80, height);
                let mut buf = Buffer::empty(screen);
                render_input_prompt(&mut p, screen, &mut buf, theme);
                assert_eq!(p.submit_value().as_deref(), answer);
                let r = p.last_rect;
                let more = (r.y..r.bottom()).any(|y| line(&buf, r, y).contains("There is more"));
                assert_eq!(more, answer.is_none());
            }
        }

        // Croft Loch surface card confirm.
        let mut loch = trash_confirm();
        let buf = loch_prompt(&mut loch);
        let r = loch.last_rect;
        assert_eq!(r.height, 4);
        assert!(line(&buf, r, r.y + 1).contains("Move 'scratch.py' to Trash?"));
        assert!(line(&buf, r, r.y + 2).contains("Enter or Y to trash"));
        assert_eq!(loch.last_caret, None);
    }

    /// #3306: what the answers do is shown whole however narrow the screen,
    /// and so are the question and the field's placeholder where they fit.
    #[test]
    fn a_long_hint_goes_on_to_the_next_line() {
        let hint = "reload + Enter discards your edits · compare + Enter diffs disk vs buffer \
                    · anything else keeps them";
        for theme in [
            crate::theme::Theme::BLACK,
            crate::theme::Theme::from_id("loch"),
        ] {
            for (width, height) in [(60, 20), (80, 20), (100, 30), (200, 50)] {
                let mut p = InputPrompt::new(
                    InputPurpose::CreateTag,
                    "a.txt changed on disk and you have unsaved edits.",
                    "type reload to discard edits, or compare to diff",
                )
                .with_hint(hint);
                let screen = Rect::new(0, 0, width, height);
                let mut buf = Buffer::empty(screen);
                render_input_prompt(&mut p, screen, &mut buf, theme);
                let r = p.last_rect;
                let said = (r.y..r.bottom())
                    .map(|y| {
                        (r.x + 1..r.right() - 1)
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(said.contains(hint), "{width}: {said}");
                assert!(said.contains(&p.title), "{width}: {said}");
                assert!(said.contains(&p.placeholder), "{width}: {said}");
            }
        }
    }

    /// Croft Loch: the question is a label inside the card, not a title on
    /// its edge; the value sits in a lifted field with the terminal's caret
    /// at its end (no painted block); the keys are in a footer on chrome.
    #[test]
    fn croft_loch_prompt_is_a_card_with_a_field_and_a_footer() {
        let t = crate::theme::tones(crate::theme::Theme::from_id("loch")).unwrap();
        let mut p = prefilled("v1.2");
        let buf = loch_prompt(&mut p);
        let r = p.last_rect;
        assert!(!line(&buf, r, r.y).contains("Tag"), "no title on the edge");
        assert!(line(&buf, r, r.y + 1).contains("Tag"));
        assert_eq!(buf[(r.x + 2, r.y + 1)].fg, t.strong());
        let field = line(&buf, r, r.y + 2);
        assert!(field.contains(" v1.2"), "{field:?}");
        assert_ne!(buf[(r.x + 2, r.y + 2)].bg, t.raised(), "a lifted field");
        assert_eq!(p.last_caret, Some((r.x + 7, r.y + 2)));
        let blinking = (r.y..r.bottom())
            .any(|y| (r.x..r.right()).any(|x| buf[(x, y)].modifier.contains(Modifier::SLOW_BLINK)));
        assert!(!blinking, "no painted caret");
        let footer = line(&buf, r, r.y + 3);
        assert!(
            footer.contains("\u{21b5} confirm   esc cancel"),
            "{footer:?}"
        );
        assert_eq!(buf[(r.x + 2, r.y + 3)].bg, t.chrome());
        let mut empty = InputPrompt::new(InputPurpose::CreateTag, "Tag", "name");
        let buf = loch_prompt(&mut empty);
        let r = empty.last_rect;
        assert!(line(&buf, r, r.y + 2).contains(" name"));
        assert!(buf[(r.x + 3, r.y + 2)].modifier.contains(Modifier::ITALIC));
        assert_eq!(empty.last_caret, Some((r.x + 3, r.y + 2)));
    }
}

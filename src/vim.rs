//! Native modal (vim-style) editing for the editor pane.
//!
//! This module is a pure input state machine: it consumes [`KeyEvent`]s and
//! emits [`VimAction`]s describing the editing intent, without ever touching
//! an `Editor`. The application layer (`app::apply_vim_action`) maps those
//! intents onto the editor's existing primitives (`move_left`, `delete_lines`,
//! `yank_lines`, ...). Keeping the parser side-effect-free is what makes the
//! brittle parts — counts, operator-pending, text objects, `f`/`t`, search,
//! ex-commands — unit-testable in isolation.
//!
//! Normal, Insert, Visual, line and block selections share one command
//! parser. Operators combine with motions or the spans in [`objects`]. The
//! app owns registers, marks, undo boundaries, repeat and scrolling. [`ex`]
//! parses commands and evaluates substitutions against the same regex
//! dialect as [`compile_vim_search`]. See `docs/KEYBINDINGS.md` for the keys.
//!
//! When vim mode is disabled the machine reports [`VimKeyResult::PassThrough`]
//! for every key, so the editor behaves exactly as before.

pub mod ex;
pub mod objects;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// High-level mode shown in the status bar and used to decide whether keys
/// reach the underlying editor (Insert) or are interpreted (everything else).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimMode {
    Normal,
    Insert,
    Visual,
    VisualLine,
    VisualBlock,
    /// Typing an ex command after `:`.
    Command,
    /// Typing a search pattern after `/` or `?`.
    Search,
}

/// Operators in scope. Each combines with a motion, a text object, or itself
/// (the doubled linewise form `dd`/`yy`/`cc`/`>>`/`<<`/`gUU`/`guu`/`g~~`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Delete,
    Yank,
    Change,
    Indent,
    Dedent,
    UpperCase,
    LowerCase,
    ToggleCase,
}

impl Op {
    /// Whether this operator reads/writes the selected Vim register.
    fn uses_register(self) -> bool {
        matches!(self, Op::Delete | Op::Yank | Op::Change)
    }
}

/// Direction of a character search (`f`/`t` family) within the current line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKind {
    /// `f` — land on the next occurrence to the right.
    CharForward,
    /// `t` — land just before the next occurrence to the right.
    TillForward,
    /// `F` — land on the previous occurrence to the left.
    CharBackward,
    /// `T` — land just after the previous occurrence to the left.
    TillBackward,
}

/// A cursor movement. Distances default to one cell; counts are carried
/// separately on the emitted action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordForward,
    WordBackward,
    WordEnd,
    /// `0` — first column.
    LineStart,
    /// `^` — first non-blank column.
    FirstNonBlank,
    /// `$` — end of line.
    LineEnd,
    /// `gg` with no count.
    FileStart,
    /// `G` with no count.
    FileEnd,
    /// `{n}G` or `{n}gg` — jump to an absolute 1-based line.
    GotoLine(usize),
    /// `f`/`t`/`F`/`T` with the resolved target character.
    Find(FindKind, char),
    /// `;` — repeat the last `f`/`t` in its original direction.
    RepeatFind,
    /// `,` — repeat the last `f`/`t` reversed.
    RepeatFindRev,
    /// `%` — jump to matching bracket.
    MatchBracket,
    /// `'{mark}` — jump to first non-blank of mark's line (linewise under ops).
    MarkLine(char),
    /// `` `{mark} `` — jump to exact `(row, col)` of mark (charwise under ops).
    MarkExact(char),
}

/// Viewport scroll commands bound to Vim Ctrl chords in Normal/Visual mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollKind {
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    LineDown,
    LineUp,
}

/// Text objects selected by `i`/`a` + object char in operator-pending or Visual
/// mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextObject {
    /// `iw` — the word under the cursor, no surrounding whitespace.
    InnerWord,
    /// `aw` — the word under the cursor plus surrounding whitespace.
    AWord,
    /// `iW` — the non-whitespace WORD under the cursor.
    InnerBigWord,
    /// `aW` — the WORD plus surrounding whitespace.
    ABigWord,
    /// `i"` / `i'` / `` i` `` — inside a quote pair on the current line.
    InnerQuote(char),
    /// `a"` / `a'` / `` a` `` — quote pair plus surrounding spaces.
    AQuote(char),
    /// `i(` / `i{` / `i[` / `i<` — inside balanced delimiters.
    InnerBracket(char, char),
    /// `a(` / `a{` / `a[` / `a<` — balanced delimiters inclusive.
    ABracket(char, char),
    /// `ip` — contiguous paragraph lines (linewise).
    InnerParagraph,
    /// `ap` — paragraph lines plus adjacent blank lines (linewise).
    AParagraph,
    /// `is` — inner sentence.
    InnerSentence,
    /// `as` — sentence plus surrounding whitespace.
    ASentence,
    /// `it` — inner HTML/XML tag body.
    InnerTag,
    /// `at` — HTML/XML tag pair inclusive.
    ATag,
}

/// What an operator acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Motion(Motion),
    /// The doubled-operator linewise form (`dd`, `yy`, `cc`).
    Lines,
    Object(TextObject),
}

/// Where `i a I A o O` place the cursor before entering Insert mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertAt {
    /// `i` — before the cursor.
    Cursor,
    /// `a` — after the cursor.
    After,
    /// `I` — first non-blank of the line.
    LineStart,
    /// `A` — end of the line.
    LineEnd,
    /// `o` — open a new line below.
    Below,
    /// `O` — open a new line above.
    Above,
}

/// Paste placement for `p` / `P`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteAt {
    /// `p` — after the cursor / below the line.
    After,
    /// `P` — before the cursor / above the line.
    Before,
}

/// Search direction for `/` `?` and the `n` `N` repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDir {
    Forward,
    Backward,
}

impl SearchDir {
    fn reversed(self) -> Self {
        match self {
            SearchDir::Forward => SearchDir::Backward,
            SearchDir::Backward => SearchDir::Forward,
        }
    }
}

/// A resolved editing intent. The application layer translates each variant
/// into calls on the editor; the vim machine never mutates a buffer itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VimAction {
    Move(Motion, usize),
    Operate {
        op: Op,
        target: Target,
        count: usize,
    },
    DeleteChar(usize),
    Insert(InsertAt),
    Paste(PasteAt, usize),
    Undo,
    Redo,
    EnterVisual {
        line: bool,
    },
    /// Toggle between charwise Visual (`v`) and linewise Visual (`V`) while
    /// keeping the active visual anchor.
    SwitchVisual {
        line: bool,
    },
    ExitVisual,
    /// Apply an operator to the active visual selection, then leave Visual.
    VisualOperate(Op),
    /// Leave Insert mode; the app clamps the caret one cell left (vim style).
    ExitInsert,
    /// Run an ex command (text after `:`, without the colon).
    RunEx(String),
    /// Execute a search for `pattern` in `dir`, advancing `count` matches
    /// (default 1) and optionally applying `op` (`d/foo`, `c?bar`, `dn`) over
    /// the exclusive span to the landing match (#1043).
    Search {
        dir: SearchDir,
        pattern: String,
        count: usize,
        op: Option<Op>,
    },
    /// Clear any pending operator/count and drop the visual selection.
    ClearPending,
    /// `q{a-z}` — start recording into a register, or `q` while recording
    /// stops it. The app owns the recording; the machine only routes the key.
    MacroRecord(Option<char>),
    /// `@{a-z}` with a count; `@@` replays the last macro (`None`).
    MacroReplay(Option<char>, usize),
    /// Start or switch to a rectangular selection.
    VisualBlock,
    /// Insert on each row of the rectangle at its left (`I`) or right (`A`) edge.
    BlockInsert {
        append: bool,
    },
    /// Reapply the last completed edit. An explicit count replaces its count.
    Repeat(Option<usize>),
    /// Dynamic feedback for an unsupported text object, `g` prefix, register,
    /// mark, or invalid operator target (#1042).
    UnsupportedMsg(String),
    /// Select register `{reg}` for the immediately following yank/delete/
    /// change/paste action (`"ayy`, `"ap`, `"+y`, `"_d`).
    UseRegister(char),
    /// `r{c}` / `{count}r{c}` — replace `count` chars starting at cursor.
    ReplaceChar(char, usize),
    /// Visual `r{c}` — replace every non-newline char in the visual selection.
    VisualReplaceChar(char),
    /// `J` / `{count}J` — join `count.max(2)` lines.
    JoinLines(usize),
    /// Visual `J` — join all lines in the visual selection.
    VisualJoinLines,
    /// `s` / `{count}s` — delete `count` chars on line and enter Insert mode.
    SubstituteChar(usize),
    /// `~` / `{count}~` — toggle case of `count` chars and advance cursor.
    SwapCaseChar(usize),
    /// `vi"` / `va(` / `vip` / ... — select a text object while in Visual mode.
    VisualSelectObject(TextObject, usize),
    /// Visual `o` — swap anchor and cursor end of the visual selection.
    VisualSwapEnds,
    /// `gv` — reselect the previous Visual / VisualLine selection.
    ReselectVisual,
    /// `m{a-zA-Z}` — record mark at the current cursor position.
    SetMark(char),
    /// `*` / `#` — search forward/backward for the whole word under cursor.
    SearchWord(SearchDir, usize),
    /// `Ctrl+D/U/F/B/E/Y` viewport scroll commands.
    Scroll(ScrollKind, usize),
    /// `Ctrl+O` — jump back in navigation history.
    JumpBack(usize),
    /// `Ctrl+I` — jump forward in navigation history.
    JumpForward(usize),
}

/// The outcome of feeding one key to the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VimKeyResult {
    /// The key was interpreted; apply these actions and do not let the editor
    /// see the key. An empty vector means "consumed, nothing to do yet" (e.g.
    /// a pending operator or a digit of a count).
    Consumed(Vec<VimAction>),
    /// The key is not claimed by vim; the editor should handle it normally
    /// (Insert-mode typing, or any Cmd/Ctrl shortcut in Normal mode).
    PassThrough,
}

/// The modal editing state for the editor pane. One instance lives on `App`.
#[derive(Clone, Debug)]
pub struct VimState {
    pub enabled: bool,
    mode: VimMode,
    /// Count accumulated for the next motion/command (`None` = unset = 1).
    count: Option<usize>,
    /// Operator awaiting its target, set by `d`/`y`/`c` in Normal mode.
    pending_op: Option<Op>,
    /// Count captured at the moment the operator was pressed.
    op_count: Option<usize>,
    /// `f`/`t`/`F`/`T` awaiting their target character.
    pending_find: Option<FindKind>,
    /// `q` pressed in Normal mode, awaiting the register letter. Set only
    /// when not already recording — a second `q` stops instead.
    pending_record: bool,
    /// The APP's recording state, pushed in by [`VimState::set_recording`]
    /// after every change. Never written by the machine: `q` needs to know
    /// whether it starts or stops, and a copy the machine maintained itself
    /// drifted out of sync with the palette's recorder.
    app_recording: bool,
    /// `@` pressed, awaiting the register letter (or a second `@`).
    pending_replay: bool,
    /// After an operator, `i`/`a` was pressed and we await the object char.
    /// `Some(true)` = inner (`i`), `Some(false)` = around (`a`).
    pending_textobj: Option<bool>,
    /// `g` was pressed and we await a second key (`gg`, `gU`, `gu`, `g~`, `gv`).
    pending_g: bool,
    /// `r` was pressed (Normal or Visual) and we await the replacement char.
    pending_replace: bool,
    /// `"` was pressed and we await the register name char.
    pending_register_pick: bool,
    /// Register chosen by `"{reg}`, applied to the next register-aware action.
    selected_register: Option<char>,
    /// `m` was pressed and we await the mark letter.
    pending_mark_set: bool,
    /// `'` (`Some(true)`) or `` ` `` (`Some(false)`) awaiting the mark char.
    pending_mark_goto: Option<bool>,
    /// Buffer for the `:` / `/` / `?` line currently being typed.
    cmdline: String,
    /// Direction of the search line currently being typed.
    search_dir: SearchDir,
    /// Pending count captured when `/` or `?` opened (`3/self`, `2d3/foo`) (#1043).
    search_count: usize,
    /// Pending operator captured when `/` or `?` opened (`d/foo`, `c?bar`) (#1043).
    search_op: Option<Op>,
    /// Mode to return to when the search command line finishes or cancels
    /// (Normal, Visual, or VisualLine) (#1043).
    search_return_mode: VimMode,
    /// Last completed search, reused by `n` / `N`.
    last_search: Option<(SearchDir, String)>,
    /// Anchor of the active visual selection (row, col).
    visual_anchor: Option<(usize, usize)>,
}

impl Default for VimState {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: VimMode::Normal,
            count: None,
            pending_op: None,
            op_count: None,
            pending_find: None,
            pending_record: false,
            app_recording: false,
            pending_replay: false,
            pending_textobj: None,
            pending_g: false,
            pending_replace: false,
            pending_register_pick: false,
            selected_register: None,
            pending_mark_set: false,
            pending_mark_goto: None,
            cmdline: String::new(),
            search_dir: SearchDir::Forward,
            search_count: 1,
            search_op: None,
            search_return_mode: VimMode::Normal,
            last_search: None,
            visual_anchor: None,
        }
    }
}

impl VimState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> VimMode {
        self.mode
    }

    /// Anchor used by the app to rebuild the visual selection after a motion.
    pub fn visual_anchor(&self) -> Option<(usize, usize)> {
        self.visual_anchor
    }

    /// Record where Visual mode started so motions can extend the selection.
    pub fn set_visual_anchor(&mut self, row: usize, col: usize) {
        self.visual_anchor = Some((row, col));
    }

    /// A count, operator, or other prefix awaits its next key (an Esc in
    /// Normal mode cancels it).
    pub fn has_pending(&self) -> bool {
        self.count.is_some()
            || self.pending_op.is_some()
            || self.pending_find.is_some()
            || self.pending_record
            || self.pending_replay
            || self.pending_textobj.is_some()
            || self.pending_g
            || self.pending_replace
            || self.pending_register_pick
            || self.selected_register.is_some()
            || self.pending_mark_set
            || self.pending_mark_goto.is_some()
    }

    /// True when Vim Normal/Visual mode owns this plain `Ctrl+{letter}` chord
    /// (`Ctrl+O/I/V/D/U/F/B/E/Y/R`), preventing global/editor shortcuts like
    /// sidebar toggle (`Ctrl+B`), Find (`Ctrl+F`), and Add Next Match
    /// (`Ctrl+D`) from stealing it while Vim mode is active in the editor
    /// (#1042). `Cmd` (`SUPER`) shortcuts are never claimed.
    pub fn owns_ctrl_key(&self, key: KeyEvent) -> bool {
        self.enabled
            && matches!(
                self.mode,
                VimMode::Normal | VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
            )
            && key.modifiers == KeyModifiers::CONTROL
            && matches!(
                key.code,
                KeyCode::Char(
                    'b' | 'd'
                        | 'e'
                        | 'f'
                        | 'i'
                        | 'o'
                        | 'r'
                        | 'u'
                        | 'v'
                        | 'y'
                        | 'B'
                        | 'D'
                        | 'E'
                        | 'F'
                        | 'I'
                        | 'O'
                        | 'R'
                        | 'U'
                        | 'V'
                        | 'Y'
                )
            )
    }

    /// Record the last search term from app-side `*` / `#` so `n` and `N`
    /// repeat it with matching direction and whole-word semantics.
    pub fn set_last_search(&mut self, dir: SearchDir, term: String) {
        self.last_search = Some((dir, term));
    }

    /// The last search pattern (used by `:s//rep/` when the pattern is empty).
    pub fn last_search_pattern(&self) -> Option<&str> {
        self.last_search.as_ref().map(|(_, s)| s.as_str())
    }

    /// Restore the selection kind and anchor for `gv` or a text object.
    pub fn set_visual_mode(&mut self, mode: VimMode, anchor: (usize, usize)) {
        self.clear_pending();
        self.mode = mode;
        self.visual_anchor = Some(anchor);
    }

    /// A command is half typed: a count, operator or other prefix awaits its
    /// next key, or the `:` / `/` / `?` line is open.
    pub fn has_half_typed_command(&self) -> bool {
        self.has_pending() || matches!(self.mode, VimMode::Command | VimMode::Search)
    }

    /// Drop a half-typed command as Esc on it does: the `:` / `/` / `?` line
    /// closes back to the mode it was opened from, and a pending count or
    /// operator (the `d` of `d/foo`) is forgotten. The app also calls it when
    /// the active editor changes under the command (#1043), so the command
    /// never lands on a buffer it was not typed in.
    pub fn cancel_half_typed_command(&mut self) {
        match self.mode {
            VimMode::Search => self.mode = self.search_return_mode,
            VimMode::Command => self.mode = VimMode::Normal,
            _ => {}
        }
        self.search_return_mode = VimMode::Normal;
        self.cmdline.clear();
        self.clear_pending();
    }

    /// Short uppercase label for the status bar, or `None` while typing a
    /// `:`/`/`/`?` line (the caller shows [`Self::command_line`] instead).
    pub fn mode_label(&self) -> Option<&'static str> {
        match self.mode {
            VimMode::Normal => Some("NORMAL"),
            VimMode::Insert => Some("INSERT"),
            VimMode::Visual => Some("VISUAL"),
            VimMode::VisualLine => Some("V-LINE"),
            VimMode::VisualBlock => Some("V-BLOCK"),
            VimMode::Command | VimMode::Search => None,
        }
    }

    /// Tell the machine whether a macro recording is live. The app calls
    /// this after every start/stop from EITHER entry point (vim `q` or the
    /// palette), so `q` always branches on the real state instead of a copy
    /// the machine maintained for itself.
    pub fn set_recording(&mut self, recording: bool) {
        self.app_recording = recording;
        if !recording {
            self.pending_record = false;
        }
    }

    /// The full command/search line including its leading sigil, when one is
    /// being typed.
    pub fn command_line(&self) -> Option<String> {
        match self.mode {
            VimMode::Command => Some(format!(":{}", self.cmdline)),
            VimMode::Search => {
                let sigil = match self.search_dir {
                    SearchDir::Forward => '/',
                    SearchDir::Backward => '?',
                };
                Some(format!("{sigil}{}", self.cmdline))
            }
            _ => None,
        }
    }

    /// Toggle modal editing. Always resets to a clean Normal state so a
    /// half-typed command can't survive the flip.
    pub fn toggle(&mut self) {
        self.enabled = !self.enabled;
        self.reset_to_normal();
    }

    /// Enter Insert mode. Used by the app after a change operator (`cw`,
    /// `ciw`, `cc`) where the deletion happens app-side and the machine must
    /// then accept typed text.
    pub fn enter_insert_mode(&mut self) {
        self.clear_pending();
        self.mode = VimMode::Insert;
    }

    pub(crate) fn reset_to_normal(&mut self) {
        self.mode = VimMode::Normal;
        self.clear_pending();
        self.visual_anchor = None;
        self.cmdline.clear();
    }

    fn clear_pending(&mut self) {
        self.count = None;
        self.pending_op = None;
        self.op_count = None;
        self.pending_find = None;
        self.pending_textobj = None;
        self.pending_g = false;
        self.pending_replace = false;
        self.pending_register_pick = false;
        self.selected_register = None;
        self.pending_mark_set = false;
        self.pending_mark_goto = None;
        self.pending_record = false;
        self.pending_replay = false;
        self.search_count = 1;
        self.search_op = None;
    }

    fn with_register(&mut self, uses_reg: bool, action: VimAction) -> Vec<VimAction> {
        let reg = self.selected_register.take();
        if uses_reg && let Some(r) = reg {
            vec![VimAction::UseRegister(r), action]
        } else {
            vec![action]
        }
    }

    fn take_count(&mut self) -> usize {
        self.count.take().unwrap_or(1)
    }

    /// Effective count for an operator+motion: the count before the operator
    /// multiplied by the count before the motion (vim's `2d3w` = 6 words).
    fn operator_eff(&mut self) -> usize {
        self.op_count
            .take()
            .unwrap_or(1)
            .saturating_mul(self.count.take().unwrap_or(1))
    }

    /// Apply the resolved motion: as an operator target if one is pending,
    /// otherwise as a plain cursor move (which the app extends in Visual).
    fn resolve_motion(&mut self, motion: Motion) -> VimKeyResult {
        self.pending_g = false;
        if let Some(op) = self.pending_op.take() {
            let count = self.operator_eff();
            let actions = self.with_register(
                op.uses_register(),
                VimAction::Operate {
                    op,
                    target: Target::Motion(motion),
                    count,
                },
            );
            return VimKeyResult::Consumed(actions);
        }
        self.selected_register = None;
        let count = self.take_count();
        VimKeyResult::Consumed(vec![VimAction::Move(motion, count)])
    }

    fn exit_visual(&mut self) {
        self.mode = VimMode::Normal;
        self.visual_anchor = None;
        self.clear_pending();
    }

    /// Feed one key to the machine.
    pub fn on_key(&mut self, key: KeyEvent) -> VimKeyResult {
        if !self.enabled {
            return VimKeyResult::PassThrough;
        }
        match self.mode {
            VimMode::Insert => self.on_key_insert(key),
            VimMode::Command => self.on_key_cmdline(key, false),
            VimMode::Search => self.on_key_cmdline(key, true),
            VimMode::Normal | VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock => {
                self.on_key_normal_like(key)
            }
        }
    }

    fn on_key_insert(&mut self, key: KeyEvent) -> VimKeyResult {
        if key.code == KeyCode::Esc {
            self.mode = VimMode::Normal;
            return VimKeyResult::Consumed(vec![VimAction::ExitInsert]);
        }
        VimKeyResult::PassThrough
    }

    fn on_key_cmdline(&mut self, key: KeyEvent, is_search: bool) -> VimKeyResult {
        match key.code {
            KeyCode::Esc => {
                self.cancel_half_typed_command();
                VimKeyResult::Consumed(vec![])
            }
            KeyCode::Enter => {
                let text = std::mem::take(&mut self.cmdline);
                self.mode = if is_search {
                    self.search_return_mode
                } else {
                    VimMode::Normal
                };
                self.search_return_mode = VimMode::Normal;
                if is_search {
                    let count = std::mem::replace(&mut self.search_count, 1);
                    let op = self.search_op.take();
                    if text.is_empty() {
                        return VimKeyResult::Consumed(vec![]);
                    }
                    self.last_search = Some((self.search_dir, text.clone()));
                    VimKeyResult::Consumed(vec![VimAction::Search {
                        dir: self.search_dir,
                        pattern: text,
                        count,
                        op,
                    }])
                } else {
                    if text.is_empty() {
                        return VimKeyResult::Consumed(vec![]);
                    }
                    VimKeyResult::Consumed(vec![VimAction::RunEx(text)])
                }
            }
            KeyCode::Backspace => {
                if self.cmdline.pop().is_none() {
                    // Backspacing past the leading sigil cancels the line.
                    self.cancel_half_typed_command();
                }
                VimKeyResult::Consumed(vec![])
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
            {
                self.cmdline.push(c);
                VimKeyResult::Consumed(vec![])
            }
            _ => VimKeyResult::Consumed(vec![]),
        }
    }

    fn on_key_normal_like(&mut self, key: KeyEvent) -> VimKeyResult {
        let in_visual = matches!(
            self.mode,
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
        );

        // A pending `r` (Normal or Visual) consumes the very next character as
        // the replacement character; Esc cancels without changing mode.
        if self.pending_replace {
            self.pending_replace = false;
            if let Some(c) = plain_char(key) {
                if in_visual {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualReplaceChar(c)]);
                }
                let count = self.take_count();
                self.clear_pending();
                return VimKeyResult::Consumed(vec![VimAction::ReplaceChar(c, count)]);
            }
            if !in_visual {
                self.clear_pending();
            } else {
                self.count = None;
            }
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending `"` register prefix consumes the next key as the register
        // name (`a-z`, `A-Z`, `+`, `*`, `"`, `_`, `0`). Any other printable
        // key reports an error rather than falling through to an insert (#1042).
        if self.pending_register_pick {
            self.pending_register_pick = false;
            if let Some(c) = plain_char(key) {
                if c.is_ascii_alphabetic() || matches!(c, '+' | '*' | '"' | '_' | '0') {
                    self.selected_register = Some(c);
                    return VimKeyResult::Consumed(vec![]);
                }
                self.clear_pending();
                return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                    "vim: register '{c}' is not supported"
                ))]);
            }
            self.clear_pending();
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending `m` mark-set consumes the next key as the mark name.
        if self.pending_mark_set {
            self.pending_mark_set = false;
            if let Some(c) = plain_char(key) {
                self.clear_pending();
                if c.is_ascii_alphabetic() {
                    return VimKeyResult::Consumed(vec![VimAction::SetMark(c)]);
                }
                return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                    "vim: mark '{c}' is not supported"
                ))]);
            }
            self.clear_pending();
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending `'` / `` ` `` mark-jump consumes the next key as a mark
        // motion (honoured in Normal, Visual, and operator-pending modes).
        if let Some(linewise) = self.pending_mark_goto.take() {
            if let Some(c) = plain_char(key) {
                let valid =
                    c.is_ascii_alphabetic() || (linewise && c == '\'') || (!linewise && c == '`');
                if valid {
                    let motion = if linewise {
                        Motion::MarkLine(c)
                    } else {
                        Motion::MarkExact(c)
                    };
                    return self.resolve_motion(motion);
                }
                let prefix = if linewise { '\'' } else { '`' };
                if !in_visual {
                    self.clear_pending();
                } else {
                    self.count = None;
                }
                return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                    "vim: mark '{prefix}{c}' is not supported"
                ))]);
            }
            if !in_visual {
                self.clear_pending();
            }
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending f/t/F/T consumes the very next character as its target.
        if let Some(kind) = self.pending_find {
            self.pending_find = None;
            if let Some(c) = plain_char(key) {
                return self.resolve_motion(Motion::Find(kind, c));
            }
            if !in_visual {
                self.clear_pending();
            }
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending text object (after operator + i/a, or Visual + i/a)
        // expects the object char. Unsupported objects report clearly instead
        // of silently dropping and leaking follow-up keys into edits (#1042).
        if let Some(inner) = self.pending_textobj.take() {
            if let Some(c) = plain_char(key) {
                if let Some(obj) = parse_text_object(inner, c) {
                    if let Some(op) = self.pending_op.take() {
                        let count = self.operator_eff();
                        let actions = self.with_register(
                            op.uses_register(),
                            VimAction::Operate {
                                op,
                                target: Target::Object(obj),
                                count,
                            },
                        );
                        return VimKeyResult::Consumed(actions);
                    }
                    if in_visual {
                        let count = self.take_count();
                        return VimKeyResult::Consumed(vec![VimAction::VisualSelectObject(
                            obj, count,
                        )]);
                    }
                } else {
                    let prefix = if inner { 'i' } else { 'a' };
                    if !in_visual {
                        self.clear_pending();
                    } else {
                        self.count = None;
                    }
                    return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                        "vim: text object '{prefix}{c}' is not supported"
                    ))]);
                }
            }
            if !in_visual {
                self.clear_pending();
            }
            return VimKeyResult::Consumed(vec![]);
        }

        // A pending register letter must consume the NEXT key whatever it is.
        // The per-character handlers below only see plain `Char`s, so without
        // this an arrow key after `q` returns at the motion arms and leaves
        // `pending_record` set — the next letter would then silently start a
        // recording the user never asked for. Vim aborts the gesture on a
        // non-register key, so consume it and clear.
        if (self.pending_record || self.pending_replay) && !matches!(key.code, KeyCode::Char(_)) {
            self.pending_record = false;
            self.pending_replay = false;
            let _ = self.take_count();
            return VimKeyResult::Consumed(vec![]);
        }

        match key.code {
            KeyCode::Esc => {
                if in_visual {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::ExitVisual]);
                }
                self.clear_pending();
                return VimKeyResult::Consumed(vec![VimAction::ClearPending]);
            }
            // Legacy terminals send the same byte for Ctrl+I and Tab.
            KeyCode::Tab if key.modifiers.is_empty() => {
                let count = self.take_count();
                if in_visual {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![
                        VimAction::ExitVisual,
                        VimAction::JumpForward(count),
                    ]);
                }
                self.clear_pending();
                return VimKeyResult::Consumed(vec![VimAction::JumpForward(count)]);
            }
            KeyCode::Up => return self.resolve_motion(Motion::Up),
            KeyCode::Down => return self.resolve_motion(Motion::Down),
            KeyCode::Left => return self.resolve_motion(Motion::Left),
            KeyCode::Right => return self.resolve_motion(Motion::Right),
            _ => {}
        }

        // Vim Ctrl chords in Normal and Visual mode (#1042): redo (`Ctrl+R`),
        // jump list (`Ctrl+O`/`Ctrl+I`), scrolling (`Ctrl+D/U/F/B/E/Y`), and
        // Visual Block (`Ctrl+V`, owned so it never pastes clipboard text).
        if key.modifiers == KeyModifiers::CONTROL
            && let KeyCode::Char(ch) = key.code
        {
            match ch.to_ascii_lowercase() {
                'r' if self.mode == VimMode::Normal
                    && self.pending_op.is_none()
                    && !self.pending_g =>
                {
                    self.clear_pending();
                    return VimKeyResult::Consumed(vec![VimAction::Redo]);
                }
                'r' => {
                    self.clear_pending();
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![
                            VimAction::ExitVisual,
                            VimAction::Redo,
                        ]);
                    }
                    return VimKeyResult::Consumed(vec![VimAction::ClearPending]);
                }
                'o' => {
                    let count = self.take_count();
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![
                            VimAction::ExitVisual,
                            VimAction::JumpBack(count),
                        ]);
                    }
                    self.clear_pending();
                    return VimKeyResult::Consumed(vec![VimAction::JumpBack(count)]);
                }
                'i' => {
                    let count = self.take_count();
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![
                            VimAction::ExitVisual,
                            VimAction::JumpForward(count),
                        ]);
                    }
                    self.clear_pending();
                    return VimKeyResult::Consumed(vec![VimAction::JumpForward(count)]);
                }
                'd' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::HalfPageDown,
                        count,
                    )]);
                }
                'u' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::HalfPageUp,
                        count,
                    )]);
                }
                'f' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::PageDown,
                        count,
                    )]);
                }
                'b' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::PageUp,
                        count,
                    )]);
                }
                'e' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::LineDown,
                        count,
                    )]);
                }
                'y' => {
                    let count = self.take_count();
                    if !in_visual {
                        self.clear_pending();
                    }
                    return VimKeyResult::Consumed(vec![VimAction::Scroll(
                        ScrollKind::LineUp,
                        count,
                    )]);
                }
                'v' => {
                    if self.mode == VimMode::VisualBlock {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![VimAction::ExitVisual]);
                    }
                    self.clear_pending();
                    self.mode = VimMode::VisualBlock;
                    return VimKeyResult::Consumed(vec![VimAction::VisualBlock]);
                }
                _ => {}
            }
        }

        let Some(c) = plain_char(key) else {
            // Cmd/Ctrl/Alt chords and unhandled special keys fall through so
            // the editor's own shortcuts (save, copy, undo) keep working.
            return VimKeyResult::PassThrough;
        };

        // Second char of a `g` prefix (`gg`, `gU`, `gu`, `g~`, `gv`).
        if self.pending_g {
            self.pending_g = false;
            match c {
                'g' => {
                    let m = match self.count.take() {
                        Some(n) => Motion::GotoLine(n),
                        None => Motion::FileStart,
                    };
                    return self.resolve_motion(m);
                }
                'U' => {
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![VimAction::VisualOperate(
                            Op::UpperCase,
                        )]);
                    }
                    if self.pending_op == Some(Op::UpperCase) {
                        self.pending_op = None;
                        let count = self.operator_eff();
                        return VimKeyResult::Consumed(vec![VimAction::Operate {
                            op: Op::UpperCase,
                            target: Target::Lines,
                            count,
                        }]);
                    }
                    if self.pending_op.is_none() && self.mode == VimMode::Normal {
                        return self.arm_operator(Op::UpperCase);
                    }
                }
                'u' => {
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![VimAction::VisualOperate(
                            Op::LowerCase,
                        )]);
                    }
                    if self.pending_op == Some(Op::LowerCase) {
                        self.pending_op = None;
                        let count = self.operator_eff();
                        return VimKeyResult::Consumed(vec![VimAction::Operate {
                            op: Op::LowerCase,
                            target: Target::Lines,
                            count,
                        }]);
                    }
                    if self.pending_op.is_none() && self.mode == VimMode::Normal {
                        return self.arm_operator(Op::LowerCase);
                    }
                }
                '~' => {
                    if in_visual {
                        self.exit_visual();
                        return VimKeyResult::Consumed(vec![VimAction::VisualOperate(
                            Op::ToggleCase,
                        )]);
                    }
                    if self.pending_op == Some(Op::ToggleCase) {
                        self.pending_op = None;
                        let count = self.operator_eff();
                        return VimKeyResult::Consumed(vec![VimAction::Operate {
                            op: Op::ToggleCase,
                            target: Target::Lines,
                            count,
                        }]);
                    }
                    if self.pending_op.is_none() && self.mode == VimMode::Normal {
                        return self.arm_operator(Op::ToggleCase);
                    }
                }
                'v' if self.pending_op.is_none() && self.mode == VimMode::Normal => {
                    self.clear_pending();
                    return VimKeyResult::Consumed(vec![VimAction::ReselectVisual]);
                }
                _ => {}
            }
            if !in_visual {
                self.clear_pending();
            } else {
                self.count = None;
            }
            return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                "vim: 'g{c}' is not supported"
            ))]);
        }

        if self.pending_op.is_some() {
            return self.on_operator_pending_char(c);
        }

        if in_visual {
            match c {
                'd' | 'x' => {
                    let actions = self.with_register(true, VimAction::VisualOperate(Op::Delete));
                    self.exit_visual();
                    return VimKeyResult::Consumed(actions);
                }
                'y' => {
                    let actions = self.with_register(true, VimAction::VisualOperate(Op::Yank));
                    self.exit_visual();
                    return VimKeyResult::Consumed(actions);
                }
                'c' | 's' => {
                    let actions = self.with_register(true, VimAction::VisualOperate(Op::Change));
                    self.visual_anchor = None;
                    self.clear_pending();
                    self.mode = VimMode::Insert;
                    return VimKeyResult::Consumed(actions);
                }
                '>' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::Indent)]);
                }
                '<' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::Dedent)]);
                }
                'U' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::UpperCase)]);
                }
                'u' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::LowerCase)]);
                }
                '~' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::ToggleCase)]);
                }
                'r' => {
                    self.pending_replace = true;
                    return VimKeyResult::Consumed(vec![]);
                }
                'J' => {
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::VisualJoinLines]);
                }
                'o' => {
                    return VimKeyResult::Consumed(vec![VimAction::VisualSwapEnds]);
                }
                'i' => {
                    self.pending_textobj = Some(true);
                    return VimKeyResult::Consumed(vec![]);
                }
                'a' => {
                    self.pending_textobj = Some(false);
                    return VimKeyResult::Consumed(vec![]);
                }
                '"' => {
                    self.pending_register_pick = true;
                    return VimKeyResult::Consumed(vec![]);
                }
                'v' => {
                    if self.mode != VimMode::Visual {
                        self.mode = VimMode::Visual;
                        return VimKeyResult::Consumed(vec![VimAction::SwitchVisual {
                            line: false,
                        }]);
                    }
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::ExitVisual]);
                }
                'V' => {
                    if self.mode != VimMode::VisualLine {
                        self.mode = VimMode::VisualLine;
                        return VimKeyResult::Consumed(vec![VimAction::SwitchVisual {
                            line: true,
                        }]);
                    }
                    self.exit_visual();
                    return VimKeyResult::Consumed(vec![VimAction::ExitVisual]);
                }
                'I' | 'A' if self.mode == VimMode::VisualBlock => {
                    self.exit_visual();
                    self.mode = VimMode::Insert;
                    return VimKeyResult::Consumed(vec![VimAction::BlockInsert {
                        append: c == 'A',
                    }]);
                }
                'I' | 'A' | 'O' | 'p' | 'P' | ':' | '.' | 'C' | 'D' | 'Y' | 'S' => {
                    self.clear_pending();
                    return VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                        "vim: '{c}' is not supported in Visual mode"
                    ))]);
                }
                _ => {}
            }
        }

        self.on_normal_char(c)
    }

    fn on_operator_pending_char(&mut self, c: char) -> VimKeyResult {
        // Digit: `0` with no count is the line-start motion (d0); else count.
        if c.is_ascii_digit() {
            if c == '0' && self.count.is_none() {
                return self.resolve_motion(Motion::LineStart);
            }
            let d = c as usize - '0' as usize;
            self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
            return VimKeyResult::Consumed(vec![]);
        }
        // Doubled operator (dd / yy / cc / >> / << / gUU / guu / g~~) is linewise.
        let op = self.pending_op.expect("operator pending");
        if c == op_char(op) {
            self.pending_op = None;
            let count = self.operator_eff();
            let actions = self.with_register(
                op.uses_register(),
                VimAction::Operate {
                    op,
                    target: Target::Lines,
                    count,
                },
            );
            return VimKeyResult::Consumed(actions);
        }
        match c {
            'i' => {
                self.pending_textobj = Some(true);
                VimKeyResult::Consumed(vec![])
            }
            'a' => {
                self.pending_textobj = Some(false);
                VimKeyResult::Consumed(vec![])
            }
            'g' => {
                self.pending_g = true;
                VimKeyResult::Consumed(vec![])
            }
            '\'' => {
                self.pending_mark_goto = Some(true);
                VimKeyResult::Consumed(vec![])
            }
            '`' => {
                self.pending_mark_goto = Some(false);
                VimKeyResult::Consumed(vec![])
            }
            'f' => self.arm_find(FindKind::CharForward),
            't' => self.arm_find(FindKind::TillForward),
            'F' => self.arm_find(FindKind::CharBackward),
            'T' => self.arm_find(FindKind::TillBackward),
            'G' => {
                let m = match self.count.take() {
                    Some(n) => Motion::GotoLine(n),
                    None => Motion::FileEnd,
                };
                self.resolve_motion(m)
            }
            ';' => self.resolve_motion(Motion::RepeatFind),
            ',' => self.resolve_motion(Motion::RepeatFindRev),
            '/' => self.enter_search(SearchDir::Forward),
            '?' => self.enter_search(SearchDir::Backward),
            'n' => self.repeat_search(false),
            'N' => self.repeat_search(true),
            _ => {
                if let Some(m) = simple_motion(c) {
                    return self.resolve_motion(m);
                }
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                    "vim: '{c}' is not a valid motion"
                ))])
            }
        }
    }

    fn on_normal_char(&mut self, c: char) -> VimKeyResult {
        // A pending register letter consumes the NEXT key whatever it is, so
        // it must be read before digits and motions — `q1` names register
        // `1`, it does not start a count.
        if self.pending_record {
            self.pending_record = false;
            // Vim discards a count on `q`. Without this the pending count
            // survives into the recording and silently retargets its FIRST
            // key — `3qa` then `j` moves three rows, and the wrong motion is
            // what gets captured. A user cannot see a pending count, so the
            // corruption is invisible until replay.
            let _ = self.take_count();
            // Alphanumeric, not just a-z: `A-Z` and `0-9` are ordinary
            // registers here. Vim reserves 0-9 as read-only yank registers
            // and treats `qA` as append-to-`a`; croft's namespace is flat,
            // so each names its own register.
            if c.is_ascii_alphanumeric() {
                return VimKeyResult::Consumed(vec![VimAction::MacroRecord(Some(c))]);
            }
            // Not a register name: swallow, like every other bad gesture.
            return VimKeyResult::Consumed(vec![]);
        }
        if self.pending_replay {
            self.pending_replay = false;
            let count = self.take_count();
            // `@@` repeats the last macro; `@{a-z}` names a register.
            if c == '@' {
                return VimKeyResult::Consumed(vec![VimAction::MacroReplay(None, count)]);
            }
            if c.is_ascii_alphanumeric() {
                return VimKeyResult::Consumed(vec![VimAction::MacroReplay(Some(c), count)]);
            }
            return VimKeyResult::Consumed(vec![]);
        }

        if c.is_ascii_digit() {
            if c == '0' && self.count.is_none() {
                return self.resolve_motion(Motion::LineStart);
            }
            let d = c as usize - '0' as usize;
            self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
            return VimKeyResult::Consumed(vec![]);
        }

        if let Some(m) = simple_motion(c) {
            return self.resolve_motion(m);
        }

        match c {
            'i' => self.enter_insert(InsertAt::Cursor),
            'a' => self.enter_insert(InsertAt::After),
            'I' => self.enter_insert(InsertAt::LineStart),
            'A' => self.enter_insert(InsertAt::LineEnd),
            'o' => self.enter_insert(InsertAt::Below),
            'O' => self.enter_insert(InsertAt::Above),
            'G' => {
                let m = match self.count.take() {
                    Some(n) => Motion::GotoLine(n),
                    None => Motion::FileEnd,
                };
                self.resolve_motion(m)
            }
            'q' => {
                let _ = self.take_count();
                // Vim's stop gesture is a BARE `q`, so whether this key needs
                // a register letter depends on the app's recording state. The
                // app pushes that in via `set_recording` rather than the
                // machine keeping its own copy — mirroring it desynchronised
                // the two entry points, so a palette Stop left vim believing
                // it was still recording.
                if self.app_recording {
                    VimKeyResult::Consumed(vec![VimAction::MacroRecord(None)])
                } else {
                    self.pending_record = true;
                    VimKeyResult::Consumed(vec![])
                }
            }
            '@' => {
                self.pending_replay = true;
                VimKeyResult::Consumed(vec![])
            }
            'g' => {
                self.pending_g = true;
                VimKeyResult::Consumed(vec![])
            }
            'x' => {
                let count = self.take_count();
                let actions = self.with_register(true, VimAction::DeleteChar(count));
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            'd' => self.arm_operator(Op::Delete),
            'y' => self.arm_operator(Op::Yank),
            'c' => self.arm_operator(Op::Change),
            '>' => self.arm_operator(Op::Indent),
            '<' => self.arm_operator(Op::Dedent),
            'D' | 'C' => {
                let count = self.take_count();
                let op = if c == 'D' { Op::Delete } else { Op::Change };
                let actions = self.with_register(
                    true,
                    VimAction::Operate {
                        op,
                        target: Target::Motion(Motion::LineEnd),
                        count,
                    },
                );
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            's' => {
                let count = self.take_count();
                let actions = self.with_register(true, VimAction::SubstituteChar(count));
                self.clear_pending();
                self.mode = VimMode::Insert;
                VimKeyResult::Consumed(actions)
            }
            'S' => {
                let count = self.take_count();
                let actions = self.with_register(
                    true,
                    VimAction::Operate {
                        op: Op::Change,
                        target: Target::Lines,
                        count,
                    },
                );
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            'Y' => {
                let count = self.take_count();
                let actions = self.with_register(
                    true,
                    VimAction::Operate {
                        op: Op::Yank,
                        target: Target::Lines,
                        count,
                    },
                );
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            'r' => {
                self.pending_replace = true;
                VimKeyResult::Consumed(vec![])
            }
            'J' => {
                let count = self.take_count();
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::JoinLines(count)])
            }
            '~' => {
                let count = self.take_count();
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::SwapCaseChar(count)])
            }
            '"' => {
                self.pending_register_pick = true;
                VimKeyResult::Consumed(vec![])
            }
            'm' => {
                self.pending_mark_set = true;
                VimKeyResult::Consumed(vec![])
            }
            '\'' => {
                self.pending_mark_goto = Some(true);
                VimKeyResult::Consumed(vec![])
            }
            '`' => {
                self.pending_mark_goto = Some(false);
                VimKeyResult::Consumed(vec![])
            }
            '*' => {
                let count = self.take_count();
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::SearchWord(SearchDir::Forward, count)])
            }
            '#' => {
                let count = self.take_count();
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::SearchWord(SearchDir::Backward, count)])
            }
            'p' => {
                let count = self.take_count();
                let actions = self.with_register(true, VimAction::Paste(PasteAt::After, count));
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            'P' => {
                let count = self.take_count();
                let actions = self.with_register(true, VimAction::Paste(PasteAt::Before, count));
                self.clear_pending();
                VimKeyResult::Consumed(actions)
            }
            'u' => {
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::Undo])
            }
            'v' => {
                self.clear_pending();
                self.mode = VimMode::Visual;
                VimKeyResult::Consumed(vec![VimAction::EnterVisual { line: false }])
            }
            'V' => {
                self.clear_pending();
                self.mode = VimMode::VisualLine;
                VimKeyResult::Consumed(vec![VimAction::EnterVisual { line: true }])
            }
            'f' => self.arm_find(FindKind::CharForward),
            't' => self.arm_find(FindKind::TillForward),
            'F' => self.arm_find(FindKind::CharBackward),
            'T' => self.arm_find(FindKind::TillBackward),
            ';' => {
                let count = self.take_count();
                VimKeyResult::Consumed(vec![VimAction::Move(Motion::RepeatFind, count)])
            }
            ',' => {
                let count = self.take_count();
                VimKeyResult::Consumed(vec![VimAction::Move(Motion::RepeatFindRev, count)])
            }
            '/' => self.enter_search(SearchDir::Forward),
            '?' => self.enter_search(SearchDir::Backward),
            ':' => {
                self.clear_pending();
                self.cmdline.clear();
                self.mode = VimMode::Command;
                VimKeyResult::Consumed(vec![])
            }
            'n' => self.repeat_search(false),
            'N' => self.repeat_search(true),
            '.' => {
                let count = self.count;
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::Repeat(count)])
            }
            _ => {
                self.clear_pending();
                VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(format!(
                    "vim: '{c}' is not supported"
                ))])
            }
        }
    }

    fn enter_insert(&mut self, at: InsertAt) -> VimKeyResult {
        self.clear_pending();
        self.mode = VimMode::Insert;
        VimKeyResult::Consumed(vec![VimAction::Insert(at)])
    }

    fn arm_operator(&mut self, op: Op) -> VimKeyResult {
        self.op_count = self.count.take();
        self.pending_op = Some(op);
        VimKeyResult::Consumed(vec![])
    }

    fn arm_find(&mut self, kind: FindKind) -> VimKeyResult {
        self.pending_find = Some(kind);
        VimKeyResult::Consumed(vec![])
    }

    fn enter_search(&mut self, dir: SearchDir) -> VimKeyResult {
        let op = self.pending_op.take();
        let count = if op.is_some() {
            self.operator_eff()
        } else {
            self.take_count()
        };
        let return_mode = if matches!(
            self.mode,
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
        ) {
            self.mode
        } else {
            VimMode::Normal
        };
        self.clear_pending();
        self.cmdline.clear();
        self.search_dir = dir;
        self.search_count = count;
        self.search_op = op;
        self.search_return_mode = return_mode;
        self.mode = VimMode::Search;
        VimKeyResult::Consumed(vec![])
    }

    fn repeat_search(&mut self, reversed: bool) -> VimKeyResult {
        let op = self.pending_op.take();
        let count = if op.is_some() {
            self.operator_eff()
        } else {
            self.take_count()
        };
        self.clear_pending();
        let Some((dir, pattern)) = self.last_search.clone() else {
            return VimKeyResult::Consumed(vec![]);
        };
        let dir = if reversed { dir.reversed() } else { dir };
        VimKeyResult::Consumed(vec![VimAction::Search {
            dir,
            pattern,
            count,
            op,
        }])
    }
}

/// A compiled Vim `/` / `?` search pattern (#1043).
pub struct CompiledVimSearch {
    pub regex: regex::Regex,
    /// Translated Rust-regex source passed to the editor's search highlighter.
    pub regex_source: String,
    pub case_sensitive: bool,
}

/// Compile a Vim search pattern (`/` / `?`) into a Rust regex, honouring
/// Vim's default magic mode (`\m`) as well as `\v` (very magic), `\M`
/// (nomagic), `\V` (very nomagic), `\c` / `\C` case flags, word boundaries
/// (`\<`, `\>`), alternation (`\|`), groups (`\(` `\)`), quantifiers (`\+`,
/// `\=`, `\?`, `\{n,m}`), and character classes (`[...]`) (#1043).
pub fn compile_vim_search(pattern: &str) -> Result<CompiledVimSearch, String> {
    compile_search_with_case(pattern, None)
}

fn compile_search_with_case(
    pattern: &str,
    ignore_case: Option<bool>,
) -> Result<CompiledVimSearch, String> {
    let (regex_source, case_sensitive) = translate_vim_pattern(pattern)?;
    let case_sensitive = ignore_case.map_or(case_sensitive, |ignore| !ignore);
    let regex = regex::RegexBuilder::new(&regex_source)
        .case_insensitive(!case_sensitive)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(CompiledVimSearch {
        regex,
        regex_source,
        case_sensitive,
    })
}

/// Where Vim's search for `re` lands from the caret at `from` (row, char
/// column) after `count` hops in `dir`, as `(row, char col, char len)`. A
/// forward hop goes to the first match after the caret, a backward one to
/// the last match before it, wrapping round the buffer as Vim's 'wrapscan'
/// does. Hops past a full round of the matches are counted off the round's
/// length instead of taken one by one, so `999999999n` in a buffer with one
/// match answers at once (#1043).
pub fn find_vim_match(
    lines: &[String],
    re: &regex::Regex,
    dir: SearchDir,
    from: (usize, usize),
    count: usize,
) -> Option<(usize, usize, usize)> {
    let row = from.0.min(lines.len().checked_sub(1)?);
    let line = &lines[row];
    let byte = line
        .char_indices()
        .nth(from.1)
        .map_or(line.len(), |(b, _)| b);
    let mut matches = LineMatches::new(lines, re);
    let mut at = (row, byte);
    let mut landed = None;
    let mut first = None;
    let mut since_first = 0;
    let mut hops = count.max(1);
    while hops > 0 {
        let (row, start, end) = matches.hop(dir, at)?;
        hops -= 1;
        at = (row, start);
        landed = Some((row, start, end));
        match first {
            None => first = Some(at),
            Some(first) => {
                since_first += 1;
                // Back on the first match landed on: from here the hops
                // repeat every `since_first`.
                if first == at {
                    hops %= since_first;
                }
            }
        }
    }
    let (row, start, end) = landed?;
    let line = &lines[row];
    Some((
        row,
        line[..start].chars().count(),
        line[start..end].chars().count(),
    ))
}

/// A search's matches on one line at a time, as byte spans, keeping the
/// last line asked for so hops along that line scan it once.
struct LineMatches<'a> {
    lines: &'a [String],
    re: &'a regex::Regex,
    row: Option<usize>,
    spans: Vec<(usize, usize)>,
}

impl<'a> LineMatches<'a> {
    fn new(lines: &'a [String], re: &'a regex::Regex) -> Self {
        Self {
            lines,
            re,
            row: None,
            spans: Vec::new(),
        }
    }

    /// The matches Vim visits on line `row`. The scan starts at the line
    /// start and resumes at the end of each match (one character past an
    /// empty one), as with Vim's default 'cpoptions' flag `c`, so no match
    /// starts inside the one before it: Vim's `/aa` on `aaa` finds column 0
    /// only. Matching the whole line keeps `^` and `\<` judged on the real
    /// text before each match.
    fn on(&mut self, row: usize) -> &[(usize, usize)] {
        if self.row != Some(row) {
            self.row = Some(row);
            self.spans.clear();
            let line = self.lines[row].as_str();
            let mut from = 0;
            while let Some(m) = self.re.find_at(line, from) {
                self.spans.push((m.start(), m.end()));
                from = if m.end() > m.start() {
                    m.end()
                } else {
                    match line[m.end()..].chars().next() {
                        Some(c) => m.end() + c.len_utf8(),
                        None => break,
                    }
                };
                if from >= line.len() {
                    break;
                }
            }
        }
        &self.spans
    }

    /// One hop in `dir` from byte `at.1` of row `at.0`, as `(row, start
    /// byte, end byte)`: the first match starting after it (backward, the
    /// last starting before it), else the first (last) match of each next
    /// row in turn, round to the start row again.
    fn hop(&mut self, dir: SearchDir, at: (usize, usize)) -> Option<(usize, usize, usize)> {
        let total = self.lines.len();
        for off in 0..=total {
            let row = match dir {
                SearchDir::Forward => (at.0 + off) % total,
                SearchDir::Backward => (at.0 + total - off % total) % total,
            };
            let spans = self.on(row);
            let hit = match dir {
                SearchDir::Forward if off == 0 => {
                    spans.get(spans.partition_point(|&(s, _)| s <= at.1))
                }
                SearchDir::Forward => spans.first(),
                SearchDir::Backward if off == 0 => spans
                    .partition_point(|&(s, _)| s < at.1)
                    .checked_sub(1)
                    .and_then(|i| spans.get(i)),
                SearchDir::Backward => spans.last(),
            };
            if let Some(&(start, end)) = hit {
                return Some((row, start, end));
            }
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum Magic {
    VeryMagic,
    Magic,
    NoMagic,
    VeryNoMagic,
}

fn push_escaped_literal(out: &mut String, c: char) {
    if matches!(
        c,
        '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '-'
    ) {
        out.push('\\');
    }
    out.push(c);
}

fn read_char_class(chars: &[char], i: &mut usize, out: &mut String) {
    out.push('[');
    if *i < chars.len() && chars[*i] == '^' {
        out.push('^');
        *i += 1;
    }
    if *i < chars.len() && chars[*i] == ']' {
        out.push_str("\\]");
        *i += 1;
    }
    while *i < chars.len() {
        let c = chars[*i];
        *i += 1;
        if c == '\\' && *i < chars.len() {
            let next = chars[*i];
            *i += 1;
            out.push('\\');
            out.push(next);
        } else if c == ']' {
            out.push(']');
            return;
        } else {
            out.push(c);
        }
    }
}

fn read_brace_quantifier(chars: &[char], i: &mut usize, out: &mut String) {
    let mut non_greedy = false;
    if *i < chars.len() && chars[*i] == '-' {
        non_greedy = true;
        *i += 1;
    }
    let mut inner = String::new();
    let mut closed = false;
    while *i < chars.len() {
        let c = chars[*i];
        if c == '}' {
            *i += 1;
            closed = true;
            break;
        }
        if c == '\\' && *i + 1 < chars.len() && chars[*i + 1] == '}' {
            *i += 2;
            closed = true;
            break;
        }
        inner.push(c);
        *i += 1;
    }
    if !closed {
        out.push_str("\\{");
        if non_greedy {
            out.push('-');
        }
        for c in inner.chars() {
            push_escaped_literal(out, c);
        }
        return;
    }
    if inner.is_empty() {
        out.push('*');
    } else if inner.starts_with(',') {
        out.push_str("{0");
        out.push_str(&inner);
        out.push('}');
    } else {
        out.push('{');
        out.push_str(&inner);
        out.push('}');
    }
    if non_greedy {
        out.push('?');
    }
}

/// The regex assertion for Vim's `\<` (a word starts here) or `\>` (a word
/// ends here). Each holds on its own side of a word only: a bare `\b` let
/// `\< ` match after `keep` in `keep this`, where Vim finds nothing.
fn word_edge(c: char) -> &'static str {
    if c == '<' { r"\b{start}" } else { r"\b{end}" }
}

fn translate_vim_pattern(pattern: &str) -> Result<(String, bool), String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut magic = Magic::Magic;
    let mut saw_icase = false;
    let mut saw_case = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c == '\\' {
            let Some(&next) = chars.get(i) else {
                return Err(String::from("trailing backslash"));
            };
            i += 1;
            match next {
                'v' => magic = Magic::VeryMagic,
                'm' => magic = Magic::Magic,
                'M' => magic = Magic::NoMagic,
                'V' => magic = Magic::VeryNoMagic,
                'c' => saw_icase = true,
                'C' => saw_case = true,
                '<' | '>' if magic != Magic::VeryMagic => out.push_str(word_edge(next)),
                'd' | 'D' | 'w' | 'W' | 's' | 'S' | 't' | 'r' | 'n' => {
                    out.push('\\');
                    out.push(next);
                }
                '|' | '(' | ')' | '+' if magic != Magic::VeryMagic => out.push(next),
                '=' | '?' if magic != Magic::VeryMagic => out.push('?'),
                '{' if magic != Magic::VeryMagic => read_brace_quantifier(&chars, &mut i, &mut out),
                '.' | '*' if matches!(magic, Magic::NoMagic | Magic::VeryNoMagic) => out.push(next),
                '^' | '$' if magic == Magic::VeryNoMagic => out.push(next),
                '[' if matches!(magic, Magic::NoMagic | Magic::VeryNoMagic) => {
                    read_char_class(&chars, &mut i, &mut out);
                }
                other => push_escaped_literal(&mut out, other),
            }
            continue;
        }
        match c {
            '[' if matches!(magic, Magic::VeryMagic | Magic::Magic) => {
                read_char_class(&chars, &mut i, &mut out);
            }
            '{' if magic == Magic::VeryMagic => {
                read_brace_quantifier(&chars, &mut i, &mut out);
            }
            '^' | '$' if magic != Magic::VeryNoMagic => out.push(c),
            '.' | '*' if matches!(magic, Magic::VeryMagic | Magic::Magic) => out.push(c),
            '+' | '?' | '(' | ')' | '|' | '}' if magic == Magic::VeryMagic => out.push(c),
            '=' if magic == Magic::VeryMagic => out.push('?'),
            '<' | '>' if magic == Magic::VeryMagic => out.push_str(word_edge(c)),
            other => push_escaped_literal(&mut out, other),
        }
    }
    // Vim's `\C` overrides `\c` if both appear in the pattern.
    let case_sensitive = !saw_icase || saw_case;
    Ok((out, case_sensitive))
}

/// Map `(inner, object_char)` to a supported [`TextObject`].
fn parse_text_object(inner: bool, c: char) -> Option<TextObject> {
    Some(match (inner, c) {
        (true, 'w') => TextObject::InnerWord,
        (false, 'w') => TextObject::AWord,
        (true, 'W') => TextObject::InnerBigWord,
        (false, 'W') => TextObject::ABigWord,
        (true, '"' | '\'' | '`') => TextObject::InnerQuote(c),
        (false, '"' | '\'' | '`') => TextObject::AQuote(c),
        (true, '(' | ')' | 'b') => TextObject::InnerBracket('(', ')'),
        (false, '(' | ')' | 'b') => TextObject::ABracket('(', ')'),
        (true, '{' | '}' | 'B') => TextObject::InnerBracket('{', '}'),
        (false, '{' | '}' | 'B') => TextObject::ABracket('{', '}'),
        (true, '[' | ']') => TextObject::InnerBracket('[', ']'),
        (false, '[' | ']') => TextObject::ABracket('[', ']'),
        (true, '<' | '>') => TextObject::InnerBracket('<', '>'),
        (false, '<' | '>') => TextObject::ABracket('<', '>'),
        (true, 'p') => TextObject::InnerParagraph,
        (false, 'p') => TextObject::AParagraph,
        (true, 's') => TextObject::InnerSentence,
        (false, 's') => TextObject::ASentence,
        (true, 't') => TextObject::InnerTag,
        (false, 't') => TextObject::ATag,
        _ => return None,
    })
}

/// The literal key that doubles an operator into its linewise form.
fn op_char(op: Op) -> char {
    match op {
        Op::Delete => 'd',
        Op::Yank => 'y',
        Op::Change => 'c',
        Op::Indent => '>',
        Op::Dedent => '<',
        Op::UpperCase => 'U',
        Op::LowerCase => 'u',
        Op::ToggleCase => '~',
    }
}

/// The single-key motions shared by Normal and operator-pending dispatch.
/// `0` is handled separately because it doubles as a count digit.
fn simple_motion(c: char) -> Option<Motion> {
    Some(match c {
        'h' => Motion::Left,
        'l' => Motion::Right,
        'j' => Motion::Down,
        'k' => Motion::Up,
        'w' => Motion::WordForward,
        'b' => Motion::WordBackward,
        'e' => Motion::WordEnd,
        '$' => Motion::LineEnd,
        '^' => Motion::FirstNonBlank,
        '%' => Motion::MatchBracket,
        _ => return None,
    })
}

/// The char of an unmodified (or shift-only) key, or `None` for any key
/// carrying Ctrl/Alt/Cmd so those chords pass through to the editor.
fn plain_char(key: KeyEvent) -> Option<char> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char(c) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn shift(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn enabled() -> VimState {
        let mut v = VimState::new();
        v.enabled = true;
        v
    }

    /// Drive a sequence of plain-char keys and return the actions emitted by
    /// the final key (earlier keys are expected to be pending no-ops).
    fn last_actions(v: &mut VimState, keys: &str) -> Vec<VimAction> {
        let mut out = Vec::new();
        for c in keys.chars() {
            out = match v.on_key(ch(c)) {
                VimKeyResult::Consumed(a) => a,
                VimKeyResult::PassThrough => Vec::new(),
            };
        }
        out
    }

    /// Disabled machines pass keys through; enabled machines start in Normal,
    /// enter Insert via `i a I A o O` with the matching placement, pass typed
    /// keys through in Insert, and return to Normal on `Esc`.
    #[test]
    fn insert_mode_entry_variants_passthrough_and_exit() {
        let mut disabled = VimState::new();
        assert_eq!(disabled.on_key(ch('d')), VimKeyResult::PassThrough);
        assert_eq!(disabled.on_key(ch('i')), VimKeyResult::PassThrough);

        let mut v = enabled();
        assert_eq!(v.mode(), VimMode::Normal);
        assert_eq!(
            v.on_key(ch('i')),
            VimKeyResult::Consumed(vec![VimAction::Insert(InsertAt::Cursor)])
        );
        assert_eq!(v.mode(), VimMode::Insert);
        assert_eq!(v.on_key(ch('x')), VimKeyResult::PassThrough);
        assert_eq!(
            v.on_key(key(KeyCode::Esc)),
            VimKeyResult::Consumed(vec![VimAction::ExitInsert])
        );
        assert_eq!(v.mode(), VimMode::Normal);

        for (label, ev, at) in [
            ("a", ch('a'), InsertAt::After),
            ("o", ch('o'), InsertAt::Below),
            ("I", shift('I'), InsertAt::LineStart),
            ("A", shift('A'), InsertAt::LineEnd),
            ("O", shift('O'), InsertAt::Above),
        ] {
            let mut v = enabled();
            assert_eq!(
                v.on_key(ev),
                VimKeyResult::Consumed(vec![VimAction::Insert(at)]),
                "{label}"
            );
            assert_eq!(v.mode(), VimMode::Insert, "{label}");
        }
    }

    /// Single-step, word, line, file, and counted motions (including `0` as
    /// line-start vs count digit, `gg`, `G`, and `{n}G`).
    #[test]
    fn motions_and_counts_dispatch_expected_moves() {
        for (keys, motion, count) in [
            ("h", Motion::Left, 1),
            ("j", Motion::Down, 1),
            ("k", Motion::Up, 1),
            ("l", Motion::Right, 1),
            ("w", Motion::WordForward, 1),
            ("b", Motion::WordBackward, 1),
            ("e", Motion::WordEnd, 1),
            ("0", Motion::LineStart, 1),
            ("$", Motion::LineEnd, 1),
            ("^", Motion::FirstNonBlank, 1),
            ("gg", Motion::FileStart, 1),
            ("3j", Motion::Down, 3),
            ("12k", Motion::Up, 12),
            ("10j", Motion::Down, 10),
        ] {
            let mut v = enabled();
            assert_eq!(
                last_actions(&mut v, keys),
                vec![VimAction::Move(motion, count)],
                "{keys}"
            );
        }

        let mut v = enabled();
        assert_eq!(
            v.on_key(shift('G')),
            VimKeyResult::Consumed(vec![VimAction::Move(Motion::FileEnd, 1)])
        );
        assert_eq!(v.on_key(ch('5')), VimKeyResult::Consumed(vec![]));
        assert_eq!(
            v.on_key(shift('G')),
            VimKeyResult::Consumed(vec![VimAction::Move(Motion::GotoLine(5), 1)])
        );
    }

    /// Operators handle linewise doubles (`dd`/`yy`/`cc`), motions, multiplied
    /// operator+motion counts (`2d3w`), and inner/around word text objects.
    #[test]
    fn operators_linewise_motions_multiplied_counts_and_text_objects() {
        for (keys, op, target, count) in [
            ("dd", Op::Delete, Target::Lines, 1),
            ("yy", Op::Yank, Target::Lines, 1),
            ("cc", Op::Change, Target::Lines, 1),
            ("3dd", Op::Delete, Target::Lines, 3),
            ("dw", Op::Delete, Target::Motion(Motion::WordForward), 1),
            ("d$", Op::Delete, Target::Motion(Motion::LineEnd), 1),
            ("2d3w", Op::Delete, Target::Motion(Motion::WordForward), 6),
            ("diw", Op::Delete, Target::Object(TextObject::InnerWord), 1),
            ("ciw", Op::Change, Target::Object(TextObject::InnerWord), 1),
            ("daw", Op::Delete, Target::Object(TextObject::AWord), 1),
        ] {
            let mut v = enabled();
            assert_eq!(
                last_actions(&mut v, keys),
                vec![VimAction::Operate { op, target, count }],
                "{keys}"
            );
        }

        // Pressing `d` alone is pending (empty Consumed) until its motion arrives.
        let mut v = enabled();
        assert_eq!(v.on_key(ch('d')), VimKeyResult::Consumed(vec![]));
        assert_eq!(
            v.on_key(ch('$')),
            VimKeyResult::Consumed(vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Motion(Motion::LineEnd),
                count: 1,
            }])
        );
    }

    /// Single-key Normal edits: `x` with count, `p`/`P` with count, `u` undo,
    /// and `Ctrl+R` redo.
    #[test]
    fn single_key_edits_delete_char_paste_undo_and_redo() {
        let mut v = enabled();
        assert_eq!(
            v.on_key(ch('x')),
            VimKeyResult::Consumed(vec![VimAction::DeleteChar(1)])
        );
        assert_eq!(last_actions(&mut v, "3x"), vec![VimAction::DeleteChar(3)]);
        assert_eq!(
            v.on_key(ch('p')),
            VimKeyResult::Consumed(vec![VimAction::Paste(PasteAt::After, 1)])
        );
        assert_eq!(
            v.on_key(shift('P')),
            VimKeyResult::Consumed(vec![VimAction::Paste(PasteAt::Before, 1)])
        );
        assert_eq!(
            last_actions(&mut v, "2p"),
            vec![VimAction::Paste(PasteAt::After, 2)]
        );
        assert_eq!(
            v.on_key(ch('u')),
            VimKeyResult::Consumed(vec![VimAction::Undo])
        );
        assert_eq!(
            v.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            VimKeyResult::Consumed(vec![VimAction::Redo])
        );
    }

    /// Visual (`v`) extends with motions and operates via `d`, while
    /// VisualLine (`V`) enters linewise selection and exits on `Esc`.
    #[test]
    fn visual_and_visual_line_modes_move_operate_and_exit() {
        let mut v = enabled();
        assert_eq!(
            v.on_key(ch('v')),
            VimKeyResult::Consumed(vec![VimAction::EnterVisual { line: false }])
        );
        assert_eq!(v.mode(), VimMode::Visual);
        assert_eq!(
            v.on_key(ch('l')),
            VimKeyResult::Consumed(vec![VimAction::Move(Motion::Right, 1)])
        );
        assert_eq!(
            v.on_key(ch('d')),
            VimKeyResult::Consumed(vec![VimAction::VisualOperate(Op::Delete)])
        );
        assert_eq!(v.mode(), VimMode::Normal);

        assert_eq!(
            v.on_key(shift('V')),
            VimKeyResult::Consumed(vec![VimAction::EnterVisual { line: true }])
        );
        assert_eq!(v.mode(), VimMode::VisualLine);
        assert_eq!(
            v.on_key(key(KeyCode::Esc)),
            VimKeyResult::Consumed(vec![VimAction::ExitVisual])
        );
        assert_eq!(v.mode(), VimMode::Normal);
    }

    /// Character search (`f`/`t`), operator+find (`df;`), and `;`/`,` repeat
    /// motions.
    #[test]
    fn find_char_till_operator_and_repeat_motions() {
        let mut v = enabled();
        assert_eq!(v.on_key(ch('f')), VimKeyResult::Consumed(vec![]));
        assert_eq!(
            v.on_key(ch('x')),
            VimKeyResult::Consumed(vec![VimAction::Move(
                Motion::Find(FindKind::CharForward, 'x'),
                1,
            )])
        );
        assert_eq!(v.on_key(ch('t')), VimKeyResult::Consumed(vec![]));
        assert_eq!(
            v.on_key(ch(',')),
            VimKeyResult::Consumed(vec![VimAction::Move(
                Motion::Find(FindKind::TillForward, ','),
                1,
            )])
        );

        assert_eq!(v.on_key(ch('d')), VimKeyResult::Consumed(vec![]));
        assert_eq!(v.on_key(ch('f')), VimKeyResult::Consumed(vec![]));
        assert_eq!(
            v.on_key(ch(';')),
            VimKeyResult::Consumed(vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Motion(Motion::Find(FindKind::CharForward, ';')),
                count: 1,
            }])
        );

        v.on_key(ch('f'));
        v.on_key(ch('q'));
        assert_eq!(
            v.on_key(ch(';')),
            VimKeyResult::Consumed(vec![VimAction::Move(Motion::RepeatFind, 1)])
        );
        assert_eq!(
            v.on_key(ch(',')),
            VimKeyResult::Consumed(vec![VimAction::Move(Motion::RepeatFindRev, 1)])
        );
    }

    /// Search mode accumulates `/` and `?` patterns, runs on `Enter`, cancels
    /// on `Esc`, ignores `n` without a prior search, and repeats via `n`/`N`.
    #[test]
    fn search_forward_backward_cancel_and_repeat_directions() {
        let mut v = enabled();
        assert_eq!(v.on_key(ch('n')), VimKeyResult::Consumed(vec![]));

        assert_eq!(v.on_key(ch('/')), VimKeyResult::Consumed(vec![]));
        assert_eq!(v.mode(), VimMode::Search);
        for c in "foo".chars() {
            v.on_key(ch(c));
        }
        assert_eq!(v.command_line().as_deref(), Some("/foo"));
        assert_eq!(
            v.on_key(key(KeyCode::Enter)),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Forward,
                pattern: String::from("foo"),
                count: 1,
                op: None,
            }])
        );
        assert_eq!(v.mode(), VimMode::Normal);

        assert_eq!(
            v.on_key(ch('n')),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Forward,
                pattern: String::from("foo"),
                count: 1,
                op: None,
            }])
        );
        assert_eq!(
            v.on_key(shift('N')),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Backward,
                pattern: String::from("foo"),
                count: 1,
                op: None,
            }])
        );

        v.on_key(ch('?'));
        v.on_key(ch('a'));
        assert_eq!(v.command_line().as_deref(), Some("?a"));
        assert_eq!(
            v.on_key(key(KeyCode::Enter)),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Backward,
                pattern: String::from("a"),
                count: 1,
                op: None,
            }])
        );

        v.on_key(ch('/'));
        v.on_key(ch('z'));
        assert_eq!(v.on_key(key(KeyCode::Esc)), VimKeyResult::Consumed(vec![]));
        assert_eq!(v.mode(), VimMode::Normal);
    }

    /// #1043: counts on `/`, `?`, `n`, and `N` are consumed by the search
    /// action and never leak into the next command; operators (`d/foo`) carry
    /// onto the search and clear on Esc.
    #[test]
    fn search_and_repeat_consume_counts_and_operators_without_leaking() {
        let mut v = enabled();
        // `3/self<Enter>` emits count=3 and leaves count clean for `x`.
        v.on_key(ch('3'));
        v.on_key(ch('/'));
        for c in "self".chars() {
            v.on_key(ch(c));
        }
        assert_eq!(
            v.on_key(key(KeyCode::Enter)),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Forward,
                pattern: String::from("self"),
                count: 3,
                op: None,
            }])
        );
        assert!(!v.has_pending());
        assert_eq!(
            v.on_key(ch('x')),
            VimKeyResult::Consumed(vec![VimAction::DeleteChar(1)])
        );

        // `3n` consumes 3 so following `x` deletes 1 char, not 3.
        v.on_key(ch('3'));
        assert_eq!(
            v.on_key(ch('n')),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Forward,
                pattern: String::from("self"),
                count: 3,
                op: None,
            }])
        );
        assert!(!v.has_pending());
        assert_eq!(
            v.on_key(ch('x')),
            VimKeyResult::Consumed(vec![VimAction::DeleteChar(1)])
        );

        // `3n` with no prior search still clears the count.
        let mut fresh = enabled();
        fresh.on_key(ch('3'));
        assert_eq!(fresh.on_key(ch('n')), VimKeyResult::Consumed(vec![]));
        assert!(!fresh.has_pending());

        // `d/foo<Enter>` carries Op::Delete; `d/foo<Esc>` clears the operator.
        v.on_key(ch('d'));
        v.on_key(ch('/'));
        v.on_key(ch('f'));
        assert_eq!(v.on_key(key(KeyCode::Esc)), VimKeyResult::Consumed(vec![]));
        assert!(!v.has_pending());

        v.on_key(ch('d'));
        v.on_key(ch('2'));
        v.on_key(ch('/'));
        for c in "foo".chars() {
            v.on_key(ch(c));
        }
        assert_eq!(
            v.on_key(key(KeyCode::Enter)),
            VimKeyResult::Consumed(vec![VimAction::Search {
                dir: SearchDir::Forward,
                pattern: String::from("foo"),
                count: 2,
                op: Some(Op::Delete),
            }])
        );
        assert!(!v.has_pending());
    }

    /// #1043: Vim regex atoms (`^`, `$`, `\<`, `\>`, `\|`, `\.`, `\+`, `\=`,
    /// `\{n,m}`, `\v`, `\V`, `\c`, `\C`) compile cleanly to Rust regexes.
    #[test]
    fn compile_vim_search_translates_vim_regex_atoms() {
        let re = compile_vim_search("^class").unwrap().regex;
        assert!(re.is_match("class Cart:"));
        assert!(!re.is_match("  class Cart:"));

        let re = compile_vim_search("return$").unwrap().regex;
        assert!(re.is_match("  return"));
        assert!(!re.is_match("return 1"));

        let re = compile_vim_search(r"\<item\>").unwrap().regex;
        assert!(re.is_match("for item in items:"));
        assert!(!re.is_match("items"));
        assert!(!re.is_match("my_item"));

        let re = compile_vim_search(r"qty\|price").unwrap().regex;
        assert!(re.is_match("unit_price"));
        assert!(re.is_match("qty = 1"));
        assert!(!re.is_match("other"));

        let re = compile_vim_search(r"item\.qty").unwrap().regex;
        assert!(re.is_match("item.qty"));
        assert!(!re.is_match("itemXqty"));

        let re = compile_vim_search(r"\v(foo|bar)+").unwrap().regex;
        assert!(re.is_match("foobar"));

        let re = compile_vim_search(r"\Vitem.qty").unwrap().regex;
        assert!(re.is_match("item.qty"));
        assert!(!re.is_match("itemXqty"));

        let re = compile_vim_search(r"cart\c").unwrap().regex;
        assert!(re.is_match("Cart"));
        let re = compile_vim_search(r"cart\c\C").unwrap().regex;
        assert!(!re.is_match("Cart"));

        let re = compile_vim_search(r"a\{2,3}").unwrap().regex;
        assert!(re.is_match("aa"));
        assert!(!re.is_match("a"));
    }

    /// #1043: `\<` and `\>` each hold on their own side of a word, and very
    /// magic's bare `<`, `>` and `=` are the boundaries and the optional
    /// quantifier while its `\<` is the character.
    #[test]
    fn compile_vim_search_keeps_word_start_and_end_apart() {
        let re = compile_vim_search(r"\< ").unwrap().regex;
        assert!(!re.is_match("keep this"));
        let re = compile_vim_search(r" \>").unwrap().regex;
        assert!(!re.is_match("keep this"));
        let re = compile_vim_search(r"\<item\>").unwrap().regex;
        assert_eq!(re.find("items item").map(|m| m.start()), Some(6));

        let re = compile_vim_search(r"\v<item>").unwrap().regex;
        assert_eq!(re.find("keep item <item>").map(|m| m.start()), Some(5));
        let re = compile_vim_search(r"\v\<item").unwrap().regex;
        assert_eq!(re.find("keep item <item").map(|m| m.start()), Some(10));
        let re = compile_vim_search(r"\vab=").unwrap().regex;
        assert_eq!(
            re.find("keep a=b").map(|m| (m.start(), m.end())),
            Some((5, 6))
        );
        let re = compile_vim_search(r"a\=b").unwrap().regex;
        assert!(re.is_match("b"));
    }

    fn buffer(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    /// #1043: a search hop visits the matches Vim does: non-overlapping from
    /// each line's start ('cpoptions' flag `c`), past the caret forward and
    /// before it backward, wrapping round the buffer.
    #[test]
    fn find_vim_match_hops_like_vim() {
        let re = compile_vim_search("ana").unwrap().regex;
        let lines = buffer(&["banana"]);
        let fwd = |from, count| find_vim_match(&lines, &re, SearchDir::Forward, from, count);
        assert_eq!(fwd((0, 0), 1), Some((0, 1, 3)));
        // The match at column 3 starts inside the one under the caret.
        assert_eq!(fwd((0, 1), 1), Some((0, 1, 3)));

        let re = compile_vim_search("x").unwrap().regex;
        let lines = buffer(&["x1 x2", "none", "x3"]);
        let at = |dir, from, count| find_vim_match(&lines, &re, dir, from, count);
        assert_eq!(at(SearchDir::Forward, (0, 0), 1), Some((0, 3, 1)));
        assert_eq!(at(SearchDir::Forward, (0, 3), 1), Some((2, 0, 1)));
        assert_eq!(at(SearchDir::Forward, (2, 0), 1), Some((0, 0, 1)));
        assert_eq!(at(SearchDir::Forward, (0, 0), 2), Some((2, 0, 1)));
        assert_eq!(at(SearchDir::Backward, (0, 3), 1), Some((0, 0, 1)));
        assert_eq!(at(SearchDir::Backward, (0, 0), 1), Some((2, 0, 1)));
        assert_eq!(at(SearchDir::Backward, (2, 0), 2), Some((0, 0, 1)));

        // Multi-byte text before a match: columns are chars, not bytes.
        let re = compile_vim_search("b").unwrap().regex;
        let lines = buffer(&["ééb"]);
        assert_eq!(
            find_vim_match(&lines, &re, SearchDir::Forward, (0, 0), 1),
            Some((0, 2, 1))
        );
        // `^` only matches at the line start, even scanning past a match.
        let re = compile_vim_search("^a").unwrap().regex;
        let lines = buffer(&["aaa", "a"]);
        assert_eq!(
            find_vim_match(&lines, &re, SearchDir::Forward, (0, 0), 1),
            Some((1, 0, 1))
        );
        // No match anywhere.
        let re = compile_vim_search("zzz").unwrap().regex;
        assert_eq!(
            find_vim_match(&lines, &re, SearchDir::Backward, (0, 0), 3),
            None
        );
    }

    /// #1043: counts past a round of the matches are reduced arithmetically
    /// (no hop-by-hop loop for `999999999n`), and a long line of matches is
    /// searched backward without re-reading its prefix for every match.
    #[test]
    fn find_vim_match_handles_huge_counts_and_long_lines() {
        let re = compile_vim_search("needle").unwrap().regex;
        let lines = buffer(&["a needle", "b", "c needle"]);
        let fwd = |count| find_vim_match(&lines, &re, SearchDir::Forward, (0, 0), count);
        assert_eq!(fwd(usize::MAX), fwd(usize::MAX % 2));
        assert_eq!(fwd(4), Some((2, 2, 6)));
        assert_eq!(fwd(5), Some((0, 2, 6)));

        let re = compile_vim_search("x").unwrap().regex;
        let lines = vec!["x".repeat(1 << 20)];
        assert_eq!(
            find_vim_match(&lines, &re, SearchDir::Backward, (0, 1 << 20), 1),
            Some((0, (1 << 20) - 1, 1))
        );
        assert_eq!(
            find_vim_match(&lines, &re, SearchDir::Backward, (0, 1 << 20), usize::MAX),
            Some((0, (1 << 20) - 1 - (usize::MAX - 1) % (1 << 20), 1))
        );
    }

    /// #1043: the app's cancel drops a half-typed search with its operator
    /// and count, back to the mode the search was opened from.
    #[test]
    fn cancel_half_typed_command_closes_the_search_line() {
        let mut v = enabled();
        v.on_key(ch('2'));
        v.on_key(ch('d'));
        v.on_key(ch('/'));
        v.on_key(ch('z'));
        assert!(v.has_half_typed_command());
        v.cancel_half_typed_command();
        assert_eq!(v.mode(), VimMode::Normal);
        assert_eq!(v.command_line(), None);
        assert!(!v.has_half_typed_command());
        assert_eq!(
            v.on_key(ch('x')),
            VimKeyResult::Consumed(vec![VimAction::DeleteChar(1)])
        );

        v.on_key(ch('v'));
        v.on_key(ch('/'));
        v.cancel_half_typed_command();
        assert_eq!(v.mode(), VimMode::Visual);
    }

    /// Ex command mode accumulates text after `:`, runs on `Enter`, and exits
    /// to Normal when backspacing past the leading sigil.
    #[test]
    fn ex_command_line_runs_on_enter_and_cancels_on_backspace() {
        let mut v = enabled();
        assert_eq!(v.on_key(ch(':')), VimKeyResult::Consumed(vec![]));
        assert_eq!(v.mode(), VimMode::Command);
        v.on_key(ch('w'));
        v.on_key(ch('q'));
        assert_eq!(v.command_line().as_deref(), Some(":wq"));
        assert_eq!(
            v.on_key(key(KeyCode::Enter)),
            VimKeyResult::Consumed(vec![VimAction::RunEx(String::from("wq"))])
        );
        assert_eq!(v.mode(), VimMode::Normal);

        v.on_key(ch(':'));
        v.on_key(ch('w'));
        assert_eq!(
            v.on_key(key(KeyCode::Backspace)),
            VimKeyResult::Consumed(vec![])
        );
        assert_eq!(
            v.on_key(key(KeyCode::Backspace)),
            VimKeyResult::Consumed(vec![])
        );
        assert_eq!(v.mode(), VimMode::Normal);
    }

    /// Normal mode passes through modified shortcuts, swallows unmapped
    /// printables, reports unsupported `.` and `>`/`<` while dropping pending
    /// counts (#934), clears pending operators on `Esc`, and resets on `toggle`.
    #[test]
    fn normal_mode_passthrough_swallow_unsupported_esc_and_toggle() {
        let mut v = enabled();
        assert_eq!(
            v.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::SUPER)),
            VimKeyResult::PassThrough
        );
        assert_eq!(
            v.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            VimKeyResult::PassThrough
        );
        assert_eq!(
            v.on_key(ch('z')),
            VimKeyResult::Consumed(vec![VimAction::UnsupportedMsg(String::from(
                "vim: 'z' is not supported"
            ))])
        );

        // Counts belong only to the command that follows them.
        assert_eq!(last_actions(&mut v, "3."), vec![VimAction::Repeat(Some(3))]);
        assert_eq!(
            last_actions(&mut v, ">>"),
            vec![VimAction::Operate {
                op: Op::Indent,
                target: Target::Lines,
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "2<<"),
            vec![VimAction::Operate {
                op: Op::Dedent,
                target: Target::Lines,
                count: 2,
            }]
        );
        assert_eq!(
            v.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            VimKeyResult::Consumed(vec![VimAction::VisualBlock])
        );
        assert_eq!(
            last_actions(&mut v, "j"),
            vec![VimAction::Move(Motion::Down, 1)]
        );
    }

    #[test]
    fn delimiter_paragraph_tag_and_unsupported_text_objects() {
        let mut v = enabled();
        assert_eq!(
            last_actions(&mut v, "ci\""),
            vec![VimAction::Operate {
                op: Op::Change,
                target: Target::Object(TextObject::InnerQuote('"')),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "da("),
            vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Object(TextObject::ABracket('(', ')')),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "yiB"),
            vec![VimAction::Operate {
                op: Op::Yank,
                target: Target::Object(TextObject::InnerBracket('{', '}')),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "dap"),
            vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Object(TextObject::AParagraph),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "cit"),
            vec![VimAction::Operate {
                op: Op::Change,
                target: Target::Object(TextObject::InnerTag),
                count: 1,
            }]
        );
        // Unsupported text object reports instead of dropping silently.
        assert_eq!(
            last_actions(&mut v, "ciz"),
            vec![VimAction::UnsupportedMsg(String::from(
                "vim: text object 'iz' is not supported"
            ))]
        );
        assert_eq!(v.mode(), VimMode::Normal);
    }

    #[test]
    fn case_operators_registers_marks_and_single_key_edits() {
        let mut v = enabled();
        assert_eq!(
            last_actions(&mut v, "gUiw"),
            vec![VimAction::Operate {
                op: Op::UpperCase,
                target: Target::Object(TextObject::InnerWord),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "guu"),
            vec![VimAction::Operate {
                op: Op::LowerCase,
                target: Target::Lines,
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "g~~"),
            vec![VimAction::Operate {
                op: Op::ToggleCase,
                target: Target::Lines,
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "\"ayy"),
            vec![
                VimAction::UseRegister('a'),
                VimAction::Operate {
                    op: Op::Yank,
                    target: Target::Lines,
                    count: 1,
                }
            ]
        );
        assert_eq!(
            last_actions(&mut v, "\"ap"),
            vec![
                VimAction::UseRegister('a'),
                VimAction::Paste(PasteAt::After, 1),
            ]
        );
        assert_eq!(last_actions(&mut v, "ma"), vec![VimAction::SetMark('a')]);
        assert_eq!(
            last_actions(&mut v, "'a"),
            vec![VimAction::Move(Motion::MarkLine('a'), 1)]
        );
        assert_eq!(
            last_actions(&mut v, "d'a"),
            vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Motion(Motion::MarkLine('a')),
                count: 1,
            }]
        );
        assert_eq!(
            last_actions(&mut v, "3rx"),
            vec![VimAction::ReplaceChar('x', 3)]
        );
        assert_eq!(last_actions(&mut v, "3J"), vec![VimAction::JoinLines(3)]);
        assert_eq!(
            last_actions(&mut v, "verx"),
            vec![VimAction::VisualReplaceChar('x')]
        );
        assert_eq!(v.mode(), VimMode::Normal);
        assert_eq!(
            last_actions(&mut v, "%"),
            vec![VimAction::Move(Motion::MatchBracket, 1)]
        );
        assert_eq!(
            last_actions(&mut v, "*"),
            vec![VimAction::SearchWord(SearchDir::Forward, 1)]
        );
        assert_eq!(
            last_actions(&mut v, "#"),
            vec![VimAction::SearchWord(SearchDir::Backward, 1)]
        );
        assert_eq!(last_actions(&mut v, "gv"), vec![VimAction::ReselectVisual]);
    }

    #[test]
    fn ctrl_navigation_and_scroll_chords_owned_in_normal_and_visual() {
        let mut v = enabled();
        for (ch_code, expected) in [
            ('o', VimAction::JumpBack(1)),
            ('i', VimAction::JumpForward(1)),
            ('d', VimAction::Scroll(ScrollKind::HalfPageDown, 1)),
            ('u', VimAction::Scroll(ScrollKind::HalfPageUp, 1)),
            ('f', VimAction::Scroll(ScrollKind::PageDown, 1)),
            ('b', VimAction::Scroll(ScrollKind::PageUp, 1)),
            ('e', VimAction::Scroll(ScrollKind::LineDown, 1)),
            ('y', VimAction::Scroll(ScrollKind::LineUp, 1)),
        ] {
            let ev = KeyEvent::new(KeyCode::Char(ch_code), KeyModifiers::CONTROL);
            assert!(v.owns_ctrl_key(ev));
            assert_eq!(v.on_key(ev), VimKeyResult::Consumed(vec![expected]));
        }
        // In Insert mode Vim does NOT claim Ctrl chords.
        v.on_key(ch('i'));
        assert!(!v.owns_ctrl_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)));
        assert!(!v.owns_ctrl_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn esc_in_normal_clears_a_pending_operator() {
        let mut v = enabled();
        v.on_key(ch('d'));
        assert_eq!(
            v.on_key(key(KeyCode::Esc)),
            VimKeyResult::Consumed(vec![VimAction::ClearPending])
        );
        assert_eq!(
            last_actions(&mut v, "dd"),
            vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Lines,
                count: 1,
            }]
        );

        // Toggling off and back on resets any pending state.
        v.on_key(ch('d'));
        v.toggle();
        assert!(!v.enabled);
        v.toggle();
        assert!(v.enabled);
        assert_eq!(v.mode(), VimMode::Normal);
        assert_eq!(
            last_actions(&mut v, "dd"),
            vec![VimAction::Operate {
                op: Op::Delete,
                target: Target::Lines,
                count: 1,
            }]
        );
    }
}

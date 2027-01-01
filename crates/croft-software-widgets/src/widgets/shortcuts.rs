use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};

#[derive(Clone, Copy)]
pub struct ShortcutEntry {
    pub keys: &'static str,
    pub description: &'static str,
    /// Names of the `is_*_key` predicate(s) in `src/app/mod.rs` that this entry
    /// documents, space-separated. Empty for bindings handled outside that
    /// predicate convention (vim modal keys, the F-key debug family, raw
    /// motion). The `every_app_keybinding_predicate_is_documented_in_f1` test
    /// fails the build if any predicate is missing here, so a new shortcut
    /// cannot ship without appearing in this F1 overlay.
    // Read only by the enforcement test, so it is dead code in non-test builds.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub handler: &'static str,
}

#[derive(Clone, Copy)]
pub struct ShortcutGroup {
    pub title: &'static str,
    pub entries: &'static [ShortcutEntry],
}

const fn entry(
    keys: &'static str,
    description: &'static str,
    handler: &'static str,
) -> ShortcutEntry {
    ShortcutEntry {
        keys,
        description,
        handler,
    }
}

#[cfg(not(target_os = "macos"))]
const QUICK_OPEN_EDITOR_ENTRY: ShortcutEntry = entry("Ctrl+E", "Quick Open from the editor", "");

const WORKSPACE_SYMBOL_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Cmd/Ctrl+P then #"
    } else {
        "Ctrl+T / Cmd/Ctrl+P then #"
    },
    "Go to a symbol anywhere in the workspace (Quick Open, then #; Ctrl+T from the editor off macOS)",
    "",
);

const REPLACE_IN_FILE_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Cmd+Opt+F / Ctrl+Alt+F"
    } else {
        "Cmd+Opt+F / Ctrl+Alt+F / Ctrl+H"
    },
    "Replace in current file (Tab switches field, Enter replaces, Cmd+Opt+Enter all)",
    "is_editor_replace_key",
);

const REDO_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Shift+Cmd/Ctrl+Z"
    } else {
        "Shift+Cmd/Ctrl+Z / Ctrl+Y"
    },
    "Redo",
    "is_editor_redo_key",
);

const SELECT_ALL_ENTRY: ShortcutEntry = entry(
    "Cmd/Ctrl+A",
    "Select the entire buffer",
    "is_editor_select_all_key",
);

const VIM_TOGGLE_ENTRY: ShortcutEntry = entry(
    "Cmd+E",
    "Toggle vim mode (Super+E off macOS, or use Toggle Vim Mode in the palette)",
    "is_vim_toggle_key",
);

const TRANSPOSE_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Ctrl+T"
    } else {
        "Alt+T"
    },
    "Transpose the characters around the cursor",
    "is_transpose_key",
);

const YANK_LINE_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Cmd+y y"
    } else {
        "Super+y y"
    },
    "Yank (copy) the current line",
    "",
);

const YANK_LINES_ENTRY: ShortcutEntry = entry(
    if cfg!(target_os = "macos") {
        "Cmd+N Cmd+y y"
    } else {
        "Super+N Super+y y"
    },
    "Yank N lines",
    "",
);

pub const SHORTCUT_GROUPS: &[ShortcutGroup] = &[
    // First, since a reader whose shortcut did something else came for this
    // (#3302): croft cannot see a key its terminal keeps.
    ShortcutGroup {
        title: "If a shortcut does something else",
        entries: &[
            entry(
                "Your terminal",
                "May take a shortcut before croft sees it: Cmd+N opens a window in Ghostty by default, not croft's untitled file",
                "",
            ),
            entry(
                "croft setup-ghostty",
                "Run this in a shell once and Ghostty passes them on to croft",
                "",
            ),
            entry("croft setup-iterm2", "The same for iTerm2 on macOS", ""),
            entry(
                "Other terminals",
                "See docs.croft.software/docs/KEYBINDINGS.html",
                "",
            ),
            entry(
                "Command Palette",
                "Runs any command by name, whatever its shortcut does",
                "",
            ),
        ],
    },
    ShortcutGroup {
        title: "Global",
        entries: &[
            ShortcutEntry {
                keys: "Cmd/Ctrl+S",
                description: "Save the open file (also stages selected source-control entry)",
                handler: "is_save_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Q",
                description: "Quit (in a focused terminal it goes to the app there)",
                handler: "",
            },
            ShortcutEntry {
                keys: "F6",
                description: "Cycle focus across panes",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+B",
                description: "Toggle the sidebar",
                handler: "is_sidebar_toggle_key",
            },
            ShortcutEntry {
                keys: "Opt+Cmd/Ctrl+B",
                description: "Toggle the secondary side bar (Outline)",
                handler: "is_secondary_sidebar_toggle_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Z",
                description: "Toggle Zen Mode (hide all chrome; press again to restore)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Esc Esc",
                description: "Leave Zen Mode",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+J",
                description: "Toggle the terminal pane",
                handler: "is_terminal_toggle_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+J",
                description: "Maximize the terminal pane (collapses editor; press again to restore)",
                handler: "is_terminal_maximize_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+P",
                description: "Quick Open: fuzzy-search workspace files by name",
                handler: "is_file_finder_key",
            },
            #[cfg(not(target_os = "macos"))]
            QUICK_OPEN_EDITOR_ENTRY,
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+P",
                description: "Command Palette: fuzzy-search and run any named command",
                handler: "is_command_palette_key",
            },
            ShortcutEntry {
                keys: "Shift+F10",
                description: "Open the right-click menu of what has the keys (the Menu key too)",
                handler: "is_show_context_menu_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+O",
                description: "Go to Symbol in Editor: fuzzy-jump to a symbol (or `:` then a line number)",
                handler: "is_go_to_symbol_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+.",
                description: "Focus Breadcrumbs: pick a folder, file or symbol from the path above the editor",
                handler: "is_focus_breadcrumbs_key",
            },
            ShortcutEntry {
                keys: "Opt+Cmd/Ctrl+M",
                description: "Toggle the editor minimap",
                handler: "is_minimap_toggle_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K",
                description: "Chord leader: press, then a follow-up key for extra accelerators (off macOS Ctrl+K leads everywhere but the terminal and the vim-mode editor)",
                handler: "is_cmd_k_leader_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+S",
                description: "Open the Keyboard Shortcuts view: every command with its chord, searchable",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+T",
                description: "Pick a color theme",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+J",
                description: "User Menu: your own commands from menu.json",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K F",
                description: "Toggle Format on Save",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+W",
                description: "Reopen the editor closed last",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F6",
                description: "Open a browser address in a new split",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F12",
                description: "Show the focused browser console",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F10",
                description: "Save the focused preview as PNG",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F8",
                description: "Chart spreadsheet or table columns in a split",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F7",
                description: "Show interactive output from the selected notebook cell",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F5",
                description: "Preview an interactive file in a split",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F9",
                description: "Browse Storybook components",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F11",
                description: "Create a read-only Navigator visualization or review a fenced reply",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F2",
                description: "Check preview setup and rendering",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F3",
                description: "Compare Git image versions in a split",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K F4",
                description: "Open an extension webview",
                handler: "",
            },
            WORKSPACE_SYMBOL_ENTRY,
            ShortcutEntry {
                keys: "Cmd+K Cmd+O",
                description: "Open File by path (Tab completes a name)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Cmd+Shift+O",
                description: "Open Folder by path (Tab enters a directory)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+R",
                description: "Open Recent folder or file (outside Explorer, Terminal, Search, and Vim)",
                handler: "is_open_recent_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K B",
                description: "Show the Testing view",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K A",
                description: "Session: who is attached to this persistent session",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+Q",
                description: "Session: detach, leaving the session running",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K X",
                description: "Collab: cancel a pair collaborator's AI stream into this file and revert its text",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Q",
                description: "Navigator: ask about the caret line or the selected lines",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Y",
                description: "Navigator: yield the turn; it reviews the active file and leaves comments",
                handler: "",
            },
            ShortcutEntry {
                keys: "F4 / Shift+F4",
                description: "Navigator: go to the next comment / ignore the comment at the caret",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+L",
                description: "Agent: new worktree lane: a worktree, its workspace folder and a pane running the lane agent",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+G",
                description: "Turn inline AI suggestions on or off",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+E",
                description: "Jump to the Explorer sidebar",
                handler: "is_explorer_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+F",
                description: "Jump to the Search sidebar",
                handler: "is_search_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+S",
                description: "Jump to Source Control (from any pane)",
                handler: "is_source_control_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+D",
                description: "Jump to Run and Debug",
                handler: "is_run_debug_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+X",
                description: "Jump to the Extensions sidebar",
                handler: "is_extensions_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+R",
                description: "Jump to Remote (SSH)",
                handler: "is_remote_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd+K L",
                description: "Disconnect a remote session and drop back into the local croft (palette: Remote: Drop to Local)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+Shift+T",
                description: "Focus the Terminal pane (un-hides it if collapsed, brings its TERMINAL tab forward)",
                handler: "is_terminal_focus_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+M",
                description: "Show the PROBLEMS tab (PORTS / CAPTURES: the palette's View: Show Ports / Show Captures)",
                handler: "is_show_problems_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+U",
                description: "Show the OUTPUT tab (pick a channel with the palette's Output: Select Channel…)",
                handler: "is_show_output_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+S",
                description: "Save All: every file with unsaved edits, in every tab and split",
                handler: "is_save_all_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+N",
                description: "New Untitled Text File: an empty editor tab to type in",
                handler: "is_new_untitled_file_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+H",
                description: "Replace in Files: the Search sidebar with its Replace row open and focused (in the terminal, Ctrl+Shift+H is command history)",
                handler: "is_replace_in_files_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+B",
                description: "Run the project's build task, auto-detected from its manifests (Makefile, package.json, Cargo.toml, …)",
                handler: "is_run_build_task_key",
            },
            ShortcutEntry {
                keys: "Cmd+\\",
                description: "Split the editor into two side-by-side columns (duplicates the active file)",
                handler: "is_editor_split_key",
            },
            ShortcutEntry {
                keys: "Cmd+Opt+Left / Right",
                description: "Move focus to the left / right editor group while split (also the palette's View: Focus Left / Right Editor Group)",
                handler: "is_focus_group_left_key is_focus_group_right_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+F9",
                description: "croft's updater: relaunch into a ready background update, or rebuild a croft older than its source checkout",
                handler: "is_update_croft_key",
            },
            ShortcutEntry {
                keys: "F1",
                description: "Open this shortcuts panel",
                handler: "",
            },
            ShortcutEntry {
                keys: "F8 / Shift+F8",
                description: "Go to the next or previous problem across files",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+F8 / Alt+Shift+F8",
                description: "Go to the next or previous problem in the current file",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+F8",
                description: "Screencast Mode: show the keys you press and what they ran, for a recording",
                handler: "",
            },
            ShortcutEntry {
                keys: "Esc",
                description: "Close this panel, clear selection, dismiss menus or cancel a pending HTTP request",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Explorer",
        entries: &[
            ShortcutEntry {
                keys: "Up / Down",
                description: "Move selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Enter / Right",
                description: "Enter pins and focuses a file, Right previews it. Both open folders",
                handler: "",
            },
            ShortcutEntry {
                keys: "Left",
                description: "Collapse folder",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Up/Down/PgUp/PgDn/Home/End",
                description: "Extend multi-selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt-click / Ctrl-click",
                description: "Toggle a row in or out of the multi-selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+A",
                description: "Select every visible row",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+C / X / V",
                description: "Copy / cut / paste paths in the explorer clipboard",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Enter",
                description: "Open the selected file to the side",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Alt+F",
                description: "Find in the selected folder",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Alt+C",
                description: "Copy selected paths to the system clipboard",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Cmd+Shift+C",
                description: "Copy selected paths relative to their workspace roots",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+F",
                description: "New file in selected folder",
                handler: "is_tree_new_file_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+N",
                description: "New folder in selected folder",
                handler: "is_tree_new_folder_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+R or F2",
                description: "Rename",
                handler: "is_tree_rename_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+/",
                description: "Re-root the workspace at the selected folder (also cd's the active terminal)",
                handler: "is_tree_make_root_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+/",
                description: "Re-root at parent of the selected node (also cd's the active terminal)",
                handler: "is_tree_make_parent_root_key",
            },
            ShortcutEntry {
                keys: "Cmd+Z",
                description: "Undo the last Explorer file operation, or jump to a directory via zoxide when there is nothing to undo (also the palette's Explorer: Jump to Directory (zoxide))",
                handler: "is_tree_zoxide_jump_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+Z",
                description: "Redo the last undone Explorer file operation",
                handler: "is_tree_redo_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+D",
                description: "Compare-anchor / diff toggle on file",
                handler: "is_compare_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+D / Cmd/Ctrl+K Cmd/Ctrl+C",
                description: "Compare Active File with Saved / with Clipboard",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+R",
                description: "Reveal the selected entry in Finder (macOS) or Open Containing Folder (Linux)",
                handler: "is_reveal_in_finder_key",
            },
            ShortcutEntry {
                keys: "Delete / Backspace",
                description: "Move every selected path to OS Trash",
                handler: "is_delete_node_key",
            },
            ShortcutEntry {
                keys: "Drag onto folder",
                description: "Move (Alt-drag copies)",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: text",
        entries: &[
            ShortcutEntry {
                keys: "Cmd/Ctrl+F",
                description: "Find in current file (Enter next, Shift+Enter prev, Esc close)",
                handler: "is_editor_find_key",
            },
            REPLACE_IN_FILE_ENTRY,
            ShortcutEntry {
                keys: "Arrows / Home / End",
                description: "Navigate; clears any active selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+arrows / Home / End / PgUp / PgDn",
                description: "Extend the selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "PgUp / PgDn",
                description: "Scroll exactly one viewport",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl/Alt+Left / Right",
                description: "Word-step left / right; Ctrl+Shift selects by word",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl/Alt+Backspace / Delete",
                description: "Delete the word left / right of the cursor",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Home / End",
                description: "Go to the start / end of the file (with Shift, select there)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Alt+Up / Down",
                description: "Copy the current line or selection up / down",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+Up / Down",
                description: "Move the current line or selection up / down",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Up / Down",
                description: "Add a cursor above / below (multi-cursor)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+K",
                description: "Toggle multi-cursor persistence (keep every caret through arrows and Enter)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+D",
                description: "Add Selection to Next Find Match (multi-cursor on repeats)",
                handler: "is_select_next_occurrence_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+L",
                description: "Select the current line; each press adds the next (also a triple-click or a line-number click)",
                handler: "is_expand_line_selection_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+K",
                description: "Delete the current line or every selected line",
                handler: "is_delete_line_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+/",
                description: "Toggle line comment for the line or selection",
                handler: "is_toggle_line_comment_key",
            },
            ShortcutEntry {
                keys: "Shift+Alt+A",
                description: "Toggle block comment around the selection",
                handler: "is_toggle_block_comment_key",
            },
            ShortcutEntry {
                keys: "Alt+a",
                description: "Align Cursors: pad every caret's selection into one column",
                handler: "is_align_cursors_key",
            },
            ShortcutEntry {
                keys: "Alt+f",
                description: "Align Cursors (Pad Front): right-align every caret's selection",
                handler: "is_align_cursors_pad_front_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Alt+a",
                description: "Align Cursors Using Tabs: align every caret's selection with tabs",
                handler: "is_align_cursors_using_tabs_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Alt+u",
                description: "Align Cursors Using Indentation Settings: align with spaces or tabs per the file's indent",
                handler: "is_align_cursors_using_auto_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Alt+l",
                description: "Align Line Last Cursors: line up the end of every affected line",
                handler: "is_align_line_last_cursors_key",
            },
            ShortcutEntry {
                keys: "Alt+x",
                description: "Run the selection, or the caret's line, in the terminal pane",
                handler: "is_run_selected_text_key",
            },
            ShortcutEntry {
                keys: "Alt+Z",
                description: "Toggle word wrap for this file",
                handler: "is_toggle_wrap_key",
            },
            ShortcutEntry {
                keys: "Alt+O",
                description: "C/C++: switch between a source file and its header",
                handler: "is_switch_header_source_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+V",
                description: "Markdown: toggle the rendered preview for this file",
                handler: "is_markdown_preview_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K V",
                description: "Markdown: open the preview in the next group, showing what you type here",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Enter",
                description: "Markdown: run the runnable fence under the caret in a named pane, new or reused (confirms first; also the palette's Markdown: Run Code Block at Cursor)",
                handler: "is_run_fence_key",
            },
            ShortcutEntry {
                keys: "Enter / Esc in notebook",
                description: "Notebook cell: edit the source or finish editing",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Enter in notebook",
                description: "Notebook cell: finish editing, run and advance",
                handler: "",
            },
            ShortcutEntry {
                keys: "A / B / Shift+A / Shift+B in notebook",
                description: "Notebook: insert code above or below (hold Shift for Markdown)",
                handler: "",
            },
            ShortcutEntry {
                keys: "D D in notebook",
                description: "Notebook: delete the selected cell",
                handler: "",
            },
            ShortcutEntry {
                keys: "M / Y in notebook",
                description: "Notebook: convert the selected cell to Markdown or code",
                handler: "",
            },
            ShortcutEntry {
                keys: "C / Shift+C in notebook",
                description: "Notebook: clear this cell's outputs or all outputs",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Up / Shift+Down in notebook",
                description: "Notebook: move the selected cell",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+F",
                description: "Format Document (reformat the whole buffer via the language server)",
                handler: "is_format_document_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+.",
                description: "Quick Fix: code actions at the cursor (auto-import, fixes, refactors)",
                handler: "is_quick_fix_key",
            },
            ShortcutEntry {
                keys: "Shift+Alt+S",
                description: "Source Action…: choose a file-wide language server action",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Alt+O",
                description: "Organize Imports in the active file",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+C / Ctrl+Insert",
                description: "Copy the selection (native system clipboard; OSC 52 fallback on remote)",
                handler: "is_editor_copy_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+C",
                description: "Copy Path: copy the active file's absolute path to the clipboard",
                handler: "is_copy_path_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+C",
                description: "Copy Relative Path: copy the active file's path relative to the workspace root",
                handler: "is_copy_relative_path_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+X",
                description: "Cut the selection",
                handler: "is_editor_cut_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+V / Shift+Insert",
                description: "Paste at the cursor",
                handler: "is_editor_paste_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Z",
                description: "Undo",
                handler: "is_editor_undo_key",
            },
            REDO_ENTRY,
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+U",
                description: "Undo Last Refactoring: revert the last multi-file workspace edit from any tab",
                handler: "",
            },
            SELECT_ALL_ENTRY,
            ShortcutEntry {
                keys: "Cmd/Ctrl+W",
                description: "Close the active tab",
                handler: "is_close_tab_key",
            },
            ShortcutEntry {
                keys: "Cmd+K →",
                description: "Close the tabs right of the active one (palette: View: Close Editors to the Right in Group)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Cmd+\\ / Cmd+K Opt+↓ / Cmd+K Opt+←",
                description: "Split the editor up / down / left: the active file in a new group on that side; Cmd+K Opt+↑ / → split up / right too (palette: View: Split Editor Up / Down / Left)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Shift+Cmd+\\",
                description: "A second view of the active file beside it in the same group (palette: View: Split Editor in Group)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Shift+← / Cmd+K Shift+→ / Cmd+K Shift+↑ / Cmd+K Shift+↓",
                description: "Move the active tab into the group on that side, opening one there if there is none (palette: View: Move Editor into Left / Right Group, Group Above / Below)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K O / Cmd+K Shift+O",
                description: "Copy / move the active file into a new window, macOS only (palette: View: Copy / Move Editor into New Window)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K E",
                description: "Show the active file in the Explorer, its row selected (palette: File: Reveal Active File in Explorer View)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Shift+M",
                description: "Move the minimap to the editor's other edge (palette: View: Toggle Minimap Side)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Shift+X",
                description: "Close the other tabs of this group, keeping pinned and unsaved ones (palette: View: Close Other Editors in Group)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K U / Cmd+K W",
                description: "Close the saved tabs / every tab in every split, keeping pinned and unsaved ones (palette: View: Close Saved Editors in Group / View: Close All Editors)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+Shift+P",
                description: "Python: select the workspace interpreter",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K P / Cmd+K Shift+P",
                description: "Pin or unpin the active tab / keep the preview tab open (palette: View: Pin Editor, View: Unpin Editor, View: Keep Editor)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+1..9",
                description: "Jump to that tab (when no vim chord is pending)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Space",
                description: "Trigger Suggest: the completion list at the caret (it also opens as you type a word or a trigger character)",
                handler: "is_completion_trigger_key",
            },
            VIM_TOGGLE_ENTRY,
            ShortcutEntry {
                keys: "Ctrl+-",
                description: "Go Back: return to the location before the last navigation jump",
                handler: "is_navigate_back_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+-",
                description: "Go Forward: return along the trail Go Back walked",
                handler: "is_navigate_forward_key",
            },
            TRANSPOSE_ENTRY,
            ShortcutEntry {
                keys: "Cmd+Shift+\\",
                description: "Go to the matching bracket",
                handler: "is_goto_bracket_key",
            },
            ShortcutEntry {
                keys: "Cmd+Opt+\\",
                description: "Select to the matching bracket",
                handler: "is_select_to_bracket_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+J",
                description: "Join the selected lines into one",
                handler: "is_join_lines_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+U",
                description: "Transform the selection to UPPERCASE",
                handler: "is_transform_upper_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+L",
                description: "Transform the selection to lowercase",
                handler: "is_transform_lower_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+A",
                description: "Sort the selected lines ascending",
                handler: "is_sort_lines_asc_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+D",
                description: "Sort the selected lines descending",
                handler: "is_sort_lines_desc_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+S",
                description: "Convert indentation to spaces",
                handler: "is_indentation_to_spaces_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+T",
                description: "Convert indentation to tabs",
                handler: "is_indentation_to_tabs_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+W",
                description: "Trim trailing whitespace",
                handler: "is_trim_trailing_whitespace_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+N",
                description: "Trim final newlines",
                handler: "is_trim_final_newlines_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+=",
                description: "Increment the number under the cursor",
                handler: "is_increment_number_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+-",
                description: "Decrement the number under the cursor",
                handler: "is_decrement_number_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+K",
                description: "Toggle a bookmark on the cursor's line",
                handler: "is_toggle_bookmark_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+.",
                description: "Jump to the next bookmark, wrapping to the top",
                handler: "is_next_bookmark_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+,",
                description: "Jump to the previous bookmark, wrapping to the bottom",
                handler: "is_prev_bookmark_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+B",
                description: "Clear every bookmark in the file",
                handler: "is_clear_bookmarks_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+E",
                description: "Expand the Emmet abbreviation before the cursor",
                handler: "is_emmet_expand_key",
            },
            ShortcutEntry {
                keys: "Shift+Alt+Right / Left",
                description: "Expand / shrink every selection to the next meaningful range (no language server needed)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+L",
                description: "Find bar: toggle Find in Selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+Opt+Up / Down / Left / Right",
                description: "Column (box) select a line up / down or a character left / right",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+Opt+PageUp / PageDown",
                description: "Column (box) select a page up / down",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+M",
                description: "Bookmarks: list every bookmark",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+B",
                description: "Bookmarks: list every bookmark, closed files too",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+F",
                description: "Format the selection through the language server",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+PageUp / PageDown",
                description: "Move the active tab one place left / right in its group",
                handler: "",
            },
            ShortcutEntry {
                keys: "F3",
                description: "Find the next match, in the Find bar and in the hex view",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: code navigation",
        entries: &[
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+Y",
                description: "CodeQL: run a variant analysis with a published pack",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+V",
                description: "Open the symbol at the caret in its own tab: it shows only that function or class and follows it as the file changes",
                handler: "",
            },
            ShortcutEntry {
                keys: "F2",
                description: "Rename the symbol across every file it touches",
                handler: "is_rename_symbol_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+F2",
                description: "Change all occurrences in this file",
                handler: "is_change_all_occurrences_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+L",
                description: "Select all occurrences of the find match",
                handler: "is_select_all_occurrences_key",
            },
            ShortcutEntry {
                keys: "Shift+Opt+I / Shift+Alt+I",
                description: "Add a cursor at the end of each selected line",
                handler: "is_add_cursors_to_line_ends_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+I",
                description: "Show or Focus Hover: type, docs and any problem at the caret",
                handler: "",
            },
            ShortcutEntry {
                keys: "F12",
                description: "Go to definition",
                handler: "is_go_to_definition_key",
            },
            ShortcutEntry {
                keys: "Opt+F12",
                description: "Peek definition (Enter jumps, Esc closes)",
                handler: "is_peek_definition_key",
            },
            ShortcutEntry {
                keys: "Opt+Shift+F12",
                description: "Peek references (Up/Down step, Enter jumps, Esc closes)",
                handler: "is_peek_references_key",
            },
            ShortcutEntry {
                keys: "Shift+F12",
                description: "Go to references (project-wide)",
                handler: "is_go_to_references_key",
            },
            ShortcutEntry {
                keys: "Cmd+F12",
                description: "Go to implementations (off macOS Ctrl+F12 is Type Definition: the palette's Go to Implementations)",
                handler: "is_go_to_implementation_key",
            },
            ShortcutEntry {
                keys: "Ctrl+F12",
                description: "Go to type definition",
                handler: "is_go_to_type_definition_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+F12",
                description: "Go to declaration",
                handler: "is_go_to_declaration_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+L",
                description: "Fold or unfold the block at the caret",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+0 / Cmd/Ctrl+K Cmd/Ctrl+J",
                description: "Fold / unfold every block",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+1..7",
                description: "Fold level 1 to 7: fold every block that many levels deep or deeper",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+/",
                description: "Fold every block comment",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+8 / Cmd/Ctrl+K Cmd/Ctrl+9",
                description: "Fold / unfold every #region",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+Q",
                description: "Go to the last edit location",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+U / Cmd/Ctrl+K Shift+D",
                description: "Show the supertypes / subtypes of the type at the caret",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+E",
                description: "Run the CodeLens on the caret line",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: line motion",
        entries: &[
            #[cfg(target_os = "macos")]
            ShortcutEntry {
                keys: "Ctrl+A",
                description: "Move to start of current line (readline-style)",
                handler: "",
            },
            #[cfg(target_os = "macos")]
            ShortcutEntry {
                keys: "Ctrl+E",
                description: "Move to end of current line",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+K",
                description: "Kill from cursor to end of line (macOS, or vim mode; elsewhere palette \"Kill to End of Line\")",
                handler: "is_editor_kill_to_eol_key",
            },
            ShortcutEntry {
                keys: "Ctrl+U",
                description: "Kill from cursor to start of line",
                handler: "is_editor_kill_to_bol_key",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: vim chords",
        entries: &[
            ShortcutEntry {
                keys: "Cmd+g g",
                description: "Go to the top of the file",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+g N g",
                description: "Go to line N (digits between the chord keys)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+N Cmd+g g",
                description: "Same as above with the count first",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+Shift+G",
                description: "Go to the bottom (or line N with a leading count)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+d d",
                description: "Delete the current line (yanks to system clipboard)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+N Cmd+d d",
                description: "Delete N lines",
                handler: "",
            },
            YANK_LINE_ENTRY,
            YANK_LINES_ENTRY,
            ShortcutEntry {
                keys: "Cmd+o",
                description: "Open a new line below, inheriting indent",
                handler: "is_editor_open_line_below_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+Enter",
                description: "Open a new line above, inheriting indent",
                handler: "is_editor_open_line_above_key",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: vim mode (Cmd+E)",
        entries: &[
            ShortcutEntry {
                keys: "i / a / I / A",
                description: "Insert at cursor / after cursor / line start / line end",
                handler: "",
            },
            ShortcutEntry {
                keys: "o / O",
                description: "Open a line below / above and insert",
                handler: "",
            },
            ShortcutEntry {
                keys: "Esc",
                description: "Leave Insert or Visual mode, or cancel a pending command",
                handler: "",
            },
            ShortcutEntry {
                keys: "h / j / k / l / arrows",
                description: "Move one cell",
                handler: "",
            },
            ShortcutEntry {
                keys: "w / b / e",
                description: "Word forward / back / end",
                handler: "",
            },
            ShortcutEntry {
                keys: "0 / ^ / $",
                description: "Line start / first non-blank / line end",
                handler: "",
            },
            ShortcutEntry {
                keys: "gg / G / N G / %",
                description: "File start / file end / go to line N / matching bracket",
                handler: "",
            },
            ShortcutEntry {
                keys: "f / t / F / T then char, ; / ,",
                description: "Find / till a character forward / back, then repeat",
                handler: "",
            },
            ShortcutEntry {
                keys: "N (digits)",
                description: "Count for the next motion or operator (3j, 2dw)",
                handler: "",
            },
            ShortcutEntry {
                keys: "x / r{c} / J / D / C / s / S / Y / ~",
                description: "Delete/replace char, join, delete/change EOL, substitute, yank line, toggle case",
                handler: "",
            },
            ShortcutEntry {
                keys: "d / y / c / > / < / gU / gu / g~ + motion or object",
                description: "Delete / yank / change / indent / case. Objects include w W \" ' ` ( ) b { } B [ ] < > p s t",
                handler: "",
            },
            ShortcutEntry {
                keys: "dd / yy / cc / >> / << / gUU / guu / g~~",
                description: "Linewise delete / yank / change / indent / case",
                handler: "",
            },
            ShortcutEntry {
                keys: "\"{reg} + y/d/c/p/P, p / P",
                description: "Registers (a-z, A-Z, +, *, \", _, 0). Paste after or before the cursor",
                handler: "",
            },
            ShortcutEntry {
                keys: "m{a-zA-Z}, '{m} / `{m} / ''",
                description: "Set a mark or jump to its line, its exact column or the previous jump",
                handler: "",
            },
            ShortcutEntry {
                keys: "u / Ctrl+r / .",
                description: "Undo / redo / repeat the last Normal-mode edit",
                handler: "",
            },
            ShortcutEntry {
                keys: "v / V / Ctrl+v, o, gv",
                description: "Visual / line / block, swap ends, reselect. Block I and A type on every row",
                handler: "",
            },
            ShortcutEntry {
                keys: "/ or ? then Enter, * / #, n / N",
                description: "Search forward / back, word under cursor, next / previous match",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+o / i, Ctrl+d / u / f / b / e / y",
                description: "Jump back or forward. Scroll by half a page, a page or one line",
                handler: "",
            },
            ShortcutEntry {
                keys: ":w / :wa / :e / :q / :wq / :sp / :vs / :bn / :bp / :s / :g / :d / :noh / :set",
                description: "Files, splits, tabs, substitute, global/range delete, clear highlight, options",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: PDF preview",
        entries: &[
            ShortcutEntry {
                keys: "Right / PgDn / Space",
                description: "Next page",
                handler: "",
            },
            ShortcutEntry {
                keys: "Left / PgUp",
                description: "Previous page",
                handler: "",
            },
            ShortcutEntry {
                keys: "Home",
                description: "First page",
                handler: "",
            },
            ShortcutEntry {
                keys: "End",
                description: "Last page",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Editor: spreadsheet preview",
        entries: &[
            ShortcutEntry {
                keys: "Arrows",
                description: "Pan one row / column",
                handler: "",
            },
            ShortcutEntry {
                keys: "PgUp / PgDn",
                description: "Pan a full viewport vertically",
                handler: "",
            },
            ShortcutEntry {
                keys: "Home",
                description: "Jump to row 1, column 1",
                handler: "",
            },
            ShortcutEntry {
                keys: "End",
                description: "Jump to the last visible page",
                handler: "",
            },
            ShortcutEntry {
                keys: "Tab / Shift+Tab",
                description: "Switch worksheet (multi-sheet workbooks)",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Run & Debug",
        entries: &[
            ShortcutEntry {
                keys: "F5",
                description: "Start debugging, or resume from a breakpoint",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+F5",
                description: "Run without debugging",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+F5",
                description: "Stop the debug session",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Shift+F5",
                description: "Restart the debug session",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+F5",
                description: "Attach to a running Python process",
                handler: "",
            },
            ShortcutEntry {
                keys: "F6",
                description: "Pause the running program (while a debug session is active)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+Opt+Shift+G",
                description: "Switch to the next debug session of a compound",
                handler: "is_switch_debug_session_key",
            },
            ShortcutEntry {
                keys: "F9",
                description: "Toggle a breakpoint on the cursor's line",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+F9",
                description: "Add or edit a conditional breakpoint",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Alt+F9",
                description: "Add or edit a logpoint: the adapter prints the message ({expr} interpolates) instead of pausing",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+F9",
                description: "Toggle break on raised (not just uncaught) exceptions",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+F10",
                description: "Run to cursor (debugger paused): resume and stop once at the caret line",
                handler: "is_run_to_cursor_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+F10",
                description: "Jump to Cursor (Set Next Statement) while paused",
                handler: "is_jump_to_cursor_key",
            },
            ShortcutEntry {
                keys: "F10",
                description: "Step over",
                handler: "",
            },
            ShortcutEntry {
                keys: "F11",
                description: "Step into",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+F11",
                description: "Step out",
                handler: "",
            },
            ShortcutEntry {
                keys: "Click \u{eb2c} in the gutter",
                description: "Run the test function defined on that line (the green play glyph on #[test] fns and pytest test_* defs); Alt+click debugs it",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+Enter",
                description: "Debug the test under the caret: pytest via a debugpy module launch, a cargo test binary via lldb-dap with the name as its filter",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K H",
                description: "Show incoming calls: a picker of everyone calling the symbol at the caret (LSP call hierarchy); pick a site and invoke again to walk up",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+H",
                description: "Show outgoing calls: everything the function at the caret calls, each entry jumping to the callee's definition",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Enter",
                description: "Testing: run the test at the caret",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Terminal",
        entries: &[
            ShortcutEntry {
                keys: "Any key",
                description: "Forwarded to the shell PTY",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+C / Cmd+C",
                description: "Copy current selection",
                handler: "is_terminal_copy_key",
            },
            ShortcutEntry {
                keys: "Cmd+T / Ctrl+Shift+T",
                description: "Open another terminal next to the active one",
                handler: "is_terminal_split_key",
            },
            ShortcutEntry {
                keys: "Cmd+W / Ctrl+Shift+W",
                description: "Close the active terminal",
                handler: "is_terminal_close_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+T",
                description: "Reopen the closed terminal: within 10s of closing, the pane comes back with its process and scrollback intact",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+[ / Cmd+]",
                description: "Cycle to the previous / next terminal (also the palette's Terminal: Focus Previous / Next Terminal)",
                handler: "is_terminal_cycle_back_key is_terminal_cycle_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K M",
                description: "Maximize the active terminal across the panel (again to restore the split)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+Space",
                description: "Quick select: label every URL / path / hash / IP on screen; type a label to copy it (UPPERCASE pastes), Esc cancels",
                handler: "is_quick_select_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+Y",
                description: "Copy mode: vi keys (h/j/k/l, w/b/e, 0/$, g/G, ^U/^D) walk the scrollback; v/V/^V select char/line/block, y copies, Esc exits",
                handler: "is_copy_mode_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K D",
                description: "Open the pane's whole scrollback in a scratch editor tab (find, vim mode, save, and path:line jumps all work there)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K N",
                description: "Annotate the selected output span: pin a note that scrolls with the content (amber underline; click it to read, Cmd/Ctrl+K N again over it edits)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+N",
                description: "Delete the annotation(s) under the selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Click the prompt line",
                description: "Move the shell cursor to the clicked column (arrow keys are synthesized; the typed text is never touched)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+F (also Ctrl+F off macOS)",
                description: "Find in terminal scrollback (Enter next, Shift+Enter prev, Esc close); on macOS Ctrl+F reaches the program, as in VS Code / iTerm2",
                handler: "is_terminal_find_key",
            },
            ShortcutEntry {
                keys: "Ctrl+Shift+H",
                description: "Command history: search every command this machine ran (cwd, exit, duration kept); ^R cycles all / this directory / failed, Enter types it",
                handler: "is_command_history_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K I",
                description: "Toggle broadcast input: keystrokes and pastes go to every pane at once (confirm gate; red ⇶ pills mark receiving panes)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+I",
                description: "Exclude / include the active pane from receiving broadcast input",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+PageUp / Shift+PageDown",
                description: "Page through the scrollback (Shift+Home jumps to the oldest line, Shift+End back to the live bottom)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+V / Ctrl+V",
                description: "Paste local clipboard into the shell",
                handler: "is_clipboard_paste_key",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+click a path:line",
                description: "Open that file in the editor at that line (compiler errors, test failures, grep hits, tracebacks)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+click a URL",
                description: "Open the link (a remote dev-server port forwards home first)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K K",
                description: "Clear the active terminal",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K R",
                description: "Rename the active terminal",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K [ / Cmd/Ctrl+K ]",
                description: "Collapse the active pane / restore every collapsed pane",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Search sidebar",
        entries: &[
            ShortcutEntry {
                keys: "Type",
                description: "Live gitignore-aware workspace search",
                handler: "",
            },
            ShortcutEntry {
                keys: "Click Aa / ab / .*",
                description: "Case-sensitive / whole-word / regex toggles",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+C / Alt+W / Alt+R",
                description: "Toggle match case / whole word / regex from any Search input",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+D",
                description: "Show or hide the files to include / exclude inputs",
                handler: "is_search_details_key",
            },
            ShortcutEntry {
                keys: "Alt+P",
                description: "Toggle Preserve Case for Replace",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+F / Cmd/Ctrl+K Shift+R",
                description: "Open the results in a Search Editor / rerun the active Search Editor",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Cmd/Ctrl+Z",
                description: "Undo the most recent Search Replace All",
                handler: "",
            },
            ShortcutEntry {
                keys: "Up / Down + Enter",
                description: "Open the file at the matched line",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+V",
                description: "Paste into the search field",
                handler: "is_search_paste_key",
            },
        ],
    },
    ShortcutGroup {
        title: "Source Control sidebar",
        entries: &[
            ShortcutEntry {
                keys: "Type",
                description: "Edit the commit message",
                handler: "",
            },
            ShortcutEntry {
                keys: "Enter",
                description: "Commit the staged changes",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+A then Cmd/Ctrl+S",
                description: "Select all changes, then stage them",
                handler: "",
            },
            ShortcutEntry {
                keys: "Shift+Up / Down, Shift+Click, Alt+Click",
                description: "In the change list: select a range, or add and remove one file. S stages the selection, U unstages it",
                handler: "",
            },
            ShortcutEntry {
                keys: "Click + / -",
                description: "Stage / unstage a file",
                handler: "",
            },
            ShortcutEntry {
                keys: "Click branch name",
                description: "Open the checkout / create-branch picker",
                handler: "",
            },
            ShortcutEntry {
                keys: "Tab / Shift+Tab",
                description: "Step between the message box, the change list and COMMITS",
                handler: "",
            },
            ShortcutEntry {
                keys: "R",
                description: "In the change list or COMMITS: refresh (Git: Refresh)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Enter / S / U / D",
                description: "In the change list: open / stage / unstage / discard the selected file. Git: Open / Stage / Unstage / Discard Changes do it to the open file",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+A",
                description: "Open the ⋯ actions menu: arrows, Enter, → / ← for its fly-outs, Esc",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd/Ctrl+K Shift+C",
                description: "Open the Commit button's ▾ menu (outside the terminal): arrows, Enter, Esc",
                handler: "",
            },
            ShortcutEntry {
                keys: "Alt+S / U / R in a diff",
                description: "Stage / unstage / revert the change hunk under the cursor (or S / U / R outside right-side editing; revert confirms first)",
                handler: "",
            },
            ShortcutEntry {
                keys: "F7 / Shift+F7",
                description: "Next / previous change hunk in a diff, or merge conflict in a conflicted file",
                handler: "",
            },
        ],
    },
    ShortcutGroup {
        title: "Extensions sidebar",
        entries: &[
            ShortcutEntry {
                keys: "Type",
                description: "Filter by name / description / id",
                handler: "",
            },
            ShortcutEntry {
                keys: "Up / Down",
                description: "Move selection",
                handler: "",
            },
            ShortcutEntry {
                keys: "Space / Enter",
                description: "Toggle on / off (or Add on an available row)",
                handler: "",
            },
            ShortcutEntry {
                keys: "Delete",
                description: "Uninstall the selected installed extension",
                handler: "",
            },
            ShortcutEntry {
                keys: "Cmd+K Cmd+Shift+X",
                description: "Update every extension that has a newer version",
                handler: "",
            },
            ShortcutEntry {
                keys: "Esc",
                description: "Clear the filter, or leave the view when it is empty",
                handler: "",
            },
        ],
    },
];

#[derive(Default)]
pub struct ShortcutsModal {
    /// Words typed after `/` (or Ctrl+F): an entry stays when every word
    /// occurs in its keys, description or group title, case-insensitively.
    pub filter: String,
    /// Caret inside `filter` as a char index; `None` follows the end (#2009).
    filter_caret: Option<usize>,
    /// True while the filter takes typed characters; false once Enter
    /// committed it (or before it was opened), when the scroll keys work.
    pub editing: bool,
    pub scroll: u16,
    pub last_inner_height: u16,
    pub last_content_height: u16,
    pub last_rect: Rect,
}

impl ShortcutsModal {
    /// Whether an entry of `group` passes the filter.
    fn entry_matches(&self, group: &ShortcutGroup, entry: &ShortcutEntry) -> bool {
        let words: Vec<String> = self
            .filter
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if words.is_empty() {
            return true;
        }
        let hay = format!("{} {} {}", group.title, entry.keys, entry.description).to_lowercase();
        words.iter().all(|w| hay.contains(w))
    }

    /// How many entries pass the filter.
    pub fn match_count(&self) -> usize {
        SHORTCUT_GROUPS
            .iter()
            .map(|g| {
                g.entries
                    .iter()
                    .filter(|e| self.entry_matches(g, e))
                    .count()
            })
            .sum()
    }

    pub fn filter_caret(&self) -> usize {
        crate::widgets::line_edit::opt_caret(&self.filter, self.filter_caret)
    }

    pub fn move_filter_caret(&mut self, step: impl FnOnce(&str, usize) -> usize) {
        crate::widgets::line_edit::walk_opt(&self.filter, &mut self.filter_caret, step);
    }

    /// Insert `s` at the filter caret in a single edit; resets scroll when changed.
    pub fn type_filter_text(&mut self, s: &str) {
        if crate::widgets::line_edit::edit_opt(&mut self.filter, &mut self.filter_caret, |t, at| {
            crate::widgets::line_edit::insert_at(t, at, s)
        }) {
            self.scroll = 0;
        }
    }

    pub fn type_filter_char(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.type_filter_text(c.encode_utf8(&mut buf));
    }

    pub fn backspace_filter(&mut self, word: bool) {
        if crate::widgets::line_edit::edit_opt(&mut self.filter, &mut self.filter_caret, |t, at| {
            crate::widgets::line_edit::delete_before(t, at, word)
        }) {
            self.scroll = 0;
        }
    }

    pub fn delete_filter(&mut self, word: bool) {
        if crate::widgets::line_edit::edit_opt(&mut self.filter, &mut self.filter_caret, |t, at| {
            crate::widgets::line_edit::delete_at(t, at, word)
        }) {
            self.scroll = 0;
        }
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.filter_caret = None;
        self.scroll = 0;
    }

    pub fn lines(&self, theme: crate::theme::Theme) -> Vec<Line<'static>> {
        let mut out: Vec<Line<'static>> = Vec::new();
        // A `surfaces` theme sets the sheet in its type ramp: group titles
        // strong over a faint rule (the accent is for focus, not headings),
        // the keys in body ink and what they do muted, so the eye scans
        // down the keys column.
        let (title, rule, keys, what) = match crate::theme::tones(theme) {
            Some(t) => (
                Style::default().fg(t.strong()).add_modifier(Modifier::BOLD),
                Style::default().fg(t.faint()),
                Style::default().fg(t.text()),
                Style::default().fg(t.muted()),
            ),
            None => (
                Style::default()
                    .fg(theme.ui(Color::Rgb(0x4e, 0x9a, 0xff)))
                    .add_modifier(Modifier::BOLD),
                Style::default().fg(theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))),
                Style::default().fg(theme.ui(Color::Yellow)),
                Style::default().fg(theme.ui(Color::Rgb(0xd0, 0xd0, 0xd0))),
            ),
        };
        let mut shown = 0;
        for group in SHORTCUT_GROUPS.iter() {
            let entries: Vec<&ShortcutEntry> = group
                .entries
                .iter()
                .filter(|e| self.entry_matches(group, e))
                .collect();
            if entries.is_empty() {
                continue;
            }
            if shown > 0 {
                out.push(Line::from(""));
            }
            shown += 1;
            out.push(Line::from(Span::styled(group.title, title)));
            out.push(Line::from(Span::styled(
                "─".repeat(group.title.chars().count()),
                rule,
            )));
            for entry in entries {
                out.push(Line::from(vec![
                    Span::styled(format!("  {:<32} ", entry.keys), keys),
                    Span::styled(entry.description, what),
                ]));
            }
        }
        if shown == 0 {
            out.push(Line::from(Span::styled("  No shortcuts match", what)));
        }
        out
    }

    /// The rows as drawn at `width` cells: like [`lines`](Self::lines), but a
    /// description too long for its row wraps inside its own column, under
    /// the description's first character, not back to the left edge.
    pub fn wrapped_lines(&self, theme: crate::theme::Theme, width: u16) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let mut out = Vec::new();
        for line in self.lines(theme) {
            // An entry row is [keys span, description span]; titles, rules and
            // blanks have one span or none and need no wrapping.
            let [keys, desc] = line.spans.as_slice() else {
                // A title, rule or blank: wrapped only when it is wider than
                // the modal, in its own style.
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                if text.chars().count() <= width {
                    out.push(line);
                } else {
                    let style = line.spans.first().map(|s| s.style).unwrap_or_default();
                    for row in wrap_words(text.trim_start(), width.max(1)) {
                        out.push(Line::from(Span::styled(row, style)));
                    }
                }
                continue;
            };
            let indent = keys.content.chars().count();
            let room = width.saturating_sub(indent);
            if room < MIN_DESCRIPTION_COLUMN {
                // Too narrow for two columns: the keys on a row of their own
                // and the description wrapped at full width under them, so
                // no description is ever cut off.
                let keys_text = keys.content.trim_end();
                for row in wrap_words(keys_text.trim_start(), width.saturating_sub(2).max(1)) {
                    out.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(row, keys.style),
                    ]));
                }
                for row in wrap_words(&desc.content, width.saturating_sub(4).max(1)) {
                    out.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(row, desc.style),
                    ]));
                }
                continue;
            }
            let rows = wrap_words(&desc.content, room);
            let mut rows = rows.into_iter();
            let first = rows.next().unwrap_or_default();
            out.push(Line::from(vec![
                keys.clone(),
                Span::styled(first, desc.style),
            ]));
            for row in rows {
                out.push(Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(row, desc.style),
                ]));
            }
        }
        out
    }

    /// The first shortcut at or below the top of the visible list, as
    /// screen reader mode reads it: its group, keys and what they do. The
    /// line count matches [`Self::lines`]: a blank line between groups, the
    /// group title and its rule, then one line per entry.
    pub fn spoken_row(&self) -> Option<String> {
        let top = usize::from(self.scroll);
        let mut line = 0usize;
        let mut shown = 0usize;
        for group in SHORTCUT_GROUPS.iter() {
            let mut entries = group
                .entries
                .iter()
                .filter(|e| self.entry_matches(group, e))
                .peekable();
            if entries.peek().is_none() {
                continue;
            }
            line += usize::from(shown > 0) + 2;
            shown += 1;
            for entry in entries {
                if line >= top {
                    return Some(format!(
                        "{}: {}, {}",
                        group.title,
                        entry.keys.trim(),
                        entry.description
                    ));
                }
                line += 1;
            }
        }
        None
    }

    pub fn scroll_down(&mut self, by: u16) {
        let max_scroll = self
            .last_content_height
            .saturating_sub(self.last_inner_height);
        self.scroll = self.scroll.saturating_add(by).min(max_scroll);
    }

    pub fn scroll_up(&mut self, by: u16) {
        self.scroll = self.scroll.saturating_sub(by);
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll = 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = self
            .last_content_height
            .saturating_sub(self.last_inner_height);
    }
}

/// The narrowest description column worth drawing beside the keys; below it
/// an entry stacks its description under its keys at full width.
const MIN_DESCRIPTION_COLUMN: usize = 20;

/// Greedy word wrap to `room` display cells. A word longer than a row is
/// split at the row edge.
fn wrap_words(text: &str, room: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    let mut row_w = 0;
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let mut word = word;
        loop {
            let w = word.width();
            let sep = usize::from(row_w > 0);
            if row_w + sep + w <= room {
                if sep == 1 {
                    row.push(' ');
                }
                row.push_str(word);
                row_w += sep + w;
                break;
            }
            if row_w > 0 {
                rows.push(std::mem::take(&mut row));
                row_w = 0;
                continue;
            }
            // A word wider than the whole row: cut it at the edge.
            let mut cut = 0;
            let mut cells = 0;
            for (i, c) in word.char_indices() {
                let cw = c.width().unwrap_or(0);
                if cells + cw > room {
                    break;
                }
                cells += cw;
                cut = i + c.len_utf8();
            }
            if cut == 0 {
                cut = word.chars().next().map_or(word.len(), char::len_utf8);
            }
            rows.push(word[..cut].to_string());
            word = &word[cut..];
            if word.is_empty() {
                break;
            }
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

pub fn render_shortcuts_modal(
    modal: &mut ShortcutsModal,
    area: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
) {
    let width = area.width.saturating_mul(8) / 10;
    let width = width.clamp(40, 110).min(area.width);
    let height = area.height.saturating_mul(8) / 10;
    let height = height.max(10).min(area.height);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    modal.last_rect = rect;

    Widget::render(Clear, rect, buf);
    let title_text = if modal.editing {
        let at = crate::widgets::line_edit::byte_of(&modal.filter, modal.filter_caret());
        format!(
            " Shortcuts — filter: {}\u{258f}{}  (Enter keeps, Esc clears) ",
            &modal.filter[..at],
            &modal.filter[at..],
        )
    } else if !modal.filter.is_empty() {
        format!(
            " Shortcuts — filter: {} ({} found) — / edits, Esc clears ",
            modal.filter,
            modal.match_count()
        )
    } else {
        " Shortcuts — / to search, Esc/q to close, ↑/↓ PgUp/PgDn Home/End to scroll ".to_string()
    };
    let title = Span::styled(
        title_text,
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
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    Widget::render(block, rect, buf);
    // Black theme: gradient border over the solid one, then re-stamp the title.
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        let max_w = (title.width() as u16).min(rect.width.saturating_sub(2));
        buf.set_span(rect.x + 1, rect.y, &title, max_w);
    }

    // Wrapped here, not by the paragraph, so a long description stays in its
    // own column. The scroll ceiling counts these drawn rows, otherwise the
    // bottom of the list is unreachable.
    let rows = modal.wrapped_lines(theme, inner.width);
    modal.last_content_height = rows.len() as u16;
    let paragraph = Paragraph::new(rows);
    modal.last_inner_height = inner.height;
    let max_scroll = modal.last_content_height.saturating_sub(inner.height);
    if modal.scroll > max_scroll {
        modal.scroll = max_scroll;
    }
    Widget::render(paragraph.scroll((modal.scroll, 0)), inner, buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Cmd/Ctrl` and `Opt/Alt` spellings folded together, modifiers sorted, so
    /// a palette hint and an F1 row can be compared as chords.
    fn canonical_chord(chord: &str) -> String {
        let spelled = chord
            .to_lowercase()
            .replace("cmd/ctrl", "cmd")
            .replace("ctrl/cmd", "cmd")
            .replace("opt/alt", "alt")
            .replace("alt/opt", "alt")
            .replace("\u{2191}", "up")
            .replace("\u{2193}", "down")
            .replace("\u{2190}", "left")
            .replace("\u{2192}", "right")
            .replace('↑', "up")
            .replace('↓', "down")
            .replace('←', "left")
            .replace('→', "right")
            .replace(" then ", " ");
        spelled
            .split_whitespace()
            .map(|step| {
                let mut parts: Vec<String> = step
                    .split('+')
                    .map(|p| match p {
                        "ctrl" | "super" | "control" => "cmd".to_string(),
                        "opt" | "option" => "alt".to_string(),
                        other => other.to_string(),
                    })
                    .collect();
                let key = parts.pop().unwrap_or_default();
                parts.sort();
                parts.dedup();
                parts.push(key);
                parts.join("+")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Expand a compact digit range such as `1..7` in a chord spelling into
    /// each individual chord so `Cmd/Ctrl+K Cmd/Ctrl+1..7` matches every fold
    /// level without duplicating rows.
    fn expand_digit_range(chord: &str) -> Vec<String> {
        let bytes = chord.as_bytes();
        for i in 0..bytes.len().saturating_sub(3) {
            if bytes[i].is_ascii_digit()
                && bytes[i + 1] == b'.'
                && bytes[i + 2] == b'.'
                && bytes[i + 3].is_ascii_digit()
            {
                let start = bytes[i] - b'0';
                let end = bytes[i + 3] - b'0';
                if start <= end {
                    return (start..=end)
                        .map(|d| format!("{}{d}{}", &chord[..i], &chord[i + 4..]))
                        .collect();
                }
            }
        }
        vec![chord.to_string()]
    }

    /// Every chord an F1 row's `keys` spell: `A / B` lists (where `B` borrows
    /// whatever of `A`'s modifiers and leading steps it leaves out) and digit
    /// ranges such as `1..7`.
    fn chords_of(keys: &str) -> Vec<String> {
        let mut alts = keys.split(" / ");
        let Some(base) = alts.next() else {
            return Vec::new();
        };
        let base_steps: Vec<&str> = base.split(' ').collect();
        let base_last = base_steps.last().copied().unwrap_or("");
        let base_mods = base_last.rfind('+').map_or("", |i| &base_last[..=i]);
        let mut out: Vec<String> = expand_digit_range(base)
            .into_iter()
            .map(|c| canonical_chord(&c))
            .collect();
        for alt in alts {
            let mut steps: Vec<String> = alt.split(' ').map(str::to_string).collect();
            if let Some(last) = steps.last_mut()
                && !last.contains('+')
            {
                *last = format!("{base_mods}{last}");
            }
            let lead = base_steps.len().saturating_sub(steps.len());
            let mut all: Vec<String> = base_steps[..lead].iter().map(|s| s.to_string()).collect();
            all.extend(steps);
            for expanded in expand_digit_range(&all.join(" ")) {
                out.push(canonical_chord(&expanded));
            }
        }
        out
    }

    /// Every default chord the command palette shows for a command is on the
    /// F1 shortcuts panel, so no binding is left for the user to discover by
    /// accident. Hints that are context rather than a chord ("S in diff") are
    /// matched by the row's own prose.
    #[test]
    fn every_palette_keybinding_hint_is_listed_in_the_shortcuts_panel() {
        let listed: std::collections::HashSet<String> = SHORTCUT_GROUPS
            .iter()
            .flat_map(|g| g.entries.iter())
            .flat_map(|e| chords_of(e.keys))
            .collect();
        let missing: Vec<String> = crate::widgets::command_palette::ALL_COMMANDS
            .iter()
            .map(|c| (c, c.keybinding_hint()))
            .filter(|(_, h)| !h.is_empty() && !h.contains(" in "))
            .filter(|(_, h)| !chords_of(h).iter().any(|c| listed.contains(c)))
            .map(|(c, h)| format!("{c:?}: {h}"))
            .collect();
        assert!(
            missing.is_empty(),
            "these palette key hints are not on the F1 panel (add a ShortcutEntry):\n  {}",
            missing.join("\n  ")
        );
    }

    #[test]
    fn a_long_description_wraps_inside_its_own_column() {
        let theme = crate::theme::Theme::default();
        let modal = ShortcutsModal::default();
        let rows = modal.wrapped_lines(theme, 60);
        let flat = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        // The description column of the entry above (wider key names push it
        // right, so it is not one constant).
        let mut indent = 0;
        let mut wrapped = 0;
        for (i, row) in rows.iter().enumerate() {
            let text = flat(row);
            assert!(text.chars().count() <= 60, "row {i} fits: {text:?}");
            // A continuation row is blank in the keys column.
            if row.spans.len() == 2 && !row.spans[0].content.trim().is_empty() {
                indent = row.spans[0].content.chars().count();
            } else if row.spans.len() == 2
                && row.spans[0].content.trim().is_empty()
                && row.spans[0].content.chars().count() > 4
                && i > 0
            {
                wrapped += 1;
                assert_eq!(row.spans[0].content.chars().count(), indent, "{text:?}");
            }
        }
        assert!(wrapped > 0, "some description is long enough to wrap");
        // Nothing is lost: every description's words survive in order.
        for group in SHORTCUT_GROUPS {
            for e in group.entries {
                let joined = rows.iter().map(flat).collect::<Vec<_>>().join("\n");
                let first = e.description.split(' ').next().unwrap();
                assert!(joined.contains(first), "{}", e.description);
            }
        }
    }

    #[test]
    fn a_narrow_modal_stacks_each_description_under_its_keys_without_cutting_any() {
        let theme = crate::theme::Theme::default();
        let modal = ShortcutsModal::default();
        let flat = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        for width in [20u16, 30, 38, 46] {
            let rows: Vec<String> = modal.wrapped_lines(theme, width).iter().map(flat).collect();
            for r in &rows {
                assert!(r.chars().count() <= usize::from(width), "w{width}: {r:?}");
            }
            // Every description survives whole: its words appear in order
            // across the rows that follow its keys.
            let words: String = rows
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            for group in SHORTCUT_GROUPS {
                for e in group.entries {
                    let want = e
                        .description
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    // Wrapping may split a very long word, so compare per word.
                    for w in e
                        .description
                        .split_whitespace()
                        .filter(|w| w.chars().count() < 12)
                    {
                        assert!(words.contains(w), "w{width}: {w:?} of {want:?} is cut");
                    }
                }
            }
        }
        // At 46 cells most entries stack: keys row, then the description row.
        let rows = modal.wrapped_lines(theme, 46);
        assert!(rows.iter().any(|r| flat(r).starts_with("    ")));
    }

    #[test]
    fn wrap_words_breaks_on_spaces_and_cuts_a_word_wider_than_the_row() {
        assert_eq!(wrap_words("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap_words("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap_words("", 5), [""]);
    }

    #[test]
    fn shortcut_groups_cover_every_pane_the_user_can_focus() {
        let titles: Vec<&str> = SHORTCUT_GROUPS.iter().map(|g| g.title).collect();
        for required in [
            "Global",
            "Explorer",
            "Editor: text",
            "Editor: line motion",
            "Editor: vim chords",
            "Terminal",
            "Search sidebar",
        ] {
            assert!(
                titles.contains(&required),
                "shortcuts panel is missing a section for {required}; new panes / chord layers must be discoverable here so the user does not have to grep the source for the binding"
            );
        }
    }

    #[test]
    fn no_group_is_empty_because_an_empty_section_is_just_chrome() {
        for group in SHORTCUT_GROUPS {
            assert!(
                !group.entries.is_empty(),
                "group '{}' has no entries; remove the group or fill it in",
                group.title
            );
        }
    }

    #[test]
    fn lines_contain_every_keys_label_so_the_user_can_find_any_binding_in_the_modal() {
        let modal = ShortcutsModal::default();
        let rendered = modal
            .lines(crate::theme::Theme::default())
            .into_iter()
            .flat_map(|l| l.spans.into_iter().map(|s| s.content.to_string()))
            .collect::<Vec<_>>()
            .join(" ");
        for group in SHORTCUT_GROUPS {
            for entry in group.entries {
                assert!(
                    rendered.contains(entry.keys),
                    "rendered modal is missing the keys label '{}' from group '{}'; the lines() builder must surface every entry so scrolling reaches everything",
                    entry.keys,
                    group.title
                );
            }
        }
    }

    #[test]
    fn scroll_down_is_clamped_so_the_view_cannot_overshoot_the_last_visible_line() {
        let mut modal = ShortcutsModal {
            scroll: 0,
            last_inner_height: 10,
            last_content_height: 25,
            last_rect: Rect::default(),
            ..Default::default()
        };
        modal.scroll_down(100);
        assert_eq!(
            modal.scroll, 15,
            "scroll must clamp at content_height - inner_height (25 - 10 = 15) so the last line stays visible at the bottom of the viewport"
        );
    }

    #[test]
    fn scroll_up_clamps_at_zero_so_the_view_cannot_undershoot_the_first_line() {
        let mut modal = ShortcutsModal {
            scroll: 5,
            last_inner_height: 10,
            last_content_height: 25,
            last_rect: Rect::default(),
            ..Default::default()
        };
        modal.scroll_up(100);
        assert_eq!(modal.scroll, 0);
    }

    #[test]
    fn explorer_new_folder_entry_documents_cmd_shift_n_not_cmd_shift_f() {
        let explorer = SHORTCUT_GROUPS
            .iter()
            .find(|g| g.title == "Explorer")
            .expect("Explorer group must be present in the shortcuts modal");
        let new_folder = explorer
            .entries
            .iter()
            .find(|e| e.description == "New folder in selected folder")
            .expect("Explorer group must list a 'New folder in selected folder' entry");
        assert_eq!(
            new_folder.keys, "Cmd/Ctrl+Shift+N",
            "New Folder lives on Cmd+Shift+N — Cmd+Shift+F now always jumps to the Search sidebar, so the modal must document the new chord"
        );
    }

    #[test]
    fn scroll_to_bottom_lands_exactly_at_max_scroll() {
        let mut modal = ShortcutsModal {
            scroll: 0,
            last_inner_height: 8,
            last_content_height: 30,
            last_rect: Rect::default(),
            ..Default::default()
        };
        modal.scroll_to_bottom();
        assert_eq!(modal.scroll, 22);
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in buf.area.top()..buf.area.bottom() {
            for x in buf.area.left()..buf.area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn scrolling_to_the_bottom_reveals_the_last_entry_even_when_lines_wrap() {
        // A width where the long descriptions (zoxide jump, re-root, etc.) wrap to
        // a second visual row but the short final entry still fits on one line.
        let area = Rect::new(0, 0, 90, 24);
        let mut buf = Buffer::empty(area);
        let mut modal = ShortcutsModal::default();
        // First render populates last_content_height / last_inner_height.
        render_shortcuts_modal(&mut modal, area, &mut buf, crate::theme::Theme::default());
        modal.scroll_to_bottom();
        let mut buf = Buffer::empty(area);
        render_shortcuts_modal(&mut modal, area, &mut buf, crate::theme::Theme::default());
        let last_entry = SHORTCUT_GROUPS
            .last()
            .and_then(|g| g.entries.last())
            .expect("there must be a final shortcut entry");
        // The description may wrap across rows, so its full text is not a
        // contiguous substring of the buffer. Word wrap never splits a word, so
        // the final word is a reliable "did we reach the bottom" marker.
        let last_word = last_entry
            .description
            .split_whitespace()
            .next_back()
            .expect("final entry description must not be empty");
        let text = buffer_text(&buf);
        assert!(
            text.contains(last_word),
            "after scroll_to_bottom the final entry '{}' must be visible; wrapped rows are not counted in the scroll ceiling so the bottom of the list is unreachable\n--- rendered ---\n{text}",
            last_entry.description
        );
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn flat(m: &ShortcutsModal, w: u16) -> String {
        m.wrapped_lines(crate::theme::Theme::default(), w)
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every word must occur (keys, description or group title, any case);
    /// groups with no match disappear; no match says so.
    #[test]
    fn the_filter_keeps_matching_entries_and_drops_empty_groups() {
        let mut m = ShortcutsModal::default();
        let all = m.match_count();
        assert!(all > 20);
        m.set_filter("TERMINAL".into());
        let some = m.match_count();
        assert!(0 < some && some < all);
        let text = flat(&m, 100);
        assert!(text.to_lowercase().contains("terminal"));
        let groups = text
            .lines()
            .filter(|l| l.chars().all(|c| c == '─') && !l.is_empty())
            .count();
        assert!(groups < SHORTCUT_GROUPS.len(), "empty groups are dropped");
        m.set_filter("terminal zzzzqqq".into());
        assert_eq!(m.match_count(), 0);
        assert!(flat(&m, 100).contains("No shortcuts match"));
        m.set_filter(String::new());
        assert_eq!(m.match_count(), all);
    }

    #[test]
    fn spoken_row_respects_active_filter() {
        let mut m = ShortcutsModal::default();
        m.set_filter("TERMINAL".into());
        let spoken = m.spoken_row().expect("a matching terminal shortcut exists");
        assert!(
            spoken.to_lowercase().contains("terminal"),
            "spoken_row must read a filtered match, got {spoken:?}"
        );
        m.set_filter("terminal zzzzqqq".into());
        assert_eq!(
            m.spoken_row(),
            None,
            "spoken_row returns None when no shortcuts match"
        );
    }

    #[test]
    fn long_filter_title_clamps_inside_framed_overlay_border() {
        let mut m = ShortcutsModal {
            editing: true,
            ..Default::default()
        };
        m.set_filter("x".repeat(120));
        let area = Rect::new(0, 0, 50, 16);
        let mut buf = Buffer::empty(area);
        render_shortcuts_modal(&mut m, area, &mut buf, crate::theme::Theme::BLACK);
        let r = m.last_rect;
        assert_ne!(
            buf[(r.x + r.width - 1, r.y)].symbol(),
            "x",
            "title must not overwrite the right corner border"
        );
        if r.x + r.width < area.width {
            assert_eq!(
                buf[(r.x + r.width, r.y)].symbol(),
                " ",
                "title must not spill outside the modal rect"
            );
        }
    }
}

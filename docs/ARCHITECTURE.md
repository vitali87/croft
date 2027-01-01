# croft architecture

Notes for maintainers and developers. For what croft does and how to use it, see the [README](../README.md); for the keyboard surface see [KEYBINDINGS.md](KEYBINDINGS.md).

croft is built on [ratatui](https://ratatui.rs/) + [crossterm](https://github.com/crossterm-rs/crossterm), with [portable-pty](https://docs.rs/portable-pty/) for the embedded shell, [alacritty_terminal](https://docs.rs/alacritty_terminal/) for terminal-state parsing, [tree-sitter](https://tree-sitter.github.io/tree-sitter/) for incremental syntax highlighting, and an inline-image protocol (iTerm2 OSC 1337, the Kitty graphics protocol on Ghostty / kitty, or DEC sixel on terminals whose DA1 reply advertises it) for image / PDF previews.

Spreadsheets are editable, not just previewed. CSV and TSV grids get a cell cursor and an in-grid editor over `SheetData`, structure ops, and a save path that serialises with the source delimiter; `sheet.rs` holds the model, the app the keys, and the editor the paint plus the frame-truth grid layout for mouse hit-tests. Workbooks are read and written by the program of the `spreadsheets` extension (#3095, see spreadsheet_tables/workbook.rs), which gets the edited cells by their place in its tables.

## How the embedded terminal works

`portable_pty::native_pty_system().openpty(...)` allocates a pseudoterminal and `spawn_command(...)` runs `$SHELL` on the slave side. A background thread reads the master fd and feeds the bytes to an `alacritty_terminal` `Processor::<StdSyncHandler>`, which applies them to an `alacritty_terminal` `Term` that maintains the screen cell grid in memory. The render path walks `term.grid()[point]` for every cell in the pane and emits styled cells to the ratatui buffer with proper foreground / background / bold / italic / underline / reverse styles.

The UI waits for terminal input, collaboration and local IPC sockets, and notifications from PTY readers and background workers. It shortens the wait for a pending terminal redraw or software cursor blink. A 64 ms fallback services timers and workers that still rely on periodic checks.

Resizes call `master.resize(...)` and `term.resize(...)` so programs like `htop`, `vim`, or your shell prompt redraw to fit the pane. Keystrokes from `crossterm`'s `Event::Key` are translated back to the byte sequences real terminals send (arrow keys to `\x1b[A`, `Ctrl+letter` to `0x01..0x1a`, `Alt+x` to `\x1b<x>`) and written to the master writer.

## Project layout

```
src/                     root `croft-software` binary crate (app, cli, remote, cloud, launch/install glue)
├── main.rs              entry point + module declarations
├── cli.rs               clap CLI: open path, setup-terminal / setup-iterm2 / setup-cross / remote / view / keys subcommands: what every part shares (the clap root, `Cli`); the command line's own code is in the files in `cli/` below, while a subcommand that drives a feature (remote, attach, record, view, ...) calls into that feature's module
├── cli/                 the command line's feature files, beside cli.rs; each file's `//!` doc says what it holds
│   ├── commands.rs       every subcommand and its flags, as clap parses them
│   ├── cross.rs          `croft setup-cross`: the cross-build's targets, and installing zig, cargo-zigbuild and the targets
│   ├── git_editor.rs     `croft edit` as git's editor: the user's own sequence editor, and git's own editor when no croft is there
│   ├── hook.rs           `croft hook`: Claude Code's edit hook itself, and installing or removing it
│   ├── keys.rs           `croft keys`: printing each key and mouse event as croft receives it
│   ├── launcher_install.rs `croft install-launcher`: the macOS Croft.app that opens croft in a new Ghostty window
│   ├── links.rs          `croft open-link` and `croft install-link-handler`: following a link into a session, and handling the links
│   ├── pair_provider.rs  `croft pair`'s provider flags: `--base-url` alone means ollama, which defaults to its local port
│   ├── plot.rs           `croft plot` draws inline, text and interactive charts or exports a PNG from stdin
│   ├── run.rs            running what was parsed: each subcommand handed to its code, or the workspace opened
│   ├── terminal_setup.rs `croft setup-terminal`, `setup-iterm2` and `setup-ghostty`: setting up macOS terminals and Linux Ghostty for croft
│   ├── tests.rs          the command line's own tests
│   ├── extension.rs      `croft extension bundle` and `install`: an extension as one file, for a machine with no network
│   ├── theme_import.rs   `croft theme-import`: converting a VS Code theme from a file or the marketplace, and installing it
│   ├── typos.rs          a misspelled subcommand clap took as a folder, turned into an error that names the one meant
│   ├── version.rs        the plain version `--version` prints, and the provenance line `--build-info` prints
│   ├── vscode_import.rs  `croft import-vscode`: converting a VS Code profile, and the report of what came across
│   ├── workspace.rs      the `PATH` and `--open-file` arguments: the workspace root and the file to open, including `file:line[:col]` locations. A relative `--open-file` starts in the primary folder
├── build_commit.rs      the git commit this croft was built from
├── devcontainer.rs      build, install and attach to development containers, including user selection and lifecycle hooks
├── devcontainer/
│   └── config.rs        transfer the allowed settings on attach and preserve edits in the container
├── host_colors.rs       giving the host terminal its own colours back, on exit and when a `croft remote` connection drops
├── install_session.rs   streams install-progress events while a remote host builds / installs the croft binary, failing the connect when its thread crashes
├── launcher.rs           macOS `croft install-launcher`: builds a clickable Croft.app via `osacompile` (an AppleScript applet, so double-clicked documents arrive as `odoc` events), brands the plist with PlistBuddy, then ad-hoc `codesign` and `lsregister`
├── module_cycles.rs     a test that lists the module cycles left in each crate and fails on a new one (docs/EXTENSIONS.md, phase 1)
├── release_notes.rs      hand-curated "IN THIS RELEASE" highlights on the welcome panel; the text is DATA, one file per version in `src/release_notes/<version>.md`, or the pending fragments in `src/release_notes/unreleased/` for a build past its release (headed "IN THIS BUILD"), baked in by `build.rs` through `release_notes/select.rs` — no git log, no network, and a build with neither is a build error
├── remote.rs             remote (SSH) sessions, the ssh-pane re-root offer and installs: what every part shares (the `SshControl` connection, the config re-push's state, `shell_quote`); each feature lives in a file in `remote/` below
├── remote/               remote's feature files, beside remote.rs; each file's `//!` doc says what it holds
│   ├── bulk.rs           bulk lane for background installs: dedicated BatchMode SSH connection when key auth works (throttled shared mux otherwise) so update bytes never queue ahead of live-session keystrokes
│   ├── clipboard.rs      the relay's clipboard requests: pasting from and copying to this machine's clipboard
│   ├── config_push.rs    pushing the user's config to the remote; `croft sync-config` and its diff
│   ├── config_repush.rs  re-pushing changed config during a session over the bulk lane
│   ├── control.rs        the SSH control master: starting or adopting it, commands over its socket, and closing one an install could not use (#2610)
│   ├── cross_build.rs    building a static croft for the remote here: toolchain probes, the build, shipping it
│   ├── extension_push.rs sending the extensions croft added here to the remote, once each, as bundles its own croft checks and installs (#3095)
│   ├── forward.rs        the relay's open and forward requests: links in the local browser, forwarded ports
│   ├── install.rs        whether the remote needs croft, the release binary, the remote build, swapping the binary in
│   ├── install_stream.rs the install the connect dialog runs, its output streamed and logged; the background install
│   ├── launch_command.rs the command line that starts croft on the remote, and the sockets it names
│   ├── offer.rs          the ssh-pane offer: a pane's host and folder, whether to offer, hosts whose install failed
│   ├── offer_tests.rs    the ssh-pane offer's tests
│   ├── pull.rs           the relay's pull request: copying remote files to this machine
│   ├── relay.rs          the drop relay's pump: reading, claiming and answering a remote croft's requests
│   ├── session.rs        launching a remote croft session, its outcome, and reconnecting after a drop
│   ├── source.rs         the source stamp, and syncing the source to the remote by allow-list
│   ├── ssh.rs            how croft starts ssh: one builder, each kind named once (a client through the connection, in the background, a request to its master, the three ways a connection opens), and rsync's `-e` line
│   ├── tests.rs          remote.rs's own tests
├── remote_connect.rs    interactive SSH connect flow (host + password prompt phases) behind the connect dialog
├── scrubber.rs           moving through a branch's history, the cursor behind "Source Control: Scrub History"; the working tree is a `Position::Working` in the cursor, so leaving restores the live buffer exactly
├── session_cli.rs        local session persistence: `croft attach` / `croft ls` run croft under the session host so terminals/LSP/DAP survive closing the window; legacy dtach sessions keep reattaching, and `ls` lists only session sockets, never the relay, hook or pane-host sockets beside them
├── update_check.rs       release-availability check plus staged upgrade: once a day it asks GitHub's latest-release endpoint off-thread, keeps the release's date and this machine's download size from the same answer, and offers Update / Skip / Later, staging into `~/.cache/croft/staged` so the binary on PATH is untouched until Relaunch; never automatic
├── marketplace.rs        fetching a theme from a marketplace: resolves an id or URL to an `ExtensionId`, downloads the `.vsix` and lifts one member out; nothing is installed or executed
└── app/                 event loop, three-pane layout + activity bar, key dispatch, status bar, mouse, clipboard, splitters, preview overlays, Customize Layout (compute_chrome_layout / panel_band_rect pure geometry, secondary side bar, Zen Mode)
    ├── mod.rs           the `App` struct and the state types it holds, `App::new`, start-up (`run`) and the main loop, focus and pane helpers; each feature lives in its own file below
    ├── agents_collab.rs coding agents in panes, agent and worktree lanes, approving agent edits, the AI navigator, and multiplayer sessions: relay, presence and peer carets
    ├── bottom_panel.rs  the bottom panel and its tab strip, the OUTPUT picker, PROBLEMS and the diagnostics store, the whole-project check, build matchers, and the PORTS panel
    ├── click.rs         double / triple click detection
    ├── code_scanning.rs SARIF results viewer (list, open, preview, baselines, export, fixes and step marks), GitHub code scanning (pick, download, follow branch, dismiss) and SARIF logs shown as problems
    ├── codeql.rs        the CodeQL side bar: databases, query history and logs, running queries, suites and packs, result viewers, AST and CFG, the model editor, the run queue, variant analysis, and downloading and updating the CLI: what every part shares (the run mode, the results its worker threads send back, the database sources and the variant analysis poll intervals); each feature is in a file in `codeql/` below
    ├── codeql/          the CodeQL side bar's feature files, beside codeql.rs; each file's `//!` doc says what it holds
    │   ├── cli_install.rs      the CodeQL CLI: which `codeql` runs, its version, downloading it and checking for updates
    │   ├── contextual.rs       contextual queries: View AST and View CFG
    │   ├── database_sources.rs adding a database from a folder, an archive, a URL or GitHub, and its source to the workspace
    │   ├── databases.rs        the database list: removing, renaming, sorting, upgrading, deleting unused copies, and where databases are kept
    │   ├── history.rs          the query history: its entries, their queries, logs and results folders
    │   ├── logs.rs             a run's evaluator and query logs, the log viewer, and Compare Performance
    │   ├── model_editor.rs     the model editor: endpoints, their models, and the model pack
    │   ├── packs.rs            suites and packs: installing, downloading and running them
    │   ├── queries.rs          the workspace's queries: finding and creating them, Quick Query, query help
    │   ├── queue.rs            the run queue: many queries in turn, or one query on several databases
    │   ├── results.rs          a run's results: result sets, the alert and raw views, Compare Results, Export Results
    │   ├── run.rs              running a query, quick evaluation and Debug Query, cancelling and recording a run
    │   ├── side_bar.rs         the side bar itself: availability, its keys and what each row does
    │   ├── test_runs.rs        CodeQL: Run Tests through the Testing view, and Accept Test Output
    │   ├── variant_repos.rs    variant analysis targets: the controller, lists, repositories, owners and Code Search
    │   ├── variant_runs.rs     variant analysis runs: submitting, following, fetching and exporting results
    ├── commands.rs      `run_command`, the Command Palette, the Extensions view, extension commands (MCP tools, viewers) and Show Memory Usage
    ├── completion.rs    the completion popup, auto-imports, snippets, signature help, ghost-text suggestions and Emmet
    ├── cursor_blink.rs  caret blink timing
    ├── debugger.rs      Run and Debug: launch configs and Add Configuration, compounds and preLaunchTask waits, adapters, debug builds, attach pickers, the paused view, watches, the console, stepping, every kind of breakpoint, Debug Test and inline values: what every part shares (a launch parked behind its `preLaunchTask` and how it waits, what became of a compound member, whether a launch replaces the running set or joins it, what runs once a launch's `${input:...}` questions are answered, and the js-debug teardown grace); each feature is in a file in `debugger/` below
    ├── debugger/        the Run and Debug feature files, beside debugger.rs; each file's `//!` doc says what it holds
    │   ├── active_file.rs      running and debugging the active file, the adapter picked by its kind, Python Run and F5 in the owning workspace folder
    │   ├── adapters.rs         finding lldb-dap, telling a runnable binary, and installing delve
    │   ├── attach.rs           the attach process pickers and attaching to the chosen process
    │   ├── breakpoint_list.rs  the BREAKPOINTS list, its checkable exception filters and the controls for line breakpoints (#975)
    │   ├── breakpoints.rs      line, conditional, hit-count, function and data breakpoints, logpoints, exceptions
    │   ├── builds.rs           debug builds: `cargo`, C/C++ and single Rust files, then lldb-dap on the binary
    │   ├── compounds.rs        compounds, preLaunchTask waits and postDebugTask in their own folders, and switching sessions
    │   ├── configs.rs          Add Configuration and the Select and Start Debugging picker
    │   ├── console.rs          the debug console, its REPL and OUTPUT mirror, and hover-to-evaluate
    │   ├── controls.rs         continue, pause, stepping, Step Into Target, Run to Cursor, restart and stop
    │   ├── debug_test.rs       Debug Test: the test at the caret or by name, its build, launch and failure breakpoint
    │   ├── events.rs           the sessions' events, including stops, output, terminal requests from any compound member and endings
    │   ├── inline_values.rs    inline values beside the paused lines
    │   ├── launch.rs           F5 and Run Without Debugging share saving, resolving configurations, spawning and installing
    │   ├── python.rs           which Python a debugged program runs under, and the note on an old one
    │   ├── view.rs             the view: its keys, button, paused-state tree, clicks, row menu and errors
    │   ├── watches.rs          watch expressions: adding, removing and evaluating them
    ├── diff_edit.rs     maps the editable right column of a working-tree or file comparison to a shared text tab for typing, undo, save and conflict detection
    ├── diff_merge.rs    diff editor upkeep and navigation, merge conflicts and the three-way merge editor, the history scrubber, local history and the who-wrote-this lens
    ├── editor_input.rs  editor keys, vim mode, macros, multi-cursor movement, word edits and line commands, typing toggles, copy, cut and paste routing and the clipboard, and reading dropped file paths out of a paste
    ├── vim_ops.rs       applying Vim objects, marks, registers, block selections, jumps, scrolling and Ex commands
    ├── vim_repeat.rs    repeat the last completed Vim change with bounded Insert text and one undo step
    ├── vim_marks.rs     keep Vim marks and the last Visual selection on the lines they name through edits, undo and Save As
    ├── editor_layout.rs the tree of editor groups: splitting, moving focus between and collapsing them, and each group's rectangle; the focused group's tabs live in `App::editor`
    ├── editor_tabs.rs   tabs and editor groups, tab menus and pickers, Go Back/Forward, bookmarks, shared split buffers, symbol tabs, and moving or copying an editor into a new window
    ├── explorer.rs      the file tree (keys, type-to-jump, preview and pin gestures, context actions for paths, search, terminals and side editors, cut, copy and paste, rename and move with server fixes, delete, drag targets), Explorer sections, workspace folders and .code-workspace files, re-rooting, file watching and outside changes, zoxide jump
│   ├── explorer_undo.rs the last 50 Explorer file operations, undo and redo checks, multi-item confirmation and restoring the exact Trash entry
    ├── ext_tables.rs   files an extension's program shows as tables, documents or trees, or checks for problems (#3095): its requests as jobs, one per tab, their answers put in the grid, the document view, the tree view or PROBLEMS, the cells edited in a table saved, and the files of a tree's nodes written out
    ├── frame.rs         drawing each frame (`render`), the status-bar text, caret visibility and the screen-reader descriptions
    ├── fs_watch.rs      filesystem watch + poll fallback feeding tree / editor / terminal refresh. The poll stats the file behind EVERY open tab, not just the focused one: a boundary dir carries no watch at all (see the storm rules — never root a stream at or above `target/`, `node_modules/`, `.git/`) and an in-place write does not move its parent dir's mtime, so for a file sitting directly in one this stat is the only thing that can notice a change; cost is one stat per open tab per (adaptively backed-off) tick
    ├── git_worker.rs    off-thread git status / changes worker
    ├── host_integration.rs the host terminal: escape sequences, restoring it on exit or panic, the panic log, the unsupported-terminal notice, the `croft view` and `edit --wait` socket and rebase-todo editing, self-update and relaunch, and the update card
    ├── hover.rs         LSP hover dwell timing
    ├── inline_images.rs pictures in the terminal: support detection, the background chrome bake, sending and clearing each picture every frame (the activity-bar icons included; every picture goes out through `write_inline_images`, which hides the caret around it: one at a time through `write_inline_image`, or the activity bar's icons together in one guard), the editor, terminal and Markdown overlays, and the minimap
    ├── key_input.rs     `handle_key` and `handle_key_inner`, Cmd+K chords, every `is_*_key` predicate, the key and mouse contexts for user keymaps, voice input and the on-screen keyboard
    ├── language_servers.rs language servers: sync, messages and progress, decorations, go-to and peek, hierarchies, rename, code actions, formatting, linked editing, smart select, highlights, symbol pickers, code lens, outline, breadcrumbs, sticky scroll, restart: the types and constants its parts share (what an on-type formatting reply means, what a crumb stands for, the outline's key and its parse channel, a place Peek References shows, the shell server and its missing-tool notices, CodeLens's settle time, sticky scroll's row cap, the inline-outline size cap, the restart notice during an update build, and the hover's divider and empty-caret message); each feature is in a file in `language_servers/` below
    ├── language_servers/ the language server feature files, beside language_servers.rs; each file's `//!` doc says what it holds
    │   ├── breadcrumbs.rs       breadcrumbs with absolute paths outside the workspace, their pickers, and the sticky-scroll headers
    │   ├── capabilities.rs      the active file's language and which features its server supports
    │   ├── code_actions.rs      Quick Fix, Source Action and Organize Imports, including resolution before a follow-up command
    │   ├── code_lens.rs         CodeLens: requesting, landing, running and toggling lenses
    │   ├── decorations.rs       document links, folding ranges, colors and Change Color Presentation
    │   ├── format.rs            Format Document and Selection, Prettier, and format-on-save
    │   ├── go_to_symbol.rs      Go to Symbol in Editor: the picker, its keys, mouse and drawing
    │   ├── hierarchy.rs         call and type hierarchies: the requests and the picker of answers
    │   ├── hover_text.rs        the hover's text: diagnostics first, then the server's answer
    │   ├── inlay_hints.rs       inlay hints: their replies, refresh, requests and the toggle
    │   ├── messages.rs          server progress, messages, queued questions, workspace edits and show-document requests
    │   ├── navigation.rs        Go to Definition and its kin: requests, jumps and the multi-location picker
    │   ├── outline.rs           the OUTLINE: syntax and server symbols, and the secondary side bar
    │   ├── peek.rs              Peek Definition and Peek References: the popup, its excerpt and stepping
    │   ├── rename.rs            Rename Symbol: preselecting the identifier, prepare-rename and landing the reply
    │   ├── rust_analyzer.rs     rust-analyzer's `Rust:` commands: sending them and acting on the answers
    │   ├── selection.rs         Expand and Shrink Selection, and occurrence highlights
    │   ├── semantic.rs          semantic tokens, their refresh, and the background syntax pass landing
    │   ├── server_edits.rs      workspace/applyEdit and code actions: validate ordered text edits and file operations, confirm destructive changes and report the outcome
    │   ├── source_save.rs       per-language source actions on save, run in sequence on the saving tab before formatting
    │   ├── sync.rs              keeping servers in step with the open files, their diagnostics, and restarts
    │   ├── typing.rs            on-type formatting, linked editing, parameter-hint triggers and snippet items
    │   ├── workspace_edits.rs   preflighting workspace edits, applying them to buffers and disk, and coordinating multi-file undo and redo across splits
    │   ├── workspace_symbols.rs Go to Symbol in Workspace: the debounced query, replies and the picker
    ├── memory_report.rs Developer: Show Memory Usage: the per-subsystem figures laid out as Markdown, opened as a rendered preview so typing can't edit it
    ├── menus.rs         right-click and dropdown menus: shortcut hints, ContextMenu methods, geometry, keys, drawing, `dispatch_menu_action`, and the status-bar click menus
    ├── mouse_input.rs   all mouse handling (`handle_mouse_inner`), Explorer click and double-click focus, hover popups and tooltips, and closing stale popups on a click
    ├── nav.rs           editor back / forward navigation history
    ├── overlay.rs       inline-image overlay state + clear-on-hide latches (iTerm2 cell eviction; the Kitty path adds a delete-all on the same clear frames)
    ├── perf_hud.rs      performance HUD (Developer: Toggle Performance HUD)
    ├── popups.rs        every pop-up drawn over the middle of the screen, in one list, and whether pictures are held back while one is open; and, from what each frame drew, which pictures any other pop-up landed on
    ├── project_check.rs decides which project tools to run, executes each checker, and combines diagnostics and per-tool outcomes
    ├── prompts.rs       the input popup and the list picker (opening, keys, clicks, drawing), `submit_input_prompt` and `confirm_list_picker`, and caret movement, selection and replacement in the small inline prompt
    ├── remote_sessions.rs SSH connect and install, the ssh-pane offer, handing off to a remote croft, Remote Explorer keys, config sync, drop relay and scp uploads, port forwarding, and opening URLs on the local machine
    ├── review.rs        pull-request review tabs (fetching with gh, viewed marks, checks, per-file diffs, worktree checkout) and the comment boxes in the editor: review threads, navigator notes and sticky notes
    ├── right_click.rs   what a right-click lands on (`right_click_target`), what the keys are on for Show Context Menu (`show_context_menu`), and the menu each of those things opens (`open_context_menu`)
    ├── runners.rs       the Testing view, Tasks (Run Task, the build task, task inputs, problem matchers), runnable Markdown blocks, notebooks and kernels, Fleet, Live Run and .http requests
    ├── saved_marks.rs   per-workspace bookmark, breakpoint and watch persistence, idle writes and workspace changes (#1049)
    ├── task_chains.rs   prepare task commands from one editor snapshot, run dependencies in named panes and release waiting builds or debug launches on success
    ├── save_restore.rs  saving (save all, auto save, format on save, sudo save, encoding loss, explicit confirmation for protected files), unsaved prompts, hot exit, session save and restore, Revert, New Untitled, Save As and the launch file
    ├── scm.rs           Source Control: the panel and its keys, background git and its log, commits, push, pull and sync, stash, branches and pickers, hunks, mapping selected diff lines to Git, permalinks, the commit graph, its dialogs, change gutters and inline blame
    ├── screencast.rs    Screencast Mode (Ctrl+Shift+F8): the keys pressed, the command each ran and the cell a click hit, drawn over the frame for a recording
    ├── search.rs        the Search view and Replace All, Search Editor tabs, the find/replace bar (including patch gutters, diffs and logs), Quick Open, and Switch Header/Source
    ├── search_refresh.rs keeps the Search view's list true once its run has ended: files that change after it, in an open tab or on disk, are searched again on their own (`crate::search::FileSearch`) and their hits replaced (#3305)
    ├── settings.rs      the Settings editor and hub, live and per-language settings, watching config files, snippets, file associations and encodings, the Keyboard Shortcuts editor and the F1 overlay, the theme picker and profiles
    ├── shortcut_capture.rs    Keyboard Shortcuts recording, conflict preview, confirmation and reset
    ├── sidebar_dwell.rs side bar auto-hide's grace delay: how long focus must stay away before the side bar collapses
    ├── terminal_panes.rs terminal panes: split, layout, collapse, maximize and rail, reorder, profiles, rename, notes, close and undo, saving and restoring the panel, redraw tracking, recordings, bells and exits, labels and pane buttons
    ├── terminal_tools.rs typing into terminals (key encoding, broadcast, paste confirm, redaction, timestamps), find, quick select, copy mode, command history and decorations, CAPTURES, links and inline suggestions
    ├── tick.rs          the main loop's background pass: every poll and drain, in a fixed order of named steps, before anything is drawn, and whether the screen needs drawing; a test calls it to run one real pass
    ├── viewers.rs       viewer controls, including spreadsheet edits, undo and redo shortcuts and consent resets, the CSV grid and that of an extension's tables, an extension's trees, PDF, hex, rendered logs, and the Markdown preview with its scroll sync
    ├── wanted_viewers.rs files only an extension's program can show, such as SQLite databases (#3095): asks it as such a file is opened, the tab showing the bytes until it answers, and offers the extension once to someone who does not have it
    ├── welcome.rs       welcome-screen state: the "IN THIS RELEASE" highlights, read synchronously from `release_notes::release_notes()` (no thread, no network)
    ├── welcome_screen.rs the welcome page (logo picture and its bake, wordmark, Start list, release-note card, Loch layout) and the guided tour
    ├── web_preview.rs   PORTS and browser views on the session host. Each scratch tab owns its navigation state, input, geometry and optional renderer. The active views follow complete socket snapshots and keep their identity across editor group moves.
    ├── web_preview/
    │   ├── documents.rs   binds a trusted document to its source tab, builds its contents off the UI thread and drops stale results
    │   ├── documents/     sheet charts, JSON explorer, image comparisons, notebook outputs, local assets, Markdown, diagram controls, email, OpenAPI and user-installed browser libraries
    │   ├── dialogs.rs   page prompts and enabled menu choices, answered once by request id
    │   ├── doctor.rs    check terminal support in the app and verify HTML and chart pixels in a one-shot TGK session
    │   ├── storybook.rs  fetch a bounded loopback story index and build component URLs from a chosen story ID
    │   ├── tools.rs     per-tab, bounded console history and explicit PNG snapshots
    │   ├── inspector.js DOM picker and Resource Timing panel run inside the page on F12
    │   └── transport.rs on-demand tg serve processes, bounded JSON lines, PNG validation, frame credit and independent shutdown
    ├── workbench.rs     screen layout and Customize Layout, the activity bar and its badges, the Manage menu, side-bar auto-hide, splitter drags and screencast mode
    ├── workspace_load.rs preparing root changes, new folders and restores on a bounded worker, keeping the current workspace live until the newest listing arrives or Escape cancels it (#3121)
    └── tests/           whole-app tests, one file per area; `mod.rs` holds the helpers more than one file uses. `golden.rs` draws whole screens the way the main loop does and compares every cell, colour and the caret with the snapshots in `golden/` (`CROFT_BLESS=1` rewrites them; its module doc lists what it pins and masks)
crates/                  workspace library crates (parallel Layer 0 -> Layer 1 -> Layer 2 -> root binary)
├── croft-software-app/      croft in a window of its own on macOS and Linux (docs/APP.md, #3303): a terminal for one program, which runs croft in a pty and draws what it writes; not on crates.io, and used by no other crate
│   ├── assets/          the icon font, the app's icon, `Info.plist` and the desktop entry
│   ├── examples/croft-app.rs    its `main`: an example, because `cargo install --git` refuses a repository in which two packages have programs
│   └── src/
│       ├── boxes.rs             lines and blocks drawn to the cell's own pixels
│       ├── draw.rs              the screen in pixels, a changed row at a time
│       ├── keys.rs              keys and the pointer as the bytes croft reads
│       ├── lib.rs               the window and its events
│       ├── palette.rs           the colours before croft sets its own
│       ├── pictures.rs          the pictures croft shows (the kitty graphics protocol)
│       ├── session.rs           croft in its pty, and the screen it writes
│       ├── settings.rs          `window.toml`: font and size
│       ├── start.rs             which croft to run, where, and through the login shell when started from a desktop
│       └── stream.rs            what croft writes, cut into text, pictures and whole frames
├── croft-software-ts-pack/  compressed tree-sitter grammar blobs and cold-pager (Layer 0, builds in parallel with core)
│   ├── build.rs         compresses the 23 tree-sitter grammars into zstd blobs at build time
│   └── src/
│       ├── cold_pager.rs        anonymous-file pager that backs rarely-touched grammar tables
│       └── ts_pack.rs           lazy on-demand inflation of compressed tree-sitter grammar tables
├── croft-software-core/     foundational primitives, process runner, git backend, session host, and CRDT collab (Layer 0)
│   └── src/
│       ├── command_history.rs    durable cross-session shell command history as JSONL under `~/.config/croft/command_history.jsonl` (cwd / exit / duration), read off OSC 133 marks with no shell hooks; Ctrl+Shift+H opens the search popup; `human_duration` is how a command's duration is written everywhere
│       ├── command_registry.rs   every built-in command: the `Command` enum, its palette order, titles, shortcut hints, `keybindings.json` ids and search words, and how a hint is spelled on each platform; the palette, menus and keybindings read it here
│       ├── diff.rs               the line diff under every diff croft shows: which lines of two texts pair up as equal, removed, added or replaced, within a time budget (`DIFF_DEADLINE`, #1152), and which characters of a replaced line changed; the diff tab (`widgets/diff.rs`), the editor's gutter, the merge editor, SARIF fixes and fleet build on it
│       ├── ext_proto.rs          what croft and an extension's program say to each other (#3095): the JSON-RPC messages as types, and `serve`, a Rust program's whole `main`
│       ├── file_index.rs        Quick Open's file index: every file under the workspace roots, walked in parallel under the ignore rules, with dependency caches, build output, VCS stores and macOS's protected folders left out (`is_noise_dir`); new files join it ahead of the rebuild they start, by a walk kept to the folders on the way to them (`index_with_files`, #3304); Quick Open, the file watcher, CodeQL and test discovery build on it, and the picker that draws it is `widgets/file_finder.rs`
│       ├── git.rs                git for the status line, the Source Control panel and the Explorer, one `GitWorker` per workspace root: the runner every part shares (`run_git`, `git_raw`, `repo_toplevel` and the mutation wrappers that never prompt and leave the terminal alone); each feature lives in a file in `git/` below
│       ├── git/                  git's feature files, beside git.rs; each file's `//!` doc says what it holds
│       │   ├── blame.rs          which commit last changed each line of a file
│       │   ├── branches.rs       the default branch; list, switch, track, create, rename, delete, merge and rebase branches
│       │   ├── changes.rs        changed files from `git status --porcelain`: kind, section and badge; Explorer decorations; line counts
│       │   ├── command.rs        how croft starts git: one builder that names what each call asks of git (no optional locks, never prompt, not an inherited repository)
│       │   ├── commits.rs        commit and amend with their refusals, undo the last commit, the commit graph's cherry-pick, revert, checkout, tag and reset
│       │   ├── contents.rs       a file at HEAD, a commit or an index stage; a conflict re-merged in diff3 style; a path's clean/smudge filter
│       │   ├── diffs.rs          staged diffs; against a branch, its merge base or the previous commit; submodule diffs
│       │   ├── history.rs        a file's history across renames, the commit graph and its lane layout (`layout_graph`, pure, run on the fetch thread), a branch's commits, a commit's files, diffs, message and card
│       │   ├── messages.rs       one-line summaries of git's output: results, conflicts, errors and refusals
│       │   ├── operations.rs     a merge, rebase, cherry-pick, revert or bisect in progress; continuing, skipping or aborting it
│       │   ├── patches.rs        applying a hunk or line patch to the index or working tree, CRLF endings kept
│       │   ├── remotes.rs        pull, push with optional annotated tags, publish, fetch and clone; add and remove remotes; a file's web link
│       │   ├── signing.rs        let a signing worker use GPG_TTY while the private terminal yields to pinentry
│       │   ├── staging.rs        stage, unstage, remove and discard paths, one or all
│       │   ├── stash.rs          stash, list, show, apply, pop and drop stashes
│       │   ├── state_watch.rs    noticing git used outside croft: stamps on the few files in git's own folder a commit, checkout, staging, fetch or push writes
│       │   ├── status.rs         the status snapshot: branch, ahead/behind, changes, ignored paths, the prepared commit message, repositories one folder down
│       │   ├── tags.rs           list, create, delete and push tags, here and on a remote
│       │   ├── tests.rs          git.rs's own tests
│       │   ├── worker.rs         the background git worker: requests, coalescing and answers
│       │   ├── worktrees.rs      lanes and pull-request checkouts in worktrees of their own, and when one is kept
│       ├── magic.rs              content-based format detection: a magic-byte signature table (images, PDF, zip family, gzip, xz, bzip2, zstd, tar, SQLite) used as the SECOND routing hint in `Editor::open` — extension first, sniffing decides when it gave no answer or lied
│       ├── glob_list.rs          comma-separated glob lists as VS Code settings and the Search include/exclude boxes write them (`*.{ts,tsx}, docs/**` is two entries, since commas inside braces are alternates); a leaf, so quickfix's rg seeding reads them without the Search widget
│       ├── gradient.rs          shared orange→green corner gradient: the welcome activity box border and the Black-theme focused-pane border
│       ├── asciicast.rs          writing a session as an asciicast v2 recording, behind "Session: Record Terminal as Asciicast"; payloads go through `serde_json`, backwards timestamps are clamped
│       ├── hot_exit.rs           hot exit (#862): the workspace's unsaved buffers backed up while unsaved under `~/.local/state/croft/hot-exit/<workspace digest>/<pid>.json`, one file per running croft; a launch restores only the files of crofts that are gone, as unsaved tabs, and a clean quit removes its own
│       ├── jobs.rs               background work that hands the UI one result, streams that send several updates and then end, and long-lived workers that answer many: started now or after the first frame, on a thread named after the job, a job or stream read as dead and a worker started again once when its thread ends
│       ├── jsonc.rs              JSONC (VS Code's JSON with comments and trailing commas) to strict JSON: the one stripper every settings, tasks, launch, keybindings and theme reader shares; a leaf, so readers need not depend on `tasks`
│       ├── keymap.rs             user key bindings from `~/.config/croft/keybindings.json`: parses chord strings into normalized Chords mapped to palette Command ids, consulted ahead of the built-in chords; tolerant JSONC, reloads on save
│       ├── output.rs             in-process OUTPUT bus behind the panel group's OUTPUT tab: named channels, each a capped ring buffer of levelled lines, pushed to across the codebase and mirrored to `lsp.log`, with a generation counter for re-pulls
│       ├── packed_lines.rs       lines held in one `String` plus their end offsets, for the copies kept beside a buffer (the highlight pass's base, the git gutter's HEAD text, blamed lines): a `Vec<String>` cost each line ~45 bytes on top of its text
│       ├── paths.rs              where croft keeps its files: the config directory (`$XDG_CONFIG_HOME/croft`, else `~/.config/croft`), the state directory for user data that must outlive a cache clean (`$XDG_STATE_HOME/croft`, else `~/.local/state/croft`) and the cache directory (`~/.cache/croft`); leaf helpers any module can call without reaching into `prefs` or `app`
│       ├── private_file.rs       publishing a file that is the user's alone: private files and verified executables, written atomically with owner-only permissions
│       ├── proc.rs               where croft starts outside programs: every git, gh, ssh, rsync and scp call (and fleet's per-host command) names its program through `proc::program`, so a test can put a stand-in in its place for its own thread; a release build starts exactly the name given; a key press, click, paste, command or frame is a `UiTurn`, and in a test a wait on a program during one fails
│       ├── proc/                 the process module's parts, beside proc.rs
│       │   ├── info.rs           what the operating system says about a running process, by pid: its name, command line, working folder and, for a terminal's session leader, the foreground group; the pane label, a split's starting folder, session recording and the ssh offer read it
│       │   ├── peer.rs           which process holds the other end of a local TCP connection; a debug server gets terminal permission only when it is the one croft spawned
│       │   └── probe.rs          asking a program one question within a time limit and reading the end of its answer
│       ├── python_env.rs         workspace Python selection, private saved paths, nearest venv lookup and background interpreter discovery for Run, Debug, Testing, tasks, language servers and notebook kernels (#2810, #1373)
│       ├── recent.rs             bounded lists of recently opened workspace folders and files for Open Recent, written on a worker thread under the shared JSON store lock (#1498)
│       ├── ssh_hosts.rs         the hosts in ~/.ssh/config, and the host a running ssh's argv names
│       ├── session.rs            the files behind local persistent sessions: per-workspace socket paths (mux, legacy dtach, collab relay, hook, pair records), the start-time sidecar, the liveness probe (a probe that fails because the machine is out of file descriptors or memory counts as alive, so nothing respawns over a live server) and the owner-only socket bind; shared by the session host, collab relay, web view and agent hooks, so it sits below all of them
│       ├── session_host.rs       the multiplayer session mux: a hidden `croft session-host` subcommand owning the inner croft's PTY and broadcasting it verbatim to N unix-socket clients, with write control and a presence roster: what every part shares (the `Host` and `Client` structs, the swap handoff's descriptors, a client's outbox, the inner channel); each feature lives in a file in `session_host/` below
│       ├── session_host/         the session host's feature files, beside session_host.rs; each file's `//!` doc says what it holds
│       │   ├── attach.rs         the attaching client: the pump, the version banner, reconnects across a swap, the exit
│       │   ├── connection.rs     one client's connection: its thread, typing attribution, write control, kicks
│       │   ├── detach_chord.rs   spotting the detach chord in a client's own keystrokes
│       │   ├── frame_write.rs    writing one frame to a socket within a deadline
│       │   ├── identity.rs       a client's roster name and its stable identity across reconnects
│       │   ├── inner_channel.rs  the inner croft's privileged channel: typing, write control, kicks
│       │   ├── launch.rs         attach-or-create: spawning the detached server, ending a stale one
│       │   ├── outbox.rs         each client's outbound queue, its delivery count, and the writer thread that drains it
│       │   ├── protocol.rs       the wire format: frame tags, control messages, encoding and decoding frames
│       │   ├── pty.rs            the PTY master and the inner command, held fresh or inherited: resize and wait
│       │   ├── roster.rs         what the roster says: stale clients, the session's version, the detach target, the shared size
│       │   ├── server.rs         the host proper: starting a session, broadcasting output, the shared PTY size, the roster
│       │   ├── sidecars.rs       the files beside the socket: the presence roster, the stale-binary marker, the host's version
│       │   ├── swap.rs           moving a live session onto an updated binary: the watch, the handoff, the adoption, the fence
│       │   ├── tests.rs          the session host's own tests
│       ├── session_record.rs     `croft record`: a 0x0 observer client writing a session to an asciicast; its pidfile names the recorder by pid and start time, so `--stop` never signals a recycled pid (see docs/MULTIPLAYER.md)
│       ├── collab.rs             multiplayer Phase D, the collab layer below the app: `CollabDoc` over the `cola` text CRDT, `text_delta_ops` diffing, remote-op integration and `CollabMsg`
│       ├── session_state.rs     captures open tabs, layout and expanded Explorer folders so a self-update re-exec can restore them, and is what a clean exit saves for the next launch: one file per workspace under `~/.local/state/croft/sessions/<workspace digest>.json` holding the open files, carets, layout, bookmarks, breakpoints and watch expressions (#1049) but no unsaved text (hot exit keeps that), read after the first frame off the UI thread; its tabs come back only into a blank editor, its bookmarks and breakpoints always, each on the text its line read when saved if the file changed since
│       ├── shell_integration.rs  OSC 133 / 7 / 9 shell integration: `OscSniffer` intercepts the marks alacritty drops (and OSC 7501 status reports), plus the per-shell rc shims that emit them
│       ├── snippets.rs           user snippets from `~/.config/croft/snippets.json` (VS Code format); `parse_body` resolves variables and repeated placeholders into insert text and ordered stop groups, and matches are injected into the completion popup; reloads on save
│       ├── startup_gate.rs       holds startup's background jobs (highlight prewarm, file index, git, watcher, downloads, icon bakes) until the first frame is flushed, so the UI thread has the CPU to itself on the way to it
│       ├── text_edit.rs          `TextSpanEdit`, the one text replacement (UTF-16 or char columns) that language servers, formatters and the editor hand each other, and how a set of them applies to plain lines (bottom-up, edits at one position joined in the order sent) and moves a position; with the char, byte and UTF-16 column conversions and newline normalising they rest on; a leaf, so the LSP layer and prettier produce and apply edits without depending on the editor widget
│       ├── program_status.rs     OSC 7501, the program status protocol: parses a program's idle / working / blocked / done / error reports per spec revision 0.4, keeps one record per id per pane with the spec's lifetimes, and holds the probe answer the pane reader sends back
│       └── workspace.rs          the workspace's root-folder set: `WorkspaceRoots` (ordered, never empty) with `primary`/`owning_root`/`replace_primary`, persisted per primary root, plus `.code-workspace` parsing
├── croft-software-formats/  document, spreadsheet, archive, media, SVG, inline-image, and utility format engines (Layer 1)
│   ├── examples/
│   │   ├── archive_tree/
│   │   │   └── archive.rs        the archives of the `archives` extension's program: zip-based packages (zip/jar/whl/apk/vsix/epub/...) and tar/tar.gz/tar.xz/tar.bz2/tar.zst member listing without payload reads, gated before the parse, and one member written out on demand
│   │   ├── spreadsheet_tables/
│   │   │   └── workbook.rs       the workbooks of the `spreadsheets` extension's program: xlsx, xlsb, xls and ods read with calamine within cell and formula budgets, and an xlsx's edited cells written by patching its XML
│   │   ├── sqlite_tables/
│   │   │   └── database.rs       the SQLite reader of the `sqlite` extension's program: each table and view becomes a worksheet, rows read a page at a time with the true count beside them, opened `SQLITE_OPEN_READONLY` over bundled sqlite3 so a live database is never locked or mutated
│   │   └── word_document/
│   │       ├── docx.rs               docx/odt read-only preview: walks the zip and XML to emit Markdown headings, styled runs, links, lists, pipe tables and extracted images under a 50MB source cap
│   │       ├── docx/styles.rs        resolves Word and OpenDocument style inheritance, direct formatting, list levels and numbering
│   │       └── word97.rs             Word 97-2003 `.doc` read-only preview for docx.rs: reads the compound file's piece table for the body text (cp1252 or UTF-16 per piece) and the PAPX pages for each paragraph's heading style, list and table role; emits the same markdown, field codes dropped and results kept
│   └── src/
│       ├── clipboard.rs         native macOS clipboard read/write (NSPasteboard) with pbpaste fallback, wl-paste / xclip / xsel on Linux, and croft's own last copy, which a paste inside croft falls back to where the host clipboard can't be read (an SSH host with no clipboard tool); `osc52_copy_seq` builds the OSC 52 sequence that asks the host terminal to copy
│       ├── dependencies.rs       the workspace's package dependencies: which ecosystems its root manifests name (Cargo.toml, pyproject.toml / requirements.txt, package.json, go.mod) and their packages, read through `cargo metadata` or straight from the manifest; the Explorer's DEPENDENCIES section (`widgets/dependencies.rs`) draws them
│       ├── fleet.rs              running one command across N ssh hosts and diffing the results, behind "Terminal: Fleet Run"; the fleet must be named (`hosts: command`, `*` for explicit broadcast)
│       ├── gh.rs                the GitHub CLI: `Client`, the one way the review tab, its write side and code scanning start `gh` (program, folder, time limit; an error that says why, worded as each caller words it); what croft says when `gh` is missing or signed out, shared by every caller (`croft pr`, PR review, code scanning, CodeQL); and the installed-and-signed-in check `croft pr` runs before taking the terminal (offline `gh auth token` first)
│       ├── ghostty.rs           Ghostty config keybinds (setup-ghostty): re-emit every croft chord as its CSI-u sequence so Ghostty's own binds don't swallow them
│       ├── doc_markdown.rs       what docx.rs and word97.rs share to write a document as Markdown: size caps, escaping and pipe tables
│       ├── ext_table.rs         the tables an extension's program reads (#3095) as worksheets in the grid: labels, NULLs, page numbers, and tables that could not be read
│       ├── file_ref.rs          `path:line[:col]` references detected in terminal text (rustc / grep / pytest / Python-traceback forms); backs Cmd/Ctrl+click-to-jump from any terminal pane with zero per-tool problem-matcher config
│       ├── quickfix.rs           parses the last `grep`/`rg`/`git grep` command line into a pattern plus Search toggles and include/exclude globs, so "Search & Replace from Last grep/rg" seeds and runs the Search sidebar via `SearchPanel::seed`
│       ├── media.rs              audio/video info cards from bounded header reads, optional ffprobe stream details and ffmpeg posters
│       ├── mem_relief.rs         hands freed heap back to the OS (`malloc_trim` on glibc, zone pressure relief on macOS) once the resident size has grown well past its low-water mark, which starts at launch so a restored tab's parse peak is not kept; a release that frees little backs off rather than repeating every tick
│       ├── merge.rs              merge-conflict marker scanning into ConflictBlocks plus Accept Current / Incoming / Both splicing; the editor caches blocks per `edit_seq`, Cmd+. opens the resolve picker, F7/Shift+F7 walk blocks, and "Complete Merge" refuses while any remain
│       ├── merge_editor.rs       three-way merge editor (`MergeView`): diffs base→ours and base→theirs, clusters overlapping hunks, auto-resolves one-sided ones; the Result IS the host editor's ordinary buffer, so LSP, undo and save need nothing special
│       ├── gui_path.rs           PATH repair for GUI launches, run once at the top of `Cli::run`: detects a launchd/no-rc PATH and puts back the login shell's PATH as last remembered, asking the shell again in the background for the next launch
│       ├── ansi_backend.rs       custom zero-allocation ratatui ANSI compositor: independent fg/bg/modifier SGR delta tracking, relative cursor moves, allowlisted ECMA-48 REP, and single-syscall ?2026h/?2026l synchronized frame batching
│       ├── live_run.rs           Python Live Run, its worker and its line-by-line report. `assets/live_run/instrument.py` records attribute and subscript assignments from the right-hand value after a successful store, without invoking a getter.
│       ├── hex.rs                hex viewer/editor core and the routing fallback for files the text heuristic rejects; pure state + windowed file IO, never loads the file whole
│       ├── archive.rs            whether a file is an archive, by its name and content (zip-based packages, tar and compressed tars), for the `archives` extension to show; extract_zip_member writes one member of a zip under a strictly lexical containment check
│       ├── history.rs            local history: per-save snapshots and labelled Replace All checkpoints under `~/.config/croft/history` (raw bytes, deduped, capped, 10s merge window), merged into the Explorer timeline, backing snapshot diff/restore plus a per-line `.seats` authorship sidecar
│       ├── iterm2.rs             iTerm2 plist mutation helpers for fonts and Croft key mappings; forwarders are tracked in a `Croft User Keymap Forwarders` ledger and swept before inserts, only while still the exact croft forwarder
│       ├── iterm2_inline.rs      inline-image baking pipeline and protocol dispatch (iTerm2 OSC 1337 / Kitty graphics / DEC sixel): wordmark, image and PDF previews, activity-bar icons, minimap
│       ├── notebook_kernel.rs    Jupyter kernels for notebook cells through the jupyter_client bridge (assets/jupyter/bridge.py) over JSON lines, project Python selection and explicit ipykernel setup (#1376), JSON outputs folded into the .ipynb buffer
│       ├── pdf.rs                PDF rasteriser (pdftoppm, falling back to macOS sips) plus link extraction via `pdftohtml -xml` and click hit-testing against cached link rects
│       ├── plot.rs               `croft plot`: numbers, CSV/TSV or JSON lines on stdin drawn as a line, bar, spark or histogram chart — an SVG emitted with the inline-image escape, or braille and blocks with `--text`, a width-aware series legend, TTY colours, and distinct bar labels. Long series are bucketed to the dot width
│       ├── pointer_shape.rs      mouse pointer shape over OSC 22: an I-beam over editor text, terminal panes and the Remote view (and a comment box's reply field), a hand over a comment box, the arrow elsewhere; set only after the launch query (`OSC 22 ; ?` answered), names by `pointer_shape_names`
│       ├── port_detect.rs        loopback-port detection behind the PORTS panel: an output-stream scraper in the terminal reader thread plus a subtree-scoped lsof/ss poll, and the Cmd/Ctrl+click URL resolver; the scoped scan says what to SURFACE, never what is still up
│       ├── provenance.rs         which SEAT wrote each line (`Seat` plus a per-buffer line map) for the gutter overlay and inline blame; the invariant is that a line croft did not watch being written is Unknown, never guessed
│       ├── quick_select.rs       WezTerm-style quick-select pure core for the terminal pane (Ctrl+Shift+Space): a priority-ordered pattern set matched over soft-wrap-stitched logical lines, with home-row labels
│       ├── review_ops.rs         the write side of review (#366): reply, resolve, submit a review, as `gh` jobs off the frame loop
│       ├── review_threads.rs     GitHub review threads as the editor's comment boxes, behind "Review: Load PR Comments for This File"; distinguishes a thread's current `line` from `original_line`
│       ├── sheet.rs             the grid of CSV and TSV files and of an extension's tables: parsing via the csv crate, delimiter detection and preservation of CSV records, BOM and Excel separator headers; knows an Excel workbook by the parts in its zip
│       ├── sheet/
│       │   ├── table_edits.rs   the unsaved cells of a table that an extension's program reads, kept while its other pages are shown (#3095)
│       │   └── history.rs       per-tab undo and redo for grid edits and sorting, with per-cell save tracking in an extension's tables
│       ├── startup_trace.rs      where a launch's time goes: each startup step's wall and CPU time, headed by when the terminal and login wrapper that started croft began, written to `~/.cache/croft/startup-trace.txt` once the first frame is up
│       ├── svg.rs                SVG file-preview rasterisation: `usvg` parse plus resvg render into a PNG the standard image-overlay pipeline consumes; the vector render happens once per open, resizes refit the stored PNG, and a parse failure falls through to the XML source
│       ├── terminal_session.rs   terminal session restore: pane order, per-pane cwd, names and active index persisted per workspace root in `~/.config/croft/terminal_sessions.json`
│       ├── user_menu.rs          the user's menu from `~/.config/croft/menu.json`: palette command ids as rows, groups and dividers; shown as the `Cmd+K Shift+J` drop-down and as the starred block heading the Command Palette
│       ├── triggers.rs           iTerm2-style terminal triggers from `~/.config/croft/triggers.json`: regex rules driving render-time `highlight`, plus `notify`/`bell` scanned in the PTY reader thread
│       ├── agent_lane.rs         per-agent ledger of files an agent changed while you looked elsewhere; each row carries a review baseline content hash so it leaves the queue only once seen, and a write during two agents is flagged `shared` rather than guessed
│       ├── agents.rs             agent lanes: which panes are running a coding agent (claude, codex, aider, gemini, crush built in, extended by `~/.config/croft/agents.json`) and whether it is working, waiting or idle, taken from the agent's own OSC 7501 report when it gives one, else judged from output stamps and prompt patterns rather than OSC 133 marks
│       ├── undo_rebase.rs        carries a collab peer's edit into this user's undo and redo states (#919), so Ctrl+Z reverts only your own steps: text a step left alone maps by offset, and an edit ending inside text the step wrote ends at its edge
│       ├── update_watch.rs      remote self-update: watch for a newer binary installed under a running remote croft
│       ├── vim.rs               Vim key parser for modes, pending operations, counts, motions and searches
│       └── vim/
│           ├── objects.rs        character and line ranges for Vim word, quote, bracket, tag, paragraph and sentence objects
│           └── ex.rs             Ex command and range parser, substitution and global deletion with Vim search patterns
├── croft-software-lang/     LSP, DAP, SARIF, CodeQL, tree-sitter highlighting, Markdown, search, prefs, themes, and web server (Layer 1)
│   └── src/
│       ├── find.rs              Find and Replace inside one buffer's lines: each line's matches, the count, the next and previous match, Replace All and a replacement's case and escapes, each optionally limited to a range (Find in Selection); the editor's Find bar (`widgets/editor_find.rs`) and the log view search with it
│       ├── guarded_replace.rs   replaces a file only while it still holds what croft last saw there: the new contents are staged beside it and swapped in atomically (or by way of a link where the filesystem has no swap) through a pinned folder descriptor, so a save landing in between is put back instead of overwritten; hard links, other owners, read-only files and files open for writing elsewhere are refused untouched; a note of each swap under way is kept in `~/.local/state/croft/replaced-underway`, so the next start puts right one that was cut short; where the system can't say who has a file open (macOS, some network filesystems), the replaced file itself is linked into `~/.local/state/croft/replaced`, where it stays for at least a week and until no program can still have it open (a restart of the computer rules that out), and for good if it is written to, and is refused when it can't be
│       ├── markdown.rs           rendered Markdown preview (Cmd/Ctrl+Shift+V): pulldown-cmark events and inline underlines to styled ratatui lines, tree-sitter fenced code, inline local images; pure, the editor holds the state
│       ├── notebook_edit.rs      in-place cell editor, cell structure and output changes to the notebook JSON (#1048)
│       ├── ansi_text.rs          SGR span parser for colour-bearing text: one pass into visible text plus styled spans, dropping every non-SGR escape, and `ansi_color_to_tui`, which resolves a parsed colour through the theme at paint time; `parse_into` reuses a caller-owned line for bulk scans, and this is the ONE implementation of the stripping rules
│       ├── http_file.rs          `.http`/`.rest` request files: REST-Client format parsed with `{{variables}}`, sent through `ureq` on a worker thread, response opened as an ordinary tab; an unresolved variable refuses to send rather than leak the hole
│       ├── layer_file.rs         reading and editing one settings layer file in place, comments kept, for `prefs` and the settings editor
│       ├── log_file.rs           LSP stderr / debug log sink at ~/.croft/lsp.log
│       ├── log_view.rs           windowed backing store for the rendered ANSI log view: a `memchr` line-offset index plus a 256 KiB parsed window around the viewport, head indexed sync and the tail in a background thread
│       ├── highlight.rs          tree-sitter highlight registry per language; every span, captured or not, styles from the active theme's `SyntaxPalette`, snapshotted once per pass rather than a hardcoded Base16 literal; Markdown alone resolves injections (the inline grammar, fenced code by its language, front matter), each with its children included since the block grammar leaves delimiter hints inside the ranges it hands off
│       ├── highlight/grammars.rs portable token rules, protected byte ranges, extension grammar lookup and Tree-sitter queries for bundled parsers
│       ├── icons.rs             Codicon and file-type Nerd Font glyphs and per-language colors
│       ├── inline_complete.rs    inline suggestions (#607): ghost text from a model after a pause in typing, or from the file's language server when it offers LSP 3.18 inline completions; a server's replace-range answer that only types ahead becomes plain ghost text, any other is applied whole by Tab; the model request uses shared TLS and proxy settings with redirects disabled
│       ├── node.rs               where Node.js is: one lookup (PATH, nvm, Volta, Homebrew, `/usr/local/bin`, then the login shell, asked once) shared by the language servers, the JavaScript debugger, Prettier, vitest and jest, the TypeScript check and the ▷ on a JavaScript fence; a Node program croft starts gets that node's folder first on its PATH (#2809)
│       ├── notifications.rs      notification sinks: the `notifications` config key, one delivery worker behind a bounded queue, pure request builders for ntfy and webhooks, plus `termux-notification` and `command` sinks; HTTP delivery uses the shared trust store and proxy selection and refuses redirects
│       ├── outline_syntax.rs     tree-sitter outline provider: extracts the OUTLINE panel's symbol tree straight from the buffer's syntax tree via per-language queries so the panel paints before a cold LSP answers; the LSP reply supersedes it
│       ├── problem_matchers.rs   user-defined problem matchers from `matchers.json`: regex sequences compiled to `CompiledMatcher`s, tasks.json `problemMatcher` mapping, and background `begins`/`ends` watching
│       ├── prefs.rs              durable user preferences (theme, layout chrome including minimap visibility, word wrap, format-on-save, auto-save) at `~/.config/croft/config.json` behind the "Preferences: Open Settings" hub; `host_accents` rules drive per-host terminal pane dressing
│       ├── search.rs             the workspace search engine behind the Search view, the search editor, the log view and the find bars: `SearchHit`, `SearchOpts` and the parts below; nothing here draws (the view is `widgets/search.rs`)
│       ├── search/               the search engine's parts, beside search.rs; each file's `//!` doc says what it holds
│       │   ├── highlight.rs      splitting a hit's line around its matches, for highlighting
│       │   ├── matcher.rs        query scope, UTF-8 match spans shared by Search and Replace All, Find patterns and invalid query errors
│       │   ├── path_filter.rs    the files to include / exclude globs, exact folder scopes and the test a path must pass
│       │   ├── replace.rs        replacement text with $1, ${name} and Preserve Case; replacing in a line, a text or a file
│       │   ├── tests.rs          the search engine's own tests
│       │   ├── walk.rs           following workspace links with cycle checks, skipping VCS stores and dirty aliases, streaming lines or scanning bounded whole files for explicit multi-line queries
│       │   ├── worker.rs         the background search worker, its requests and events, and the typing pause; each search run is numbered and its events carry the number, so the view keeps only the run it shows, and a run stopped part-way ends `Cancelled`, never `Done` (#2608); each scan is a `search-scan` job the worker watches while it waits, so a run whose scan crashed ends `Crashed` (#2611)
│       ├── collab_agent.rs       a headless collab guest exposed as an MCP server on stdio (`croft collab-agent --workspace <path>`): joins the relay and serves five `collab_*` tools over JSON-RPC NDJSON so an external AI co-edits with a live named caret; croft itself contains no LLM code
│       ├── pair.rs               the AI pilot core ("croft pair" / resident navigator): spawns the `claude` CLI as a persistent stream-json conversation and parses its fenced `«EDIT»` / `«NOTE»` protocol: what every part shares (the pilot's state, `PairState`); each feature lives in a file in `pair/` below
│       ├── pair/                 the pilot's feature files, beside pair.rs; each file's `//!` doc says what it holds
│       │   ├── apply.rs          applying fence events to the collab seat: the bootstrap wait, the streamed region and its revert, and the pump tick
│       │   ├── caret.rs          the navigator's caret: parking it at a row until the file is live, and this seat's site ids
│       │   ├── claude_cli.rs     the claude CLI: its sandbox, finding it on a GUI PATH, its launch command, its stream-json events, and the tests' fake claude
│       │   ├── event.rs          what the pilot tells the app: notes, finished turns, commentary, thinking, and its end
│       │   ├── fence.rs          the fence machine: the `«EDIT»` / `«NOTE»` markers, the events it resolves from streamed text, and its header parsers
│       │   ├── local.rs          the navigator's local-model transport: one Anthropic-compatible `/v1/messages` streaming call per turn (Ollama, LM Studio, llama.cpp, vLLM), deliberately not the claude CLI; selected by `croft pair --provider local [--base-url <url>] --model <m>`; the selected model route determines the proxy while the turn deadline covers headers and streamed reads
│       │   ├── models.rs         endpoint model discovery, wire selection metadata and caching. The authenticated model list uses the shared proxy and certificate settings with redirects disabled.
│       │   ├── notes.rs          the navigator's anchored notes: listing, dropping and replying to them, and landing one from the app side
│       │   ├── offsets.rs        byte offsets into the replica text: a fence range or a note row as offsets, kept true through remote edits
│       │   ├── proactive.rs      the proactive-look detector (pure text-in/row-out): tree-sitter judges that the driver completed a new construct since the navigator's last look; `App::tick_proactive_navigator` owns the gates and hands the seat a comment-only yield turn
│       │   ├── provider.rs       the provider (the claude CLI or a local endpoint), `PairConfig`, and the system prompt each model is taught
│       │   ├── repl.rs           `croft pair --repl`, the debug REPL driver
│       │   ├── seat.rs           seating the pilot: the claude and local-endpoint seats, their threads, and teardown
│       │   ├── state.rs          the turn books: arming a turn and undoing a staged one, what the navigator last saw, and the bounded lock the App's threads take
│       │   ├── tests.rs          the pilot's own tests
│       │   ├── turns.rs          user turns: the sink, composing task, ask, yield and reply turns, and sending one
│       │   ├── voice.rs          the pilot's voice and diagnostics: to the in-process host inside croft, else stdout and stderr
│       ├── pair_host.rs          the resident navigator's in-process host: the App spawns the pilot from the workspace's `<hash>.pair.json` record, drains `PairEvent`s per tick, and drives ask / yield turns
│       ├── settings_table.rs     one row per setting: who may set it (a workspace layer, or the user's alone), when a change applies (on save, in the next terminal pane, at the next start) and the values Settings (UI) offers; `Prefs` keeps the names, types and defaults, and a test fails when the two disagree
│       ├── word_suggest.rs       word-based completion (#1566, VS Code's `editor.wordBasedSuggestions`): the words of the open documents, nearest the caret first, offered on Ctrl+Space when no language server reports on the file (at once) or a server answers with nothing; `word_based_suggestions` picks the documents (current, same language, all, or off), and a `.` typed never opens them
│       ├── symbol_range.rs       keeping a symbol view pointed at its symbol while the file changes: an edit above shifts the range, below moves nothing, inside grows or shrinks it
│       ├── tasks.rs              auto-detected project tasks read from the manifests the repo already has (tasks.json, Makefile, justfile, package.json, Cargo.toml, pyproject.toml, go.mod, CMakeLists.txt); backs "Tasks: Run Task" and the Cmd+Shift+B default build in a reused named terminal pane
│       ├── termux.rs            Termux font auto-install: downloads Meslo Nerd Font Mono into ~/.termux/font.ttf (background, no-clobber) so the activity-bar codicon glyphs render
│       ├── theme.rs              IDE color theme: a `Theme` palette plus `SyntaxPalette`, loaded as data from `[[themes]]` manifest blocks, with `Theme::LOCH` (Croft Loch, the default) as a const fallback, light-theme chrome adaptation, and the `Surfaces` a `surfaces` theme (Croft Loch) paints instead of pane boxes
│       ├── theme/                the theme's parts, beside theme.rs
│       │   └── tones.rs          the `Tones` a `surfaces` theme draws its chrome from (canvas, chrome and raised surfaces, seams, three text inks, the accent), derived once from the theme's colours; the theme's colour getters and `widgets/surface.rs` read them
│       ├── ext_manifest.rs       declarative `extension.toml` loader for the extension system: parses a manifest's `[[languages]]`, `[[language_servers]]`, `[[themes]]`, `[[debug_adapters]]`, `[[test_runners]]`, `[[mcp_servers]]`, `[[commands]]` and `[[viewers]]` blocks
│       ├── ext_manifest/         what a manifest describes, beside ext_manifest.rs
│       │   ├── build_manifests.rs    turns the bundled manifests into Rust at compile time; `build.rs` includes it
│       │   ├── config.rs             per-language LSP config (basedpyright, ruff, ty, vtsls, rust-analyzer, gopls); the ServerConfig factories are the executable spec the bundled manifests reproduce, and Language is an open newtype so extensions can add one
│       │   ├── languages.rs          language table: filenames, extensions, first-line patterns, literal and suffix root markers and server family, all built from extension manifests' [[languages]] blocks (replaces the old hardcoded Language enum match arms), rebuilt when an extension is added or removed
│       │   └── provision.rs          how a server is installed (`Provision`, `ArchiveKind`), which `lsp/install.rs` carries out
│       ├── ext_tree.rs           the tree an extension's program shows of a file (#3095): open branches, the selection, scrolling, and safe names for the files of its nodes
│       ├── ext_host.rs           running the programs extensions bring (#3095): started by the first request, one per extension, restarted after a crash, a hang or an upgrade
│       ├── ext_payload.rs        the program an extension brings (#3095): checked against the signed index, unpacked under `~/.croft/extensions/<id>/<version>-<manifest hash>/` whole or not at all, and the one path croft may run
│       ├── import_vscode.rs      one-shot VS Code profile import (`croft import-vscode`): settings, keybindings, snippets with transform warnings and the colour theme converted into croft's own files; merge never overwrite, and everything unmapped is REPORTED rather than dropped
│       ├── net.rs                the setup every ureq request shares: the proxy from `https_proxy` / `http_proxy` / `all_proxy` unless `no_proxy` (or loopback) exempts the host, and a trust store of the platform CAs (or `SSL_CERT_FILE` / `SSL_CERT_DIR`) on top of the Mozilla roots, so downloads work behind a TLS-inspecting proxy; `describe` turns a failure into a reason fit for the status bar, and `read_capped` reads a body up to a cap and refuses a longer one rather than truncating it. Transport errors can report an untrusted issuer without including resolved URLs, headers or certificate identities.
│       ├── net/cancel.rs         interruptible socket for a single HTTP request, below the shared TLS transport
│       ├── vscode_settings.rs   VS Code's settings by croft's names: the table of keys croft understands and how each value converts, for the profile import and for `.vscode/settings.json` layers
│       ├── vscode_theme.rs       VS Code colour theme import: converts a theme `.json` into a croft `[[themes]]` manifest under `~/.config/croft/extensions/`, behind `croft theme-import`
│       ├── view_ipc.rs           `croft view <file>` (#362): the channel a pane uses to ask the croft hosting it to open a file, so a shell prompt can reach the paged-PDF and sheet viewers that only exist as editor tabs. The pane's shell is a child of that croft, so both ends share a host and uid and a 0600 socket suffices; the CLIENT resolves the path (croft's idea of a pane cwd is a scraped approximation) and it travels as raw BYTES in a JSON line, since `to_string_lossy` would open a different file. Croft binds `view-<pid>-<nonce>.sock` under the cache dir, accepts non-blocking from the frame loop, and sweeps stale sockets by `kill(pid, 0)` on the pid in the NAME rather than by connecting, which would race a concurrent bind. `croft view -` stages piped bytes under a sniffed extension in `~/.cache/croft/view-stdin/`, 0600 under 0700, swept after 24h
│       ├── voice.rs              voice input for the Termux OSK mic key: delegates to `termux-dialog speech`, auto-installs `termux-api`, and injects the transcript via handle_key; a tap opens the dialog, a second tap cancels
│       ├── zoxide.rs            Explorer directory ranking through zoxide query, typo-tolerant fuzzy fallback (Damerau-Levenshtein), user consent in the jump popup, the shell hook and background installation status. Only an explicit y installs or retries. Launching croft never runs an installer or edits shell files.
│       │   └── installer.rs     verified zoxide release archives on Linux and macOS, direct pkg install on Termux, failure notes per version and target
│       ├── dap/                 debugger stack: Debug Adapter Protocol client. debugpy (Python: the adapter on a private 3.14+ venv, the program on the project's own interpreter, #864) is the verified mechanism; Rust/C/C++ route to lldb-dap; JS/TS route to vscode-js-debug; Go routes to delve (`dlv dap` over TCP, single-session, #264). Which file types each handles is a data-driven extension axis (see registry.rs)
│       │   ├── mod.rs
│       │   ├── transport.rs     DAP wire framing (Content-Length + seq envelope, not JSON-RPC, so async-lsp can't be reused); spawns the adapter detached via setsid (so the debuggee can't tcsetpgrp-background and SIGTTIN-suspend croft, and so teardown can killpg the whole group), blocking reader thread frames stdout into an mpsc channel; Drop signals the process group and reaps the child, except after a `disconnect` (#1536): then a detached teardown thread gives the adapter up to 2 s to answer and end the debuggee, kills the group, and SIGKILLs the debuggee pid from the `process` event if a launched program is still running (debugpy's launcher puts it in its own group, out of `killpg`'s reach); quit stops every session and joins these teardowns
│       │   ├── session.rs            one debug launch session: the initialize → setBreakpoints → configurationDone → stopped state machine, event classifier, the stackTrace → scopes → variables chain, evaluate, breakpoints and logpoints, over one adapter-agnostic launch_with: what its parts share (`DapSession` and the types its fields hold: its phase, a source breakpoint, a stack frame, a scope, a variable and delve's build folder; and the `DapEvent`s `poll` returns); each part is in a file in `session/` below
│       │   ├── session/         the debug session's feature files, beside session.rs; each file's `//!` doc says what it holds
│       │   │   ├── breakpoints.rs       line, function and data breakpoints, what the adapter reports back, and Run to Cursor
│       │   │   ├── child_sessions.rs    reverse requests, opening the vscode-js-debug child and validating `runInTerminal` for local launches
│       │   │   ├── completions.rs       selected-frame console suggestions, adapter insertion text, and UTF-16 replacement ranges
│       │   │   ├── events.rs            a raw DAP message classified into a `DapEvent`, the output worth showing, and why an adapter refused to start
│       │   │   ├── exceptions.rs        per-workspace exception choices, negotiation of supported filters during launch, live updates and what was thrown (#975)
│       │   │   ├── inspection.rs        threads, the call stack, frame-scoped variable reads and writes, evaluate, and locals for inline values
│       │   │   ├── launch.rs            spawning or reaching each adapter, delve's build folder, the fresh session, and disconnecting
│       │   │   ├── messages.rs          the per-frame poll, the handshake (skipping breakpoints for `noDebug` launches), message handling and adapter capabilities
│       │   │   ├── running_set.rs       the sessions in flight: their names, console streams and backlogs, and which one is focused
│       │   │   ├── session_set_tests.rs the tests of the set of debug sessions in flight
│       │   │   ├── start_requests.rs    `initialize`, each adapter family's `launch` and Python worker defaults, `configurationDone` and `disconnect`
│       │   │   ├── stepping.rs          pause, continue, step over, into and out, Step Into Target, and Jump to Cursor
│       │   │   ├── tests.rs             the debug session's own tests
│       │   ├── configs.rs            launch.json, `.croft` over `.vscode`: its configurations and compounds, `inputs`, `presentation`, `${...}` variables and `envFile`, each entry resolved into its adapter's DAP request, and the entry Debug: Add Configuration… writes: what its parts share (`DebugConfig`, its `RequestKind` and its `preLaunchTask`); each part is in a file in `configs/` below
│       │   ├── configs/         launch.json's feature files, beside configs.rs; each file's `//!` doc says what it holds
│       │   │   ├── add_configuration.rs Debug: Add Configuration…: its fields, the entry it makes, and writing `.croft/launch.json`
│       │   │   ├── compounds.rs         reading compounds and resolving folder or workspace members without guessing between duplicates
│       │   │   ├── debug_test.rs        the configuration for debugging tests, laid over croft's pytest launch
│       │   │   ├── discovery.rs         folder launch.json files and workspace launch blocks, precedence within each folder and lookup by name
│       │   │   ├── dotnet.rs            C# project lookup, Debug builds and netcoredbg launch and attach requests
│       │   │   ├── env_files.rs         reading a dotenv `envFile`: quotes, escapes, comments and `${NAME}` references
│       │   │   ├── go.rs                delve's requests, `auto` mode, and Connect to server
│       │   │   ├── inputs.rs            the `inputs` array, the `${input:id}` ids a configuration uses, and which are still to ask
│       │   │   ├── js.rs                vscode-js-debug's requests: browsers, `node-terminal`, and what a Node launch must name
│       │   │   ├── lldb.rs              lldb-dap's requests, redirecting standard streams to a PTY on macOS, process selection and `cargo` builds
│       │   │   ├── presentation.rs      `presentation` blocks: hidden entries, groups and order, and the picker's sort
│       │   │   ├── python.rs            debugpy's `launch` and `attach` requests, including the Python subprocess policy
│       │   │   ├── resolve.rs           resolving a configuration: substitution, `envFile`, the mapped fields and the adapter a `type` maps to
│       │   │   ├── substitution.rs      `${...}` variables: expanding them, with an unknown one an error
│       │   │   ├── tests.rs             the launch configurations' own tests
│       │   ├── registry.rs           data-driven debug-adapter registry: maps a file extension to an AdapterKind from the `[[debug_adapters]]` blocks in bundled + user manifests, skipping adapters whose extension is disabled in the Extensions panel
│       │   ├── log.rs           optional DAP wire log at ~/.croft/dap.log (gated by CROFT_DAP_LOG), mirroring log_file.rs
│       │   ├── install.rs       provisions a private debugpy venv at ~/.croft/debug-venv via uv (PEP 668 forbids pip-ing into the uv-managed CPython; mirrors ~/.croft/servers), and the vscode-js-debug server at ~/.croft/js-debug from a release pinned by version and SHA-256
│       │   ├── remote_attach.rs pure attach planning: parse / gate the CPython version (>=3.14 ships sys.remote_exec), the platform-aware sudo-elevation decision (macOS always, Linux unless Yama ptrace_scope is relaxed), and the `pdb -p` command builder
│       │   ├── discovery.rs     enumerate attachable CPython 3.14+ processes via sysinfo (argv included, for the picker row; `-m pdb -p` attach clients left out, #868) plus a per-candidate `--version` probe
│       │   └── reaper.rs             sweeps orphaned vscode-js-debug processes (server plus its detached watchdog) left by a crash or force-quit; kills only `~/.croft/js-debug` scripts reparented to pid 1, so a live session is never touched
│       ├── mcp/                 MCP sidecar host (Tier-1 extensions): croft is a DETERMINISTIC MCP host — a human invokes a contributed palette command and croft calls one pre-known tool on one vetted local server (no LLM picks tools), which removes MCP's whole prompt-injection/tool-poisoning attack family
│       │   ├── mod.rs           module overview + McpOutcome (the off-thread worker's result)
│       │   ├── transport.rs     JSON-RPC 2.0 over newline-delimited JSON on the server's stdio (the MCP stdio framing; simpler than DAP's Content-Length); setsid-detached child, reader thread -> mpsc, stderr drained into an 8 KiB tail whose last line names why a server exited before answering, least-privilege env_clear()+envs()
│       │   ├── client.rs        the MCP lifecycle, dual-era: a server/discover probe settles each server's era once, then 2026-07-28 per-request _meta with no handshake, or the legacy initialize -> notifications/initialized fallback, before tools/list -> tools/call; synchronous id-correlated calls; tool_fingerprint for trust-on-first-use rug-pull detection
│       │   ├── registry.rs           data-driven command registry: `contributed_commands_in_dir()` for eager palette registration and `resolve_command_in_dir()` for lazy tool/server resolution from `[[commands]]`/`[[mcp_servers]]`, plus the `[[viewers]]` lookups
│       │   ├── bundle.rs             an extension as one file (index, signature, manifest, program) for an offline install that makes the same checks as an online one
│       │   ├── catalog.rs            the curated MCP catalog (AVAILABLE tier of the Extensions panel): bundled CATALOG_MANIFESTS merged with the remote signed index, with install/uninstall gated by provenance so croft removes only what it added, never a hand-dropped user manifest
│       │   └── registry_index.rs the remote vetted index (extensions.croft.software): fetches index.json plus its signature and verifies ed25519 against a baked `INDEX_PUBLIC_KEY` BEFORE caching; stale-while-revalidate, disarmed when the key is all-zero
│       └── lsp/                 LSP client stack
│           ├── mod.rs
│           ├── client.rs             async-lsp client wrapper: routes diagnostics (pushed and pulled) and `$/progress` to the status bar, acknowledges refresh requests into shared re-pull flags, declares `workspace.workspaceFolders` and answers the server→client folder request from the same list initialize carried
│           ├── rust_analyzer.rs      rust-analyzer's non-LSP requests (expandMacro, parentModule, openCargoToml, rebuildProcMacros, reloadWorkspace) sent as raw JSON, their params and how their answers read
│           ├── install.rs            croft-managed server provisioning: lazy background installs into `~/.croft/servers` via four backends — npm, uv (rerouted to Termux `pkg` on Android), Binary (per-platform release download, PATH-first), and Go (`go install` with the user's toolchain, PATH-first); owns the detached, marker-based shell probe for `node` that the JavaScript debugger shares
│           ├── settings.rs      per-server settings from the merged preferences, initial and live LSP configuration, default JSON associations and bounded offline schema cache (#1026)
│           ├── manager.rs            the language-server manager: the `LspManager` type, its constructor and the command enum, the worker's and each server's state, and the helpers several features share; each feature lives in a file in `manager/` below
│           ├── manager/              the language-server manager's feature files, beside manager.rs; each file's `//!` doc says what it holds
│           │   ├── capabilities.rs      what croft tells a server it can do: the client capabilities sent at initialize, and the standard semantic token types and modifiers it declares
│           │   ├── code_actions.rs      code actions: filter by source kind when requested, match diagnostics, resolve data and retain ordered workspace operations
│           │   ├── completion.rs        completion and its kin: completion lists and resolving an item, trigger characters, signature help, and inline (ghost text) completion
│           │   ├── decorations.rs       what servers lay over the text besides tokens: inlay hints, document links, code lenses, folding ranges, and document colours and their presentations
│           │   ├── diagnostics.rs       diagnostics: the problems servers report, pushed or pulled per document and for the whole workspace, with their result ids, debounce and timeouts
│           │   ├── discovery.rs         finding each file's server: its language and project root, the server's config, and the executable on PATH, in a toolchain's folders or through rustup, and the note shown once when a server is missing
│           │   ├── documents.rs         keeping servers in step with open documents: open, change, save and close, the text each server last saw, and the files the workspace watcher reports changed
│           │   ├── eslint.rs            discover project configs and dependencies inside the owning root, request session consent and attach the linter to open files (#1281)
│           │   ├── formatting.rs        formatting: a whole document, a range, and as you type
│           │   ├── hover.rs             hover, and rust-analyzer's own requests (expand macro, parent module and others)
│           │   ├── navigation.rs        going to code: definition, declaration, type definition, implementation, references, and the call and type hierarchies
│           │   ├── rename.rs            renaming: rename and prepare rename, and the edits servers make when files are renamed
│           │   ├── semantic_tokens.rs   semantic tokens: whole-document and range requests, the server's legend, and turning its token stream into the editor's batches
│           │   ├── servers.rs           running the servers: sharing one client set per matching language family and project root, pre-warming the workspace, restarting a server that died, swapping in a new registry, and which server serves a document
│           │   ├── symbols.rs           symbols: a document's outline, and workspace symbol search
│           │   ├── tests.rs             the language-server manager's own tests
│           │   ├── text_ranges.rs       ranges a server reports around the caret: occurrences of the symbol, linked editing ranges, and the selection ranges that expand and shrink a selection
│           │   ├── worker.rs            the worker loop: the manager's thread that takes each command and routes it to the servers
│           ├── registry.rs      ServerRegistry (language -> ordered servers), sharing a family only when all server configurations agree; built from the bundled manifests in assets/extensions/* plus user-installed extensions, instead of hardcoding configs
│           ├── runtime.rs       Tokio runtime owned by the LSP manager
│           ├── semantic_cache.rs content-keyed disk cache of semantic-token batches at `~/.croft/sem-cache`; a batch is applied or stored only while its `seq` still matches the live buffer, so a stale reply is never decoded over rewritten lines
│           ├── trace.rs         raw JSON-RPC trace tee (OUTPUT panel RPC toggle): TraceRead/TraceWrite wrap a server's stdio and, only while tracing is enabled, reassemble Content-Length frames each way into the server's "<name> (trace)" channel (Zed's RPC-messages equivalent)
│           └── watched_files.rs the globs each server registers for `workspace/didChangeWatchedFiles` (#908); the manager forwards the workspace watcher's file events to every server whose globs cover them, less the documents it has open
└── croft-software-widgets/  interactive ratatui widgets, test-runner views, notebook controller, and terminal pane host (Layer 2)
    └── src/
        ├── notebook.rs           Jupyter rendered view: .ipynb parses into the SAME (lines, images) state the Markdown preview renders, so wrap, scroll, image overlays and Reopen as Text all reuse; code cells run in a Jupyter kernel via notebook_kernel.rs
        ├── terminal_grid.rs      the terminal model a pane's widget and its host share: the event listener, the resize that clips rows instead of re-wrapping them, and the grid as coloured rows
        ├── testing/              Test Runner: a background worker runs the project's test tool off the render loop (cargo/pytest/vitest/jest/go/codeql, picked by `registry::runner_for`) and streams parsed cases into the Testing panel
        │   ├── mod.rs           shared NO_RUNNER_STATUS, `suite_pattern` (anchors a suite as `parse::` so cargo's substring filter and the panel's marking cannot sweep `parse_utils::b`), and `regex_escape` (shared by the JS `-t` argv builders and the locator; test titles are arbitrary strings)
        │   ├── codeqltest.rs         `codeql test run` (#578): test packs (a pack file declaring `tests:`, or `extractor:` with tests), `.ql`/`.qlref` tests with a `.expected` beside them as `dir::File.ql` ids, and a streaming parser pairing each result line with its diff or compile errors
        │   ├── dotnet.rs             VSTest discovery and result parsing, and the filters for .NET methods and suites
        │   ├── gotest.rs             `go test -json` (#264): `./pkg::TestName` ids from the module path, the event and `-list` parsers, per-level anchored `-run` selectors, and the cover profile turned into LCOV
        │   ├── failure_site.rs       per-run failure reasons and locations, parsing libtest, pytest, Go and jest/vitest frames to a `file:line` in the user's own code, rejecting registry/`node_modules`/`site-packages`/stdlib locations; the last location in a block wins
        │   ├── locate.rs             test-name → source location: `find_test_source` walks the workspace grepping `fn <leaf>` and ranks by module path, while pytest and JS node IDs grep just their own file; run on a background thread so a big workspace cannot freeze the render loop
        │   ├── model.rs         TestStatus (NotRun/Running/Passed/Failed/Skipped) + TestCase; suite_and_leaf splits a `module::name` path for the tree
        │   ├── nodetest.rs           recognize Node test projects and use Tree-sitter to discover literal Node and Mocha declarations without evaluating project code
        │   ├── registry.rs           data-driven test-runner registry: maps a workspace root to a Runner from the `[[test_runners]]` blocks in bundled + user manifests, skipping runners whose extension is disabled in the Extensions panel
        │   ├── parse.rs              per-tool output parsers — libtest, pytest (plain `-v` lines and pytest-xdist's outcome-first `[gwN]` lines), vitest, jest — with all node IDs normalised to `::` separators so one panel tree serves every runner
        │   ├── worker.rs             the test-runner command layer: RunAll / RunOne / RunFilter / RunSuite / Discover per runner, building each tool's argv and streaming cases over an mpsc channel: what its parts share (`Runner`, `TestRequest` and the numbered `Sent` that carries it, `TestResponse` with the `CoverageError` it carries, `TestWorker`, the handle the app holds, and the `RunControl` and `EpochTx` structs whose fields several parts read); each part is in a file in `worker/` below
        │   ├── worker/          the test runner's feature files, beside worker.rs; each file's `//!` doc says what it holds
        │       └── cargo_tests.rs       attach package and target identities to libtest rows using Cargo artifacts and ordered runner banners, then scope reruns to the chosen executable
        │       ├── commands.rs          cargo's command line, and its build-status lines as progress
        │       ├── control.rs           cancelling a run by killing its runner's process group, as for a thread that crashed
        │       ├── coverage.rs          coverage runs, LCOV, scopes and coverage tool installation in the selected test environment
        │       ├── discovery.rs         listing each runner's tests without running them
        │       ├── dotnet.rs            `dotnet test` child process, VSTest console locale and streaming results
        │       ├── go_and_codeql.rs     `go test -json` and `codeql test run`: their command lines and results
        │       ├── handle.rs            queueing runs and discoveries, cancelling, re-rooting, draining results, and a thread that crashed
        │       ├── node_runs.rs         stream structured node:test events, Mocha JSON reports and the exit status of custom npm test scripts
        │       ├── js_args.rs           vitest's and jest's command lines, and the arguments that pick a test, a suite or a file
        │       ├── main_loop.rs         the worker thread's loop
        │       ├── pytest.rs            pytest's command line: which Python or script runs it, and its verbosity
        │       ├── runners.rs           which runner runs a folder's, a file's or a test's tests
        │       ├── runs.rs              running every test, one, several, or a filter's
        │       ├── streaming.rs         streaming a runner's output, tagged with its request, and its exit code
        │       ├── test_binaries.rs     the cargo test harnesses built, and the one that holds a test
        │       ├── tests.rs             the test runner's own tests
        └── widgets/
            ├── mod.rs
            ├── command_palette.rs   VS Code Command Palette (Cmd/Ctrl+Shift+P): the fuzzy-filtered picker over command_registry.rs; the App's run_command dispatches each entry
            ├── commit_graph.rs       the Source Control COMMITS section: a repo-wide commit graph with box-drawing lane rails, laid out by `git::layout_graph`
            ├── completion_popup.rs  LSP completion popup (anchored at the cursor, ranked once per typed word by subword match and server sort key, deprecated labels struck through at the end, preselected live item honoured (#1528); a list the server marked `isIncomplete` re-asks it on each keystroke with trigger kind 3, keeping the old matches up until the reply replaces them (#1529); `area_for` clamps to the editor pane on all four edges — a popup wider than a narrow pane used to be pushed left past the pane's own edge and paint over the Explorer; rows are sized for label and signature, and `details_area_for` places the selected item's signature and documentation beside the list, or on the far side of it from the caret (#1527))
            ├── signature_help_popup.rs  LSP parameter hints (#1531) use the editor's cell-aware wrap, keeping the active argument in view and showing parameter and signature documentation through `popup_docs`. The counter is drawn after the frame. Arrow keys cycle overloads and `RequestSignatureHelp` returns the chosen signature to the answering server on retrigger. `normalise_signature_help` converts UTF-16 parameter offsets before layout.
            ├── connect_dialog.rs    remote SSH connect modal (host + auth prompt phases)
            ├── confirm_frame.rs     the frame the confirm dialogs share: centred, 50 to 96 columns wide, bordered and titled in the dialog's accent, the warning card laid over it; each dialog gives its title, accent, height and inset and draws its own body
            ├── dependencies.rs       collapsible, language-aware DEPENDENCIES section: shows the workspace's package ecosystems and their packages, resolved off-thread; display-only, gated on detection; the reading is `src/dependencies.rs`
            ├── diff.rs               side-by-side file diffs and Git patches with independent old and new line numbers and whitespace-aware row alignment; also derives hunk ranges and the unified patches behind the diff pane's stage / unstage / revert keys
            ├── editor.rs             the `Editor` type and its constructor, the data types its parts share (undo snapshots, diff inks, tab state and others) and the small helpers every part uses; each feature lives in a file in `editor/` below
            ├── editor/               the editor's feature files, beside editor.rs; each file's `//!` doc says what it holds
            │   ├── align.rs         Cursor Align: padding every caret's selection into one column with spaces at both ends, at the front only (right-aligning the text), or with tabs snapped to the buffer's own tab stops, and padding whole lines so their selection ends line up
            │   ├── brackets.rs      brackets: matching pairs, jumping and selecting to the matching bracket, and highlighting the pair at the caret
            │   ├── comments.rs      comment toggling: line and block comments for each language, JSX comments, and the comment tokens each language uses
            │   ├── diff_view.rs     the diff and merge views: side-by-side and inline diffs, aligned selections and unnumbered patch headers, the three-way merge panes and their accept chips, merge conflicts, and a file as it was at a commit
            │   ├── disk.rs          opening, reloading and saving a file: reading and decoding it, line endings and encodings, outside changes and conflicts, write protection, live EditorConfig rules, and the cleanups on save
            │   ├── folding.rs       folding and indent guides: fold ranges from indentation, language servers and #region markers, hidden lines, and the guides drawn at each indent
            │   ├── gutter.rs        the gutter and its marks: breakpoints, bookmarks, git change marks and blame, the overview ruler, line numbers, and keeping marks on their lines as text moves
            │   ├── highlighting.rs  syntax colouring: background passes with a zero wait from 200 KB, carrying colours across an edit, bracket-pair colours and colour swatches
            │   ├── language.rs      language and indentation settings: picking a buffer’s language, resolving indentation from language defaults, settings, detection, EditorConfig and tab overrides, whitespace display and rulers
            │   ├── line_commands.rs whole-line commands: move, duplicate, delete, join and sort lines, indent and dedent selected row blocks, trim whitespace, replace in place, and converting indentation
            │   ├── lsp_overlays.rs  what language servers report, laid over the text: semantic tokens, inlay hints, links, colours, occurrences, diagnostics, inline values, code lenses and ghost text
            │   ├── mouse.rs         the mouse in the editor: clicks, double and triple clicks, drags, and what lies under the pointer (a word, a diagnostic, a hover region)
            │   ├── multi_cursor.rs  several carets at once: adding carets, selecting occurrences, box and column selection, and distributing clipboard lines and applying word deletion, Tab or a mirrored edit to each caret
            │   ├── navigation.rs    moving the caret and the view: arrows, words, Home and End, pages, Go to Line, scrolling, the minimap and the scrollbar
            │   ├── on_enter.rs      what Enter does: auto-indent, continuing comments and lists, the per-language Enter rules (Markdown, YAML and others), and re-indenting a paste
            │   ├── render.rs        drawing the editor: each row's text, colours and overlays, the caret, selections and search matches, diagnostics, and how wide each character is drawn
            │   ├── selection.rs     selections: making and clearing them, the selected text, linked editing, and expanding or shrinking a selection by syntax
            │   ├── snippets.rs      snippets, mirrored tab stops and their ranges after edits, and Emmet: expanding abbreviations, wrapping, and editing the tag at the caret
            │   ├── span_edits.rs    edits that arrive from elsewhere: language servers, formatters and peers, applied (through `text_edit.rs`) as text spans that keep the caret, the view and the undo history in step
            │   ├── symbol_tabs.rs   symbol tabs and sibling tabs of one file: keeping a symbol tab on its symbol, and sharing split text, history and save state while keeping independent views
            │   ├── tabs.rs          the editor's tabs: opening, closing, pinning and moving them, previews and diff tabs, the tab strip and its labels, and the breadcrumbs
            │   ├── tests.rs         the editor's own tests
            │   ├── transforms.rs    text transforms: changing case, bumping the number at the caret, and transposing characters
            │   ├── typing.rs        typing and deleting: inserting and pasting text, overwrite mode, auto-closed pairs, quotes and tags, and what completion needs to know about the caret
            │   ├── undo.rs          undo and redo for text and spreadsheets: grid history, snapshots with shared text, undo groups and coalescing, the stack limits, and the history a closed tab keeps for when its file is opened again
            │   ├── viewers.rs       files the editor shows rather than edits as text: pictures and SVG, PDF pages, spreadsheet grids and those of an extension's tables (including edits and history across saves), an extension's trees, hex, logs and gzip, SARIF, and the Markdown and notebook previews
            │   ├── wrap.rs          soft wrap and comment boxes: global and per-language defaults, the Alt+Z tab override, the rows each line takes on screen, and drawing and clicking the comment boxes shown between lines
            ├── editor_find.rs        VS Code-style inline Find bar (`Cmd+F`) with match highlight, Enter/Shift+Enter walk, independent case/whole-word/regex controls, regex error messages and a Replace row (`Cmd+Opt+F`); Replace All runs through the same `split_for_highlight` as count and paint; the matching itself is `src/find.rs`
            ├── extensions.rs         Extensions sidebar widget: projects bundled and user manifests into a theme-aware list grouped under BUILT-IN/INSTALLED/AVAILABLE, with pill toggles, +Add, trash, a local filter box and clear/refresh; reports clicks back to App, which owns the state
            ├── file_finder/paths.rs path completion for Quick Open, Open File and Open Folder. A bounded worker reads directory entries, and Enter or Tab waits only for the current query (#1498).
            ├── file_finder.rs   VS Code-style Quick Open (Cmd+P) fuzzy file picker with tiered match ranking (exact filename > prefix > substring > path > subsequence); the index it searches is `src/file_index.rs`
            ├── file_tree.rs          `ignore::WalkBuilder` backed file tree: lazy children, fs-watcher refresh, multi-select, drag-drop, bulk trash, reveal-path, multi-root section rows, sticky scroll and compact folders: what its parts share (`FileTree`, its constructor, and `Node`, the row its fields hold); each part is in a file in `file_tree/` below
            ├── file_tree/        the Explorer's file tree's feature files, beside file_tree.rs; each file's `//!` doc says what it holds
            │   ├── freedesktop_trash.rs  croft's own way into the freedesktop trash: on Android, where the `trash` crate has none, and by a rename alone for the source of a cross-device move, which that crate could copy
            │   ├── decorations.rs     a row's git decoration, name and icon colours, the active indent guide, and ignored or agent-changed paths
            │   ├── deletion.rs        which rows may be deleted, moving entries to Trash, and retaining their specific restore locations
            │   ├── drawing.rs         drawing the rows, icons, guides, sticky band and scrollbar
            │   ├── filter.rs          the tree filter's fuzzy match, and the matched letters bold in a row's name
            │   ├── listing.rs         reading a folder, Explorer order, compact folders, and refreshing children on file system events
            │   ├── move_and_copy.rs   pasting and dropping: a free destination name, no folder into itself, moving and copying
            │   ├── navigation.rs      the arrow, page, Home and End keys, scrolling, expanding and collapsing, revealing a path, and type-to-find
            │   ├── new_and_rename.rs  New File, New Folder and Rename: resolving relative paths within the owning root, checking existing parents and creating missing directories
            │   ├── roots.rs           the workspace roots: replacing the primary, adding and removing the others, and which owns a path
            │   ├── selection.rs       the cursor, the multi-selection and its anchor, and the paths an action takes
            │   ├── session.rs         restoring expanded folders and collapsed roots from a saved session in the background (#1115)
            │   ├── sticky.rs          the folders pinned at the top while their contents scroll
            │   ├── tests.rs           the file tree's own tests
            ├── header_pill.rs   shared section-header pill button (chip-backed codicon affordance + theme colours) used by both the Remote Explorer (+ / refresh) and Source Control (refresh) headers
            ├── captures.rs           the panel group's CAPTURES tab (iTerm2's Capture Output): lines collected by `capture` triggers, with Enter jumping to the originating pane row; pure widget capped at 500 entries, and it also shapes the "Ask Navigator about this line" turn
            ├── history_popup.rs      `Ctrl+Shift+H` command-history popup over command_history.rs: query line, newest-first deduped results with exit/duration/cwd meta, `Ctrl+R` scope filter
            ├── hover.rs         shared hover-feedback helpers (pointer hit-test + theme-aware row-hover background) used by the side panels, header pills and Markdown preview links
            ├── popup_docs.rs        inert Markdown rows for symbol hovers and completion details, including language-tagged code and inline formatting (#1027)
            ├── hover_popup.rs        anchored 300 ms-dwell popup: LSP hover, tab-path tooltips and compact button hints off one `ui_tooltip_at` dispatch; also renders Peek Definition (Alt+F12) as a caret-anchored excerpt that Enter converts to the real jump
            ├── open_editors.rs  collapsible OPEN EDITORS section: the open editor tabs projected from EditorTabs each frame (dirty dot, active highlight), click-to-activate; one of the Explorer sub-views toggled by the ⋯ "Views and More Actions" menu on the EXPLORER title line
            ├── outline.rs            collapsible OUTLINE section under the file tree: the active editor's symbol tree, painted instantly from tree-sitter and refined by the LSP documentSymbol reply, with `apply_outline_symbols` the sole judge filtering on active path and exact edit-seq
            ├── osk.rs                on-screen keyboard for Termux: a bottom-docked tappable band synthesizing KeyEvents through `handle_key`, with shift, symbol pages, caps lock and a split foldable layout
            ├── output.rs             the panel group's OUTPUT tab: a read-only viewer over the `output.rs` bus with a channel dropdown, minimum-level filter, RPC trace toggle and clear action, auto-following the tail; the dropdown windows and scrolls long channel lists
            ├── problems.rs           the panel group's PROBLEMS tab: aggregated workspace diagnostics with severity, text and group-by-file filters, plus build problem matchers scanning finished command output
            ├── ports.rs              the panel group's PORTS tab: the registry of detected loopback ports with a `⇄ host` marker for forwarded remote ports; pure widget, App runs open/forward/copy/stop, and `reconcile_live` compares against every loopback listener, never the pane-subtree scan
            ├── process_picker.rs centered selectable list of attachable Python 3.14+ processes for "Debug: Attach to Python Process"; selecting one has the App spawn `pdb -p <pid>` in a PTY
            ├── remote.rs        Remote (SSH) sidebar widget with empty-state hero illustration
            ├── run_debug.rs          Run and Debug sidebar widget: the Run button empty state, and when a session is live the call stack, expandable variables, watches and console results, a debug console and a `❯` REPL prompt; the App builds the rows and maps clicks back to frames and variables
            ├── run_debug/repl.rs     in-memory workspace history, multiline paste and the Debug Console completion list
            ├── testing.rs            Testing sidebar widget: one header per suite, assertion messages and pass/fail/skip glyphs, the Activity summary line, and the failing-test count feeding the beaker activity badge
            ├── scrollbar.rs     shared vertical- and horizontal-scrollbar geometry
            ├── search.rs        the Search view (query/replace/include/exclude inputs, results and Replace All): the `SearchPanel` type, its constructor and the types its parts share (`SearchField`, `SearchToggle`, `SearchProgress`); the engine it drives is `src/search.rs`; each feature lives in a file in `search/` below
            ├── search/          the search panel's feature files, beside search.rs; each file's `//!` doc says what it holds
            │   ├── fields.rs        the input fields: caret, selection, typing, focus, the Replace and details rows
            │   ├── hit_test.rs      what a click or the pointer lands on: toggles, buttons, fields, result rows
            │   ├── render.rs        drawing the panel and each input field
            │   ├── replace.rs       Replace All checkpoints each resolved target before writing and verifies both versions before Undo, skipping dirty files and paths outside the workspace roots
            │   ├── results.rs       the results list: hits in order, counts, selection, scrolling, the mode toggles
            │   ├── tests.rs         the Search view's own tests
            ├── shortcuts.rs     F1 shortcuts modal: every binding grouped by pane, scrollable
            ├── branch_picker.rs Branch picker with purpose-specific titles, hints and eligible refs for checkout, merge, rebase, delete and create-from. Only checkout offers to create a new branch. Merge, rebase and create-from keep fetched refs alongside local ones and put the upstream first. The app checks the repository and tip again before a confirmed force deletion.
            ├── input_prompt.rs  single-line text modal for SCM ops that need a typed value (clone URL, branch rename, remote name/URL, tag name), tagged by `InputPurpose`; `InputPrompt::confirm` is the same box with no field, a Y/N question (trash, uninstall, remove, consent) that nothing typed can answer
            ├── list_picker.rs   generic single-choice picker for SCM ops that act on one of a git-owned list (apply/pop/drop a stash, delete a tag, remove/push-to a remote), tagged by `ListPurpose`
            ├── picker_colours.rs the colours the pickers draw with on a boxed theme, each named for what it paints (border, body, text, prompt, dim, detail, selection); every use still passes through `Theme::ui`
            ├── picker_query.rs  the query field the pickers share: inserting and removing a character at the caret, and moving the caret, counted in characters; each picker keeps its own text and caret and decides what an edit does to its results
            ├── picker_rows.rs   what the eight pickers share under the mouse: the wheel moves the selection three rows, a press outside closes the picker, a left press on a row takes it; each picker says only how it closes and what taking a row does
            ├── scm_menu.rs      the Source Control "⋯" title menu: a static tree of leaves + one-level fly-out submenus (Commit/Changes/Pull-Push/Branch/Remote/Stash/Tags); every leaf is an `ScmAction` dispatched in `App::dispatch_scm_action`
            ├── surface.rs            pane and overlay chrome for a `surfaces` theme (Croft Loch), painted with the theme's `Tones`: padding frames on the bordered inset, hairline seams, section hairlines, the focused pane's rule and the overlay card with its shadow
            ├── source_control.rs     Source Control sidebar widget: multi-root REPOSITORIES overview, branch summary, commit input, change list, inline stage/unstage/discard actions, commit split-button and menu: what every part shares (the `SourceControlPanel` type, its constructor and the row action areas); each feature lives in a file in `source_control/` below
            ├── source_control/       the Source Control panel's feature files, beside source_control.rs; each file's `//!` doc says what it holds
            │   ├── buttons.rs        the primary button every view draws, the Commit split button, their colours and hover
            │   ├── change_list.rs    the change list: git's status, selecting and moving through rows, scrolling, and its layout
            │   ├── clicks.rs         what a click lands on: the header pills, the branch, a row's action icons and the buttons
            │   ├── commit_menu.rs    the Commit button's dropdown: its items, labels and icons, and the clicks that open and pick from it
            │   ├── empty_state.rs    the "No repository detected" card and its Git fork drawing
            │   ├── message.rs        the commit message box: typing, the caret across subject and body, git's prepared message, and clearing it
            │   ├── palette.rs        the panel's colours and glyphs, and the width of a row's action icons
            │   ├── render.rs         drawing the panel: header, branch, message box, Commit button, change list and feedback, with space reserved for the first change and its staging controls
            │   ├── repositories.rs   the multi-root REPOSITORIES overview: its rows, drawing them, and the click that picks one
            │   ├── tests.rs          the Source Control panel's own tests
            ├── symbol_picker.rs VS Code "Go to Symbol in Editor" (Cmd/Ctrl+Shift+O): a fuzzy picker over the active file's outline symbols (kind-iconed, depth-indented); a `:` prefix switches to Go to Line; the App jumps via go_to_definition
            ├── workspace_symbols.rs  Go to Symbol in Workspace picker: query fans out to every running server as `workspace/symbol`, rows show kind icon, name and workspace-relative path; Enter opens the definition
            ├── terminal.rs           the embedded terminal pane (`portable-pty` + `alacritty_terminal` drawn through ratatui): the `PtyTerminal` type, the scrollback size, and the structs its parts share (selection anchors, marks, images, notes, captured rows, the scroll clock); each feature lives in a file in `terminal/` below
            ├── terminal/             the terminal pane's feature files, beside terminal.rs; each file's `//!` doc says what it holds
            │   ├── annotations.rs   notes pinned to output, and the text under a masked secret for click-to-reveal
            │   ├── backend.rs       the local PTY, adapter-owned debug terminal or session host behind a pane, waiting on its output, resizing it, noticing it exit, and shutting it down
            │   ├── captures.rs      what a clear wipes away: spotting a program clearing the screen, keeping the rows it cleared, finding a captured line again, and the rewind buffer
            │   ├── clock.rs         the scroll clock and row times: how far output has scrolled, which keeps selections and notes on their text, and the time each row was printed
            │   ├── commands.rs      shell integration: the prompt and command marks the shell reports, finished commands and their decorations, a command's input and output text, jumping between prompts, and the prompt line as typed
            │   ├── images.rs        pictures a program prints into the pane: keeping them and placing them on the grid
            │   ├── input.rs         writing to the pane: typed input, pastes and bracketed paste, and the clipboard sequences
            │   ├── mouse.rs         mouse reporting: whether the program in the pane asked for mouse events, a click, drag or wheel encoded as the report it expects, and which grid cell a screen point falls on
            │   ├── overlays.rs      what is painted over the text: find matches, quick-select hints, trigger highlights, problem-matcher watches, links and the colour palette
            │   ├── processes.rs     the pane's processes: the shell and the foreground process, their names, command lines and working directories (asked of `proc/info.rs`), and changing directory
            │   ├── render.rs        drawing the pane: each cell's text and colours, selections, overlays, decorations and notes
            │   ├── scroll.rs        scrolling and resizing: the scrollback offset, scrolling to a line, clearing the screen and scrollback, and reflowing the grid on resize
            │   ├── selection.rs     selecting text: making, extending and clearing a selection, words and blocks, keeping it on its text as output scrolls, alt-screen selections, the copy cursor, and the text a selection holds
            │   ├── shell_env.rs     the environment a pane's shell starts in: shell integration for each shell, the terminal and locale variables, and croft's helpers on PATH
            │   ├── spawn.rs         starting a pane: spawning the shell or a program with its own environment, attaching to a hosted pane, the reader thread that parses its output, and replaying a saved transcript
            │   ├── status.rs        the pane's state the app reads each frame: its label and name, the agent in it, its reported status and progress, bells, notifications and ports, and whether it is quiet or untouched
            │   ├── tests.rs         the terminal pane's own tests
            │   ├── text.rs          reading the grid as text: visible and wrapped lines, logical rows across soft wraps, find lines, and the screen as ANSI with its colours
            ├── update_popup.rs   the update popup as a card in the manner of Ghostty's: glyph and title, a label / value grid of the release, rounded pill buttons with the one primary action flush right, and a link row under a divider; framed per theme (gradient box, `surfaces` card, accent line) and pure, handing back where each control landed
            ├── timeline.rs      collapsible TIMELINE section: the active file's git history (`git log --follow`) fetched off-thread, two rows per commit (summary + author/age), click-to-open the commit's diff; a ⋯-menu Explorer sub-view
            ├── view_cx.rs        `ViewCx`, what a side-bar or panel view draws with this frame (the theme, whether it has the keyboard, the cell under the pointer), built by the app when it draws and passed to the view's `draw`, so no view keeps a copy that can go stale; the Explorer's sections (OPEN EDITORS, OUTLINE, TIMELINE, DEPENDENCIES, the agent lane) the panel's PROBLEMS, OUTPUT, PORTS and CAPTURES, and the side bar's Remote, Extensions, Testing and COMMITS take it so far, and the secondary side bar draws its Outline with one that says unfocused
            └── zoxide_jump.rs   Cmd+Z zoxide jump popup: fuzzy directory jumper that re-roots + cd's the terminal, showing the pinned release, destination, shell-hook offer and last failure
tests/cli.rs             integration tests for the CLI surface
extensions/              the extensions whose programs are built here, a folder with a manifest each (docs/EXTENSIONS.md, #3095)
scripts/pack_extension.py  packs such a program for a target, and lists the archives for the signed index
scripts/build_app.sh     builds and packs croft's own window: `Croft.app` on macOS, a tarball for `~/.local` on Linux
```

## Module notes

The tree above is the index. This section carries the design reasons behind the
modules that have them - why an approach was chosen, and which failure forced it.

### terminal.rs

The integrated terminal pane: `portable-pty` plus `alacritty_terminal` rendered through ratatui, with selection and scrollback on top. `terminal.rs` keeps the `PtyTerminal` type and the structs its parts share; each feature's code is in a file in `terminal/`, named at the end of its paragraph below.

**Pane order and live drag-reorder.** Pane order lives in `App::terminals`. A pane can be dragged by its name pill side-by-side, or by its rail row in maximize mode. `App::move_terminal` keeps the active pane pinned to its terminal, and re-seats each pane's `last_area` in SLOT order. The rect is a slot's geometry but it lives on the terminal object, and the main loop drains the whole mouse burst before drawing. Without the re-seat, the next motion report over the same cell would resolve to the pane that just left it and swap the two back. In maximize mode neither positional rule holds: there is exactly ONE live rect, and it belongs to whichever pane was active at the last PAINT — the press and the drag are drained together, so that is not the dragged terminal. The drag leaves the dragged terminal active, so the live rect is found and seated on the pane the reorder leaves active. The session write is marked and flushed once per tick rather than run per motion report.

**Shutdown.** `Drop` kills AND reaps the shell. `portable-pty`'s SIGKILL escalation never waits, so a HUP-trapping shell left a zombie per closed pane. It then wakes the reader through a shutdown pipe it polls beside the pty fd, and joins it. EOF alone is not a reliable wake: on Linux a background job keeps the pty slave open after the shell dies, and a bare blocked `read` would hang the join — and the UI — for as long as the job runs. Code: `terminal/backend.rs`.

**Shell exit (#912).** The tick calls `poll_exit` on every pane: it reaps the shell with `try_wait` (it stayed a zombie for the pane's whole life before), waits for the reader to finish so the footer lands under the last output, or 500 ms when a background job holds the pty open, and paints `[Process exited with code N]`. A pane host sends the code in its `Exit` frame instead. The app closes a shell pane that exited, as VS Code does, unless the pane was awaiting a task's or fenced block's outcome (the exit code becomes that outcome and the pane stays to be read) or it is the last pane. A kept pane takes no input: a key closes it, or starts a new shell in the last pane. `Drop` never signals a reaped shell, whose pid may have been reused. Code: `terminal/backend.rs`.

**Mouse-wheel forwarding.** `mouse_reporting()` reports whether the child enabled a tracking mode (`TermMode::MOUSE_MODE`). `report_mouse()` and the pure `encode_mouse_report()` emit an SGR (1006) or legacy X10 report. `App`'s wheel handler forwards the notch as a wheel report when the child tracks the mouse, so the child scrolls its own buffer — unless `Shift` is held, which scrolls croft's scrollback. A child that doesn't track the mouse still gets the arrow-key fallback. Code: `terminal/mouse.rs`.

**Left-button forwarding.** The LEFT button is forwarded the same way. `App::handle_mouse`'s Down(Left) arm sends the press when `report_mouse` accepts it (child tracking, cell inside the grid, Shift not held) and records the pane in `App::terminal_pointer_forwarded`. The Drag arm sends motion to that pane when the child asked for it (`mouse_motion_reporting`: 1002/1003). Otherwise — for a click-only 1000 child such as Claude Code — it anchors croft's own selection at the remembered press cell on the first motion and extends that pane's selection directly, bypassing the generic drag path, which extends the ACTIVE pane's selection where Cmd+] can move that mid-drag. The Up arm sends the release either way. Both are clamped to the pane's grid via `clamp_to_grid`, so a pointer that leaves the pane reports the edge cell rather than leaving the child with a button it thinks is still held. Code: `terminal/mouse.rs`.

A gesture that stayed the child's skips click-to-move, copy-on-select and the annotation/secret popups; one that became a selection falls through to the normal mouse-up. The Cmd/Ctrl link-open runs before the forward, so it still wins over a tracking child. Shift+click bypasses the forward and makes croft's own selection; Shift+click on an existing selection extends it. Middle and right clicks are not forwarded, since they mean paste and context menu.

**Selection drift correction.** Selection and copy-cursor coordinates are down-anchored grid lines, re-based every frame against a monotonic scroll clock. The clock is a one-cell tracer selection parked in alacritty's own (otherwise unused) `Term::selection` slot, which alacritty rotates on every scroll including ring rotation after scrollback saturates — the point where `history_size` freezes and can no longer serve as the clock. History growth is the fallback for the rare windows where a clear kills the tracer, and the alt screen freezes the clock. Code: `terminal/selection.rs`, on the scroll clock in `terminal/clock.rs`.

**Alt-screen selections.** A selection made ON the alt screen instead carries an `AltSelAnchor` content fingerprint: the full text of its rows. Alt-screen apps such as Claude Code scroll by repainting, so every rebase re-finds the rows by the exact-row count per candidate shift. That is at least 2 exact rows when the block has two, at least 1 non-blank otherwise, with ties broken to the shift whose captured neighbour rows also match — so a one-row selection on a repeated divider row follows its own copy, not the nearest lookalike — and then to smallest movement. App chrome like Claude Code's input box or floating pills overdraws rows anywhere in the block as scrolling slides it underneath, so partial survival anchors by however many exact rows remain. Code: `terminal/selection.rs`.

Only the surviving rows are painted, using `visible` per-row column clips. A row part-covered by a pill keeps BOTH intact ends via `partial_overlap_cols`: paint-only credit at the anchored shift, trailing-blank runs stripped, at least 4 solid chars per end, and no minimum share, so a mid-row pill leaves under-half ends lit. Overlapping ends — an animated counter mid-row — keep the row whole. Drift is measured against `AltSelAnchor.top`, the anchor's OWN remembered position, never the selection's top, which mid-drag is the pointer, and walked upward drags' anchors one row down per event. Copy is served from the remembered extract whenever the block is not fully live.

While a mouse drag is held (`drag_selecting`, ended by `end_drag` from the app's mouse-up) the selection never goes dormant and follows the pointer over whatever the grid shows — drags start on blank or animated rows whose anchors can't match — with the definitive anchor captured at release. It goes dormant (hidden, coordinates frozen) when no run survives, revives when the content returns, and dies when the app leaves the alt screen. Edge-drag autoscroll on the alt screen forwards wheel reports to a mouse-tracking app — it scrolls, the anchor drags the selection, the head re-pins to the edge — instead of scrolling nonexistent scrollback.

**Find in terminal.** `Cmd+F` works everywhere, plus `Ctrl+F` off macOS only: on macOS Ctrl+F is a control byte the child owns and reaches it as 0x06, matching VS Code and iTerm2. Find reuses `editor_find`'s match helpers over `find_lines_and_clock()`, which returns the whole grid plus scrollback as logical lines (`FindLine`: soft-wrapped rows joined, with the absolute `Line` of each line's first row and its rows' lengths) and the scroll-clock reading, under one lock, so a match the pane's width cut in two is still found and painted on both rows. `App::terminal_find` holds the query and is bound to the pane it opened on, like quick-select and copy mode (`terminal_find_pane`, per-frame invariant plus sibling-click close; closing clears every pane's highlight). `set_search` and `set_current_match` drive the render-loop highlight, with the active match clock-stamped so it rides streaming output, and navigation re-bases its anchor before walking. `scroll_offset_for_line()` centers the active match in the viewport. Code: `terminal/text.rs` (the find lines), `terminal/overlays.rs` (the matches), `terminal/render.rs` (painting them) and `terminal/scroll.rs` (centering the active one).

**Wide characters and text extraction.** Wide chars (CJK, emoji) occupy a `WIDE_CHAR` cell plus a spacer cell. `row_text_and_cols()` skips the spacers and returns a char-index → grid-column map, so copy and search read contiguous text while highlights still land on the right cells. `extract_selection_text` consults the WRAPLINE flag when joining rows: a soft-wrapped logical line copies as ONE line — and is stored that way in the durable history and pinned that way in the sticky header — while only hard row breaks keep their newline. Code: `terminal/text.rs` and `terminal/selection.rs`.

**Hyperlinks and the bell.** OSC 8 hyperlinks surface via `hyperlink_at` and `hyperlink_at_screen`, checked by the app's Cmd/Ctrl+click before the plain-text URL regex. Only http/https URIs open: the cell can carry any scheme behind unrelated visible text, so `open_detected_url` refuses non-web links and surfaces the real destination in the status line. BEL latches into a flag the app drains per tick (`take_bell` → status bar). Code: `terminal/overlays.rs` (links) and `terminal/status.rs` (the bell).

**Explorer re-root seeding.** An Explorer re-root seeds `cd` into the active pane only when `cwd_seed_is_safe()`. That means either the shell owns the tty's foreground group (`foreground_is_shell`, tcgetpgrp vs shell pid), or the pane is still in shell startup — nothing ever written toward the child's stdin (`input_seen`) and no OSC 133 mark recorded — where a non-shell foreground group can only be rc startup, and the seed queues as type-ahead for the first prompt. Gating on `foreground_is_shell` alone skipped the seed whenever Make Root landed inside the startup window. Code: `terminal/processes.rs`.

**Command decorations.** OSC 133 marks are anchored on the scroll clock like annotations and images: `(line_rec, clock_rec)`, stable past scrollback saturation. A destructive clear drops the marks whose content it erased, so no phantom dots resurface. `pair_decorations()` folds the mark stream into one `CommandDecoration` per finished command: prompt line, exit code, and duration measured 133;C→133;D in the reader thread. A `CommandEnd` with no pending `CommandStart` is dropped, which filters a second integration layer's duplicate marks. The render loop paints each as a dot on the pane's left border — blue for ok, red for fail. `decoration_at_screen` hit-tests clicks and opens the decoration menu (Copy Output / Select Output / Re-run Command, headed by exit code and `human_duration`); `⌘K ⇧C`, `⇧S` and `⇧R` apply the same to the last finished command. The record carries the `PromptEnd` cell and the `CommandStart`..`CommandEnd` span, so `command_input_text`, `command_output_text` and `select_command_output` can extract or highlight exactly the typed command and its output. `drain_finished_commands` feeds the app's long-command notification for unfocused panes. Code: `terminal/commands.rs`.

**Quick-select and triggers.** Quick-select (Ctrl+Shift+Space) pushes `HintSpan`s in via `set_hints`; the render loop paints match spans green and overlays black-on-gold label cells through the same colmap (see quick_select.rs). Trigger highlights ride the same per-row pass from the `set_triggers` Arc (see triggers.rs). Code: `terminal/overlays.rs`, painted in `terminal/render.rs`.

**Pane inline images.** OscSniffer also captures iTerm2 OSC 1337 `File=…;inline=1` payloads with a dedicated multi-megabyte carry cap; alacritty drops the sequence, so the tee is the only survivor. Images are anchored on the scroll clock like annotations (`(line_rec, clock_rec)`), so the picture rides ring rotation past scrollback saturation. `pane_images()` surfaces them with their current grid line. A destructive clear drops them — the pane's Clear, and program-emitted wipes via WipeSniffer over the raw bytes, where ED 2 erases on-screen anchors, ED 3 scrollback ones and RIS both; the sniffer tracks alt-screen transitions positionally within each chunk and ignores only wipes that land while the alternate screen is active. The app's `update_terminal_image_overlay` bakes the active pane's newest image through the standard ImageOverlay pipeline (`fit_image_auto` → `build_inline_image_z` at `KITTY_Z_BELOW_TEXT_AND_BG`, unique `KITTY_ID_TERMINAL` slot, clear latch in `consume_any_image_clear`). It reuses the baked payload on a pure anchor move (same seq, pane and cell size — no per-row re-decode), yields to an open context menu on iTerm2/Sixel like the editor preview, and hides the image when the anchor scrolls off screen, in the alt screen, or when the panel is hidden. Code: `terminal/images.rs`, captured by the reader thread in `terminal/spawn.rs`.

**Colors and scrollback.** Named and Indexed 0-15 cell colors render through the theme's 16-color ANSI palette (`set_palette`, VS Code dark defaults, `ansi` array override in `[[themes]]` manifests). Shift+PageUp/PageDown/Home/End drive keyboard scrollback, and all four fall through to an alt-screen program, End included. Scrollback depth comes from `terminal_scrollback` in config.json at spawn. Each pane can record its recent output for rewind (`src/rewind.rs`), bounded by one budget that all panes share and split evenly (`terminal_rewind_mb` in megabytes; unset or `0` is off, since nothing replays the buffer yet), counting each recorded chunk's bookkeeping as well as its bytes. A pane that closes frees its buffer and gives its share back to the others. Code: `terminal/overlays.rs` (the palette), `terminal/scroll.rs` (scrolling), `terminal/spawn.rs` (the scrollback depth, the rewind budget, and the reader thread recording output), `terminal/captures.rs` (the rewind buffer) and `terminal/backend.rs` (freeing it when the pane closes).

**Narrowing a pane (#1857).** alacritty reflows every row wider than a narrowed pane onto the row below, which splits each row of a Rich panel or a table in two and moves its right border halfway along the next row. `resize_term` cuts a row the program ended itself at the new width instead, and keeps the cells it cut past the row's last shown column, where nothing draws or writes; widening shows them again. Every cell of a clipped row carries a bit alacritty leaves unused (`CLIPPED`). Writing a cell replaces its flags, so a row that is no longer fully marked was written to while cut, and drops what it kept rather than bring a stale end back after its new content. Soft-wrapped lines and the cursor's row still reflow. Narrowing would reflow what a row keeps, so it is taken off first and put back after alacritty's resize onto the marked rows, matched from the bottom since a full scrollback drops the oldest. The pane host's model resizes the same way, so a reattach redraws the rows the pane showed. While a full-screen program holds the alternate screen the primary screen is out of reach, and a resize reflows it as before. Code: `terminal_grid.rs`, the model the pane widget and the pane host share.

**Persistent panes.** With `terminal_persistent_panes` on (Linux and macOS), a shell pane's PTY lives in a `croft pane-host` process (`src/pane_host.rs`) instead of in croft. The pane is its client over a unix socket, in session-host's framing. A demux thread turns the host's frames back into a pipe, so the reader thread reads it exactly as it reads a PTY. The pane reads the foreground group from the process table (`/proc/<shell>/stat` on Linux, `proc_pidinfo`'s `e_tpgid` on macOS), having no master fd. The host keeps its own terminal model, so a client that attaches is sent the screen, scrollback, alternate screen, input modes and cursor redrawn. Closing a pane sends `Kill`; a croft that dies leaves the hosts, and `terminal_sessions.json` records each pane's host socket so the next launch reattaches (`PtyTerminal::attach_hosted`), falling back to a fresh shell and transcript. Code: `terminal/backend.rs` (the hosted backend and its demux thread), `terminal/spawn.rs` (starting or attaching a hosted pane, `attach_hosted`) and `terminal/processes.rs` (the foreground group from the process table).

**Broadcast input.** Broadcast input (Cmd+K I) lives in the app: `write_terminal_key` and `paste_terminal_input` mirror shell-bound input to every non-excluded pane. Keystrokes are encoded per pane because DECCKM is per-PTY state — a zsh pane gets SS3 arrows while a bash pane gets CSI. The focused pane always receives its own input, and `broadcast_excluded` is the per-pane opt-out (Cmd+K Shift+I). Enabling routes through a red confirm modal, receiving panes wear a red ⇶ name pill, and closing down to one pane switches broadcast off. Code: the app; the pane's side is in `terminal/input.rs`.

**Block selection and copy mode.** Selection carries a `block` flag for copy mode's Ctrl+V rectangle: `block_bounds` min/maxes rows and columns independently, `cell_in_block_selection` paints, and `block_selection_text` extracts the same column slice per row. Copy mode itself is app state (`App::terminal_copy_mode`, Ctrl+Shift+Y) driving `set_selection` and `set_copy_cursor` — a green modal block painted last in the cell loop — with vi motions over `row_text` and `grid_bounds`. Each keypress first folds the scroll clock's movement since the last key into the stored coordinates, so motions continue from the re-anchored highlight instead of teleporting back to stale lines. The mode is bound to the pane it opened on: activating a sibling pane closes it, tmux-style, rather than folding that pane's independent clock into the coordinates. `w`, `b` and `e` all wrap across rows like vim. Code: `terminal/selection.rs`, with `row_text` in `terminal/text.rs` and `grid_bounds` in `terminal/scroll.rs`.

**Command history and OSC 7 trust.** The reader thread reads the typed command (`last_command_input_text` over the B→C span) at the 133;C mark, while it is still on screen: a `clear; make` has erased it by the time the command ends (#876). At the 133;D mark it sends that text with the OSC 7 cwd as a `FinishedCommand` down the drain — the durable command history's feed. OSC 7 paths are trusted for LOCAL filesystem use (split-in-cwd, session save) only via `local_shell_cwd()`. That requires the reporting host to be this machine (`command_history::is_local_host`: full-hostname match after one mDNS `.local` strip, or the bare short name — never first-label vs first-label) AND the claimed path to name the directory the kernel says the shell is in (`cwd_of_pid`, canonicalized so macOS's /tmp → /private/tmp symlink still matches). PTY bytes carry no author and a foreground job can print a claim and die before the bytes are parsed, so no tty-ownership sample establishes provenance; a forged claim equal to the kernel's truth grants nothing. The zsh and bash shims percent-escape `%` in `$PWD` (fish always escaped) because the sniffer percent-decodes every report, and the bash DEBUG-trap guard joins an ARRAY `PROMPT_COMMAND` with `;` (scoped IFS) so empty Enters never fabricate a command. Code: the reader thread in `terminal/spawn.rs` and `terminal/commands.rs`; `local_shell_cwd` and `cwd_of_pid` in `terminal/processes.rs`; the shell shims in `src/shell_integration.rs`.

**Close undo and session persistence.** Closing a pane parks it in `App::closed_terminals` for a 10s undo window; Cmd+K ⇧T restores process plus scrollback. The tick reaps expired parks, whose `Drop` then kills the child. The panel layout persists across restarts via terminal_session.rs.

**Progress gauge.** OSC 9;4 progress renders as a gauge over the bottom border's glyphs: heavy strokes in the state's colour (blue, red, yellow), with a wall-clock-phased sweeping segment for indeterminate. The name pill appends the percent when painted. It is held in a shared slot the reader thread writes and clears. Code: `terminal/status.rs`, drawn in `terminal/render.rs`.

**Timestamps gutter.** The reader thread stamps rows by content id keyed on the shared scroll clock (clock reading plus cursor grid line — stable through scrollback saturation, frozen across alt-screen trips, never wiped by a cursor-up redraw), at chunk granularity, into a bounded BTreeMap. The "Terminal: Toggle Timestamps" palette command paints each stamped row's HH:MM:SS (libc `localtime`) down the right edge, amber with a warning mark when a row landed `STALL_GAP_MS` after its predecessor. Code: `terminal/clock.rs`, drawn in `terminal/render.rs`.

**Sticky command header.** When the view is scrolled so the top row falls inside a command's output with its prompt above the view, the typed command pins to the pane's top row with the scroll depth. The text comes from the decoration span for finished commands, or the newest `CommandStart`'s B→C span for the running one. Code: `terminal/render.rs`.

**Click-to-move prompt cursor.** `prompt_click_arrows` maps a plain click on the cursor's own prompt row (newest mark = 133;B) to synthesized ←/→ sequences, clamped to the typed span. The app's mouse-up hook writes them pane-locally, never broadcast. Code: `terminal/commands.rs`.

**Annotations.** Cmd+K N on a selection creates a `PaneAnnotation` span anchored on the scroll clock like selections: `(line_rec, clock_rec)` captured when the prompt OPENS, so rows streaming while the note is typed don't shift the pin. They are GC'd off the scrollback floor and rendered amber and underlined, under the cursor, selection and find layers. A plain click pops the note in a `HoverPopup`, Cmd+K N over a note edits it, and Cmd+K ⇧N deletes it — all via `PromptKind::AnnotateTerminal`. Code: `terminal/annotations.rs`.

**Host accents.** The app matches each pane's `shell_host()` against the compiled prefs rules per frame and sets `accent` and `accent_badge`. An accented pane's border wears the rule colour over the focus blue with the gradient suppressed, the name pill goes black-on-accent with a warning mark, and the badge paints dim top-right. Code: `terminal/status.rs`, drawn in `terminal/render.rs`.

**Collapsing a pane.** The `‹` header button, Cmd+K `[`, or the pane menu sets `PtyTerminal::collapsed` — a flag on the PANE rather than a set of indices held by the app, since indices shift on a close or a reorder and a stored one comes to name a different terminal. `terminal_pane_constraints` turns the flags into the row's widths: `Length(1)` per collapsed pane and `Fill(1)` for the rest, deliberately not `Ratio(1, k)`, which is a share of the WHOLE row and would ask the solver for more columns than exist. A collapsed pane is NOT rendered, and that is what preserves it: rendering is what resizes the PTY, and `resize` clamps to two columns, so painting a folded pane would quietly rewrap its running shell rather than erroring. `paint_terminal_collapsed_strip` draws the one-column strip (expand chevron, then the pane name down the column, single-width characters only) and records `terminal_strip_rects`, so a click anywhere on it expands. At least one pane is always expanded: `toggle_terminal_collapse` refuses to fold the last one, and `close_terminal_at` calls `ensure_a_terminal_pane_is_expanded`, because closing the expanded pane reaches the same state from the other side. Collapse and maximize are orthogonal — maximize ignores the flags rather than clearing them — and the state is session-scoped, never written to the terminal session store.

**Grid dump.** Cmd+K D dumps `grid_lines()` (blank tail trimmed) into an `open_text_buffer` scratch editor tab named after the pane. Code: `terminal/text.rs`.
### editor.rs

A tree-sitter highlighted editor with a full write path, mouse-drag selection, native-clipboard copy and cut, plus image, PDF and spreadsheet preview tabs. `editor.rs` holds the `Editor` type, its constructor and the data types its parts share; each feature below lives in its own file in `editor/` (#2062), named in the tree above.

**Canvas backgrounds.** The CSV and diff canvases fill with `canvas_bg`: `Reset` on iTerm2 to inherit the SetColors session bg, and the theme's `editor_bg` on every other host, where `Reset` would override the frame prefill and leave a host-black island. The image and PDF canvas uses `image_canvas_bg` instead — still `Reset` on Kitty hosts, because the preview sits at `KITTY_Z_BELOW_TEXT_AND_BG` and Kitty paints any cell with a non-default background over an image that deep, so an explicit fill would hide the picture behind its own canvas. The themed look survives via the bake's theme-bg letterbox.

**Minimap.** The minimap rasterizer is `minimap_rgba`. Where the terminal cannot draw images, `App::render_text_minimap` folds the same raster into braille cells (`braille_minimap`, 2x4 dots a cell, four source columns a dot) instead (#1231).

**Highlighting off the keystroke path (#850).** tree-sitter-highlight parses the whole buffer from scratch on every call, tens to hundreds of milliseconds on a large file, and that pass used to run inside every edit. `recompute_highlights` now carries the current spans and bracket colours through the edit at once, then hands the text to a worker thread (`run_highlight_pass`, which also runs the bracket scan against the grammar's string and comment ranges). `carry_highlights` diffs the buffer against the text the spans describe: lines the edit left alone keep theirs, and in the edited stretch the text before and after the change keeps its colours, a span the change falls inside stretches over it, and new text stays uncoloured until the pass lands. Every carried offset stays inside its line and on a char boundary. An interactive edit waits for its pass only below 200,000 bytes (including line breaks) and when the last pass fit `HIGHLIGHT_INLINE_BUDGET` (8 ms), so a small file still colours each keystroke in the same frame and a large one never makes it wait. A pass that does not fit lands on a later tick through `App::poll_highlights`, which polls every tab in every group, and bumps `highlight_generation`, which the minimap's bake is keyed on. One pass runs per buffer at a time. Edits made while it runs are carried, and when it lands a single follow-up pass picks them all up, so a burst of typing costs a pass or two rather than one per key. A pass is dropped when the buffer changed language or the theme changed after it started. `Editor::historical` waits for the whole pass, since it is built off the UI thread and no tick polls a scrubber view. The worker reuses the previous parse tree for grammars that support incremental parsing. Markdown, HTML, Vue and Svelte use the full pass for their embedded languages.

**Code folding.** Folding is indentation-based. `fold_range` drives a gutter chevron. `is_line_hidden` binary-searches `hidden_ranges`, the merged spans rebuilt on every write to `folded` — it runs per rendered row per frame, so deriving it from the fold set there made Fold All on a large file cost millions of iterations a frame. The render's row builder skips hidden lines, and cursor movement steps OVER a collapsed block. `reveal_cursor_fold` guarantees the caret is never left on a hidden line: it runs from `pin_on_edit` so no edit lands on one, and again at the top of the render, where every direct `cursor_row` setter converges (Go to Definition, search, Ctrl+G, a restored session) and where a caret with no painted row would otherwise leave nothing drawn at all. `open` drops fold state — line numbers into the old file — only when the incoming path DIFFERS, since `open` is also the same-path reload behind every FS-sync sweep, and dropping it there popped the user's blocks open whenever anything rewrote the file.

**Debugger inline values.** This is VS Code's `debug.inlineValues: auto`. On `InspectionUpdated` the app feeds `inline_locals` — the Locals-named scopes' already-fetched variables, with the first scope as fallback — into `set_inline_values_from_locals`. That annotates each line from the enclosing fold header down to the stop that mentions a local as a whole identifier (`identifier_tokens`) with a capped, middle-elided `name = value` trailer. It is painted like the blame trailer, which yields to it on the cursor line, and cleared wherever the stop arrow clears. Palette "Debug: Toggle Inline Values" and Settings control it, persisted as `disable_inline_values`.

**Testing play glyph.** `locate::test_fn_on_line` marks `#[test]`-family fns and pytest `test_*` defs with a green ▷ in the sign margin; the breakpoint dot and stop arrow outrank it. `test_glyph_at` maps a click to the test's name, which the app runs through the test worker.

**Git gutter.** `refresh_git_marks` diffs the buffer against the app-supplied HEAD baseline, and `GitMark` bars paint in the gutter. The app fetches and invalidates those baselines across EVERY editor group, since inactive split panes render their editors too, and a baseline left at the old HEAD keeps marking lines a commit already cleaned.

**Bracket matching.** `bracket_match_pair` tints the bracket beside the caret and its partner.

**Render whitespace.** `WhitespaceMode` has three settings. Selection — the VS Code default — swaps space and tab cells to `·` and `→` inside the primary and secondary-caret selections; All does it across the row. Both are painted after the indent guides so the real character's glyph wins the cell, while the later selection band only recolours its background. Palette "View: Toggle Render Whitespace" cycles selection→all→none, persisted as the `render_whitespace` string, frame-synced to every editor.

**Bracket-pair colorization.** VS Code has had this on by default since 1.67. `scan_bracket_colors` rebuilds per-line `(col, colour idx)` pairs in every syntax pass, on its worker thread, using one shared depth counter cycling three theme colours (`bracket_pair_color` picks the VS Code dark or light set by bg luminance). Unmatched closers are red. Brackets inside the grammar's string and comment captures are skipped via `highlight_text_with_protected`'s merged byte ranges. The row loop repaints just those cells' fg after the text, so search and selection layers still win. Palette "Editor: Toggle Bracket Pair Colorization" and Settings control it, persisted as `disable_bracket_colors`, frame-synced to every editor.

**Indentation guides.** This is VS Code's `editor.guides.indentation`. The row loop paints a dim `│` into blank cells at each indent-unit column below a line's leading-whitespace width. `guide_indent_width` lets a blank line borrow the MIN of its non-blank neighbours, so guides cross gaps inside a block but stop between blocks. `active_indent_guide` resolves the cursor block's innermost guide once per frame — a header activating the body it opens — painted brighter over that block's rows only. First visual segment only, translated through horizontal scroll and inlay cells like every painter. On by default; palette "View: Toggle Indent Guides" and Settings control it, persisted as `disable_indent_guides`, pushed to every editor in every group by the per-frame focus sync.

**Rulers (#1524).** VS Code's `editor.rulers`, from the `rulers` setting (a list of columns, empty by default; a workspace layer may set it, since it only draws). After the row loop, a pass paints a dim `│` (`Theme::ruler`) at each ruler column on every row of the text area, past the end of the file too, into blank cells only, so text wins and a long line runs over its ruler. The column is fixed on screen: the flat path shifts it by `scroll_col`, and in wrap mode every visual row carries it at the same column. Comment-box rows are skipped.

**LSP occurrence highlights.** `apply_occurrences` converts documentHighlight's UTF-16 spans to char columns. The row loop tints reads with `occurrence_bg` and writes with the stronger `occurrence_write_bg`, cleared on every edit or caret move. This is VS Code's word highlight.

**Multi-cursor editing.** `carets` holds them: `select_next_occurrence` for Cmd+D, `add_caret_at_screen` for Alt+click, and `begin_box_select` / `box_select_to` for Shift+Alt column selection. Mouse and keyboard boxes keep their sides in display cells. `RowCells::nearest_col` finds the closest whole grapheme boundary on each line using that row's tab stops and widths. Mouse drags also account for the scrolled prefix and inlay hints. ALT owns these because SGR mouse reports carry only shift, meta and ctrl and no super, so Cmd+click cannot be told from Option+click — and Go to Definition rides CTRL instead, the modifier the terminal pane already uses for its file and URL clicks. The line commands (comment, duplicate, move, join, sort, transform case) apply to every caret: `selected_row_blocks` merges the rows all carets touch into blocks, edits them from the bottom up, and `remap_carets` / `pin_from_end` carry each caret to where its text went.

**LSP inlay hints.** `apply_inlay_hints` decodes the seq-gated batches into per-line `inlay_spans`. The render splices each label into the row as dim italic virtual cells at its anchor. Every overlay painter, the caret (`cursor_screen_pos`), horizontal scroll (`ensure_cursor_col_visible`, `content_cols`) and mouse mapping (`buffer_pos_at`, where hint cells snap to the anchor) translate buffer columns past them via `inlay_cells_before` — except carets (primary, secondary blocks, ghost carets), which use the strictly-before rule so a caret AT a hint's anchor sits left of the hint like VS Code. Wrap mode suppresses hints. On by default; palette "Editor: Toggle Inlay Hints", persisted as `disable_inlay_hints`.

**Tab-title disambiguation.** Following VS Code's labelFormat, `disambiguated_tab_labels` gives colliding basenames the shortest distinguishing trailing directory, going deeper only when parents also collide. The strip and the OPEN EDITORS projection share it, so the two views never name one file two ways.

**Breadcrumbs and sticky scroll.** `EditorTabs` renders both. App pushes `breadcrumbs` and `sticky_lines` each frame from the outline scope chain, and `breadcrumb_target_at` / `sticky_line_at` map clicks to jumps. Crumbs are budgeted and advanced in display CELLS via `set_stringn`, so a CJK segment is neither overpainted by the next crumb nor mis-hit. The sticky band floats over content but stops above the caret's PAINTED row, read back out of the frame's own row layout so a collapsed fold or comment box between the top and the caret cannot make the band overshoot. A caret under the band cannot be painted at all, so `caret_floor_row` keeps the scroll from parking it there in the first place — dragging it to the first row the band does not cover, instead of to `scroll`, which had suppressed the band for the whole of a wheel scroll.

### src/remote.rs

Remote (SSH) target metadata and launch dispatch, plus the ssh-pane re-root offer. `remote.rs` keeps what its parts share: the `SshControl` struct, whose host and socket paths code in a dozen of its files reads, the config re-push's state structs (`SyncExclusions`, `RepushState`, `PushResult`), which the tests read, `shell_quote`, and the tests' stand-in for `ssh`. Each feature's code is in a file in `remote/`, named at the end of its paragraph below.

**Detecting the host from argv.** `ssh_destination` parses a pane's foreground ARGV for the host it is connected to. It uses argv rather than scrollback because what the user typed may have scrolled away, been edited, or never been typed at all — a shell function, or a `Host` alias ssh resolved itself — while argv is what is running. The parse needs ssh's own flag grammar: without knowing which flags take a separate argument, `ssh -p 2222 box` yields `2222`, the first word not starting with `-`. Boolean flags need no listing, so a flag added to ssh later degrades to "skipped" rather than to a wrong host. `resolve_offer_host` matches alias or HostName case-insensitively, ignoring any `user@` — the user is how you log in, not which machine it is — and refuses a host with no config entry, because the remote flow it hands off to is keyed on one. Code: `remote/hosts.rs`; `resolve_offer_host` is in `remote/offer.rs`.

**Why a palette command first.** The first slice used a palette command rather than an automatic prompt. An offer that appears on detection needs a per-host opt-out, a memory of hosts that refused provisioning, and a decision about nagging, none of which should be invented alongside the detection.

**Launch dispatch and stdin discipline.** An installed remote croft is attached to immediately — the presence probe fires the launch signal within one roundtrip — while any update cross-builds and ships on a background thread, surfacing as the running croft's `Ctrl+Shift+F9` relaunch. The install must never read the terminal the attached session is reading, or the two split the user's keystrokes between them. So every ssh command it runs directly carries `-n`, and rsync and the zig cross-build (whose nested ssh has no `-n` of its own) are spawned with stdin closed, which their children inherit. The exceptions are the throughput probe and an extension sent without rsync, which pipe their payload into a remote `cat` and so must keep the stdin they feed. Code: the attach in `remote/session.rs`, the presence probe in `remote/install.rs` (`remote_croft_present`), the background install in `remote/install_stream.rs` (its commands spawned with stdin closed in `run_command_streaming`), ssh's `-n` in `remote/control.rs` (`ssh_socket_command`), and the throughput probe in `remote/bulk.rs`.

**A crates.io install ships the release binary (#261).** Before any build, `try_prebuilt_install` checks whether this croft IS a release: installed from crates.io (`remote_prebuilt::eligible`, a `/registry/src/` source dir; `cargo install --git` checkouts do not count). If so, it fetches `v<CARGO_PKG_VERSION>/croft-<triple>.tar.gz` and `SHA256SUMS` from the GitHub release LOCALLY, checks `SHA256SUMS` against the release's Sigstore bundle (`SHA256SUMS.sigstore.json`) with `cosign verify-blob` pinned to `release.yml` at tag `v<version>` before trusting any sum (a bad signature or a missing bundle refuses the release; with no `cosign` installed the sums rest on HTTPS and the install log says the signature was not checked, and a binary cached that way is checked again once it can be), refuses a checksum mismatch or any link entry, caches the verified binary under `~/.cache/croft/prebuilt/`, and ships it through the same rsync-and-activate steps as the cross-build. The remote therefore needs no outbound internet. The install stamp stays the local source hash, which is honest only because the release was built from that exact published source; a source checkout keeps cross-compiling rather than pairing a newer local with an older release. A version with no release artifacts is a plain skip, and `croft remote --build` forces the build path. Code: `remote/install.rs`, with the release checks in `remote_prebuilt.rs`.

**Toolchain probes run from the checkout.** The toolchain-sensitive rustup queries on this path run FROM THE CHECKOUT (`cross_tool_command_in_checkout`); plain availability probes stay directory-neutral via `cross_tool_command`. `rust-toolchain.toml` resolves per working directory, so a probe run elsewhere answers for the DEFAULT toolchain while `cargo zigbuild` answers for the pinned one. A target present on only one of them made the "target missing" guard pass immediately before the build died with E0463 — four days of silent fallback to remote `cargo install` after the 1.95.0 to 1.97.1 bump. Rustup targets are per-toolchain and a bump orphans them all, which `.github/workflows/ci.yml` and `remote::tests::the_pinned_toolchain_has_every_cross_target` now catch. Code: `remote/cross_build.rs`.

**Source sync uses an allow-list.** The sync ships an ALLOW-list built from the same `SOURCE_STAMP_INPUTS` the stamp hashes (`source_sync_filter_args`), never a deny-list. The old `--exclude=target` never matched this repo's real build dir `target.noindex`, so every fallback install pushed 176 GB of artifacts to the box at the bulk lane's throttle, and three servers sat 23 to 27 GB deep in it. Each sync first clears the remote source dir of everything but the `target/` build cache and the inputs the local checkout still contains (`remote_source_dir_prep`), since `--exclude=*` protects stale unlisted files from `--delete` and the tar fallback never deletes. Current inputs stay, so a concurrent install's source is never yanked and rsync stays incremental. The source stamp gating reinstalls hashes only the build inputs (src/, assets/, Cargo.toml/lock, build.rs, rust-toolchain.toml), never build artifacts or docs. Code: `remote/source.rs`.

**Drop-relay pump.** The local launcher tails the remote `requests.log` and runs each verb locally: pull, clipboard (fetch the local clipboard for a remote paste), copy (the reverse — put a remote croft's copied text on the LOCAL clipboard, so `Cmd+C`, Copy Output, copy mode, quick select and copy on select on a remote box all reach the clipboard the user pastes from), open, plus forward (adds an `-L` to the live SSH master via `ssh -O forward` and opens the local browser) and unforward (`ssh -O cancel`). Code: the pump in `remote/relay.rs`; pull in `remote/pull.rs`, clipboard and copy in `remote/clipboard.rs`, and open, forward and unforward in `remote/forward.rs`.

**The automatic offer.** In the second slice, the label thread in `refresh_terminal_labels` — already off the loop for the sysinfo name lookups — also runs `ssh_pane_samples`. For a pane whose foreground is ssh, that reads the argv (`process_cmdline`, which must ask sysinfo for the command line by name: its plain `refresh_processes` never reads it, and the offer never fired until #1846) and resolves the host (`ssh_offer_host` against `discover_ssh_targets`, parsed once per pass and only when some pane is ssh). An ssh whose argv cannot be read gets no verdict rather than a session end. It ships `(shell pid, host)` over `ssh_rx`; `apply_ssh_samples` maps the shell pid to the pane uid and hands it to `consider_ssh_offer`, which raises an `SshOffer` in the status bar when a pane's host CHANGES to a known one. `offer_allowed` requires that it is not `disable_remote_offer`, not in `remote_offer_excluded_hosts`, and not in the learned-refusal set. The offer drops when the session ends, the pane moves to another host, the pane closes (`expire_ssh_offer`, from the top of `render`, no system calls), Esc is pressed (Press/Repeat only, non-consuming, top of `handle_key`), or 90 s pass. Cmd+K G accepts through `request_remote_launch`. Code: `remote/offer.rs`, with the hosts from `remote/hosts.rs`; the app's side in `app/remote_sessions.rs`, and `process_cmdline` in `widgets/terminal/processes.rs`.

**Remembering failed installs.** Hosts whose install failed are remembered in `~/.cache/croft/remote-offer-refused.json` (`note_provisioning_failed` → `remember_refused_host`, with `load_refused_hosts` at startup) and not offered again until a later install of that host succeeds (`note_provisioning_succeeded` → `forget_refused_host`). The seven-day TTL is checked by `refusal_live` each time the policy is asked, so it binds entries learned during the run too, and a timestamp from the future — a clock moved back — counts as expired. Both prefs re-apply on a settings remerge, which also takes down an offer the new settings no longer allow. Code: `remote/offer.rs`; `note_provisioning_failed` and `note_provisioning_succeeded` are in `app/remote_sessions.rs`.

### git.rs

Branch, dirty and ahead-behind status, plus the full set of working-tree operations the Source Control panel drives. `git.rs` keeps the git runner every part shares: `run_git`, `git_raw`, `repo_toplevel` and the mutation wrappers, all built through `Git` in `git/command.rs`, which names what each call asks of git: no optional locks for a read-only query, never a prompt for a call that may reach a remote, and the `-C` folder's repository rather than one an inherited `GIT_DIR` names. Every git call croft starts on this machine outside its tests, in `git/` and elsewhere, is built through it. Each feature's code is in a file in `git/`, named at the end of its paragraph below.

**Multi-root.** There is one `GitWorker` per workspace root (`App::git` primary plus `git_extra`), each discovering its own toplevel. The SCM surfaces — status-line branch, panel, COMMITS graph, and `scm_root` for panel ops — follow the ACTIVE repo, meaning the root owning the focused file, with the primary as fallback. Non-active workers drain status-only and have their change lists re-requested on switch. HEAD-oid invalidation for gutter baselines is per repo, gutter/blame/timeline pair each file with its owning root, and the Explorer's ignored set is unioned across every root's cwd-scoped query. Code: the app's `GitWorker` handle in `app/git_worker.rs`; the loop it talks to is in `git/worker.rs`.

**Comparing raster images.** `src/app/web_preview/documents/compare.rs` captures the target path and version pair when the command runs. A Source Control row compares HEAD with the index or the index with disk. An editor compares HEAD with disk. A dedicated worker reads both versions on open and F5. `git/contents.rs` uses a private `cat-file --batch` process with optional locks and lazy fetching disabled. It checks blob size before allocation and bypasses checkout filters. A file read rejects symlinks and non-regular files. `compare/pixels.rs` decodes bounded rasters and compares RGBA at the original resolution. The browser receives three generated PNGs with the same origin and scale. Each white mask pixel covers at least one changed source pixel.

**Git used outside croft (#2577).** A commit, checkout, staging, fetch or push run in another terminal changes only files in git's own folder, which the file watcher skips (its write storms are what #898 fixed). So each `GitWorker` keeps a `GitStateWatch`: on the watcher's poll it stamps (modification time and length) `HEAD`, its reflog, the `index`, `FETCH_HEAD` and `packed-refs` in the git dir, plus the `refs/heads` and `refs/tags` folders (a ref made, deleted or moved is renamed into its folder), the branch's ref and its upstream's (`GitStatus.upstream`) in the common dir. A stamp that moved re-reads the status and, for the active repo, refetches COMMITS, whose ref labels a same-commit checkout, a fetch or a new tag changes without moving HEAD. The git and common dirs are worked out from the filesystem the way git does (`.git` or the `gitdir:` file it names, then `commondir`), so a linked worktree or submodule is watched too and the poll never starts a process. croft's own reads run with `GIT_OPTIONAL_LOCKS=0` and write none of these files, so a refresh never sets off the next. Code: `git/state_watch.rs`; `refresh_if_git_moved` in `app/git_worker.rs`, called from `poll_filesystem_changes` through `refresh_git_status_if_git_moved` in `app/scm.rs`.

**Toplevel versus workspace root.** The status poll discovers the repository toplevel (`repo_toplevel`, `rev-parse --show-toplevel` — the same probe that answers repo membership) and carries it on `GitStatus.repo_root`. Porcelain and numstat paths and `HEAD:<rel>` pathspecs resolve against the TOPLEVEL however `-C` is set, so every porcelain-derived join, Source Control mutation and HEAD read goes through `App::scm_root` (the toplevel, or the workspace root outside a repo). That way a workspace rooted in a repo subdirectory stages, discards and diffs correctly. Paths croft itself computed relative to the workspace — merge-complete staging, blame, file history — keep their workspace pairing, and the Explorer's ignored-set query deliberately stays at the workspace root, because `ls-files` is cwd-scoped and that is exactly the subtree the Explorer needs. Code: `repo_toplevel` in `git.rs`, `GitStatus` and the ignored-set query in `git/status.rs`, porcelain and numstat parsing in `git/changes.rs`, HEAD reads in `git/contents.rs`.

**Operations.** stage(/all), unstage(/all), commit (the index when anything is staged, else every tracked change, as VS Code's smart commit / staged / all / amend), push (/force/to-remote/publish), pull (/rebase), fetch, sync, clone, branch list / checkout / create (/from) / rename / delete / merge / rebase, remote list / add / remove, stash push (/untracked/staged, optionally named) / list / show / apply / pop / drop, tag list / create / delete, discard (/all), and diffs. Hunk-level staging feeds self-generated single-hunk unified patches to `git apply --cached[/-R]` on stdin. Every read-only poll runs with `GIT_OPTIONAL_LOCKS=0`, so background status never takes `index.lock` out from under a user mutation; the change list's line counts also turn off `diff.autoRefreshIndex`, because `git diff` does not honour that variable and would write the refreshed index back for a file whose timestamp changed but not its bytes (#2593). `blame` and `parse_blame` (`git blame --line-porcelain`) back the editor's GitLens-style inline annotation, and `commit_card` its hover card, read when the pointer rests on it because porcelain gives only a commit's first line (#1556). Code: one file per area — `git/staging.rs` (stage, unstage, discard), `git/commits.rs`, `git/remotes.rs` (push, pull, fetch, clone, remotes), `git/branches.rs`, `git/stash.rs`, `git/tags.rs` and `git/diffs.rs`; hunk staging in `git/patches.rs`; the lock-free poll in `run_git` in `git.rs`; `blame` and `parse_blame` in `git/blame.rs`; `commit_card` in `git/history.rs`.

**The Explorer's greyed-out set.** This is two steps. `ls-files --others --ignored --directory` gives a cheap candidate list, where a fully-ignored dir collapses to one entry instead of enumerating `target/`. Then `check-ignore -z --stdin` confirms each, because the listing also collapses any entirely-untracked directory whose contents merely happen to be ignored — `logs/` would otherwise grey with no rule matching it. Both calls read RAW bytes (`git_raw`): git sorts a leading-space filename first, so a blanket `trim()` would eat that space, and a filename need not be UTF-8. Code: `query_ignored` in `git/status.rs`, over `git_raw` in `git.rs`.

**The Explorer's git decorations (#1513).** The same status refresh parses its `git status --porcelain` output (read raw, since a trimmed first line loses its status column) into `GitStatus::decorations`: each changed path, joined onto the workspace root after `rev-parse --show-prefix` is stripped (porcelain paths are toplevel-relative), and each folder between it and the root with the strongest status beneath it (`GitDecoration` is ordered weakest to strongest; a folder already at least as strong stops the walk). The tree colours the name and draws the letter, or a dot on a folder, at the row's right edge; ignored and root rows, and every row while the scrubber shows a commit, wear none. Code: `parse_decorations` and `GitDecoration` in `git/changes.rs`, called from the status refresh in `git/status.rs`.

**Worktree lanes.** The pane half lives in `App::open_lane_pane`: a pane named `Lane: <slug>` in the worktree, with the `lane_agent` row's launch line typed in, recorded in `lane_panes` and saved on the pane's `terminal_session::PaneRecord.lane` so `restore_terminal_session` seats the agent again. `close_lane_panes` closes it when the lane is removed. `sync_lane_root_badges` → `FileTree::root_badges` shows it on the lane's Explorer root row — branch plus the seated agent's badge — and the review queue is grouped by root through `AgentLedger::lane_by_root` → `App::agent_lane_rows`, each group named by its lane's branch. Code: the app, in `app/agents_collab.rs`.

`WorktreeLane::plan` derives a branch `agent/<slug>` and a SIBLING directory from one slug. A worktree nested inside its own repo is a working tree git then tries to track, and the Explorer would show the lane inside the root it was cut from. One slug covers git's ref grammar (no `..`, whitespace, or `~^:?*[\`) and the filesystem together, rather than sanitising twice with two chances to disagree. A name with nothing usable is REFUSED rather than becoming the branch `agent/`. Code: `git/worktrees.rs`.

**Lane removal fails closed.** `lane_removal_block` runs `status --porcelain --ignored`, because plain `--porcelain` OMITS ignored entries while `git worktree remove` deletes them anyway. Measured: a `.env` in a lane was destroyed while the check reported the tree clean, and a lane is exactly where an uncommitted local config or an expensive `node_modules` lives. This is the safety rule and the one check here where being wrong destroys work. `git worktree remove` discards a dirty tree, so the check FAILS CLOSED: a status git cannot report on is treated as unsafe, since refusing costs one manual removal while guessing costs the user their work. `remove_worktree_lane` deliberately omits `--force`, which would make that refusal advisory. And the caller runs git BEFORE dropping the workspace folder, because "is there uncommitted work" is not the same question as "will git remove this" — a LOCKED worktree reports a clean status and is then refused — so the other order would leave the lane gone from the workspace and the directory still on disk. git sees only the disk, so before it `unsaved_file_under` refuses while any editor group holds a lane file with unsaved edits (#1050): once the lane is gone, saving that tab recreates its folder as a stray directory off the lane's branch. After it, `close_clean_tabs_under_everywhere` closes the lane's tabs with its panes. Code: `lane_removal_block` and `remove_worktree_lane` in `git/worktrees.rs`; `unsaved_file_under` in `app/agents_collab.rs` and `close_clean_tabs_under_everywhere` in `app/editor_tabs.rs`.

### collab.rs

Multiplayer Phase D (docs/MULTIPLAYER.md): the whole collab layer below the app. A replicated text document (`CollabDoc`) over the `cola` text CRDT lets participants editing the same buffer from independent viewports converge without a central authority.

**The document.** `CollabDoc` owns the canonical text next to a `cola::Replica`, which holds positions only. `text_delta_ops` diffs a buffer's last-synced text against its current text and emits convergent ops, so the editor needs no apply-edit chokepoint: multi-cursor, paste, undo and wholesale reloads all reduce to text-state transitions. `apply_remote` integrates inbound ops into sequentially replayable spans, draining cola's causal backlog with insertion text stashed by run identity. `byte_offset` and `position` bridge `(row, char-column)` to byte offsets, UTF-8 aware.

**The wire.** `CollabMsg` carries ops, the SnapshotRequest/SnapshotReply bootstrap handshake, carets, and the AI-stream pair StreamState/StreamCancel. Unknown variants are skipped at drain, so peers across versions interoperate. It rides `relay_serve`, a dumb attach-or-create fan-out over `<hash>.collab.sock`. Forwarding writes are bounded with `SO_SNDTIMEO` 2s, and a wedged peer is shut down and dropped, since forwarding holds the global client mutex and one SIGSTOPped peer used to deadlock relay and participants alike.

**The channel and reconnect.** `CollabChannel` is a participant's non-blocking framed connection (CROFT_COLLAB_SOCKET / CROFT_COLLAB_ROLE, exported by the launch tails). The read is inert under `cfg(test)` so a suite launched from a croft session never hands test-built Apps a live seat. EOF or a failed send latches it dead, and the app drops the session — harvesting each live doc's last replicated text as a merge base — then reconnects, replaying offline buffer divergence into the re-bootstrapped doc as a three-way merge against that base (`merge_offline_texts`, line-level, ours wins a same-line conflict). Neither the offline work nor the edits the owner made during the outage are wiped. Before this, a killed relay used to read exactly like an idle one.

**The per-file state machine.** `CollabSession` handles it. Guests bootstrap each opened workspace file from the owner, input-gated until the snapshot lands, timing out to local-only when no owner answers — a latch that plain re-requests respect, that exempts the file from the guest save gate, and that only the collab agent's `collab_open` rejoins. The owner allocates site ids, pid-seeded so a restarted owner never re-issues an id a surviving guest holds. Every wire file key is checked with `contained_path` — plain components plus canonical containment of the deepest existing ancestor, so symlinks cannot smuggle a path outside the root — before touching the filesystem. The session is the single writer to disk.

**Pumping it.** `App::poll_collab` runs per tick with extract-before-apply, the echo-storm invariant. Remote spans go into every attached tab via `apply_span_edits`. Buffers carry the doc's `text_gen`: a fresh split or reopen of a live file holds stale disk text, never extracts, is input-gated until seeded from the replica, and `Editor::open` drops the attachment on a path change while keeping it for same-path reloads. Behind panes mirror, so all panes of a live file converge — text tabs only, and every matching one, since diff, image and sheet tabs carry the path without being documents. With the link down, the active pane mirrors onto its siblings so offline panes cannot diverge, and a disconnected guest may save. Peers' carets paint as colored ghosts with a name tag; the name rides `CollabMsg::Caret`, and the tag paints on the row above the caret and hides 2s after it rests, VS Code Live Share style.

**Launch.** `croft attach --solo` / `croft remote <host> <path> --solo`.

### log_view.rs

A windowed backing store for the rendered ANSI log view.

**The line index.** A `u64` line-offset index is built with `memchr`, because a per-byte comparison cannot use the vector instructions that make a newline search memory-bound, and this scan IS the cost of opening a large log: `188ms against 53ms over 122 MiB`. It is capped at `MAX_INDEXED_LINES`, past which the view reports truncation rather than showing a prefix as if it were the whole file. A 256 KiB parsed window around the viewport means each scroll costs one bounded read.

**Split indexing.** `open` indexes the first `HEAD_INDEX_BYTES` (8 MiB) synchronously, and a background thread streams the rest back in per-chunk batches that `App::poll_log_index` folds in from the main loop. A multi-gigabyte log therefore opens in the time its head takes to scan. Until the pass finishes, `len()` is a lower bound, the header says "so far, indexing…", and a sweep that reaches the moving end reports out-of-reach or partial rather than absent.

**Find.** `find_next`, `find_prev` and `count_matches` stream their own windows WITHOUT touching the viewport cache, matching on the stripped text through the shared `line_matches`, with an allocation-free `line_may_match` pre-filter in front of it.

**Mouse selection.** It lives here for the same reason: the tab's `lines` is a stub. The view carries its own `selection` in absolute (line, char column), the renderer publishes the body rect it painted (frame truth) for hit-testing, and `selection_text` gathers the STRIPPED text through the same windowed sweep, capped at `MAX_COPY_BYTES` and reporting when it clamped.

**Budgeted sweeps.** Every sweep is budgeted (`FIND_SCAN_BYTES`) because find runs per keystroke and an unbounded sweep would stream the whole file per keypress. A budgeted count is reported AS budgeted — `count_truncated` renders `N+` — since a partial count shown as a total is the one outcome a reader cannot detect.

**Highlighting.** `ensure` runs each line of the window that is BOTH free of escape bytes AND starting from the default carried style through the `tailspin` crate (library only, `default-features = false`) before `parse_line`. A line inside a colour block an earlier line opened is not "plain", and lines wider than `MAX_HIGHLIGHT_BYTES` are skipped. Routing is unchanged: `Editor::should_open_as_log` still requires ANSI colour in the first 8 KiB, so an uncoloured log stays an editable text file. That text tab is highlighted instead (#1537): a grammar-less buffer whose path ends in `.log` (`Editor::is_plain_log`, labelled "Log") gets `log_view::plain_line_spans` per line, which keeps only spans over the raw text, cached by line text in `Editor::log_spans` so an edit re-runs tailspin on the changed lines only, and is skipped past `LOG_HIGHLIGHT_MAX_BYTES`. "Reopen as Preview" on a grammar-less text file sets `Editor::force_log`, which routes it to the rendered view and sticks across same-path reloads like `force_text`. Dates, numbers, UUIDs, IPs, URLs, paths, quotes and severity keywords come out as ordinary SGR spans through the same palette path as a self-coloured log, and a line that carries its own colours is parsed as written. There is one `Highlighter` per thread, a `thread_local`, since building it compiles its regex set.

**The highlight flag.** The per-view `highlight` flag (`set_highlight` drops the parsed window so the next paint re-parses; index, selection and find never read colours) is seeded from a process-wide default. The app sets that from `disable_log_highlight` at startup, on a settings remerge (a workspace layer may set the key), and on the "Log: Toggle Highlighting (tailspin)" palette or Settings toggle — each of which also flips every open view, and recolours every plain `.log` text tab, through `App::set_log_highlight`.

### iterm2_inline.rs

The inline-image baking pipeline and protocol dispatch: iTerm2 OSC 1337, Kitty graphics, and DEC sixel via a DA1 probe. It serves the welcome wordmark, image and PDF preview, activity-bar icons including the sponsor heart and the settings gear, the SSH empty-state hero, and the editor minimap.

**Icon colors are chosen at bake time.** A baked icon picks its colors at bake time, not at the render call site, so it cannot route through `Theme::ui` the way a styled cell does. The whole icon family — activity bar, Customize Layout toolbar, Run and Debug headline — takes an `IconInk` palette (resting and selected-and-hovered glyph, plus selection pill) that App resolves from the active theme. That is what keeps a light bar from painting the selected icon white on white. The glyph fallback for image-less terminals reads the same `Theme::activity_icon_*` values, so both paths draw the bar in one palette. The sponsor heart is the one icon with an ink of its own, GitHub Sponsors' pink at rest and a step along that scale on hover (`Theme::activity_sponsor_*`), and it shares the gear's bottom bias so the two keep the view icons' spacing.

**Bakes never hold up a frame (#1973).** Rasterising the activity bar's icons (every state of every icon) and its two illustrations is tens of milliseconds, four times that on a Retina canvas, and decoding, scaling and re-encoding the welcome wordmark is as much again. Both used to run on the UI thread before the first frame. `App::init_graphics` now resolves its inputs (protocol, cell size, inks, background) into a `ChromeBakeInput` and bakes on a thread of its own; `poll_chrome_bake` installs the pictures, and the badges built on them, when they land, and the bar draws its codicon glyphs until then. `render_welcome` does the same for the wordmark, keeping the logo's cells blank rather than flashing the text label. A newer bake (a theme switch, a font zoom, a relayout) replaces the receiver of one still running, so a picture for an older request never goes up. Pictures the new bake outdates come down at once, so the bar shows its glyphs in the new theme rather than the old theme's opaque icons: a theme switch outdates them, and so, on sixel, where a picture is sized in pixels and would outgrow its cells (#1843), does a cell-size change. A font zoom on Kitty or iTerm2 only rescales them, so they stay up until the new ones land.

**The DA1 probe reads the descriptor itself.** `PendingHostProbe::answer` reads the replies with `read(2)` a byte at a time up to DA1's `c` terminator (`read_da1_reply`), not through `std::io::Stdin` (#1007). Through Stdin's buffer the first byte pulled the whole reply in, the next `poll` on the descriptor found nothing, and every launch on a terminal without inline images waited out the 250 ms timeout and then missed the sixel attribute.

**The probe is asked before the editor is built.** `app::run` turns on raw mode and sends the queries (`ask_host`) before `App::new`, and reads the replies only after it, so the round trip, a network one over SSH, overlaps building the editor instead of following it. Should `App::new` fail, `StartupProbe`'s `Drop` still reads the replies off the tty, so they never land at the shell's prompt, and undoes raw mode before the error prints.

**Stale-image eviction is protocol-keyed.** `App::image_eviction_needs_screen_wipe` decides: iTerm2 and sixel cells need the main loop's full `2J` plus repaint, while Kitty images are deleted on their own layer with the delete-all escape and the text buffer untouched. A Kitty screen wipe would blank the app for an SSH round trip on every clear latch — the every-keystroke blink bug.

**Content-only overlay changes.** A minimap rebake on edit or scroll re-emits over the same cells and must never arm the clear latch; only a moved or resized placement may.

**The minimap and menus.** The minimap raster is emitted at Kitty z=0, above text, after ratatui's diff on EVERY frame, so any pane that ratatui paints over the strip would be painted back over. A menu whose rect actually INTERSECTS the strip (`App::menu_covers`, checked against both `menu_rect` and the further-right `submenu_rect`) evicts it and suppresses the re-emit — the same collision `cb0481b` fixed for the welcome logo. The test is the intersection and not `context_menu.is_some()`, because menus are clamped to the frame rather than snapped to it: gating on any open menu would arm the clear latch on every right-click in the app, which is a full screen wipe and repaint on the cell-buffer protocols.

**The one unconditional wipe.** Resize/WINCH (`App::consume_resize_repaint`) always wipes. A dtach reattach fires WINCH against a blank physical screen while ratatui's back buffer says every cell is painted, so the next frame must clear and repaint on every protocol, Kitty included.

**Re-asserting terminal modes on reattach.** The same WINCH also re-asserts the startup terminal modes (`mode_reassert_seq` in app/host_integration.rs: alt screen, mouse tracking, bracketed paste, kitty keyboard flags via the SET form, never a push) when `CROFT_SESSION_PERSISTENT` is set, because a reattached terminal never received the startup DECSETs and would otherwise have a dead mouse until the next updater re-exec. `takeover_mode_seq` is the single source of truth for those modes — startup, the post-scp TUI restore, and the reattach re-assert all emit the same block, with a test pinning the embedding — so a mode added at startup can never go missing from the reattach path. New startup modes go there, never inline at a call site.

**Releasing the terminal when the transport drops (#1460).** A dropped SSH connection ends the session's ssh without the remote croft running its teardown, and ssh puts the tty back in cooked mode. The terminal is left on that croft's alt screen with mouse tracking on. Anything printed next would scroll croft's screen, and every mouse move would echo as `^[[<35;…M`. So `run_croft_session` (remote.rs) writes `lost_session_release_seq` before it prints anything about a failed session, then drops whatever input is already queued. The sequence clears the kitty keyboard flags while the alt screen still shows, turns off every mode `takeover_mode_seq` turns on (a test checks the two against each other), and leaves the alt screen last, behind a DECSC so that leaving is harmless when the main screen already shows. It also resets the default colours (OSC 110/111, and iTerm2's session background), as croft's own exit does: nothing runs after a session that is given up (Ctrl+C during the reconnect, the attempts running out, a host with no session to resume), so the shell gets its colours back here. The reconnect progress then prints on the main screen. The resumed croft's WINCH sends `reattach_reassert_seq`, which is the startup modes followed by the theme's default colours, and repaints. The colours also reach a terminal attaching for the first time, which never had them.

### session_host.rs

The multiplayer session mux (docs/MULTIPLAYER.md): a hidden `croft session-host` subcommand whose server owns the inner croft's PTY and broadcasts output verbatim to N unix-socket clients. It is byte-transparent, so Kitty graphics survive. `session_host.rs` keeps the structs whose private fields more than one of its parts reads: `Host` and `Client`, `HandoffFds` (built by the server and read by the swap), `Outbox` and its state (read by the tests), and `InnerChannel` (read by the tests); every feature, and those structs' methods, lives in a file in `session_host/`.

**What the mux adds over dtach.** Per-connection input attribution with server-enforced write control: the first attacher holds it, Grant/Revoke frames move it, and read-only input is dropped at the host. Winsize is the min of clients, with a same-size repaint jiggle on attach — the role dtach's `-r winch` played. There is a presence roster (an atomic sidecar JSON next to the socket plus Presence frames), and inner exit-code propagation, so drop-to-local's 88 survives the mux where dtach swallowed it. Code: write control in `session_host/connection.rs`; the shared size in `session_host/roster.rs` (`min_winsize`) and `session_host/server.rs` (`apply_winsize`); the roster's sidecar in `session_host/sidecars.rs` and its Presence frames in `session_host/server.rs` (`update_presence`); the inner exit code in `session_host/pty.rs` (`ChildHandle::wait_code`).

**Framing.** Both ways: `[type u8][len u32 be][payload]`. Type 0 is raw PTY bytes; type 1 is one compact-JSON Control message. Code: `session_host/protocol.rs`.

**Read-only participants.** The host sends a private `SelfRole` frame when a participant joins or changes role. A terminal or browser draws its own banner, so a holder sees the unmodified session. The host drops read-only input and rate-limits feedback, ignoring passive terminal reports. Observers request control or detach through separate control messages. Requests wait behind open dialogs, and only a deliberate grant or the existing vacant-seat rule enables typing.

**The privileged channel.** A token-authenticated channel (CROFT_SESSION_TOKEN, `InnerChannel`) lets the inner croft grant, revoke and kick, and receive Typing attribution frames, sent on writer change and ordered before that client's bytes reach the PTY. Those drive per-participant parked carets and the editor's colored ghost carets. The env read is inert under `cfg(test)` so test-built Apps never authenticate to a live host. The remote launcher prefers the mux behind a `--probe` guard and falls back to dtach. Code: the inner croft's side in `session_host/inner_channel.rs` (the `InnerChannel` struct itself stays in `session_host.rs`); the host's side, the token check and the Typing frames, in `session_host/connection.rs`.

**Version mismatch no longer strands an attach.** A stale server that survived binary upgrades used to. Now Hello carries the client version, the server answers with ServerHello before any PTY bytes, and a mismatch — or a pre-0.1.698 server, detected by a 2s reply timeout — shows a plain-text banner offering continue, restart (SIGTERM via the socket-unique argv, then respawn), or detach, never a silent blank screen. Code: the client's side, the 2s wait and the banner, in `session_host/attach.rs`; the ServerHello in `session_host/connection.rs`; the restart's kill in `session_host/launch.rs` (`kill_stale_server`).

**Host self-replacement.** A host replacing its own image latches `swapping` under the clients lock BEFORE it broadcasts HostSwap, and from then on answers a newly accepted connection with HostSwap plus close instead of seating it. The reconnect its own invitation triggers arrives ~200ms later, inside the flush pause, and a client seated by a process about to `exec` reads the resulting EOF as "session over" and exits — which is how a background update kicked every attached client off a live remote session. The latch is released if the exec fails, so a stale host still serves. Code: the swap and its latch in `session_host/swap.rs`; the answer to a connection arriving mid-swap in `session_host/connection.rs`; a client's reconnect across the swap in `session_host/attach.rs`.

**Two smaller fixes.** The attach repaint jiggle runs even when every client is a size-less observer; `min_winsize` returning None used to skip it. And `broadcast` bounds each client write with `poll(2)` at `WRITE_FRAME_DEADLINE`, evicting a non-draining peer and recomputing the shared size so a dead ghost releases the min winsize it pinned — a plain `write_all` used to wedge the PTY pump forever while holding the clients lock. Code: `min_winsize` in `session_host/roster.rs`; `broadcast` and the jiggle (`apply_winsize`) in `session_host/server.rs`; `WRITE_FRAME_DEADLINE` in `session_host/frame_write.rs`; each client's bounded queue in `session_host/outbox.rs`.

### fleet.rs

Running one command across N ssh hosts and comparing what came back, behind "Terminal: Fleet Run".

**Output shape.** Results are TEXT LINES in a `Fleet` OUTPUT channel: one per host marked `same`/`DIFFERS`/`FAILED`/`TIMEOUT`/`CANCELLED`, then the summary. Under a `DIFFERS` row, `- line` is a reference line the host's output lacks and `+ line` is one the host printed instead, so a missing line is named too, not just an extra one. `localhost` and `docker:<name>` targets come from the request and the groups. croft never runs `docker ps`, which would wait on the Docker daemon before the run started; a container that does not exist fails in its own row. The same results also open as tiles in the **Fleet** tab (`widgets/fleet.rs`). Each tile has an exit-status dot and the host's time, and in diff mode it shows only its `- `/`+ ` lines against the reference. `r` makes the selected tile the reference, `s` saves the run to `fleet-<time>.txt`, and Enter opens a shell pane on that host. Broadcast typing covers "type once"; this is the other half, and the comparison is the whole value, because reading ten near-identical `uname -r` outputs by eye is the task a person is worst at.

**The fleet must be named.** The request is `hosts: command`, with `*` as the explicit broadcast. Defaulting to every entry in `~/.ssh/config` would mean running arbitrary text on every remote the user ever configured — a live production box beside a `github.com` entry that is not a shell host — and a confirmation reading "run on 5 hosts?" asks them to approve a list they cannot inspect. Choosing the fleet is the feature, not a nicety on top of it.

**The reference is the plurality output.** Keying on the first host makes the answer depend on the order hosts happen to be listed in, so the same fleet listed differently would highlight a different set. Only SUCCESSFUL hosts vote: three identical `Permission denied` results becoming the normal would paint every working host as the deviant one, the exact inversion of what the summary is for. An even split yields no reference at all, because with 2-and-2 there is no honest normal, and choosing one deterministically is worse than choosing none — a stable wrong answer reads as a considered one.

**Parallel, and off the event loop.** Hosts run in parallel, one thread each, and a host that never reports still gets a tile: a fleet view that silently drops a host is worse than one showing it red, since the user counts tiles to know the run finished. Results arrive through a channel drained on the tick, like the port poll and the label lookup. `run_on_hosts` returns a `Vec` so calling it inline reads naturally — and that would freeze the editor for up to the timeout while the network answers, leaving the user unable to scroll, type or cancel.

**The ssh invocation.** It carries `-n`, or the remote commands read the terminal croft is using and race for the user's keystrokes, and `BatchMode=yes`, so a host wanting a password fails rather than hanging on a prompt nobody can see.

**Fleet deadlines.** The default per-host limit is 30 seconds. A bracketed duration in the request overrides `fleet_timeout_secs`. Zero removes the deadline. Starting a run clears old tiles. Pressing `c` signals the workers and leaves the result channel open for partial stdout and stderr. Each worker stops its local process group and drains bytes already in its pipes. SSH requests a remote terminal so disconnecting sends a hangup to foreground work, with stdin redirected to `/dev/null`. A remote program can ignore that signal or detach, so timed-out and cancelled tiles warn that the command may still be running.

### review_threads.rs

GitHub review threads rendered as the editor's comment boxes, behind "Review: Load PR Comments for This File".

**The core difficulty.** GitHub anchors a comment to the diff line it was written against, and NULLS that `line` once the branch moves under it, while keeping `original_line`. The two mean different things — where the comment is NOW versus where it WAS — so rendering an outdated thread at `original_line` silently attaches someone's objection to whatever code now occupies that number, which after a rebase is routinely a different function.

**Verified against the live API, not a model of it.** An outdated comment really does arrive as `line: null` with `original_line` set. The REST comments endpoint carries NO resolution state at all: `isResolved` lives only on GraphQL's `reviewThreads`, a different query keyed on threads rather than comments, so `resolved` here is filled by a caller that has merged it in, and defaults to unresolved otherwise. And `position` / `original_position` are DIFF offsets, not file lines.

**Writing back (#366).** Replies (`in_reply_to_id`) fold into their root's box, and a reply typed in a thread's box posts to that root. The loader also runs the GraphQL `reviewThreads` query, which supplies `isResolved` and the node id that Resolve / Unresolve need. Review comments written in croft stay pending, and are drawn as boxes, until Review: Submit Review sends them with a verdict. GitHub refuses the whole review if one comment sits outside the diff, so the submit reads `gh pr diff` first and moves any such comment into the summary with its `path:line`.

**Marking outdated threads.** An outdated thread is anchored but MARKED, in the title rather than only in a colour, since a reviewer skims titles and a colour is what a screenshot or a colour-blind reader loses.

**Nothing is dropped.** A thread with neither line becomes a file-level box rather than being dropped: a review comment nobody sees is the failure this exists to prevent. An outdated line past the end of a since-shrunken file is clamped into view, because a box at line 4000 of a 100-line file is the same as losing the comment.

**One conversion site.** Lines are converted 1-based to 0-based ONCE, in `anchor_of`, because two conversion sites is how an off-by-one reaches the screen.

**Filtering to the file.** Threads are filtered to the file being viewed, or another file's objections hang off this buffer's line numbers. That filter compares against the REPOSITORY TOPLEVEL, not the workspace root: the API's `path` is repo-relative, and the two coincide only when the root IS the toplevel, so opening croft on `repo/src` made every comparison fail silently and a file with comments reported having none — the same toplevel-versus-workspace-root rule as git.rs, hit again in a new place. Components are joined with forward slashes, since the API always uses them and a Windows `to_string_lossy` would yield backslashes that match nothing.

### theme.rs

The IDE color theme. A `Theme` is a palette — background, accent, selection, button, gradient flag, OSK colors, 16-color ANSI, and a `SyntaxPalette` of eight code-highlight colors — loaded as data from `[[themes]]` blocks in bundled and user extension manifests. Croft Black, Loch, Present, Dark and Light ship in `assets/extensions/themes/` and are baked in. Croft Loch is the default a fresh config gets, and `Theme::LOCH` is a const fallback so croft is never themeless.

**Light themes.** `Theme::is_light` (background luma) flips the derived blends: sticky headers, ignored-file grey, occurrence tints, tab lift. `Theme::ui` adapts the legacy hardcoded dark-chrome constants — identity on every dark theme, a curated VS Code Light Modern mapping (plus a hue-keeping luminance-flip fallback) on light ones — so popups, pickers, sidebars and menus follow Croft Light without repainting dark themes. A theme declaring `high_contrast` (High Contrast and its light twin, #1548) takes a third path: chrome greys resolve to the pure foreground or background, tinted fills keep their color, and colored foregrounds are blended toward the foreground until they read at 7:1.

**Host terminal colors.** The theme drives SetColors, baked-image fills, and the portable OSC 10/11 dynamic-colors pair, emitted at startup and on switch for every host terminal and reset via OSC 110/111 on exit and in the panic restore. So the HOST terminal's default fg/bg follow the theme on Ghostty and friends, not just iTerm2.

**Syntax palette.** It is pushed into `highlight::set_syntax_palette` on every theme switch and at startup, so tree-sitter and LSP semantic-token colors follow the active theme, with open editors re-highlighted on the switch. Omitted `syn_*` manifest fields fall back to the historical Base16-Ocean-Dark defaults.

**Tab-strip chrome.** Strip background, inactive and active tab, hover lift and close pill are per-theme data too (`tab_*` manifest fields). The two built-ins pin their historical constants, and every other theme derives them from its palette — strip from `search`, active from `selection`, hover and pill from `accent` — so the tab bar follows the theme instead of staying navy.

**Surfaces (Croft Loch / Croft Present).** A theme that declares `surfaces = true` draws the workbench as layered tones instead of boxed panes, VS Code 2026's structure: the editor and terminal on the theme background, the side bar, activity bar, tab strip, panel title row and status bar on `chrome`, overlays on `raised`, and a `hairline` where two meet (each derived from `background` when the manifest omits it). Panes keep `Borders::ALL`'s one-cell inset and paint it as padding through `widgets/surface.rs`, so every rect, hit target and content position is the same as under a boxed theme; only what the frame cells show changes. The workbench draws the seams in `App::paint_surface_seams`, because only the layout knows where two surfaces meet; the focused pane shows an accent rule along its top edge instead of the gradient box (sweeping the full teal-to-orange brand gradient under `ambient_glow`); overlays get a one-eighth-block card edge and a one-cell shadow. `Theme::ui` moves croft's navy-tinted chrome vocabulary onto the theme's surfaces, the way it moves it onto VS Code Light Modern for a light theme.

**Ambient backdrop glow (Croft Present).** A theme declaring `ambient_glow = true` (with optional `glow_top_left` / `glow_bottom_right` hex peaks, defaulting to Croft's presentation teal `#102826` and warm amber `#24140a`) runs `widgets::surface::paint_ambient_backdrop` once per frame after all panes and the status bar paint and before modals draw. Using a C2-smooth zero-`sqrt` radial falloff `(1 - d^2)^3`, it blends the dual-corner glow into resting pane surfaces (canvas at full strength, chrome and neutral hover fills slightly attenuated to preserve surface hierarchy) while leaving semantic fills, raised popups and explicit ANSI backgrounds intact. On Kitty-protocol terminals, above-background inline icon and welcome canvases (`z >= 0`) bake transparent so they composite over the glowing cells, while deep-z (`KITTY_Z_BELOW_TEXT_AND_BG`) placements keep `Color::Reset` backgrounds so images remain visible beneath popups; the raster minimap tints its own background pixels from the same field (deferred past `startup_gate::first_frame_pending()` on launch).

**Integrated terminal.** Each pane is prefilled with `theme.editor_bg()` before the grid paints, so default-bg cells show the theme background even on Ghostty and Kitty, which ignore the `SetColors` OSC that iTerm2 honors. Its 16-color ANSI palette comes from the theme's `ansi` array via `set_palette`.

### workspace.rs

The workspace's root-folder set for multi-root support: `WorkspaceRoots`, an ordered, never-empty list.

**The four accessors.** `primary()` is the launch identity — session sockets, relay and pair records stay keyed on it. `owning_root()` is the longest-prefix owner that per-root subsystems resolve against. `replace_primary` is the re-root semantic: a re-root changes what the window IS and collapses the set. `add` and `remove` are the Add/Remove Folder gestures, and the primary is never removable.

**Persistence.** The folder set persists per PRIMARY root in `~/.config/croft/workspace_folders.json`, following the terminal-session model where an empty list prunes its key. It is restored at startup and on a re-root through the normal add fan-out, with vanished folders dropped from the record.

**`.code-workspace` files.** VS Code-compatible files are supported. `read_workspace_file` parses JSONC, resolves folders relative to the file and retains explicit names and the `launch` block. Run and Debug reads the opened file again for picker and repeat launches, with the first folder as the default for workspace configurations. Returning to a directory clears the file association. Workspace-level settings and tasks are still ignored. `write_workspace_file` writes its own dir as `.`, siblings through `..`, and absolute paths only without a shared prefix. Saving over an existing file changes only its `folders` array, edited in place through `jsonc_edit` so a team file's settings, launch and task configs, extension recommendations and comments survive, and a folder it already lists keeps its entry with its `name`; a file that is not a JSONC object is refused, never replaced. The palette asks before changing an existing file's folder list and writes nothing when it already lists the set. `croft x.code-workspace` opens one from the CLI, where the first folder is primary and the file's set replaces the auto-store restore. Palette "Workspaces: Save Workspace As" and "Open Workspace from File" round-trip in-session.

**Fan-out on add.** `App::add_workspace_folder` fans an added root out to: the Explorer section; a per-root `FsWatch` (the per-OS watch caps split across roots, since they bound kernel resources per PROCESS, and each instance attributes drain events against ITS root); the multi-root Cmd+P index (`build_multi_file_index`, with root-name-prefixed rels and `filename_start` shifted so filename-tier scoring holds); the search worker (`SetRoots`, one balanced Hits stream over every root, with the panel stripping display paths against the owning root, name-prefixed when multi); the LSP layer (no `didChangeWorkspaceFolders`, because croft runs a server per (language, project root), so `project_root_for_roots` just bounds its manifest walk by the OWNING root and the added root is prewarmed like a fresh workspace); and the window title's " (Workspace)" marker.

### gui_path.rs

PATH repair for GUI launches, run once at the top of `Cli::run` before anything spawns.

**Why it is needed.** macOS launchd starts Croft.app — from the Dock, Spotlight, or an opened document — with only `/usr/bin:/bin:/usr/sbin:/sbin` plus whatever bundle dir the launching app appends. Ghostty's `--initial-command` runs croft under `bash --noprofile --norc`, so no rc file ever restores the rest. Every tool croft shells out to (pdftoppm, pdfinfo, git, ripgrep, the language servers, the pair CLIs) becomes invisible, and PDF previews freeze on page 1 with no page count.

**Detection and repair.** A PATH holding nothing but those system directories — `.app/` entries discounted, since an app putting its own bundle there is not a shell having run — is taken as a GUI inheritance. The probe asks the user's login shell via `$SHELL -l -i -c`. csh and tcsh accept `-l` only alone, so that family is marked a login shell the way login(1) does it, with a leading dash in argv[0], and runs `-i`, which makes tcsh read `~/.login`, the conventional home of a csh user's `path`. The value is printed by an inner `/bin/sh` reading the environment, because fish expands its own quoted `$PATH` space-joined. It is marker-delimited so rc-file chatter cannot be mistaken for the value, and read up to the END marker so a backgrounded grandchild holding the pipe open cannot stall it. It is bounded by a 3s timeout and reaped off-thread, so a wedged rc cannot wedge the probe. And it runs in its own session: an interactive zsh takes the terminal's foreground process group for job control, and a probe left in croft's session stole the TTY and made raw-mode setup fail with EIO once it exited.

**Startup never waits for the shell (#1973).** An interactive login shell takes as long as the user's rc files, often a second or more, and croft starts in milliseconds with no exceptions. So the repair runs from memory: the login shell's last answer is kept in `~/.cache/croft/login-path`, keyed by the shell's path so a user who switched shells never runs under the old one's PATH, and a GUI launch puts it back at once, before anything spawns. Once the editor's first frame is on screen (`main_loop`, never a short-lived subcommand, which could exit with the probe's shell still running), the shell is asked again on a thread of its own and its answer is remembered for the next launch, so a directory added to an rc file is seen one launch later. An editor session normally runs past the probe's 3 s timeout, which kills a shell wedged in its rc files. That probe starts under the PATH the launch inherited, never the one repaired from memory, or a remembered directory would come back in every answer and taking it out of an rc file could never take it off croft's PATH. The first GUI launch with nothing remembered starts under the inherited PATH; `croft install-launcher` and `croft setup-ghostty`, which a user runs from a terminal before that launch, ask the shell then (under launchd's PATH, not the terminal's) so it does not come to that.

**The refresh waits for the first frame.** The probe runs the user's whole rc, beside the pane's own login shell, so asked from the top of `app::run` it competed for the CPU with everything building the first frame. It is only for the next launch, so it starts once that frame is flushed.

**What skips the repair.** The pure liveness probes (`session-host --probe`, `collab-relay --probe`) return before the repair runs, because the remote launch script fires them on every SSH connect and remote attach never waits. The recovered answer goes in front of what we inherited, deduped, and nothing inherited is dropped. A terminal launch never probes. This is the same approach VS Code and Zed take.

### worker.rs

The test worker: RunAll, RunOne, RunFilter, RunSuite (header click) and Discover, per runner.

**Suite anchoring differs per runner.** The cargo arm anchors the suite with `suite_pattern`. pytest gets it positionally as a node-ID prefix. vitest and jest anchor the describe chain via `suite_title_anchor`, because their `-t` is an unanchored regex over the space-joined full name. One test is its whole chain anchored at both ends (`exact_title_anchor`, `^add works$`), so `works` does not also run `works with negatives`.

**The runners.** cargo (`test --no-fail-fast`, `-- --list`, plus `--workspace` when the root manifest has a `[workspace]` table, since at a root that is also a package plain `cargo test` covers only that package), pytest, vitest (`run --reporter=tap-flat`, `list`, file plus regex-escaped `-t`, since vitest's `-t` is a regex like jest's; with vitest `projects` or a `vitest.workspace.*` file, `list --json` and the json reporter's report instead, see #1504) and jest (`--json`, `--listTests` for file-level discovery, `--runTestsByPath` file plus regex-escaped `-t`; a bare file argument is a path regex that also matches `legacy/src/a.test.js`). They run via `cargo_cmd` / `pytest_cmd` / `js_cmd` — absolute binaries for the GUI-stripped PATH, `node_modules/.bin` first, NO_COLOR and CI for JS — plus `run_streaming`, which tees stderr to the Test Runner OUTPUT channel and streams Started(Activity)/Case/Finished over an mpsc channel the app drains each tick. The parse contract is a Vec per line, since jest's one JSON line carries the whole run. Go runs through `go_cmd` (`go test -json`) and `run_streaming_shown`, which puts the tests' own printed text, not the JSON events, in the OUTPUT channel. A Go package is named by its directory relative to the root (`.`, `./internal/db`), which `go test` also takes as its package argument. A root with no `go.mod` but a `go.work` is a Go project too: its `use`d modules' packages are named the same way, and every-package runs spell `./...` as one `./<module>/...` per module, since `go test ./...` refuses a workspace root with no module of its own, and a subtest keeps Go's `TestName/sub` as its leaf so it is never a suite. Debugging a Go test launches delve in `test` mode on the package directory with `-test.run`, anchored level by level like the run. CodeQL tests run through `run_codeql` (`codeql test run` with the app's `codeql`, which the worker is told via `SetCodeqlProgram`): discovery walks for query files with a `.expected` beside them without shelling the CLI, a suite is its folder and a test its file, and a failure's diff or compile errors are summarised in OUTPUT. The runner comes with the CodeQL extension from the signed index (#1842), not built in, so it claims nothing until CodeQL is added; the worker reads added extensions from the folder the app gives it (`SetExtensionsDir`), and the registry loads them after the bundled runners, so CodeQL's is detected last. It claims only a pack file that declares a test pack, so a query pack alone claims nothing; coverage and debugging report that they are not available.

**Debug-a-test binary selection.** `test_binary_candidates` builds candidates (lib before bin before integration, each carrying its target name and `src_path`), narrowed by the gesture's source file. A file that IS a target's `src_path` owns that target outright — exact even for a renamed `[[test]] path` target the file stem cannot predict. A module file narrows to its side of the build: `tests/` to integration harnesses, anything else to lib/bin, never widening. A `--list` probe then matches the listed name's final `::` segment exactly, so a lib test never claims an integration test's bare name, or vice versa. A nonzero cargo exit is a build error even when partial artifacts came out.

**Building off the UI thread.** The app runs `build_test_binary` on a background thread, with `pending_test_debug` drained per tick, so a cold build never freezes the UI. The pending slot remembers its build root, and the drain discards a binary whose workspace was re-rooted mid-build, instead of debugging the old project in the new cwd.

### quick_select.rs

A WezTerm-style quick-select pure core for the terminal pane (Ctrl+Shift+Space).

**Patterns.** A priority-ordered set: markdown and scheme URLs, scp git remotes, email, diff paths, sha256 digests, filesystem paths with optional `:line:col`, UUIDs, IPFS CIDs, git SHAs, IPv4/IPv6, hex colours and addresses, and 4+-digit numbers. Earlier patterns claim their span, so a URL is never shredded into path plus number.

**Matching across soft wraps.** Matching runs over the visible viewport rows stitched into LOGICAL lines by their soft-wrap flags (`find_matches_wrapped`). The pane hands per-row WRAPLINE bits alongside the text, keeping a wrapping row's trailing spaces since they are real mid-line cells. A match crossing the pane edge is seen whole, with its label anchored on the head span and highlight-only tail segments on the continuation rows — never an invisible head plus a mislabelled path-fragment tail.

**Labels.** WezTerm's scheme: a home-row alphabet, single chars until they run out, then the alphabet tail reserved as two-char prefixes. `label_matches` pairs bottom-priority: labels are assigned in reverse so the bottom-most match is cheapest to type, and when matches outnumber labels the TOP overflow is dropped, never the prompt-adjacent bottom. The status line counts the unlabelled.

**Mode ownership.** The app owns the mode (`App::terminal_quick_select`), pane-bound like copy mode: a per-frame invariant in `sync_focus_flags` closes it whenever anything moves the active pane. Typed chars filter the labels, a completed label copies via the clipboard, and UPPERCASE also pastes into the shell. The app pushes `HintSpan`s into the pane at the open-time scroll-clock reading (one `visible_lines_and_clock` snapshot), which the render loop re-bases every frame so labels follow their matches through streaming output. That render loop paints match spans green and overlays black-on-gold label cells through the same char-index colmap the find highlight uses.

### asciicast.rs

Writing a session as an asciicast v2 recording, behind "Session: Record Terminal as Asciicast". A cast is JSON Lines: a header object, then `[time, "o", data]` per output event and `[time, "r", "COLSxROWS"]` per resize. Both traps are in that sentence.

**The data is a JSON string, not bytes.** A terminal stream is full of control characters, so a raw quote, backslash or escape byte written with `format!` produces a file that is not JSON at all, and the player rejects the WHOLE recording rather than the one frame. Every payload goes through `serde_json` for that reason.

**Time must not go backwards.** `SystemTime` can step back across an NTP correction, and a player reading a decreasing timestamp either sleeps forever or panics. A backwards frame is therefore CLAMPED onto the previous instant, which shows as a burst — rather than dropped, which loses output the user saw, or written raw, which breaks playback for everything after it.

**It records the screen, not the byte stream.** The PTY bytes are consumed by the grid before the app sees them. Sampling comes from the dirty-drain, so an idle session records nothing rather than a frame per tick.

**Colour and cursor come from the grid.** A frame is the screen read in one lock (`screen_ansi_wrapped`): each row re-emits its cells' colours and attributes as SGR per run of equal style, and the frame ends by moving the player's cursor to the pane's cursor and showing it, or hiding it when the program hid it, so no frame inherits the previous frame's cursor. Redaction runs on the plain twin of each row; a row a rule touches is written as its masked plain text and gives up its colour, because a mask spliced between escapes could break them.

**Two sizing traps, both caught in review.** The header and the `r` events take the pane's INNER rect, because `Borders::ALL` costs a cell each side and the PTY is sized from the inner one; recording the outer size declares a terminal two columns too wide and the player re-wraps every long line at the wrong column. And a frame carries only the VISIBLE rows: `grid_lines` starts at `topmost_line()`, which is negative scrollback of up to 5000 rows, so writing all of it after a clear scrolls the live screen off the top. The cast would then show the tail of the history rather than what the user was looking at, at roughly 400 KB per frame.

### pair.rs

The AI pilot core (docs/MULTIPLAYER.md, "croft pair" / "resident navigator"). It spawns the `claude` CLI as a persistent stream-json conversation on stdio and teaches it a fenced protocol via `--append-system-prompt`. `pair.rs` keeps the one struct whose private fields nearly every part reads: `PairState`, the pilot's shared state, which the reader, pump and driver threads each lock briefly. A file in `pair/` is a child of `pair.rs` and can reach those fields, where a sibling could not. Each feature lives in a file of its own in `pair/`, beside `local.rs` and `proactive.rs`.

**The protocol.** `«EDIT file:R:C-R:C»` bodies stream into buffers token by token; `«NOTE file:R»` bodies anchor commentary to a line. Coordinates are 0-based char coordinates throughout. `FenceMachine` parses the token deltas incrementally, correctly across arbitrary splits, even mid-marker. EDIT headers also take a two-integer whole-line form `<file>:SR-ER` (rows inclusive, no column counting), which is what local models are steered to. Code: `pair/fence.rs`.

**Applying edits.** Edits apply through a regular collab guest seat at a tracked byte anchor. Both the anchor and every note offset shift via `shift_offset` over incoming RemoteEdit spans. Code: `pair/apply.rs`, with `shift_offset` in `pair/offsets.rs` and the notes in `pair/notes.rs`.

**Cancellation.** Any participant cancels mid-run via the gutter `■`, Cmd+K X, or the palette, which sends `CollabMsg::StreamCancel`. The pilot interrupts claude (`control_request`, feature-detected), reverts the streamed region, and broadcasts `CollabMsg::StreamState` inactive. Code: `pump_session` and `revert_region` in `pair/apply.rs`.

**Comment-only turns.** Yielded turns are comment-only at the host: `PairState::comment_only` discards EDIT fences whatever the model says. Code: the discard in `apply_fence_event` (`pair/apply.rs`); `PairState::begin_turn` (`pair/state.rs`) sets the flag.

**Sandboxing.** The claude child is sandboxed read-only — Read/Grep/Glob plus a read-only collab-agent MCP seat, `--strict-mcp-config`. The fence is the only write path. `--tools Read,Grep,Glob` makes those three its only built-in tools, and they carry no allow rule, so `dontAsk` runs them inside the workspace and denies them outside it. `--setting-sources user` loads only the user's own Claude Code settings: the workspace's `.claude/settings.json`, and the hooks in it, would otherwise run as soon as the navigator starts (#1926). Code: `claude_command` and the tool and settings lists in `pair/claude_cli.rs`.

**Seats and drivers.** `seat_pilot` builds the claude seat (child plus reader, stderr and pump threads); `seat_local` builds the childless local-endpoint seat (pair/local.rs). Both return the transport-polymorphic `Pilot`: a shared `TurnSink` for turn injection plus a `Transport` enum for teardown. That serves both drivers, the hidden `croft pair --repl` terminal REPL and the in-process PairHost. `Provider` (claude or local `base_url`) rides `PairConfig` and dispatches the seat. It is e2e-tested against a scripted python3 fake claude. Code: the seats, `Pilot` and `Transport` in `pair/seat.rs`, `TurnSink` in `pair/turns.rs`, `Provider` and `PairConfig` in `pair/provider.rs`, the REPL in `pair/repl.rs`, and the fake claude in `pair/claude_cli.rs`.

### hex.rs

The hex viewer and editor core. It is the routing fallback for every file the text heuristic rejects, plus the explicit "File: Reopen as Hex", replacing the old "Binary file" error.

**Pure state plus windowed file IO.** A 256 KiB window around the viewport is read on demand, so a multi-GB file opens instantly and is never loaded whole. Find streams in 1 MiB chunks with needle-length overlap, wraps at EOF, and is capped at 64 MB per invocation with the cap reported honestly.

**Rendering and frame truth.** The editor widget paints it (`render_hex`: offset gutter, hex grid with an 8-byte group gap, ASCII gutter, cursor and selection, status row) and writes the frame's layout and chosen bytes-per-row — 16, or 8 in narrow panes — back into the view for navigation and mouse hit-testing.

**FS-sync reload.** It refreshes the view in place with a new length and the same reader offset, following an atomic-write rename to a new inode.

**Save is refused for previews.** Save is structurally refused for every preview kind at the `write_buffer_to_disk` choke point, because the placeholder text buffer used to truncate the previewed file.

**Editing.** Overwrite-mode only. A sparse offset→byte map overlays the window (`effective_byte`). Bytes are typed as hex nibbles (high first) in the grid, or as characters in the ASCII gutter; Tab switches, and the cursor's mirror in the other pane stays visible. Undo/redo is an offset-plus-prior-value stack, with an amber tint on pending cells. `hex_save` writes just the changed bytes IN PLACE — an atomic rename would copy gigabytes for a two-byte fix — through its own path, never the text choke point, with the text tabs' disk-conflict double-press contract. Pending edits survive a same-path re-open; Revert discards them explicitly (`discard_edits`) before the reload; and read-only files refuse typing up front.

### symbol_range.rs

Keeps a symbol view pointed at its symbol while the file changes. A symbol tab is a view over a byte range, not a copy — that is what lets edits, LSP, diagnostics, undo and collab all work through one pipeline instead of two. The cost is that every edit can move the range.

**Three edit cases, and the one that matters.** An edit above the range shifts the whole range. An edit below it moves nothing. An edit inside it must grow or shrink the range rather than shift it. The third case is the one a naive implementation gets wrong: a symbol tab exists to be typed in, so shifting on an inside edit slides the range off the end of the very function it is showing.

**Two boundary decisions.** A deletion ending exactly at `start` counts as above, because its text was not the symbol's. A zero-width insertion at `start` counts as inside: the typed bytes land at the symbol's first position, and treating it as above would push the tab down and off as you type at the top of the function.

**Straddling an edge reports `Gone`.** An edit that straddles either boundary does not re-anchor. The surviving range would be half a function glued to whatever followed it, so closing the tab with a notice is the honest answer.

**`enclosing_symbol` picks by narrowest span.** It takes the innermost match by narrowest span, not by depth, so opening from inside a method shows the method rather than its `impl`. On a tie the last one wins, matching `OutlinePanel::follow_caret`. Symbols arrive parents-before-children, and two pickers disagreeing about "innermost" would highlight one symbol in the Outline while opening another as a tab.

**The tab carries its file as well as its range.** An offset means nothing in another buffer. Without the file, a collaborator editing `other.rs` would move a tab pointed at `main.rs`.

### osk.rs

On-screen keyboard for Termux, needed because mouse tracking blocks the native soft keyboard. It is a bottom-docked tappable band whose keys synthesize KeyEvents through `handle_key`.

**Layers.** Lower, shift, and two symbol pages: a Gboard `?123` page of digits and punctuation, and a `=\<` more-symbols page holding tilde, backtick, pipe, the bracket family, and math, typographic and currency glyphs. The row-3 lead key switches between them, in the position where Shift sits on the letter layers. There is also caps lock (letters only) and one-shot ctrl and alt latches on the bottom row next to space.

**Physical-keyboard geometry.** Structural keys carry max cell widths. The left column staggers `esc` < `tab` < `caps` < `shift` like a MacBook. Letters and space absorb wide-frame slack by water-filling. Enter grows into a two-row L on the right in both merged and split layouts, full-height even on one-row bands, and the collapse `⌄` key is about twice the width of the `split` key.

**Gboard-style split layout for foldables.** The number and top rows split 5|5; the home and bottom rows split one column earlier so `g` and `b` fall in the right thumb cluster. The top-right cluster parks a `\` at the far edge (`y u i o p \`), and qwerty letters keep their natural order. The halves are solved independently around a center gap of 2·width/9, space appears on both halves, and the layout merges again under 60 cols. The `split` key toggles it and it persists as `osk_split` in prefs.

**Sizing and theming.** Thumb-sized keys scale with frame height, and the non-focused pane folds away while the band is up. Key caps are drawn from the active theme's palette — brand-teal armed accent on Black, the historical navy on Dark.

**Dictation.** A tap-to-dictate mic key sits immediately right of the left alt, eating into the space bar (and into the left space half when split). It drives `voice.rs`.

### app/screencast.rs

Developer: Toggle Screencast Mode, VS Code's keystroke overlay, on `Ctrl+Shift+F8`. A terminal recording shows what happened but not what was pressed: the palette closes before anyone reads it, and there is no mouse pointer in it. While the mode is on, `handle_key` hands each press to `Screencast::press` before dispatching it, and the keys show as key caps in a box at the bottom of the workspace for `LINGER` after the last one.

**Chips.** A run of typed characters is one chip, a held key is one chip with a count (`↓ ×12`), and a `Cmd+K` chord's second key joins the leader's chip (`Ctrl+K Z`). A key that answers an armed `cmd_k_leader` is recorded after dispatch instead, as a chord step (`note_chord_step`), whether `handle_cmd_k_chord` ran a chord for it or it completed none, which, as in VS Code, only ends the wait. A character that completed none where typing is left out (a masked prompt, the shell) stays out all the same: it reached neither, but it may be the first character of a secret typed after a stray `Cmd+K`. `run_command` names its command on the chip of the key being dispatched, so a palette Enter or a `keybindings.json` chord reads `Enter  View: Toggle Zen Mode`. The hard-wired chords call their methods directly, and the overlay does not guess a title for them from the keybinding hints: `Ctrl+C` is Copy in the editor and SIGINT in the terminal, and a guessed name would be wrong there.

**Secrets stay off the screen.** The key is recorded before dispatch, while the prompt or pane it goes to is still the one open, so `screencast_hides_typing` knows where it lands. A key that would type a character there (a character with neither `Ctrl` nor `Cmd` held, `Alt` included, the test a masked prompt applies before it takes one) is left out in a masked input prompt, the connect dialog's password or passphrase phase, and the shell: a hosted pane's PTY lives in its pane host, so croft cannot read the termios that would say echo is off for a sudo password, and what the shell does echo is on screen anyway. Chords and named keys still show. A paste from the host terminal reaches croft as text, not as its `Cmd+V`, so `handle_paste` adds a `Paste` chip: never the text, which is as likely as anything to be a secret.

**Placement.** The box sits in `main_area`, above the status bar and the on-screen keyboard, and above the Zen hint while that shows. It moves to the top of the workspace while the bottom box would cover the editor or shell caret, which in a terminal demo is usually on the last row. A press lights its cell in the accent for `CLICK_LIT_FOR`; a press with a modifier held is a chip too (`Ctrl+Click`). `expire` runs every loop tick and redraws only when the keys or the light go. The mode is off at every launch, as VS Code's is. An inline image (an editor, Markdown or terminal preview) is sent after the frame and draws over the box where they meet; on Kitty images sit above the text layer, so the box cannot be repainted over one there as the chrome tooltip is on iTerm2 and Sixel.

### scrubber.rs

Moves through a branch's history. This is the cursor behind "Source Control: Scrub History": arrows step between commits, Home returns to the working tree. At a commit, Enter ("Open Scrubbed File Here") opens that version as a tab with no file behind it, and "Diff Scrubbed File to Working Tree" diffs it against the working copy: its open tab's unsaved edits, else the file on disk. Both leave the scrubber.

**Enter opens here only at a commit.** There, the edit guard already refuses typing into the live buffer hidden under the historical view. At the working tree, Enter is ordinary typing. The diff is a palette command.

**Leaving must restore the live buffer exactly, unsaved edits included.** Scrubbing is a way of looking, not of editing, and losing uncommitted work to answer a question about history would be worse than not having the feature. So the working tree is a *position* in the cursor rather than something the scrubber replaces — there is no state where the live buffer has been discarded and the scrubber owes it back.

**`Position::Working` is a variant, not `Option::None`.** An `Option` over a commit index invites "nothing selected" and "back at the working tree" to be the same value, and the second is where the user started.

**The Outline and breadcrumbs follow the commit.** While a commit is on screen, `sync_outline` fills the Outline from that version's own syntax tree, recomputed once per step (keyed by file and commit). No language server has seen that text. The breadcrumbs read the historical view's caret, and an Outline or breadcrumb jump lands in the historical view through `jump_in_scrub_view` rather than moving the hidden live buffer. Leaving drops the key, and the live outline is recomputed.

**The key hook sits below every modal guard in `handle_key_inner`.** A palette, prompt or picker opened while scrubbing keeps its own arrows. This holds by construction: each of those returns unconditionally, so a key only reaches the scrubber when none of them wanted it.

**Fed by `git::branch_history` (`--first-parent HEAD`), not `commit_graph`.** The commit graph's `--branches --tags` ref set exists to draw the repo-wide graph. With any other branch present, index 0 there is whatever topological order put first rather than HEAD.

**Two boundary decisions.** Stepping back from the tree lands on HEAD rather than skipping it — they are different views, since one has your unsaved edits. And the oldest commit is a wall rather than a wrap, because a drag that reappeared at the present would read as the slider slipping.

**A step never builds a view on the UI thread.** Highlighting and diffing a big file takes far longer than a frame (a 35,000-line file takes over half a second), and even splitting it into lines costs several milliseconds. So `ViewBuilder` runs two lanes on their own threads. The plain lane keeps the split text of the commits around the cursor ready; a step shows that at once. The finished lane builds the highlighted, gutter-marked view, which `App::drain_scrub_views` swaps in when it lands. Each step replaces both queues rather than adding to them, so a held arrow key leaves no backlog of commits already passed. The app keeps up to `SCRUB_VIEWS_KEPT` of each kind, so stepping back is free, and frees evicted views off the UI thread. The finished lane also parses the version's OUTLINE symbols, which `sync_outline` shows once they land (the previous outline of the same file stays until then; another file's is cleared), since parsing the whole file on each step cost about 400 ms. Both lanes also fill the whole-buffer caches a first paint would compute (fold tables, conflict markers, the widest line), so the UI thread paints only the visible rows. Measured on this repository's `src/app/mod.rs` before it was split into feature files (35k lines, 121 commits), a warm step is about 1 ms p50 and 2 ms p95, against the 16 ms budget.

### pair_host.rs

The resident navigator's in-process host. The App spawns the pilot itself, the way it hosts LSP servers, when the workspace's `<hash>.pair.json` activation record (written by `croft pair`, `session::pair_record_path`) is enabled. On a plain launch it self-appoints the collab OWNER seat first: only an owner answers the pilot's snapshot requests, and solo guests never host.

**The pilot's voice arrives as `PairEvent`s.** They are drained once per tick by `App::poll_pair`, covering anchored notes (gutter `◆` diamonds plus the anchored note popup, F4 cycles, Esc dismisses), commentary on the Navigator OUTPUT channel, turn ends, and death. On death the seat is unseated with no auto-respawn, following the LSP precedent.

**Two kinds of turn.** Ask turns (`Cmd+K Q`, gutter and selection menus) may edit. Yield turns (`Cmd+K Y`) carry the diff since the navigator's last look and are comment-only.

**A persistent visible caret.** The seat keeps one in the navigator's identity orange (`NAVIGATOR_ACCENT`, the comment-box accent). It parks at the ask/reply row and at every landed note (`PairState::park_caret`; pending parks are resolved by the pump after bootstrap and superseded by any newer explicit caret), and streams along during edits. It is identified by the seat's per-file site ids (`caret_sites`, never the display name), both for coloring and for the `collab.carets` cleanup on every unseat path.

**Teardown.** Dropping the host reverts, hangs up, and grace-kills the claude child. A local seat has no child: its turn queue closes and the worker drains out.

**Backend.** It comes from the record's provider — claude by default, `local` (older `ollama`) meaning pair/local.rs — and the idle `◆` badge names the local model via `title()`.

### marketplace.rs

Fetches a theme from a marketplace. It resolves a `publisher.name` id, a marketplace or Open VSX URL, or a `vscode:extension/...` link into an `ExtensionId`, downloads the `.vsix`, and lifts one member out of it for `vscode_theme.rs` to convert.

**A `.vsix` is treated as a hostile container.** It is a zip that may carry JavaScript, native binaries, and a manifest telling an editor to run them. So no extension code is fetched to be run or kept, no `package.json` field but `contributes.themes` is read, nothing is installed or executed, and the scratch directory goes whether the conversion succeeded or not.

**Drawing the fetch boundary.**

- The URL is rebuilt from the parsed id rather than echoing the input, so nothing attacker-shaped reaches the fetch even if host parsing were loose.
- Redirects are followed one hop at a time, with the host re-checked at each hop against a small fetch allowlist. ureq re-applies no host policy across a hop, so following them blindly would carry the fetch off the boundary. Refusing them outright is not the answer either: Open VSX 302s its downloads to its CDN, so every Open VSX theme would fail.
- The URL Open VSX names is re-checked against that same allowlist.
- The theme LABEL is sanitised before it names a file. The label is the one field arriving from inside the archive that no charset rule had touched, and `Path::join` with an absolute one discards the base entirely.

**Both galleries are real destinations, not one with a spare alias.** The themes bundled with VS Code answer 404 on the Microsoft gallery and 200 on Open VSX.

### testing/

Test Runner. A background worker runs the project's test tool off the render loop and streams parsed cases into the Testing panel, mirroring the drain-per-tick pattern of app/git_worker and dap. It is a `jobs::Worker` on a thread named `test-runner`. `worker.rs` keeps what the app and the worker's parts share: `Runner`, `TestRequest` and the numbered `Sent` that carries it, `TestResponse` with the `CoverageError` it carries, `TestWorker`, and the `RunControl` and `EpochTx` structs whose fields several parts read. Each part of the worker lives in a file of its own in `worker/`.

**Runner selection.** `cargo test` for Rust, `pytest` for Python, `vitest`, `jest`, `node --test` or Mocha for JS/TS, `npm test` for custom test scripts, `go test` for Go and `dotnet test` for .NET, picked per workspace by `registry::runner_for` from `[[test_runners]]` manifest data. When no enabled runner claims the root, the four run entry points refuse with a status, and the worker refuses a queued request with a dedicated `Refused` response *before* any `Started`. The panel rolls the Running marks back and keeps its tree. Neither layer ever falls through to cargo, so a disabled runner extension really does stop runs. Opening the Testing view never looks for the runner on the UI thread (#1841): finding it reads every runner manifest and can walk the tree for CodeQL test packs, so the view queues a *quiet* discover and the worker decides. The worker answers a quiet discover with a `QuietDiscovery` marker before anything else, and only that marker clears the view's queued flag, so another request's answers cannot let a reopen queue a second discover. A root no runner claims ends at the marker, which says nothing; `r` in the view asks loudly and gets the refusal.

**Re-rooting.** An Explorer re-root rebinds the worker, resets the panel, and re-discovers. So does focusing a file in a different workspace folder under multi-root (`active_test_root`, the same focus-follow as the SCM surfaces; tasks, run-active-file, and the DAP launch cwd/venv ceiling resolve per owning folder too). Every request carries the epoch it was sent under, and its answers come back tagged with it, so a run still streaming for the old root is dropped by the drain — the commit graph's root-tag idea.

**After a crash (#2592).** The app numbers its requests and tags them with their epoch; the thread counts nothing itself, so a fresh thread agrees with the app about which requests a cancel covers and which root an answer is for. When the thread ends, the drain kills the runner it was reading from, ends a run or discovery in flight as stopped (its Running marks go back, as on a cancel) and says so on the status line, and gives the fresh thread the root, `codeql` program and extensions folder again. The run is not sent again: a run can have side effects. A second crash within a minute stops the worker and the status line says so; the next run or discovery starts it again.

**Debug-a-test.** `Cmd+K Shift+Enter`, or Alt+click on the gutter `▷`, hands a test to the DAP stack. pytest goes as a debugpy `module` launch under the project's interpreter (`pytest_debug_launch_request`; the adapter injects debugpy into the debuggee). cargo goes via `worker::build_test_binary` (`cargo test --no-run --message-format=json`, with the bin/lib artifact outranking integration targets), launched under lldb-dap with the test name as its libtest filter argv (`lldb_test_launch_request`).

### commit_graph.rs

The Source Control COMMITS section: a repo-wide commit graph with box-drawing lane rails — VS Code's Source Control Graph in the tig idiom.

**`layout_graph` is the pure classic lane algorithm.** Each lane holds the hash it expects next. A commit lands on the first lane expecting it; duplicate expectations close into the node (`╯`/`╰`); a merge's extra parents open lanes (`╮`/`╭`) or junction into a lane already expecting that parent (`┤`/`├`); pass-through rails cross long connectors as `┼`. It runs on the fetch thread over `git::commit_graph` (`git log --branches --tags HEAD --topo-order`, 400 commits).

**Row painting and interaction.** Rows paint rails colour-cycled by lane, ref badges (HEAD bold accent, tags gold), the subject, and a right-aligned age. Clicking a row opens the commit's full patch (`git::show_commit`) in a read-only tab. Right-clicking a row opens the commit's actions (#1627): Cherry-Pick and Revert run through `run_mutation_keeping_conflicts`, so a conflict stops like one started in a terminal and Git: Continue / Skip / Abort take over; Checkout (Detached), Create Branch / Tag Here (the existing name prompts, with the commit as the start point), Reset Current Branch to Here (Soft / Mixed / Hard, Hard asked twice like Undo Last Commit on a pushed commit), and Copy Commit Hash / Message.

**Refetching.** It refetches whenever the git worker sees `head_oid` move (commit, checkout, pull). A refresh triggered while one is inflight is queued to re-fire when the stale reply drains, so a Make Root racing a fetch never strands the panel on Loading. The section collapses from its header and keeps scroll across same-tip background refreshes.

**Section hit rects are zeroed every frame.** This panel's rects, and the Explorer's OPEN EDITORS / TIMELINE / DEPENDENCIES / OUTLINE rects, are zeroed at the top of every `App::render` and re-recorded by whichever sections actually paint. Otherwise a section that stops rendering keeps its stale rect, and `handle_mouse`'s swallow-on-containment checks ate every click the new view painted in those cells: the Explorer's bottom sections shadowed this graph's rows after a view switch, killing commit clicks.

### markdown.rs

Rendered Markdown preview (`Cmd/Ctrl+Shift+V`): a pulldown-cmark event stream turned into styled ratatui lines.

**Pure module, stateful editor.** The module is pure; the editor holds the `MarkdownPreview` state and paints it through a wrapping Paragraph, so text reflows with the pane. It is rebuilt lazily when `built_seq` falls behind the buffer's edit seq, and rebuilt eagerly by `rehighlight_for_theme` on a theme switch, since the lines bake the theme's colors in.

**Link navigation (#931).** Tab and Shift+Tab move through the rendered destinations in `MdLinks`. The preview reveals the focused link using its span and wrapped row, even within a long paragraph. Enter follows it through the same path and scheme checks as a click. Focus belongs to the rendered link list so rebuilding a preview drops stale targets.

**Heading links in interactive previews.** `src/app/web_preview/documents/markdown.rs` shares `heading_slug` with the text preview. The document worker collects heading labels and reserves explicit heading IDs, footnote targets and HTML anchors before assigning names. A second pass supplies the IDs to the HTML writer. Unless the document supplies a base address, a local `about:srcdoc` base keeps fragment navigation in TGK’s current document. The browser handles scrolling and history.

**A preview to the side follows its source (#1605).** Split panes hold separate buffers, so a preview in one pane whose file is the active tab of another pane is built from that tab's text, not its own buffer, by `App::sync_markdown_side_previews` each tick (Markdown: Open Preview to the Side, `Cmd+K V`, sets the pair up). `follows` records the source edit it shows, so a still source costs nothing, and the preview's own buffer stays clean. A same-path reload (the FS-sync sweep after that source is saved, an external rewrite, a revert) keeps the preview and rebuilds it from the new text instead of dropping the tab back to source.

**What it renders.** Headings (H1/H2 accent bold), emphasis and strikethrough, inline code, links (underlined accent), nested, ordered and task lists, blockquote bars, GitHub alerts (`> [!NOTE]`, a title row with an icon and the bar in the alert's colour, #1386), aligned tables with a header rule, horizontal rules, and fenced code blocks highlighted by the same tree-sitter registry the editor uses (`lang_for_fence` maps info strings).

**Footnotes and README HTML (#970).** References receive numbers on first use. The parser defers definition events until the end of the document so links and runnable fences get their final rows during rendering. Definition rows stay out of the monotonic scroll map. `html5gum` tokenizes raw blocks and inline tags for text, formatting and links. HTML images always show their labels and the preview never loads remote content.

**Local images render inline.** When the terminal supports an image protocol, the build resolves non-URL paths against the file's directory and reserves aspect-derived blank rows per picture, using trim-safe anchors. The render publishes each anchor's wrapped visual row plus the paragraph area as frame truth. The app's overlay bakes the topmost visible picture once per `(path, mtime, fitted cells)` into a dedicated image-overlay slot and re-emits it per frame. On Kitty that slot is its own image id at the below-text z; iTerm2 and sixel paint cells directly. It hides under menus and popups like every image overlay. Without a protocol, the preview keeps the alt text and path on a single line. A capability change rebuilds the preview from its source, including side previews and document cards.

**Remote URLs and missing files keep the labelled placeholder** — the preview never fetches.

**Links can be followed (#931).** The build keeps each link's destination with the `(line, span)` of every span drawing it, and each heading's GitHub slug with its source line. `link_at` repaints the visible lines with each link's spans coloured by its index, so the paragraph's own wrap places them and the cell under the pointer names the link. The app follows a click or Ctrl+click on release: `#slug` scrolls through the scroll-sync map, a relative path opens through the file-reference path, `http(s)` goes to the browser, any other scheme is refused.

**Chord forwarding.** `setup-iterm2` forwards the chord (and also relocates iTerm2's "Paste Selection" menu item off `Cmd+Shift+V`), as does `setup-ghostty`.

### testing.rs

The Testing sidebar widget: the test suite tree, grouped by module or pytest file, with live pass/fail/skip status glyphs.

**Summary line.** It reflects the Activity — Discovering, Running, or a tally — with a leading `run failed` marker when the runner exited nonzero without streaming a Failed case. A compile error reports no cases, and a stale failure from an earlier run cannot mask the marker. The failing-test count here feeds the beaker activity badge.

**A failure during a run is never downgraded by a later pass for the same name.** Two harnesses in one `cargo test --no-fail-fast` can report the same test path, and stdout carries no harness identity to separate them (cargo's "Running unittests …" banner is on stderr, read by another thread). The row they share is honest only when it shows the worst outcome. The `Running` run-start mark is exempt, since `start_single` paints it through the same call and a fixed test must be able to go green on a re-run.

**A scoped run's skips land only on the rows it marked Running.** vitest and jest run one test, or a suite, as the whole file under a `-t` filter, and report every test the filter left out as skipped (`# SKIP`, `pending`). That is the filter, not a result (#1371), so while a `start_single` or `start_filter` run is in flight a skip for any other known row is ignored: the rest of the file keeps its last pass or failure, and the header tally with it. A full run takes every skip.

**Rollback on finish.** A finished run rolls back marked cases it never reported, the same as a worker refusal, so a compile error cannot strand Running dots.

**Run at cursor** resolves a leaf that is unique in the tree to its full name, for an exact run.

**Clipping.** Rows clip by display width (`set_stringn`), so CJK names stop at the scrollbar lane.

**Controls.** The view discovers on first open, Enter runs all tests, and `r` re-discovers. Each row's play/status glyph is the click-to-run button, while clicking a case's name reveals its source (`hit_at` maps the click).

### triggers.rs

iTerm2-style terminal triggers read from `~/.config/croft/triggers.json` — tolerant JSONC like `keybindings.json`, opened from the palette via "Preferences: Open Terminal Triggers (JSON)", and reloaded on save. Each rule is a regex plus an action.

**`highlight` is painted at render time** over the visible rows, with per-rule `#rrggbb` fg/bg drawn under find, quick-select, cursor and selection so those win. It is free when idle and persists into scrollback.

**`notify` and `bell` run in the PTY reader thread**, as a third sniffer beside `PortSniffer` and `OscSniffer`. `TriggerScanner` strips escape sequences with a CSI/OSC/DCS state machine, buffers the current line capped at `LINE_CAP`, treats a lone `\r` as an in-place rewrite so progress bars never spam, but treats `\r\n` as the PTY line ending. It matches once per completed line.

**Alt-screen tracking is positional.** It tracks entry and exit by DECSET/DECRST 47/1047/1049 and RIS in the stream itself, so alt-screen content never fires while primary text sharing a chunk with a transition still does. The reader feeds it every chunk unconditionally — otherwise its state machine would desync and splice phantom lines across skipped gaps.

**Hit delivery.** Hits flow over an mpsc channel drained by the app tick into the status bar, with `\0`-`\9` capture interpolation. `capture` hits carry the whole matched line and land in the CAPTURES panel instead — see `widgets/captures.rs`. The reader scans a chunk before parsing it, so every hit knows where its line ended in the chunk; the parser stops there for a `capture` hit, and the hit records the row the line started on.

**Distribution to panes.** Panes get the set via `set_triggers`, a ptr-eq no-op re-pushed every drain tick, so panes are covered wherever they were created; the inner Arc swaps on config reload.

**The built-in secret rules are a flag, compiled once.** `with_builtin_redactions` only turns them on; the rules live in one process-wide `BUILTIN_REDACTIONS`, which `app::run` compiles on a thread of its own at launch (it was a fifth of the work before the first frame). `redact_spans` reads them only for a row with text, since every built-in shape carries text, so a blank pane never waits for the compile, and a row with text that arrives first waits only for the rest of it.

### terminal_session.rs

Terminal session restore. The panel's layout — pane order, per-pane cwd and manual name, active index — persists per workspace root in `~/.config/croft/terminal_sessions.json`.

**When it saves.** On structural changes (split, close, undo-close, rename, reorder), at quit, and on a workspace re-root.

**Re-root behavior.** A re-root files the outgoing root's layout under *its* key before the switch. It then restores the incoming root's saved layout the way startup does, but only when the panel is still the untouched startup default: one unnamed shell, no input ever written, no launched program (`PtyTerminal::is_pristine`). A panel with any user state survives the re-root untouched, since navigation must never destroy live shells.

**What comes back depends on where croft runs (#1458).** Over SSH (`SSH_CONNECTION`/`SSH_CLIENT`, as `croft remote` runs it), every recorded pane comes back, as a fresh shell in its directory when its pane host is gone, so a dropped connection returns to the panel it had; running programs are not re-run. A local launch brings back only panes with something still in them: a shell still running in its pane host, and an agent lane whose worktree exists. A plain pane whose shell ended would only come back empty, so it is left out, and a launch with nothing to bring back keeps the one default terminal. `App::restore_terminal_session_with(respawn)` is the switch the tests drive.

**Pruning the default.** The default single-unnamed-pane-at-root layout prunes its key. Directory equality goes through `canonicalize`, so macOS's `/private` symlink never defeats the prune.

**Testability.** `App::terminal_session_path` is a field so tests can redirect it.

**An unreadable store refuses updates rather than being treated as empty.** Treating an existing but unreadable or unparseable store as empty wiped every other workspace's layout. A missing file, by contrast, is the normal first run.

**Save safety.** Saves run under `workspace::update_json_store`'s exclusive cross-process lock with unique-temp-file renames, and a failure is latched into the next structural status (`terminal_status`).

### pdf.rs

PDF rasteriser. It prefers `pdftoppm` (poppler) and falls back to macOS `sips`.

**Link extraction.** `page_links` shells out to `pdftohtml -xml` and parses the result with `parse_pdf2xml_links`. A click on the preview maps its cell back through the `fit_image_auto` placement (`iterm2_inline::cell_source_fraction`) to page fractions, then hit-tests the current page's cached link rects.

**Per-anchor geometry is approximated.** Each `<a>` gets the proportional horizontal slice of its text run's rect, because pdf2xml carries no per-anchor geometry and poppler often wraps only part of a run. Among several overlapping hits — adjacent TOC lines overlap outright — the link covering most of the cell wins.

**Where links go.** External URLs open with the OS opener behind an http/https/mailto allowlist. A document-supplied `file://` or custom scheme is a one-click app launch and is dropped. Internal GoTo targets flip the page.

**The renderer's stderr is read from one place, without blocking (#553).** A reader thread published it chunk by chunk, which was right about the constraint — the pipe only reaches end of file once every holder of its write end is gone, and a descendant the renderer forked can hold it long after the renderer exited — but it made the answer depend on that thread being SCHEDULED. Measured on a loaded machine, the renderer's second line was still in the pipe when the poll gave up, so a failing render reported its generic first line and dropped the specific cause.

The pipe is non-blocking now and drained by the same loop that waits for the exit. Everything the renderer itself wrote is in the pipe by the time it exits, so a drain-until-`WouldBlock` after the exit takes all of it with no window to lose. `WouldBlock` means "nothing more available", not "nothing more coming" — the distinction a blocking read cannot make, and the reason end-of-file was never usable here. The settle poll survives only for a DESCENDANT's late writes, which is generosity rather than the thing standing between the user and half an error.

**Extraction is lazy.** Text-anchored links only, extracted on first click and re-extracted after a page flip.

**FS-sync reload keeps your place in one rasterisation.** When pdflatex rebuilds the open file, the reader comes up on its current page in a single render: `open_pdf` consumes the editor's `pdf_restore_page` request, clamped to the fresh page count. Restoring the page with a *second* render after the open left a window where that render's transient failure silently snapped the reader to page 1. Now such a failure fails the whole open, and the failed-reload path keeps both the last good render and the place.

### problems.rs

The panel group's PROBLEMS tab: aggregated workspace diagnostics projected from the App's per-file store.

**Keyboard navigation.** F8 and Shift+F8 walk matching diagnostics in panel order. Alt restricts the walk to the current file. The walk respects text and severity filters and expands a folded group when it reaches that file. The panel uses its live layout for selection, related locations and Enter. A refresh preserves the selected diagnostic by path and content. Mouse hits still use the frame the user saw.

**Toolbar.** A severity filter cycling All / Errors / Errors & Warnings; a free-text filter typed while the tab is focused that substring-matches message or path and composes with the severity cycle; and a group-by-file toggle between collapsible per-file headers and a flat file-annotated list. Click a diagnostic to jump, a header to collapse. Under a diagnostic, each related location its server sent (`relatedInformation`: "immutable borrow occurs here") is an indented row of its own that jumps there. croft's `Diagnostic` stores no copy of them; `Diagnostic::related` builds them on demand from the server's own diagnostic, which it already keeps. The editor's hover lists them too. The filter drops files with no matching diagnostic, but the tab badge counts stay unfiltered.

**Whole-project checks.** The explicit command builds a plan on a worker from the primary folder's TypeScript, ESLint, Python, Cargo and Go markers. A TypeScript solution checks each referenced project. The worker runs the tools in sequence and checks for cancellation between them. Each invocation uses the existing timeout and output limits. The app scans both output streams, reports per-tool failures, and replaces the project producer's batch. Automatic TypeScript checks preserve the other tools' rows. An explicit request during a background check reuses its compiler output and runs the remaining tools.

**Workspace reports.** The empty state distinguishes an unanswered workspace request from an empty report. A successful workspace pull, including an empty one, reaches the UI separately from file updates. An explicit project check can also establish the result. In Whole Project scope the default for `ty.diagnosticMode` is `workspace`. The setting is applied when the server first requests configuration. Changing the effective mode restarts the server groups that run ty and sends open documents again. On retirement the worker also withdraws the old server’s findings for unopened files, even if it never supplied result ids.

**Build problem matchers.** Every finished command's output — captured escape-free at the `133;D` mark into `FinishedCommand::output`, with a clock-rebased span from the C mark's row and a tail cap of 5000 lines. Once a wipe erases that row, the span starts at the top of the screen the wipe left; the reader stops the parser at each wipe, as at each mark, so the scroll clock still counts the rows that scroll after it — runs through `build_matchers::scan`. That covers rustc two-line pairs, tsc (both shapes), gcc/clang generic, python tracebacks (deepest frame), and eslint stylish. The hits land beside the LSP entries under their tool's source badge, with paths resolved lexically against the command's cwd.

**Column units.** Each `BuildDiag` keeps its matcher's units across path resolution and project checks. Rust counts characters, TypeScript and ESLint use UTF-16, Go and Clang count UTF-8 bytes, and modern GCC uses display cells. For a generic compiler row we use `-fdiagnostics-column-unit` first, then `build_column_unit` or detection from the command. A hidden compiler defaults to display cells. A pattern in `matchers.json` can set `"columnUnit"` to `"char"` (default), `"utf16"`, `"byte"` or `"display"`. At installation we convert a file's rows together, grouped by line and unit, within the existing 8 MiB per file and 32 MiB per batch limits. Unresolved UTF-16 columns take the same path as LSP positions when opened.

**Replacement, not accumulation.** A pane's next scanned command replaces its previous contribution, so a clean rebuild clears its errors. "Problems: Clear Build Diagnostics" wipes them all.

**User-defined matchers** (`problem_matchers.rs`) extend the same boundary scan, and background matchers publish mid-run — see that module's entry.

### diff.rs

Side-by-side file diff renderer, used by the explorer's Compare action. It also derives hunk ranges from the row model and builds the single-hunk unified patches behind the diff pane's S / U / R stage / unstage / revert keys.

**Staging is gated to the Source Control HEAD diff** via `left_is_git_head` — a Timeline snapshot diff never reaches the index. A `HeadVsIndex` view can unstage (its right side is the index itself) but not revert. Patches restore each line's CRLF bytes and git's no-newline marker. The action row follows the newest click or hunk jump, never a stale caret.

**Live refresh.** Every `DiffData` records a `DiffSource` plus `(mtime, len)` stamps of its file-backed sides. The sources are `HeadVsWorking {root, rel}` for the Source Control view, `HeadVsIndex {root, rel}` for its Staged Changes rows (both sides read from git, so only a status drain rebuilds it, #3307), `FixedLeft` for a Timeline snapshot, `TwoFiles` for Compare, `GitCommand` for the staged, branch and previous-commit views, and `Static` for a deletion tombstone.

**The sweep.** `App::refresh_open_diff_views` walks every split group's diff tabs and rebuilds through `rebuild_diff_view`: from disk when a side's stamp moved (called from `drain_fs_events` and the poll), and from HEAD or a re-run `git diff` when the git worker's status lands (called from `drain_git_responses`, so the cadence is the worker's debounce).

**Reader state survives.** `carry_view_from` keeps the reader's whitespace mode, scroll, pan, hunk anchor and find. Identical content is left untouched, so selection and find survive a no-op write.

### manager.rs

LSP lifecycle: pre-warm, spawn, `did_open`, `did_change`, `did_save`, completion, `documentSymbol`, inlay hints, `documentHighlight`, call hierarchy, and shutdown. `manager.rs` keeps the `LspManager` type, its constructor and the command enum, the worker's and each server's state, and the helpers several features share; each feature's code is in a file under `manager/`, named with it below.

**Replies** (`manager.rs`). Each of the 31 kinds of reply (completion, hover, definition, diagnostics, progress and the rest) has its own channel from the worker back to the app. `reply_channels` makes them in pairs: the worker holds the senders (`ResultSenders`) and the manager the receivers (`Replies`), named alike. Kinds never share a channel, so one kind's replies arrive in the order they were sent, and the app drains the kinds in its own fixed order each tick. Tests answer a request without a server through one clone of every sender. The app reads declaration, type definition, rename, formatting and code-action replies with one rule, `take_reply` (in `app/language_servers.rs`): drain the channel, keep the last reply to the request still waited on, and end the wait. The other kinds keep their own rules: definition and peek share a channel, completion shares one with its resolve, and hover, on-type formatting, linked editing, colour presentations and rust-analyzer each read their replies their own way.

**What a server can do** (`server_support`, in `manager/capabilities.rs`). As each server starts, its initialize reply is read once into a `ServerSupport`: one answer per feature croft asks servers for, kept on the server's state for its life. A provider sent as a bare `false` counts as unsupported. Type-hierarchy support is the one answer read from the raw reply instead, which `lsp-types` 0.95 cannot carry (#613). Tests feed it a server's capabilities as JSON, without starting a server.

**Framework language servers** (#2276). A server can opt in with `workspace_markers` or `package_deps`. Croft checks the project and its ancestors up to the owning workspace before provisioning, also on late installs. A matching Angular or Tailwind project can give an HTML file its own server root. The first capable primary and every capable `additive` server contribute completions, hover, navigation and colours. Each completion keeps its origin for resolution. Existing JS/TS client sharing and the ESLint consent check still apply. A framework server holds up an answer the primary has given for at most one second (`ask_all`), restarts by itself while the primary keeps running, and is never sent a file from outside the workspace.

**Workspace pre-warm at startup** (`prewarm_workspace`, in `manager/servers.rs`) follows VS Code's `workspaceContains` activation: every language whose root marker sits in the workspace root gets its servers spawned before any file opens, asked by `main_loop` the moment the first frame is up so a server's start never competes with it, so rust-analyzer's cold indexing overlaps with tree browsing instead of starting at the first `.rs` open. The scan is non-recursive stat calls, and the command is inert under `cfg(test)` so test-built Apps never spawn real servers.

**`did_save`** (`manager/documents.rs`). `Cmd+S` makes rust-analyzer re-run check-on-save, so PROBLEMS refreshes. The notification goes only to a server whose `textDocumentSync` asked for it: `save` present (rust-analyzer's `save: {}`), or the bare pre-`save` sync-kind number, which VS Code also reads as a request. A server that omits `save` (ruff) is not sent one, and `includeText: true` gets the saved buffer in the notification. croft declares document sync without dynamic registration, which is what makes rust-analyzer advertise `save` up front rather than register it later.

**Pull diagnostics (LSP 3.17 `workspace/diagnostic`, `manager/diagnostics.rs`).** Servers that advertise `diagnosticProvider.workspaceDiagnostics` (taplo does; vtsls does not, which is why the `tsc --noEmit` fallback exists) are asked for the whole project's problems over the existing connection, once as they spawn and again whenever one sends `workspace/diagnostic/refresh`. Three things make it work rather than merely happen:

- **croft has to ask to be told.** A conforming server publishes `diagnosticProvider` only when the client declares `textDocument.diagnostic`, and sends the refresh only when it declares `workspace.diagnostics.refreshSupport` - plural, the one capability the spec pluralises, and the one `lsp-types` 0.95 emits in the singular. croft declares BOTH names, since a server reading the spec name would otherwise never see it and never send a refresh. Undeclared, the capability reads as "no server supports this" rather than as a missing declaration.
- **`previousResultIds` are what make it cheap.** Each server's last ids go back with the next pull, and files that have not moved come back as `Unchanged` and are not re-processed. A `Full` report with no id *forgets* the file: sending back an id the server never issued for the current content invites an `Unchanged` answer for a file that did change.
- **The reports rejoin the push path.** They land on the same channel under the same server name, so the per-file, per-server store already replaces a server's set wholesale and `rebuild_problems` already walks files no editor has open. An empty report is the server clearing a fixed file, so it is forwarded rather than skipped.

**Document pulls (LSP 3.17 `textDocument/diagnostic`, #866, `manager/diagnostics.rs`).** Declaring `textDocument.diagnostic` also tells servers that croft pulls per document, and many then stop pushing: rumdl and the VS Code JSON, CSS and HTML servers publish nothing once they see it. So every server advertising `diagnosticProvider` is asked for each open document: at `didOpen`, after edits (debounced, so a burst of typing sends one pull), and on `workspace/diagnostic/refresh`. The answer rejoins the push path like a workspace report. A per-document generation drops any pull a later edit has overtaken, before it is sent or when it answers late; generations never repeat within a session, so a pull from before a close is stale after the reopen too. An unanswered pull retires the server from document pulls, for the same leaked-request reason as the workspace pull. `didClose` withdraws a pulled set, unless that server also reports per workspace.

**Inlay hints** (`manager/decorations.rs`). A whole-document `textDocument/inlayHint` once per edit-batch, capability-gated, with labels normalised (parts joined, padding folded to spaces). The reply is seq-tagged so the app drops a batch computed against older text.

**`documentHighlight`** (`manager/text_ranges.rs`). The occurrences of the symbol under a resting caret, fired by the app's 250ms idle tick. It is request-id and edit-seq gated, so a reply for a moved caret or edited text never paints.

**Split documents.** A new text split starts from the current buffer, including unsaved text, undo and redo, line endings, encoding, BOM and the disk stamp that protects against overwriting an external change. Each pane owns its cursor, selection, folds and scroll. `App::sync_symbol_views` also checks plain text splits around edits and saves, with a cheap revision check when nothing changed. The changed view sends its text and save point to the others. Undo snapshots share their packed text across groups. Independently changed views with different unsaved contents stay separate so a move or quit can warn before discarding either copy. A live collaboration session manages its own replicas.

**Symbol tabs.** `Cmd+K Shift+V` (palette "Editor: Open Symbol as Its Own Tab", OUTLINE right-click, `Alt+Enter` in the workspace symbol picker) opens a normal `Editor` tab that holds the whole file plus a `symbol_view: Option<SymbolView>` (`src/symbol_range.rs`). Render, caret, scroll, secondary carets, occurrence selection, edge deletes, line moves, join, counted line deletes, find and Replace All are clipped to the view's `first..=last` lines, so every editor feature works unchanged. Vim operators clamp their lines and selection to those lines too, and the minimap draws and maps only them. A file and its symbol tabs share one group with separate `edit_seq`s, so every per-path pass over `iter_tabs()` must let one tab speak for the path: `sync_lsp` takes the active tab when it holds the file, else the first, and walks every split group, the active one first, so a file held only in another group stays open on the servers with its unsaved text and a rename computed for it fits that buffer (#915); `sync_markdown_lint` takes the first. The minimap's re-emit key carries the document and its drawn lines, so switching between two tabs that agree on everything else still repaints it. A symbol tab is found again by its tree-sitter identity (name, kind, depth and item line), not by the picker's title or first line. `App::sync_symbol_views` runs each tick, right after every editor key and before the watcher drain. It first mirrors the text between all tabs of one path, except for a file live in a collab session, whose tabs each receive the session's edits: the tab whose `edit_seq` moved past its `mirror_seq` is the source, and `Editor::mirror_lines_from` splices its lines into the others, keeping carets and clear selections and folding each of the source's undo steps (`undo_step_id`) into one step of its own. Because siblings are synced before any watcher event, a save from one tab never reads as a conflict in another. Then `SymbolView::follow` shifts each range through the edit. An edit on the range's edge is placed by the caret that made it: a line opened just above a symbol stays out, one opened at its end from its own tab grows it, and a collaborator's edit is never the tab's own. The name is re-derived from the Tree-sitter outline only when the edit touches the symbol's heading line, whose offset moves with lines added or removed above it; a lost range re-anchors to a same-named symbol of the same kind and depth overlapping the old lines carried through the edit, and a symbol that is gone closes its tab, unless the tab holds unsaved text no whole-file tab of the path holds: then it becomes that file's ordinary tab, so the edits survive. `find_tab_with_path` skips symbol tabs so opening a file never lands in one; session capture keeps only orphaned symbol tabs, one per file, as plain file tabs.

**Inline completion (LSP 3.18, #607, `manager/completion.rs`).** `textDocument/inlineCompletion` is still "proposed" in `lsp-types` 0.95, so croft builds it with the `proposed` feature, which also adds clangd's unofficial `offsetEncoding` fields (left unset). croft declares the capability, records per server instance (language and project root, as completion triggers are) whether a running server advertises `inlineCompletionProvider`, and the app reads that synchronously for the file's root: such a server (Copilot's) answers for its files instead of the model. Only the first item with text is used; a snippet becomes its plain text, and an item whose range spans lines is skipped, as the protocol forbids it. An unroutable request is never answered, like linked editing, because the app asks once per caret and edit anyway.

**Call hierarchy** (`manager/navigation.rs`). `prepareCallHierarchy` plus `incomingCalls`/`outgoingCalls`, one level per `Cmd+K H` / `Cmd+K Shift+H` invocation into the shared location picker. Incoming rows jump to the call expression, outgoing to the callee's definition.

**A language left with no server says so once (#930, `manager/discovery.rs`).** When every server a language registers is missing from PATH and none can be installed (no provision, or a Go provision with no `go`), `missing_servers_note` names the missing commands and `report_missing_servers_once` puts the note in the status bar and OUTPUT › Server Provisioning, once per language per session. A provisioned server that can still install stays quiet here, since its install reports its own progress.

### problem_matchers.rs

User-defined problem matchers, read from `~/.config/croft/matchers.json` and workspace `.croft/matchers.json` (palette "Preferences: Open Problem Matchers (JSON)", reloaded on save). They compile into `CompiledMatcher`s: single or multi-line regex sequences with named groups (file/line/col/severity/message/code, VS Code-style `loop` tails), `applies_to` command globs, and `severity_map`.

**tasks.json `problemMatcher` values.** `$tsc`, `$tsc-watch`, `$rustc`, `$eslint-stylish` and `$gcc` map onto the built-in table narrowed by source tag. Inline VS Code pattern objects with numeric indices translate. Unknown `$names` degrade to the built-in scan. These are assigned per task pane on run and are exclusive for that pane's batch scans.

**Background matchers (`begins`/`ends`) run on the live stream.** `WatchEngine` consumes the completed lines the `TriggerScanner` already produces (`scan_collect` — no second byte scanner), collects the window with a cap, and on `ends` publishes the scanned batch over an mpsc the app drains. That replaces the pane's PROBLEMS batch every cycle, with the watcher's own exit-rescan skipped once so old cycles never resurrect.

**Bad regexes drop at load.** A regex compile error drops the entry with a warning in OUTPUT · Matchers, so the stream path only ever sees compiled regexes.

### vscode_theme.rs

VS Code colour theme import: converts a theme `.json` (JSONC, plus `include` chains, base first) into a croft `[[themes]]` manifest under `~/.config/croft/extensions/`, behind `croft theme-import`. It reads a theme file; `marketplace.rs` next door is what fetches one.

**The mapping is real work, not a rename.** VS Code names hundreds of workbench keys and colours code by TextMate scope, while a croft theme is a small fixed palette.

- **Workbench keys map by a documented priority list per slot.** `activityBarBadge.background` leads the accent, because most themes set `focusBorder` to a muted grey.
- **Translucent colours composite over the resolved background** rather than dropping their alpha.
- **The `terminal.ansi*` palette is taken all-16-or-none**, because a half-themed terminal reads as a rendering bug.
- **Each syntax role takes the first TextMate scope a theme defines for it, matching downward only.** A rule for `entity.name.function.decorator` colours decorators and must not answer for functions in general — which is what turned One Dark Pro's calls yellow before it was fixed.

**Derived slots are reported.** Every croft slot the source theme never named is derived and reported, so an imported theme's invented colours are visible rather than silent.

### app/explorer.rs

Explorer checks for zoxide when the jump popup opens. If the host lacks
the binary, the popup restores the last failure for this release and
target from `~/.croft/zoxide-<version>-<target>.failure`. Termux uses
a separate record for its package manager. Only `y` starts another
attempt. The worker publishes the result before the UI refreshes the
directory list, and writes the offered shell hook only after a successful
install.

### file_tree.rs

An `ignore::WalkBuilder`-backed tree with lazy children, fs-watcher refresh, multi-select, drag-drop, bulk trash, and reveal-path on `Cmd+P` open. `file_tree.rs` keeps the tree itself: `FileTree`, whose private fields every part reads, its constructor, and `Node`, the row it lists. Each feature lives in a file of its own in `file_tree/`.

**Symbolic links (#985).** Listings record whether a row is a link and whether its target exists. Linked directories expand under the alias and compact chains stop at the link. The file index and workspace search keep aliases in results while filtering resolved destinations at link boundaries. Replace All resolves the paths again at confirmation and refreshes clean tabs open through any alias.

**Multi-root ready.** `add_root` appends further workspace roots as depth-0 section rows (`root_paths` enumerates them; `self.root` stays the primary). Every root-special behavior keys on the row's *depth*, not index 0: Collapse All spares all root rows, the delete guard refuses them, and `reveal_path` plus the ignored-set ancestor walk resolve through the owning root (longest prefix, so nested roots pick the deeper one). Sticky ancestors were depth-based already.

**Sticky scroll** (VS Code 1.86's tree sticky). Scrolled deep, the off-screen ancestor chain of the top visible row pins to the top band. `sticky_ancestors` walks nearest-smaller-depth backwards, with a cap of 3 that keeps the deepest levels. The band overpaints content rows but never the selected row: the scroll clamp keeps selection on screen, so its band-relative row bounds the band.

**Mouse handling against the band.** Hit rows are recorded per render as frame truth. A left-click on a pinned row selects it and scrolls it to the top; a right-click context-menus the pinned dir instead of the covered row. Both mouse arms resolve the band *before* `node_at_y`.

**Compact folders** (VS Code's `explorer.compactFolders`, #1486). Listing a folder row (`fold`) also lists each folder that is the only entry of the one above, so `src/main/java/com/acme` is one row. Its `path` is the deepest folder, so create, paste, drop, rename and delete act there, and `folded` counts the folders above it. Folding happens when the row is listed, as VS Code resolves single-child folders on expand. Listing a parent never peeks into its children, so a big folder costs no more to open than before. Each listing re-derives the chain from the top, and `index_of_dir` / `row_of` answer for every folder a row shows. An entry added to `main` therefore reaches that row and splits it, and the poll stamps the folded folders too. Workspace roots never fold. `disable_compact_folders` turns it off.

### shell_integration.rs

`OSC 133` / `7` / `9` shell integration. The module holds `OscSniffer`, an incremental scanner that the PTY reader thread tees raw bytes through, plus the per-shell shim writers that make the shell emit those marks.

**Why croft sniffs the bytes itself.** alacritty drops unknown OSC before any handler sees it, so croft splits its `Processor::advance` at each mark and samples the cursor exactly where it landed.

**zsh.** `ensure_zsh_shim` writes a `ZDOTDIR` shim that sources the user's real dotfiles, then installs precmd/preexec hooks emitting prompt marks and cwd. `CROFT_SHELL_INTEGRATION=0` opts out. An inherited `ZDOTDIR` pointing at croft's own shim falls back to HOME. One pointing at another terminal's injection shim — Ghostty or kitty launching croft as their command — is chained through instead: after sourcing that shim's `.zshenv`, whatever `ZDOTDIR` it restored is taken as the user's true dotfile dir.

**bash.** `ensure_bash_shim` uses the `$ENV` + `--posix` bootstrap kitty invented and Ghostty copied. Posix-mode bash reads only `$ENV`, so the shim leaves posix mode, replays the login/non-login startup files bash itself would have picked, then wires precmd via `PROMPT_COMMAND` — array-aware on 5.1+, exit capture first, arm last — and preexec via funsub `PS0` on 5.3+ or a bash-preexec-style `DEBUG` trap below that. Where bash-preexec is present, it joins that project's hook arrays. A version probe gates the `$ENV` route on bash >= 4.4, because macOS's system 3.2 ignores `$ENV` in posix mode and would lose its startup files. Below that, bash reads the shim through `--rcfile`, as VS Code's `--init-file` does it. A login bash ignores `--rcfile`, so that shell starts non-login and `CROFT_BASH_LOGIN` asks the shim to replay `/etc/profile` and the first of `.bash_profile`, `.bash_login` and `.profile` in its place; only a spawn that asked for `-l` sets it. The cost is login-only behaviour: `logout` refuses and `.bash_logout` does not run.

**fish.** `ensure_fish_integration` injects a `vendor_conf.d` script by prepending `XDG_DATA_DIRS`. The script restores `XDG_DATA_DIRS` first so children never see it, then defers to fish 4's native `OSC 133`/`7` emission — kitty's `forward-char-passive` detection. It installs event hooks only on old fish, since a second emitter double-decorates. fish 3 has no event for the end of the prompt, so on each `fish_prompt` event (which fires just before the prompt is drawn) the hooks wrap the user's `fish_prompt`, unless it is already croft's wrapper, so that it prints `133;B` after the prompt. Without that mark the B→C span is empty and no command reaches the history (#1514).

**The running croft first on PATH.** `croft` typed in a pane must be the croft running it, or `croft view`, `croft edit` and `croft --version` answer from another install (#1854: cargo's 0.2.32 window, Homebrew's 0.2.28 in its pane). `ensure_pane_bin` keeps a directory under the cache dir, keyed by the binary's path, holding only a `croft` link to the running binary; anything else in it would shadow the user's tools. The pane's PATH starts with it and `CROFT_PANE_BIN` names it. Each shim puts it first again once the user's startup files have run, because one running `brew shellenv` prepends /opt/homebrew/bin after croft set PATH: zsh and fish at the first prompt, bash after the replayed startup files. zsh waits for a one-shot `precmd` because a login zsh reads the user's own `.zlogin` after `.zshrc` (the shim has handed `ZDOTDIR` back by then, so the shim's `.zlogin` never runs in a pane); fish waits for the first `fish_prompt` because `vendor_conf.d` runs before `config.fish`. With no `CROFT_PANE_BIN` the hooks are not installed, since prepending an empty value would put the current directory on PATH. A croft that cannot make its own link drops an inherited `CROFT_PANE_BIN`, which would name the outer croft.

**What the marks feed.** They power Cmd+Opt+Up/Down command navigation and the command decorations. `OSC 7` feeds split-pane cwd inheritance and carries the reporting host (`Cwd(path, Option<host>)`) — an in-pane SSH session with integration moves it to the remote hostname, feeding the per-host accents. `OSC 9` surfaces in the status bar.

**Progress reports.** The `9;4;state;percent` sub-namespace (ConEmu progress: 0 clear / 1 normal / 2 error / 3 indeterminate / 4 warning, percent clamped) parses to `OscEvent::Progress` rather than a notification, and drives the pane's bottom-border gauge — held per pane, cleared on state 0 or the command's `133;D`.

### source_control.rs

The Source Control sidebar widget, including the multi-root REPOSITORIES overview. `source_control.rs` keeps the panel itself: `SourceControlPanel`, whose private fields every part reads, its constructor, and `RowActionAreas`, which the drawing fills in and the clicks read. Each feature lives in a file of its own in `source_control/`.

**The repositories overview.** One row per workspace folder that is a repo, each with a disambiguated label, its branch, and a porcelain change count from `GitStatus.changed_count`. The active row is highlighted, and the overview paints in the no-repo state too so other folders' repos stay reachable. Clicking a row PINS the panel via `App::scm_pin`, released when the focus-derived folder changes. The rows are a Tab stop (#871): the arrows move a keyboard row (`repo_cursor`), which takes the selection band while the section has the keys, and Enter pins as a click does. The activity badge sums `changed_count` across all workers. Code: `source_control/repositories.rs`.

**The Tab stops (#871).** `KeyStop` names the one part of the view that has the keys: REPOSITORIES, the message box, the change list, COMMITS, or in a folder with no repository the card's buttons. `source_control/key_stops.rs` lists the stops on screen in VS Code's order, which Tab and Shift+Tab walk round, and `settle_keys` hands the keys back to the message box (or the card) when their stop leaves the screen, so only a drawn part ever wears the focus. It runs when the status or the repositories change and before every draw. Code: `source_control/key_stops.rs`.
### agents.rs

Tracks agent lanes: which panes are running a coding agent, and whether that agent is working, waiting for the user, or idle. `claude`, `codex`, `aider`, `gemini` and `crush` are built in, and `~/.config/croft/agents.json` extends or replaces those rows and is reloaded on save. A row's `launch` is the command a worktree lane starts the agent with.

**How an agent is recognised.** By the pane's foreground process name against each row's `process` list. A script runtime (`node`, or `MainThread` on newer Node, `bun`, `deno`, `python`) says nothing by its name, and Codex CLI and Gemini CLI installed with npm run as `node`, so for those alone the sampler also reads argv and the script's basename (`node …/bin/gemini` is `gemini`) is matched first. A script that names no agent leaves the runtime's own name, so a row listing `node` still matches.

**How the state is judged.** An agent that reports its own status over OSC 7501 (Claude Code 2.1.295+, Crush 0.98+) is taken at its word, with no screen reading: `working` is Working; `blocked`, `done` and `error` hand the turn back to the user, as a prompt on screen did, so they are Waiting; `idle` is Idle. Only the seated agent's own reports count, so one agent's leftover `done` never speaks for the next: reports made while no agent held the foreground are dropped at the next sample, and a probe, shell prompt or reset in the stream marks a new program, which is what tells two agents apart when one replaces the other between samples (with no such mark, the newcomer's reports so far cannot be told from the old one's and go too). An agent that has not reported is judged from the pane's last-output stamp and its last visible rows, matched against its prompt patterns. An agent in the foreground never emits OSC 133 marks, so there is no shell-integration signal to read instead. `crush` has no prompt patterns: before 0.98 it reads only as working or idle.

**What the UI shows.** The pill wears `◆ claude ◐`, and the status bar counts seated agents with a click that reveals the waiting pane. `AgentEvent::{Seated, Working, Waiting, Gone}` are queued for the tick, with `Waiting` fired once per prompt.

**The built-in prompt regexes compile once, off the startup path.** `Prompts` holds an agent's patterns and compiles them the first time a screen is read for that agent; every copy of the built-in table shares the one compile, which `app::run` starts on a thread of its own at launch (it was a sixth of the work before the first frame). Rows from `agents.json` compile when they load, so a broken pattern is still counted.

### program_status.rs

OSC 7501, the program status protocol (spec revision 0.4): a program reports for itself whether it is idle, working, blocked on the user, done or failed.

**The probe is answered in stream order.** Claude Code sends `ESC ] 7501 ; ? ST` and reports nothing until the terminal answers. It sends a device-attributes query right behind the probe, which every terminal answers, to tell "unsupported" without a timeout. So the pane reader answers on the same channel alacritty's own replies use, after advancing the parser only up to the probe: the answer is queued before the device-attributes reply the next bytes produce.

**Parsing follows the spec's ignore rules.** A malformed pair or unknown key is skipped; a missing or unknown state, a bad `id` (never falling back to the root record), or `msg`/`title` text that is too long, not base64 or holds a control character ignores the report whole, as does a sequence over 4096 bytes. `kind`, `progress` and `app` are read for nothing yet, and their bad values are harmless by the spec.

**Lifetimes.** One record per id, at most 256, the least recently updated evicted first. `clear` removes an id and everything under it, or every record. A new shell prompt (`133;A`) drops all but `done` and `error`; a full reset (RIS) drops everything. Both, and a probe, also mark a new program having the pane: `reported_since` reads only reports after the latest such mark.

### ansi_text.rs

An SGR span parser for colour-bearing text. One pass turns a raw line into visible text plus styled spans, covering 16 / 256 / truecolor, bold, dim, italic, underline and inverse.

**Why non-SGR escapes are dropped.** Cursor movement, OSC and DCS sequences are discarded because a log file is a stream transcript, not a screen.

**Two entry points, one allocation.** `parse_into` writes into a caller-owned line so a bulk scan reuses one allocation instead of building a String and a span Vec per line. `parse_line` wraps it for one-shot callers.

**One implementation on purpose.** There is a single copy of the stripping rules. A second "just strip the escapes" implementation would drift from this one, and everything that trusts the stripped text — find, copy, `path:line` scanning — must see the same characters the renderer painted.

**A stream ends lines at newlines, not at chunks.** `AnsiStream` parses output that arrives in pieces, as a debug adapter's `output` events do, where one line can come in several events and an event can end mid-line or mid-escape (#1501, #932). It keeps the line it is in the middle of open until a newline ends it, blank lines included, and a carriage return rewrites the open line, so a progress bar redraws in place. The Debug Console keeps one stream per session and output category, shows each open line as it reads so far and redraws it where it stands.

### archive.rs

Whether a file is an archive, and one file out of a zip. What is in an archive is read by the program of the `archives` extension (see archive_tree/archive.rs); this stays in croft because the theme import takes files out of a `.vsix`.

**A name or the content alone can mislead,** so `is_archive` takes both: a `notes.zip` may be plain text, a jar may open with a shell script, and a gzip is an archive only when the first block it decompresses to is a tar header (a rotated log is not). croft cannot look into xz, bzip2 or zstd, so `notes.txt.xz` is taken by its name for what it is, one compressed file. As it runs on the frame loop, it reads little: the head, the last 64 KB of a zip (and its ZIP64 record), and of a gzip as much as the first block takes, at most 1 MB.

**Extraction is lexically contained.** `extract_zip_member` writes ONE member into a destination under a strictly LEXICAL containment check: absolute paths, drive prefixes and `..`-traversal are refused before anything is written, and zip-slip is tested. Extraction is capped at 100MB.

### archive_tree/archive.rs

How the program of the `archives` extension reads an archive. It lists members without reading payloads: zip-based packages (zip, jar, whl, apk, aar, war, ear, nupkg, vsix, epub) through the central directory, tar, tar.gz, tar.xz, tar.bz2 and tar.zst through a header walk. The bzip2 and zstd decoders are pure Rust (`bzip2` on its libbz2-rs-sys backend, and `ruzstd`), so the musl and Android cross builds need no C toolchain for them.

**Why the gate comes before the parse.** `ZipArchive::new` parses the whole central directory before any count exists, and a zip's members cost as little as 47 bytes each. So the directory's own size, from the record at the end of the file, is what is capped (`ZIP_LIST_CAP`, #493): a large zip of a few files lists, and one of 400k tiny members is refused. Tar is capped by file size at `TAR_LIST_CAP`, with an additional decoded-byte cap while a compressed one streams. The bzip2 and zstd readers take every stream or frame in the file, as `bzip2 -d` and `zstd -d` do, so a `pbzip2` or `pzstd` archive lists whole. A `.tar.xz` is decoded into memory under the same cap: its declared size is checked first, then the decoder stops at the cap, so an xz bomb is refused rather than inflated.

**How it reaches the editor.** As the tree of an extension's program (`ext_tree.rs`). Enter has the program write the member to the session scratch dir, whose copy opens read-only through the standard open dispatch, so every member renders with its real viewer.

### captures.rs

The panel group's CAPTURES tab, modelled on iTerm2's Capture Output. It holds output lines collected by `capture` triggers — the pane label, the interpolated message, and the whole escape-stripped line — with the newest selected. It is a pure widget, capped at 500 entries.

**Jumping back to the line.** Enter or a click has the App switch to TERMINAL, find the pane by shell pid, locate the grid row matching the captured text, scroll it into view and select it. The match is a prefix match, since long lines wrap. Each entry carries an id for the row its line started on, which the pane's reader records with the parser stopped right after the line, so the jump takes that row (or a match at most two rows from it): a line every re-run prints again jumps to its own run's copy, not the newest (#1450). The pane owns the rows (`CaptureRows`), kept as scroll-clock content ids. A wipe that erases a row drops it, as does the pane's Clear, and a resize re-finds each row by its place among the line starts counted up from the cursor, since re-wrapping moves different lines by different numbers of rows. Under a full-screen program the hidden primary grid re-wraps too, out of reach, so each row's place becomes unknown and its entry finds the line by its text and its order among the copies: one match further up for each later printed line of that text still held (two triggers on one line count once), so a repeat is not stood in for and a copy that rotated off reports gone; a wipe of the scrollback drops such rows, since their place cannot be checked. A row that was erased or rotated off the scrollback makes the entry report the line gone instead of standing a later copy in for it. An entry with no anchor, or whose pane closed so the jump falls back to the active one, takes the newest match.

**Asking Navigator about a line.** It also shapes the "Ask Navigator about this line" turn: `context_window` gives the rows around the hit, `first_file_ref` gives the leftmost `path:line` in the line, and `ask_prompt` masks the line, the trigger message and the context through the caller's redaction, capping the excerpt at `ASK_CONTEXT_CHARS`.

### catalog.rs

The curated MCP catalog, the AVAILABLE tier of the Extensions panel. Bundled `CATALOG_MANIFESTS` (Web Fetch, Time, MarkItDown and csvlens) are merged with the remote signed index. csvlens is a `[[viewers]]` entry: a terminal program run on a file in its own pane rather than an MCP sidecar.

**CodeQL is an add-on from the signed index, not a built-in (#1842).** Its side bar, activity-bar icon and "CodeQL:" commands are native code, but most users never need them, so its manifest (the `ql` language, the CLI's language server and the `codeql test run` runner) is published in croft-extensions and reaches AVAILABLE through the signed index; the tests carry a byte-identical copy, `registry_index::CODEQL_MANIFEST`. App keeps `installed_extensions`, the bundled ids plus the user extensions dir's, read at launch and again whenever the panel refreshes; `is_extension_enabled` requires installed and not disabled, so the icon, the side bar, session restore and variant-analysis polling stay off until CodeQL is added. The palette hides every `Command::is_codeql` command until then, and `run_command` refuses one a keybinding names, saying where to add it. Adding any extension clears a disabled state left for its id, as from when CodeQL was built in. Its language server is live at once: when the installed set or the disable set changes, `App::reload_lsp_extensions` hands the manager the manifests on disk, `LspManager::reload_extensions` rebuilds the language table and, if any language's servers changed, sends the worker the new registry. The worker stops the servers of each language that changed and forgets them, every other language's servers keep running, and the app re-opens its tabs, so a `.ql` already open reaches the new server.

**Install and uninstall paths.** `install_in()` writes a bundled entry's manifest into the app's own extensions dir, or delegates a remote id to `registry_index::install_remote` (Available → Add → Installed). `uninstall_in()` removes it from that dir (Installed → Available), an index entry as well as a catalog one.

**The provenance gate.** An install, from the bundled catalog, the signed index or a bundle, leaves `.croft-added` beside the manifest with the sha256 croft wrote. `is_removable()` goes by it: a manifest that still matches is croft's, an edited one is the user's and is neither removed nor replaced. What the index lists does not matter then, so an entry that leaves the index, or a machine that only ever used bundles, can still uninstall. A record or a manifest that cannot be read counts as the user's. Without that file, as for an install from before croft kept it, `is_catalog_entry() ‖ registry_index::is_index_entry()` decides. A hand-dropped user manifest is never removed.

**One install at a time.** An install and an uninstall hold a lock on the extensions folder (`.lock` in it), because the program and the manifest that names it are two steps. An uninstall and the add of a bundled catalog entry run on the UI thread, so they say that another croft is busy instead of waiting. `registry_index::put_manifest` readies the settings: unless the manifest is the one already there, it forgets what the user allowed the old one to run, before the new one is written. What its tools looked like stays recorded, so a replacement whose tool changed is refused until the user approves it. It clears a disabled state the id had when the user asked for it (one set since, in another window, stays), before a first install and after a replacement, so an interruption leaves neither a new extension that stays off nor an old one that is back on. A program is unpacked into a folder named for its manifest's hash, so the installed manifest has its own until it is replaced; the same manifest again is a repair, and if that fails, the program that was there comes back (`ext_payload::Placed`). An uninstall removes only the manifest its confirmation was about. A settings change holds `prefs::writing` from reading the file to replacing it: a lock between this croft's threads, and on the settings folder between crofts, since a window saves settings while `croft extension install` runs.

**A consent is about one manifest.** A resolved viewer or command carries the sha256 of the manifest it was read from, a consent is saved with it (`mcp_consented_manifests`), and `App::has_extension_consent` compares the two. So a replaced manifest is asked about again, in an open window, after a restart, and in every profile, though only the active profile's consent is taken out of its files. An id in `mcp_consented` without a manifest, from a hand edit or an older croft, holds only while there is no `.croft-added`: once croft has installed the extension, the id may be about a manifest that was replaced, or uninstalled from another profile. It never lets an extension's program open files (`App::has_program_consent`). For an extension with a program, the saved value is a hash of the manifest's and the archive's (`ext_payload::approval`), because the signed index can list another archive for the same manifest. `ask_program` checks it before every request, and `ext_host` starts only the program it was about, so a tab opened before a replacement never asks the new program; its file has to be opened again. The check and the start, up to the program's first answer, happen under a lock on that extension's programs (`ext_payload::hold`), which an install holds from before it moves a program into place until it is settled or undone. A running program also has a shared lock on the note in its own folder (`ext_payload::in_use`), so an upgrade deletes the folder it replaced only when nothing runs from it, and marks it otherwise; the next start of the new program deletes marked ones. The yes is for the whole extension, so for one with a program the question names everything it runs, and for a server or viewer that croft installs, what that is and where it comes from (`lsp::install::origin`).

**Destructive actions need confirmation.** Add goes through the panel's +Add. Remove goes through the trash button or Delete, and both open a confirmation popup (`InputPurpose::ExtensionUninstall`, Enter uninstalls, Esc keeps), so a destructive action never fires from a single click or keypress.

### lsp/client.rs

The async-lsp client wrapper. Its router forwards diagnostics and work-done progress (`$/progress`, for example rust-analyzer's "Indexing…") to the status bar, and acknowledges workspace refresh requests (`semanticTokens/refresh`, `inlayHint/refresh`, `diagnostic/refresh`) into shared re-pull flags the app polls.

**Workspace folders declared and answered from one list.** It declares the `workspace.workspaceFolders` capability, because without it a server may legally ignore the folders array in `initialize`. It answers the LSP 3.6 server→client `workspace/workspaceFolders` request with the same folder list `initialize` carried — one list serves both, so they can never disagree. `didChangeWorkspaceFolders` waits for a multi-root add/remove-folder lifecycle.

**Server stderr keeps its severity.** stderr lines land in OUTPUT at the severity of their tracing level token (`stderr_level`), not a blanket info.

**async-lsp is built from `vendor/async-lsp`.** It is the 0.2.4 release with one change, described in that folder's `PATCHED.md` and wired in through `[patch.crates-io]`: a message from a server is parsed once. Published, every reply went through serde's `flatten` over an `untagged` enum, which buffers the whole message into a tree, copies it, and builds a `Value` from the copy, before the waiting request converts it into its own type; the semantic tokens of a 2 MB file briefly took ~90 MB that way. Now a response's result stays the JSON text it arrived as until the request decodes it straight into its type. The remote source sync ships `vendor/` with the rest of the build inputs, and CI runs the vendored crate's tests, which pin the patched decode.

### command_history.rs

Durable cross-session shell command history, the atuin model embedded in the editor. Every command a shell-integrated pane finishes is appended as one JSONL line under `~/.config/croft/command_history.jsonl` with cwd, exit, duration and timestamp.

**No shell-side hooks needed.** The reader thread reads the typed text from the OSC 133 B→C mark span at the `133;C` mark and sends it at `133;D` (`FinishedCommand`), so the record needs nothing installed on the shell side.

**Search and compaction.** `search` is newest-first, case-insensitive substring, deduped to the newest run per command text, with scopes all / this-directory / failed-only. The file compacts back to the newest 10k entries once it doubles past the cap.

**Using it.** Ctrl+Shift+H opens the popup (`widgets/history_popup.rs`); Enter types the pick at the prompt without running it.

### command_registry.rs

The shortcut hints for Replace in File, Go to Symbol in Workspace and Transpose Characters follow the editor's platform-specific key routing. The keymap also checks alternate editor shortcuts for conflicts. The clipboard commands share their selection and paste handlers with the editor menu.

Every built-in command croft can run from the palette, a menu or a keybinding, declared once in the `commands!` table: one row per command, in the palette's order before anything is typed, with its variant, `keybindings.json` id, title and shortcut hint, and the reason beside any hint that is empty or unusual. The macro makes the `Command` enum, `ALL_COMMANDS`, the id, title and hint lookups, `from_id` (one `match` from a `keybindings.json` id to its command) and each command's `Group` from the rows, and a row missing a field does not compile. A group (the terminal's commands, whose chords run while the terminal has focus; CodeQL's, which leave the palette until CodeQL is enabled) is declared on its row, so renaming a title cannot change what a command does. Beside the table are `LAYOUT_COMMANDS` (the Customize Layout popup's order) and each command's extra search words. The hints are written with the macOS names; `hint_for_platform` and `glyph_hint_for_platform` spell a hint or a menu's glyph chord for another platform, `Ctrl` for `Cmd` except the chords with no `Ctrl` form, which read `Super` or the chord Linux uses. `src/app/tests/golden/commands.txt` saves every command as the palette knows it (#2062), and `every_command_matches_the_saved_registry` fails when any of it moves.

### extensions.rs

The Extensions sidebar widget. It projects the bundled and user extension manifests (`ext_manifest.rs` summaries) into a theme-aware list, grouped under BUILT-IN, INSTALLED and AVAILABLE headers.

**Row anatomy and affordances.** Each row is a coloured language/file mark, a name, a blurb, and a rounded pill toggle (Powerline caps plus knob, brand-teal on, grey off). AVAILABLE rows get a +Add affordance; removable INSTALLED rows get a trash button, just left of the switch. `RowState`, which App sets with `set_states`, adds what is going on: a download, a newer version (with an Update button left of the trash), or what went wrong, each as a line in place of the blurb. The newer versions come from `catalog::relisted`, which compares the manifests croft installed with those the catalog and the cached index list; stopped programs come from `ext_host::Programs::troubles`. A local filter box narrows by name, blurb or id — there is no marketplace — with a clear (✕) and a refresh (⟳) affordance.

**The widget reports, App owns the state.** Row, switch, trash, clear and refresh clicks are reported back to App through `click_uninstall` / `click_action` / `click_clear` / `click_refresh` / `item_at`. App owns the disabled-set prefs, the catalog install/uninstall, the remote-index refresh, and the per-control hover tooltips, which fire only over a control and never over the row body.

### hover_popup.rs

An anchored popup with a 300 ms dwell. It serves the LSP hover (wide), the tab-path tooltip, and `new_compact` button hints (shrink-to-fit) for chrome controls, all driven off one `ui_tooltip_at` dispatch in `app/mod.rs`. Show or Focus Hover (`Cmd+K Cmd+I`, #1518) opens the same LSP hover from the keyboard: `hover_at` resolves it for the caret's buffer point instead of the pointer's cell and anchors the popup at the caret. `ui_tooltip_text_at` wraps that dispatch for the hints whose text is the data under the pointer rather than a control's name: a Search result row's full path (#2008), since the row itself names only the file. Rows move under a resting pointer as hits stream in or the list scrolls, so `reread_ui_tooltip` reads the hint again at the pointer whenever the list's scroll, hit count or visibility changes.

Language server hovers request Markdown first and retain the reply's format. The shared `popup_docs` renderer sizes both hover themes and the completion pane from the visible text, reuses syntax highlighting for fenced code and keeps link labels inert. Plain text, diagnostics and chrome hints keep their punctuation. A selected completion caches its rows until the selection or theme changes.

**Peek Definition.** It also renders Peek Definition (Alt+F12 or the palette). The same LSP definition request, tagged with `peek_definition_request_id`, opens a caret-anchored excerpt popup: a `status_path(path):line` header, a `peek_excerpt` window (4 above, 12 total, clamped), and the definition row marked `▶`. Text comes from the buffer when the target file is the open one, so unsaved edits are visible, and from disk otherwise. Enter converts to the real jump, Esc closes, and any other key closes and keeps its meaning.

**F12 no longer tolerates a stray ALT bit.** Bare F12 now rejects it, so that fold-noise lands on the strictly-less-disruptive peek instead.

### http_file.rs

Support for `.http` and `.rest` request files. The REST-Client format is parsed — `###` blocks, headers, bodies, and `{{variables}}` from the file's own `@name = value` lines, a `.http.env.json` beside the file, or `{{$env.NAME}}` — and sent on a worker thread through `ureq`.

**Env files and environments.** Beside the request file, `.http.env.json` and JetBrains' `http-client.env.json` / `http-client.private.env.json` are read in that order, a later file winning a name. A top-level scalar is a variable (croft's flat format); a top-level object is a named environment in REST Client's and JetBrains' shape. Values layer flat, then `$shared`, then the environment picked with HTTP: Switch Environment (held in the App, `None` meaning `$shared` only), and the file's own `@name` lines win over all of them. While environments exist and none is picked, a hole with no value refuses naming them and the command that picks one, rather than skipping them silently.

**Timeout and cancellation.** A `# @timeout` comment before a request overrides the user's `http_request_timeout_secs` (default 30 seconds, zero disables the deadline). An in-flight request owns a receiver and a weak handle to its current TCP socket. Dropping it interrupts socket I/O through `net/cancel.rs` and prevents late responses from opening tabs.

**What counts as an error.** A non-2xx status is a response, not an error. Bodies are capped at 8 MiB.

**The response is an ordinary tab.** The result renders as a response document the editor opens like any other tab: `.jsonc` with the status and headers as `//` comments and the body pretty-printed, or `.xml`, `.txt`, or the image bytes themselves.

**Explore a response.** `src/app/web_preview/documents/data.rs` uses the same editor binding and worker as other document previews. JSONC stripping removes the commented request line and headers from the existing response. The worker walks borrowed JSON tokens in source order, preserves number text and builds a bounded list of typed values with parent indices. `data.js` builds text nodes and calculates JSON Pointers on demand. Tables use the union of field names across all rows. An invalid edit replaces the previous data with a diagnostic. Only an explicitly trusted `.json` file can be routed to the existing OpenAPI renderer. JSONC and JSON Lines always stay in the data viewer.

**Secrets never leave substitution.** History and the response document carry the RAW request line with variables unresolved, and a `{{name}}` with no value refuses to send rather than leak the hole to a server.

### import_vscode.rs

A one-shot VS Code profile import behind `croft import-vscode`. It locates the user directory per platform (VS Code, Insiders, VSCodium, Cursor, Windsurf) and converts `settings.json`, `keybindings.json`, `snippets/*.json`, and the colour theme named by `workbench.colorTheme` — resolved from the product's extensions directory and converted through `vscode_theme.rs` — into croft's own files.

**Three conversions of very different difficulty.** Snippets are nearly free, since croft's format already mirrors VS Code's; the only real work is that VS Code carries a snippet's language in the FILE NAME while croft carries it in a `scope` field. Keybindings share a file shape but no command ids, so they convert through a table whose every entry is checked against `Command::from_id` by a test. A row's `when` carries over only when it is a plain focus key croft has: `editorTextFocus`/`editorFocus` become `editor` and `filesExplorerFocus`/`explorerViewletFocus` become `file_tree`; `terminalFocus` and any compound condition are reported as not carried over rather than widened into a global binding. Settings genuinely differ, so only keys croft has a real equivalent for are mapped.

**Unmapped items are reported, not dropped.** "My settings imported" and "my settings are gone" must not look the same.

**Merge, never overwrite.** An existing croft value always wins and the conflict is listed, which is also what makes a second run a no-op.

### launcher.rs

The macOS `croft install-launcher` command. It builds a clickable Croft.app via `osacompile`, then brands the plist with PlistBuddy.

**Why an AppleScript applet, not a shell bundle.** A double-clicked document arrives as an `odoc` Apple Event that only an `on open` handler can receive, so a `#!/bin/sh` bundle cannot work. Opened files launch `--zen`.

**Why the deletes are separate best-effort calls.** PlistBuddy exits non-zero on deleting an absent key, and the cleanup deletes target keys `osacompile` never emits: `CFBundleIconName` is always absent, and `CFBundleDocumentTypes` is cleared before the rebuild. One shared exit status failed every install before signing and registration, so the deletes now run as separate best-effort invocations while the required Add/Set batch stays fatal.

**A Homebrew croft is launched through its `opt` link.** `install-launcher` resolves the running binary, and a Homebrew one resolves into `<prefix>/Cellar/croft/<version>/bin/croft`, which `brew upgrade` leaves behind: the launcher kept starting the version it was built from after every upgrade. `stable_croft_path` swaps a Cellar path for `<prefix>/opt/croft/bin/croft`, which follows the installed version, or the `bin` link on PATH.

**Signing and registration.** It finishes with an ad-hoc `codesign`, because editing `Info.plist` invalidates `osacompile`'s signature, plus an `lsregister` nudge so Spotlight sees the bundle.

### locate.rs

Maps a test name to a source location. `--list` carries no file or line, so `find_test_source` walks the workspace grepping `fn <leaf>` and ranks files by module-path match.

**What the walk skips.** `.gitignore` is honoured even outside a git checkout, via `require_git(false)`. `target` and `node_modules` are always skipped, because build output can define a same-named fn.

**Languages that carry their own file.** pytest and JS node IDs carry their file, so those grep just that file with the escaped title. JS prefers a `test(`/`it(` declaration line over a comment or fixture that merely mentions the title, falling back to the bare title.

**Kept off the render loop.** The app runs it on a background thread, with `test_jump_rx` drained in `sync_explorer_panels` and replies from before a re-root dropped, so a big workspace cannot freeze the render loop.

**Buffer-local scans.** `enclosing_fn_name` (run-at-cursor, total on an empty buffer) and `test_fn_on_line` (the gutter play glyph) scan the open buffer.

### magic.rs

Content-based format detection: a pure magic-byte signature table covering PNG, JPEG, GIF, WebP and BMP, PDF, the zip family, gzip, xz, bzip2, zstd, tar's offset-257 `ustar`, and SQLite. A bzip2 stream needs its first block's magic after `BZh` and the block-size digit, since those four ASCII bytes alone can start a text file. A zstd stream is also recognised behind leading skippable frames (`pzstd` output), but only when a zstd frame follows them, since LZ4 uses the same skippable frames.

**Second hint, not first.** It is consulted as the SECOND routing hint in `Editor::open`. The extension stays first, and sniffing decides when the extension gave no answer or lied — an image or sheet extension whose decode or parse fails falls through rather than failing the open.

**Where sniffed types go.** Sniffed images and PDFs re-route to their viewers. A zip container with a workbook's parts in it goes to the `spreadsheets` extension (`is_workbook`), any other to the `archives` one, as does a tar, compressed or not (`is_archive`). Every failed attempt continues into the text/binary path, whose hex fallback guarantees the open never dead-ends.

### merge.rs

Merge-conflict machinery. It scans VS Code-regex markers (`<<<<<<<`, `|||||||` diff3 base, `=======`, `>>>>>>>`) into `ConflictBlock`s, and does Accept Current / Incoming / Both resolution by line-splicing.

**Caching that cannot go stale.** The editor caches blocks per `edit_seq`. Every whole-buffer swap bumps the seq, including image, sheet and PDF previews, so the cache can never go stale. The editor tints the regions, and Cmd+. opens the resolve picker. Palette merge commands refuse non-text tabs.

**The guided flow.** Source Control classifies unmerged porcelain codes into a MERGE CONFLICTS section whose entries open the working file parked on the first conflict. F7 and Shift+F7 wrap between blocks. Each header row paints clickable Accept Current / Incoming / Both buttons (#1169), shortened to Current / Incoming / Both on a narrow row rather than dropped, with hit spans cleared per render — the frame-truth invariant — and the inline blame annotation is suppressed inside blocks so it cannot overpaint them.

**Bulk accept and completion.** "Accept All Current/Incoming" splices every block back-to-front, one undo step each. "Merge: Complete Merge" refuses while blocks remain, then saves and `git add`s the file so it rejoins the staged flow.

**Accept Both puts back what git trimmed.** Git's default conflict style moves the lines both sides share at a conflict's ends out of the markers and writes them once. Two functions added at the same spot then share one closing `}` below `>>>>>>>`, and joining the sections as written leaves the first one unclosed; shared lines in the middle can also split one conflict into several blocks. For a file git holds unmerged, Accept Both re-merges the index stages with `git merge-file --diff3` (`git::remerge_diff3`), whose conflicts keep each side whole, and `untrimmed_both` finds the conflict the block was cut from by walking out over the lines and neighbouring blocks that read as its sides. Both whole sides replace that span in one undo step. When nothing fits (a plain marker file, an add/add with no base, two different edits of the same lines), the sections are joined as written.

### merge_editor.rs

A three-way merge editor following VS Code's 2022 merge-editor model. `MergeView` diffs base→ours and base→theirs with `build_diff_rows`, clusters transitively overlapping hunks in doubled coordinates so that same-point insertions conflict while adjacent hunks stay independent, auto-resolves one-sided clusters straight into the initial Result, and keeps base text in the conflict regions.

**The Result is the ordinary buffer.** The view only tracks each region's span. Accepts splice through one undo step, and manual edits reconcile per-frame off `merge_edit_row`/`edit_seq` and mark the region manually resolved. Because the Result is the host editor's own buffer, LSP, undo and save need nothing special, and the renderer just carves Current | (Base) | Incoming panes off the top of the editor rect — stacked when narrow, with checkbox gutters clickable per conflict and, in a pane with room for it, a row of Accept buttons above each conflict (#1169) that sets it outright.

**Where the sides come from.** Inputs are `git show :1:/:2:/:3:` via `git::read_file_at_stage`, where missing stages are empty sides (AA/DU/UD), or synthesized from the marker scan for a plain conflicted file. SCM's MERGE CONFLICTS entries open this editor, and "Reopen as Text" reaches the unchanged in-buffer marker flow.

**The working file's work is kept (#906).** Git lists a file as conflicted until it is staged, even after the user resolved it in the marker flow, so `open_on_file` checks the buffer before the stages' Result replaces it. A marker-free file becomes the Result as is: each region is bounded by the lines it shares with the stages' Result, and its state is read off its text (a side or combination, Unresolved while it is still base, else Manual), so Complete Merge stages it. A file that is still git's marker rendering of the merge (compared as all-ours and as all-theirs, which tolerates git's narrowed blocks) opens on the stages. Anything else opens on its remaining markers, so resolved blocks and typed lines survive. A modify/delete always opens on the stages, since its file carries no markers to tell.

### notebook.rs

The Jupyter rendered view. An `.ipynb` file parses into the same `(lines, images)` state the Markdown preview machinery already renders, so wrap, scroll, the inline-image overlay and Reopen as Text (the raw JSON, sticky via `force_text`) all come for free.

**Cell rendering.** Markdown cells go through the markdown builder, with anchors offset into the merged document. Code cells render as fenced blocks in the kernelspec language under an `In [n]` frame. Stream and error outputs paint dim or red with ANSI stripped, and a rich output shows the richest type croft can draw, in Jupyter's order (#1188): `image/png` and `image/jpeg` decode into hash-named scratch files that reserve overlay rows the way Markdown pictures do, `image/svg+xml` is rasterised through `svg::rasterize` and placed the same way, `text/markdown` renders as a Markdown cell does, and `text/html` is turned into Markdown first (`html_to_markdown`: headings, paragraphs, emphasis, lists, code and tables such as a DataFrame's survive, `<style>` and `<script>` contents are dropped). Only then does `text/plain` show.

**Cell editing (#1048, `notebook_edit.rs`).** The preview maps visual rows to cells and keeps a single inline source editor. Typing replaces the highlighted lines of that cell and shifts later image and run anchors. Saving, leaving the cell or running it commits the source over the latest kernel output as a single JSON edit. Session recovery includes pending source. Structure changes wait for an empty execution queue because older notebooks identify cells by position. New cells carry unique IDs in nbformat 4.5 and later.

**Dispatch.** The preview carries a `notebook` flag so the stale-rebuild and theme-switch paths route to this builder rather than the plain Markdown one.

**Kernels (#355, `notebook_kernel.rs`).** Each code cell is an `MdRunnable` with `kernel_cell` set, so the run glyph, its hit-testing and its row mapping are the runnable-docs machinery. `run_markdown_block` sends a kernel cell to the notebook's `NotebookRun`, not to a pane. The kernel runs behind `assets/jupyter/bridge.py`, a `jupyter_client` script croft talks to in JSON lines, so croft carries no ZMQ client. The bridge sends outputs in nbformat v4 shape. `NotebookRun::fold_into` applies a bounded batch in memory and writes changes back to the buffer by cell id (or by index when the file has no ids) as one edit per tick, re-serialised in nbformat's layout (one-space indent, sorted keys). A run clears its cells' old outputs only once the kernel is up, and a kernel that fails to start drops its `NotebookRun`, so the notebook stays as it was and the next run starts a new kernel (#878).

**Streaming output (#971).** A tick takes at most 2,048 bridge events. Successive stream-only bursts can wait up to 100 ms to share a single buffer edit. A full batch or a queued control event bypasses the delay. Adjacent chunks on the same stream share one line array, and the bridge counts that array as a single output when tracking display IDs. The parsed document is reusable while the tab and edit sequence match. The editor text stays current for saving and undo. The preview reuses unchanged PNG and JPEG outputs from private scratch after checking the directory and file again.

**Kernel input and progress (#972).** The same bridge thread polls stdin and iopub. An input request stays with its active run until the matching answer, cancellation or completion. It waits behind other dialogs. Password fields use the masked prompt and stay out of screencasts and recorded macros. In stream outputs only the open line can change on `\r` or backspace. A final carriage return waits for the next chunk so a split CRLF still becomes a newline.

### outline.rs

A collapsible OUTLINE section under the file tree: the active editor's symbol tree, indented and kind-iconed, with follow-cursor highlight and click-to-jump.

**Two sources, one judge.** The tree paints instantly from tree-sitter (see `outline_syntax.rs`) and is refined by the LSP `documentSymbol` reply when it arrives. Each request carries the edit seq, and `drain_lsp_document_symbols` forwards EVERY reply to `apply_outline_symbols`, which is the sole judge: it filters on the active path and on exact edit-seq equality, so a slow server cannot flicker the breadcrumb's symbol crumb while you type.

**No pre-selection in the drain.** Collapsing a tick's replies to whichever arrived last let a late reply for the file just left evict the active file's. Collapsing by highest seq is no better, since seq is a per-`Editor` counter that restarts at zero in a fresh editor group.

**Placement.** It is one of the ⋯-menu Explorer sub-views, alongside Open Editors, Folders, Timeline and Dependencies. `App::render_explorer_sections` stacks the visible ones, with the tree absorbing the leftover rows.

### pair/proactive.rs

The proactive-look detector, pure text-in and row-out. Tree-sitter judges whether the driver COMPLETED a new construct since the navigator's last look.

**Language-specific completion tests.** Code languages multiset-compare outline symbols via `outline_syntax::symbols_for`; half-typed code parses as an `ERROR` node and never fires. Markdown walks its block grammar for a new heading or an ADDED paragraph, keyed on count growth, so prose edits never re-fire.

**Gates live in the App.** `App::tick_proactive_navigator` owns them: seated, idle, a 2s typing pause, the file previously yielded, and one scan per buffer state. It then hands the seat the same comment-only yield turn Cmd+K Y would, anchored at the new construct.

**Opt-out.** The `disable_proactive_navigator` pref and the palette command "Navigator: Toggle Proactive Comments".

### parse.rs

Per-tool output parsers. All node IDs are normalised to `::` separators so one panel tree serves every runner.

**The runners covered.** libtest (`parse_test_line` for run lines, `parse_list_line` for discovery), pytest (`<id> PASSED` result lines at `--verbosity=1`, `--collect-only` node IDs at `--verbosity=-1`, both set outright so a project's `addopts` `-q` cannot shift them), vitest (`parse_vitest_list_line` for `vitest list`, `parse_vitest_tap_line` for the streaming `--reporter=tap-flat` run lines, whose `file > describe > test` IDs are complete per line), and jest (`parse_jest_json`). A vitest `projects` setup (#1504) is read differently: tap-flat names a test by its file relative to its project and drops the project, so two packages' `x.test.ts` would merge and same-named tests overwrite each other. There discovery parses `vitest list --json` (`parse_vitest_list_json`) and a run's cases come from the json reporter's report, which is jest's document (`parse_jest_json`), both rooted at the workspace-relative file. The tap-flat lines still reach OUTPUT, but the tree fills when the run ends.

**Why jest is different.** jest prints one `--json` document to stdout at run end, with human output going to stderr, yielding every assertion with its describe chain and treating `pending`/`todo` as the skip family.

### port_detect.rs

Loopback-port detection behind the PORTS panel. A stateful output-stream scraper runs in the terminal reader thread, watching for URL banners and `listening on :PORT` lines and emitting each port once, alongside a low-cadence lsof/ss socket poll scoped to the shell's process subtree. The module also holds the Cmd/Ctrl+click URL resolver.

**The bare-announce regex needs a colon or the word `port`.** An announce verb followed by a plain count is ordinary output — `running 289 tests`, `Started 15 workers` — and fabricating a port from it offers to forward one nothing is listening on.

**Idle polling.** The app backs unchanged socket snapshots off from 3 seconds to a maximum of 30 seconds. PTY output (including shell integration marks), terminal creation/removal, changed snapshots, failed/crashed scans, and the PORTS `r` refresh reset the cadence. On Linux, a shell with no children and no socket descriptors can skip its scoped process and socket scans. Croft still checks machine-wide listeners to retire stale ports. A prompt does not prove that background descendants have exited, so polling never stops while terminals exist; silent delayed listeners remain discoverable within the capped interval.

**Subtree scoping answers only one question.** It says what should be SURFACED, never what is still UP. `poll_all_listening` is the unscoped companion the reconciliation uses, and it returns `None` (no evidence) rather than an empty set when neither tool runs.

**Probes own no tty.** Every `ps`/`lsof`/`ss` the poll spawns goes through `probe`, which `setsid`s the child. The kernel prints a hung-NFS notice ("nfs server X: not responding") on the controlling tty of the process waiting on the mount, and a probe that inherited croft's tty put that text on top of the UI every few seconds. `lsof` also runs with `-b -w`, which skips the `stat` of every mounted file system that stalls on an unreachable server.

### ports.rs

An explicit preview opens one local HTTP or HTTPS address. While that tab exists the socket worker uses listener PIDs to compare the shell, working directory and command across restarts. A complete scan must identify a single matching replacement before the tab can change ports. A printed URL alone cannot redirect the tab.

The panel group's PORTS tab: a registry of detected loopback ports (port, address, process, origin) fed by `port_detect.rs`, with an orange `⇄ host` marker for a forwarded remote port. It is a pure widget handling selection and click hit-testing; the App runs the open, forward, copy and stop actions.

**Reconciliation uses the unscoped scan.** `reconcile_live`'s `live` set is EVERY loopback listener on the box, from `port_detect::poll_all_listening`, never the pane-subtree scan that decides what to surface. A container's published port is nobody's descendant, and retiring it for being missing from a snapshot that could never contain it dropped the row and `ssh -O cancel`ed a live tunnel seconds after the scrape found it. A failed probe reconciles nothing at all.

**`x` means two things, and they are not the same.** `stop_forwarding` tears the tunnel down and LEAVES the row; `remove` dismisses the row and suppresses re-detection for the session. Routing the stop through `remove` blacklisted a still-listening port the user could never forward again.

**Scrolling.** The body scrolls to keep the selection visible, since `f` and `x` act on it.

### provenance.rs

Which SEAT wrote each line: a `Seat` (you, navigator, agent-by-pane, or collab peer) plus a per-buffer line map, feeding the gutter overlay and the inline blame annotation. Git blame answers "which commit", which cannot answer "did I write this or did the model?" — a commit records the author of the SAVE, not of the keystrokes.

**A line croft did not watch being written is Unknown, never guessed.** This invariant shapes the whole module. An overlay that is right most of the time gets read as fact, and the one line it attributes wrongly is exactly the line someone is arguing about.

**Splicing drops rather than carries.** `splice` drops the attribution of every line an edit replaced instead of carrying it onto the replacement, and the caller records the new lines against the seat that made the edit. A caller that forgets leaves them unknown, which is the safe direction.

**The seat is a call-site parameter.** It is a parameter on `insert_str_as` rather than editor state, because the same buffer takes text from several seats and which one is making THIS edit is known only at the call site.

### quickfix.rs

Parses the last `grep`, `rg` or `git grep` command line (the last search of a pipeline or list, redirections dropped) into a pattern (`-x` and several `-e` become one regex), Search toggles, and include/exclude glob lists (its paths, resolved from the pane's cwd, and rg types become `./`-anchored include globs via `scope_filters`; a scope it can't reproduce is refused), so "Terminal: Search & Replace from Last grep/rg" can seed and run the Search sidebar — reusing its multi-file replace-all — from a terminal search.

**Flag handling.** `-g`/`--glob`s accumulate comma-separated. rg's `!`-negated globs and grep's `--exclude`/`--exclude-dir` land in files-to-exclude. rg and ag treat `-s` as forcing case sensitivity, while grep's `-s` stays the no-messages flag. Match Case starts from the tool's own default (case-sensitive, except ag's smart case) and `-i`/`-s`/`-S` overwrite it in order, as in rg. Smart case is resolved the way each tool reads the pattern: rg's on the literals of its regex-syntax AST (so `\W` isn't uppercase), ag's on every byte, and case-sensitive where unsure, since a narrower seed can't make Replace All touch a line the terminal never listed (#922).

**The seed replaces wholesale.** `SearchPanel::seed` swaps the panel's query and both filter lists outright, and also resets field selections, because a stale byte range into shorter seeded text panicked. It then refocuses the query. Code: `seed` in `widgets/search/fields.rs`.

### registry_index.rs

The remote vetted index at `extensions.croft.software`. It fetches `index.json` and `index.json.sig` over Cloudflare HTTPS, verifies an ed25519 signature against a baked public key (`INDEX_PUBLIC_KEY`) BEFORE caching — verify-at-write, trust-on-read under `~/.cache/croft` — gates entries by `api_version`, and on install fetches the manifest and checks its sha256 against the signed index. It is disarmed (no network, bundled-only) when the key is all-zero.

**Stale-while-revalidate.** Cached entries render synchronously while a background refresh always refetches. `App::drain_ext_index_refresh` signals a panel rebuild only when the verified index changed, so a new extension appears on the next launch with no TTL wait. The panel's ⟳ button (`App::refresh_extension_index`) re-pulls mid-session.

**Where the index lives.** It is git-hosted at `codeberg.org/vitali87/croft-extensions` and published to the VPS by a systemd timer mirroring croft-docs.

### release_notes.rs

Hand-curated "IN THIS RELEASE" highlights (feature or fix, glyph plus summary) shown on the welcome panel. The text is DATA: one file per version in `src/release_notes/<version>.md`, or the pending fragments in `src/release_notes/unreleased/`, baked in by `build.rs` and parsed once. No git log, no network.

**Fragments in pull requests, versions after merge.** A pull request writes its highlights to `src/release_notes/unreleased/<name>.md` and never changes `version`; `.github/workflows/version-bump.yml` runs `scripts/release.py cut` on main after each merge, folding the pending fragments into the next version's file and bumping the version once. A single shared const, and then a version bump in every pull request, sat on every open pull request's conflict path.

**Refactor notes make no version.** A third kind, `refactor:`, marks a change that ships but changes nothing in use (code moved between files, a rename, a restructure that behaves the same). A merge whose pending notes are all refactor ones makes no version, so it never counts toward publish-crate.yml's cadence and never sets off a release that changes nothing for users; its notes wait for the next version with a feature, a fix or a dependency update. The card leaves refactor lines out (`parse`), and a GitHub release sums them up in one line. The rule for a refactor line is written out three times, since the binary, the build script and the Python cannot share code: `select::is_refactor_line`, `parse` and `scripts/release.py`. A test holds `parse` to `select`'s answers.

**Which notes a build carries.** `release_notes/select.rs`, which `build.rs` includes by path and the tests compile as `release_notes::select`, picks the pending fragments when any of them has a feature or a fix, headed "IN THIS BUILD (vX.Y.Z+)" (`heading`, `unreleased`), and this version's file otherwise: with only refactor notes pending, the build changes nothing in use on top of its release. A build with neither is a BUILD error, so a binary always describes itself.

**The card is sized before the logo.** `welcome_card_inner_width` is the one wrap width shared by the height measure and the paint pass, and the logo yields down to its 4-row minimum before the card may clip. The logo-first order kept a full-height logo above a note clipped mid-sentence in height-starved windows.

### run_debug.rs

The Run and Debug sidebar widget: an empty-state Run [filename] button, and when a session is live the paused-state tree (call stack, variables, watches and console results), a debug console of program output (soft-wrapped to the panel width by display columns, #867, and coloured by the program's own SGR sequences, which `ansi_text` turns into spans; other escapes are dropped, #1501; a line per newline the program printed, however the adapter cut its output into events, #932), and a `❯` REPL prompt. Every console line is also mirrored, as plain text, to the OUTPUT bus's "Debug Console" channel. The App builds the rows and maps clicks back to frames and variables.

**Debug Console input (#1422).** The prompt keeps the last 100 distinct expressions per workspace in memory. Each history walk sets aside the draft and its caret. Line breaks and tabs remain in the pasted expression and display as single characters. The adapter receives one-based UTF-16 positions within the selected frame. Moving the caret, changing the input or leaving the frame invalidates the outstanding completion request.

**The debug tree scrolls independently of the prompt (#962).** The last drawn page excludes the toolbar, wrapped console output and input field. It bounds wheel, page and scrollbar movement. A manual scroll keeps the row cursor in view so a refresh cannot snap the page back. Clicks in the same event batch still resolve against the last drawn rows and offset.

**Object handles last for one frame (#1405).** Variables, watches and structured console results use the same child rows. Each open watch follows its expression to the next stop and requests children using the new handle. Console results keep up to 32 distinct expressions for the current pause, newest first. Expanding a result requests its children without evaluating the command again. Hover hints follow the last painted row through a refresh or scroll.

**WATCH is frame-relative.** Session-scoped expressions are re-evaluated on every stop via DAP `evaluate` with context `watch`, against the SELECTED frame. The stop selects the top frame, and clicking a call-stack frame re-evaluates every watch against that frame.

**The changed-value baseline rotates exactly once per stop.** It is armed by `Stopped` and consumed by the first `InspectionUpdated`. Later `InspectionUpdated`s — frame switches, variable expansions — re-evaluate WITHOUT rotating, or the stop's own values would clobber the comparison.

**Row mechanics.** A rejected expression renders `<not available>`, the `success:false` branch of `DapEvent::Evaluated`. Rows carry a right-edge remove `✕` with hit rects cleared per render, and the trailing "+ Add Expression" row and the palette's "Debug: Add Watch Expression" both open the input popup.

### dap/session.rs

One launch session: the initialize -> setBreakpoints -> configurationDone -> stopped state machine, the event classifier, the stackTrace -> scopes -> variables inspection chain, `evaluate` (REPL, hover, watch), breakpoint-verification tracking, pause and reverse-request replies — all over one adapter-agnostic `launch_with`.

**Conditional breakpoints and logpoints.** `SourceBreakpoint` carries `condition` and `log_message`. A logpoint's message is interpolated and printed by the adapter instead of pausing; it is set with Shift+Alt+F9 or the gutter menu and shows as an amber diamond in the gutter.

**No vendored protocol types.** Requests are built from `Value`-based builders, and `AdapterKind` names the launch mechanisms.

### src/session.rs

Local session persistence. `croft attach` and `croft ls` run croft under the session host (`session_host.rs`) so terminals, LSP and DAP survive closing the window. Live legacy dtach sessions keep reattaching through dtach.

**`ls` lists only session sockets.** The sessions directory also holds the workspace's `<hash>.collab.sock` relay and `<hash>.hook.sock` agent-approval listener, which share the keying, and hosted panes' `pane-<id>.sock`. None is a session, and listing them printed phantom `(unknown)` rows. So `ls` uses an allowlist, `<hash>.mux.sock` and the legacy dtach `<hash>.sock`, rather than a denylist the next socket would slip past. Pruning the others belongs to their own bind paths, not here.

### svg.rs

SVG file-preview rasterisation: `usvg` parse plus `resvg` render into a PNG that the standard image-overlay pipeline consumes unchanged.

**Vector render once, bitmap refit after.** The vector render happens once per open at a fixed quality — longest edge `1600px`, with small icons capped at 8× natural so they stay crisp instead of blurring. A pane resize refits that stored PNG through `fit_image_auto` like any image tab: a bitmap rescale, never a fresh vector render. Because the raster's size is a quality choice, `render` also returns the SVG's own size in CSS pixels (`width` and `height`, or the viewBox's), and the preview header shows that rather than the raster's.

**The `<text>` fontdb is lazy.** It is built on the FIRST preview, never at startup, because `init_graphics`' icon bake is the critical path and codicons carry no text. Generic families are remapped to a real face when the host lacks the fontdb defaults (Arial, Times) — imperfect typography beats invisible text.

**Fallbacks and overrides.** A parse failure falls through to the XML source in the text editor. The per-tab `force_text` override ("File: Reopen as Text") skips every preview route and sticks across same-path FS-sync reloads, so an SVG edited in one split refreshes the preview in the other.

### tasks.rs

In `.vscode/tasks.json`, platform overrides apply to the file defaults and individual tasks. The current editor supplies the relative file, line and selection. Unsupported placeholders fail before a pane opens. Uppercase shell parameters such as `${HOME}` keep their existing shell meaning. A selection with control characters cannot safely be typed into a terminal and is rejected.

`dependsOn` accepts a label or an array of labels. Croft runs them in order by default and concurrently for `dependsOrder: "parallel"`. A shared prerequisite runs once per plan. A background dependency needs a matcher that signals the end of its first build. A failed prerequisite cancels the remaining commands and the associated debug launch.

Auto-detected project tasks. It reads the manifests the repo already has — `.vscode/tasks.json` with JSONC tolerated, Makefile, justfile, `package.json` with a lockfile-matched runner, `Cargo.toml`, `pyproject.toml` with the runner its project uses (uv, Poetry or PDM while that tool is on PATH, else the project venv), `go.mod` (build, test and vet every package, with the `$go` matcher) and `CMakeLists.txt` (configure, build and ctest, from `CMakePresets.json` when it has presets, with the `$gcc` matcher) — into runnable `Task` commands, backing "Tasks: Run Task" and the Cmd+Shift+B default build. A `tasks.json` `isDefault` outranks the first build task. As in VS Code, the file's top-level `options` sit under every task's own (the task's `cwd` wins, `env` maps merge key by key), a task with no `command` runs the top-level `command` and `args`, and a `{ "value", "quoting" }` command or argument stays one shell word quoted as it asks (`strong`, `weak` or `escape`). In a JS workspaces monorepo, each member package's scripts are listed too (#1515). The packages come from the root `workspaces` globs (yarn's `{ "packages": [...] }` form included) or `pnpm-workspace.yaml`, followed at most `WORKSPACE_GLOB_DEPTH` folders deep without entering `node_modules`. Each script is labelled `npm: <script> - <dir>` as VS Code labels it, runs from its package folder, and is never a build default.

**Terminal-pane reuse is strict about the directory.** Each task runs in a named terminal pane that is reused only while its shell sits idle at EXACTLY the task's directory; a shell that has cd'd into a subdirectory is not reused. Where the platform cannot report a cwd at all (Android, a remote pane's ssh process), reuse falls back to the pane's name alone. The cwd is kernel-reported, and the write clears a half-typed prompt line first.

### update_check.rs

A release-availability check plus a staged upgrade. Once a day, tracked by the cache file `~/.cache/croft/update-check.json`, a local croft asks GitHub's latest-release endpoint off-thread; a newer, undismissed version raises a click-only card at bottom-left (`widgets/update_popup.rs`) with the version, the one installed, the release date and this machine's download size, offering Skip, Later or Update and linking to the release notes. The date and size come from the release JSON the check already fetched, so the card costs no request of its own; the size is shown only when Update would download that archive rather than build from crates.io. A release is offered only when this install can stage it: the release carries the archive for this machine's target (the Linux musl and macOS builds), or crates.io has that version for `cargo install`. A tag that is neither is never offered, so Update cannot be a guaranteed failure.

**Update stages, it does not replace.** A croft that is itself a release (from crates.io or a release archive) on Linux or macOS copies in the release's own archive binary, checked against its signed `SHA256SUMS`; otherwise, or when that fails, Update runs `cargo install croft-software --version X --root ~/.cache/croft/staged`. Either way it runs in the background, so the binary on PATH is untouched and a fresh launch stays on the current version. While it runs the popup is down: the status bar's spinner, naming the version, is the one progress indicator, as it is for every other update (#1852). The popup then comes back to offer Relaunch, which copies the staged binary over the installed one and re-execs — the same path the updater chord (`Ctrl+Shift+F9`) takes.

**Failures say why (#1844).** A release download that cannot reach the server at all, or loses it mid-download, is logged as the network being out of reach, and the `cargo install` fallback still runs: GitHub out of reach is not crates.io out of reach, and cargo honours a proxy that croft's own HTTP client does not. When the staging fails, the card comes back saying why, with Retry, Skip and Later and a link that opens the staging's log in a tab: "no internet connection" when cargo could not reach crates.io or there was no cargo to fall back to, else that cargo is missing or that the build failed. A staging whose thread crashed fails the same way, saying so (#2604). The updater chord and "Help: Update croft" stage a version the popup offers; with none on offer they ask GitHub now, whatever the daily throttle and an earlier Skip, and say what they found: up to date, a newer version, or why they could not ask. They never ask where the startup check stays off: on a remote-launched croft, which the croft that launched it updates, or with `CROFT_NO_UPDATE_CHECK` set.

**Never automatic.** Skip remembers the version so it is not offered again, and `CROFT_NO_UPDATE_CHECK` disables the check entirely.

**Later is not Skip.** Later folds the card into an "Update Available" pill on the status bar and remembers nothing, so the offer is one click away for the rest of the session and comes back on the next launch; a click on the pill opens or folds the card. Skip is the one that declines the version for good, as Ghostty's Skip does. A Homebrew install's card names `brew upgrade croft` and copies it, since croft must not stage over a binary Homebrew owns (#375).

### voice.rs

Voice input for the Termux OSK mic key. It delegates to `termux-dialog speech` (Android's SpeechRecognizer, the same engine Gboard's mic uses), auto-installs the `termux-api` package via `InstallState`, and reads each session's result on a background job whose transcript the app injects through `handle_key`. A reader that crashes reads as dead, so the session ends, the listening flag is cleared and the next tap starts a new one, instead of every tap cancelling a session nothing will ever answer (#2602).

**`termux-dialog speech`, not `termux-speech-to-text`.** The service closes its output on `onEndOfSpeech` and so discards the final `onResults` transcript.

**Tap, not hold.** A tap opens the system speech dialog and the result is injected when Android finalizes on silence; a second tap cancels, since killing preempts the result. The process runs in its own process group so cancel kills the whole tree. It is a tap rather than a hold because Termux steals finger-holds for text selection.

### collab_agent.rs

A headless collab guest exposed as an MCP server on stdio, behind the hidden `croft collab-agent --workspace <path>` subcommand. It joins the workspace's relay and serves five `collab_*` tools (open/read/replace/caret/status) over JSON-RPC 2.0 NDJSON, so an external AI co-edits with a live named caret — for example Claude Code via `claude mcp add croft-collab -- croft collab-agent --workspace <path>`.

**Both MCP eras.** Claude Code opens a stdio server with a 2026-07-28 `server/discover` probe, so the seat answers it with both revisions it serves, and serves any request whose `_meta` carries a protocol version statelessly: the version and client capabilities are checked on every such request, and its result names its type and this server. An `initialize` handshake still gets the legacy answer, so older clients keep working.

**Keeping the replica fresh.** A `30ms` pump thread runs between tool calls, so the agent's replica does not go stale while it is thinking.

**It is an ordinary guest.** The agent inherits every guest property: owner-only disk writes, per-file site ids, CRDT convergence, and the 0600-socket trust boundary. croft itself contains no LLM code.

### pair/local.rs

The navigator's local-model transport: one minimal Anthropic-compatible `/v1/messages` streaming call per turn, against Ollama, LM Studio, llama.cpp or vLLM. Selected with `croft pair --provider local [--base-url <url>] --model <m>`.

**Deliberately not the claude CLI.** The CLI's roughly `213 KB` tool-schema prefill `500s` local servers regardless of flags, so this transport talks to the endpoint directly instead.

**A per-seat worker owns the conversation**, because the endpoint is stateless. It maps SSE text deltas into the shared fence machine and apply path. When the endpoint is down it fails the turn naming that endpoint, and the seat survives.

**Keyed gateways.** `ANTHROPIC_AUTH_TOKEN` is read from the environment; a token is never persisted.


### agent_lane.rs

A per-agent ledger of the files an agent changed while you were looking elsewhere. While a pane's agent is `Working`, every workspace content event is attributed to it.

**Each row carries a review baseline.** The baseline is an FNV-1a content hash taken at the last "mark reviewed", so a row leaves the queue only once its content has actually been seen. Reviewing is not dismissing.

**Concurrent writes are attributed, not guessed.** A write while two agents work is attributed to BOTH and flagged `shared`. A write with no agent working belongs to the user and never enters a lane.

### dap/configs.rs

Reads `launch.json` (`.croft` over `.vscode`), both its `configurations` and its `compounds`, and resolves a chosen entry into a DAP request. `configs.rs` keeps `DebugConfig`, the configuration every part reads, with its `RequestKind` and its `preLaunchTask`. Each feature lives in a file of its own in `configs/`.

**`presentation` is honoured for configurations AND compounds, in one sorted list.** VS Code puts both kinds through the same comparator, so a config and a compound naming the same `presentation.group` belong together; sorting the two kinds separately would split that group no matter what the file asked for. `visible_and_sorted` is transcribed from VS Code's `getVisibleAndSorted` rather than invented, because each of its rules is one croft would otherwise get subtly wrong: an entry that HAS a `presentation` sorts ahead of one that has none, a grouped entry ahead of an ungrouped one, groups by name rather than first-seen, and a numeric `order` ahead of a missing one. The sort is stable, which is what leaves a workspace declaring no `presentation` in exactly its file order. One divergence, deliberate: VS Code compares group names with locale-aware `localeCompare` where croft compares bytewise, which agrees on ASCII and would otherwise cost a collation dependency for a picker's ordering.

**Row ids are built before the sort.** `compound:{i}` and `{i}` index the UNSORTED lists, so a row keeps naming the same entry however the sort moves it; indexing the sorted sequence would launch a different configuration than the row says as soon as one entry declares a `presentation`.

**A compound refuses only what croft cannot READ.** `preLaunchTask` (as a string), `hidden`, `group` and `order` are all honoured; a `preLaunchTask` that is not a string asks for a task croft cannot name, so it is refused rather than launched with the task quietly skipped; what remains in `unsupported_keys` is a value croft cannot read — a `presentation` that is not an object, or a `hidden`, `group` or `order` that is not a bool, string or number. A `presentation` that is `null`, `false`, `""` or empty is not recorded — the first three ask for nothing, and an empty block asks only to be declared, which the sort reads by placing it ahead of a row carrying no block at all. Inside the block only `null` is carved out. A mistyped KEY is ignored rather than refused, so whatever VS Code adds next is not rejected. Those keep refusing because `{"hidden": "true"}` is a typo, and launching it unhidden with no signal is worse than the refusal. `stopAll` is honoured (#567). With `false` or no key, VS Code's default, one member ending leaves its siblings running. With `true`, one member ending, focused or in the background, stops the whole set. A value that is not a bool (the `"true"` typo) cannot be read; at two or more members it is refused and named in the message, the same as a malformed key, and at one member it is ignored because there are no siblings for it to affect.

### dap/session.rs — the session set

croft debugs several configurations at once (#310). `DebugSessions` holds them with one FOCUSED, and the distinction is the whole feature: the call stack, variables, stepping and the status line mean the focused session, while stopping and polling mean all of them.

**A background member is still heard.** Only the focused session's events drive the call stack, variables and stop arrow, but a background member's program output goes to the debug console tagged `[name]`, and everything else it reports is kept on its own backlog rather than dropped (#567). A `stopped` there moves the view to it when the focused member is still running, as VS Code does; when the user is already inspecting a stop, the status names the member instead of stealing the view. Debug: Switch Session (`Cmd+Opt+Shift+G`) cycles members, and the backlog replays through the normal event handling when a member is focused, so its stop, stack and arrow appear as if it had been focused all along. Events the previously focused member produced in the same tick go back on ITS backlog, never onto the newly focused one.

**A configuration launch REPLACES the set; a compound member JOINS it.** Starting a configuration has always terminated whatever was running, and that stays true — but the normal launch path opens by stopping the world, so calling it per member would leave only the last one alive. That asymmetry is why a compound has its own launch path rather than a loop over the single one.

**A member that fails does not take its siblings down.** They are real processes, and killing them because a later member could not resolve would turn one failure into two. The error names the member; the survivors keep running and the status says how many of how many started.

**Focus lands on the FIRST member**, since compounds are usually written server-first and landing the user in whichever happened to start last would put them in the wrong one.

**A member's own `preLaunchTask` is skipped**, with a status saying so. Parking a launch behind a task is a one-at-a-time mechanism, and a set of parked members would interleave unpredictably; the compound's OWN task still runs, and parks the whole member list.

**The BREAKPOINTS list (#250) is rebuilt at render, not refreshed at each change.** Breakpoints change from F9, the gutter, the condition and logpoint editors and the failure-breakpoint arming, so the Run and Debug panel's list is synced from the editor's maps just before the panel draws (`sync_breakpoint_list`, a no-op when nothing changed). At rest it sits under the Run button; while a session is shown it is the tree's LAST section, so a change swaps that section in place rather than rebuilding the tree. A row click opens the file at the line; its `✕` removes the breakpoint with its condition or log message and pushes the file's remaining breakpoints to every session, as F9 does.

**`"processId": "${command:pickProcess}"` opens a process picker (#250).** It is not a substitution variable, so `resolve` takes it out before substitution would reject it and sets `pick_process`. The launch then parks the resolved config and lists the user's processes (`ps -x -o pid=,comm=`, croft's own pid excluded, since attaching to the editor would freeze it); the chosen pid fills `processId` and the launch resumes where it stopped. The picker is asked before the adapter lookup, so a missing lldb-dap is reported on resume. Only lldb attaches by pid here: on debugpy or js-debug the placeholder is refused with a message rather than dropped.

**`postDebugTask` runs when the run ends, not when the set is replaced (#250).** Each launched configuration's `postDebugTask` is recorded (a compound's members contribute theirs, de-duplicated) and the list runs once, in launch order, when the user stops the run (Shift+F5, Debug: Stop Debugging) or its last session terminates, including a `stopAll` teardown. The internal `debug_stop` a new launch uses to replace the set does not run it, and neither does a user stop with nothing running, so a launch that failed before a session started triggers no cleanup. A label no tasks.json declares is reported in the status, the same contract as `preLaunchTask`.

### dap/reaper.rs

Sweeps orphaned vscode-js-debug processes left behind when croft crashes or force-quits without running `Drop` — both the server and its detached watchdog, which setsids into its own session and so survives a group-kill. It runs async at startup and after each session teardown.

**It kills only scripts under `~/.croft/js-debug` that have been reparented to init (pid 1).** That restriction is what keeps a live session from ever being touched.

### dap/registry.rs

A data-driven debug-adapter registry. It maps a file extension to an `AdapterKind` using the `[[debug_adapters]]` blocks in the bundled and user manifests, and skips adapters whose extension is disabled in the Extensions panel.

**Manifest data replaced a hardcoded match.** It supersedes the old `adapter_for_extension` match, but only the mapping is data-driven: the launch mechanisms themselves stay native, like the PDF/CSV viewers.

### docx.rs

How the program of the `documents` extension reads docx and odt. Both are zip+XML, so the walker emits markdown — headings from styles and outline levels, bold/italic runs, list items, tables as pipe rows, and embedded pictures extracted hash-named into scratch — which the proven markdown builder then renders, reusing its styling, wrap, and inline-image overlay.

**The text side is a stub.** Reopen as Text shows the zip's bytes in the hex viewer.

**Structure fidelity, not layout**, with a 50MB source cap.

### history.rs

Local history: per-save snapshots and labelled Replace All checkpoints under `~/.config/croft/history`, FNV-keyed with legacy-key migration, stored as raw bytes so any encoding round-trips, deduped and capped. It merges into the Explorer TIMELINE beside git commits (out-of-root files list snapshots only) and backs snapshot diff and restore. Recording runs off the render thread.

**Saves inside a 10s merge window replace the newest entry**, the way VS Code's mergeWindow does.

**A `<millis>.seats` JSON sidecar records who typed each line.** It is written and removed with its snapshot, and read back onto an unchanged file.

### iterm2.rs

iTerm2 plist mutation helpers for fonts and Croft key mappings.

**User-keybinding forwarders are tracked in a ledger.** They are recorded in a root-plist ledger (`Croft User Keymap Forwarders`, key to hex) and swept on the next setup run before any inserts, but only while their value is still the exact croft forwarder. That way a chord deleted from `keybindings.json` releases its Cmd chord without destroying an entry the user has since rewired in iTerm2 prefs.

### jobs.rs

Background work that runs off the UI thread and hands back one result, which the UI collects on a later tick with `Job::poll`.

**A start choice, made on purpose.** `Job::spawn` takes a `Start` with no default: `Now` for work someone is waiting on, `AfterFirstFrame` for work the first frame does not need, which then waits on `startup_gate`.

**A thread named after the job.** The crash notice (`poll_background_panic`) names the thread that crashed, so a crashed job says which one it was. A job's, stream's or worker's thread is marked as one croft recovers from (`on_supervised_thread`), so its notice says croft carried on, where any other thread's still says to save and restart; and the notice is shown before the polls that settle the task, and a task that says what its crash cost claims its notice (`claim_background_panic`), so that message is the one left on the status line. Crashes between two notices are all named, and one croft did not recover from keeps the advice to restart (#2609).

**A dead job is not a running one.** `poll` reports `Died` when the job's thread ended without a result, which a channel whose sender the `App` also kept could never see: Check Project stayed "already running" after its thread crashed (#2562). Go to File's index is built by the `file-index` job: a rebuild queued while one runs starts when that one ends, whether it landed or crashed, where it used to wait for the next file change after a crash (#2618). A thread that cannot be started at all is an error from `spawn`, reported where it happens. The places that collect a background thread's result by hand move onto this module one at a time (#2062).

**Long-lived workers.** `Worker<Req, Resp>` is a thread croft sends requests to and reads answers from for as long as croft runs, the git status worker first (#2062). It is spawned with a `Start` and on a thread named after it, like a job. `poll` gives one answer at a time, `Idle`, or what happened to a thread that ended: `Restarted`, when a fresh thread has been started and the caller sends again what it needs (what was sent to the old one is lost), or `Stopped`, when it ended again within `RESTART_WINDOW` (a minute) of the last restart, so a crash that repeats on the same input cannot loop. `Stopped` is said once, so a caller that puts it on the status line says it once, and the worker reads as `Idle` after that; `restart` starts it again when the user asks. The git worker resends its folder and a full status request on a restart, and on a stop says so on the status line, with Source Control: Refresh starting it again (#2589). The test runner ends the run it was on as stopped and resends its root and settings, never the run, and the next run starts a stopped one (#2592). Live Run's runner forgets what it had sent, so an armed file runs again once it is the active tab and typing pauses, as Live Run only ever runs the active file; turning Live Run on for a file starts a stopped runner, or one whose thread ended where no tick saw it (#2597). Inline suggestions never send a request again on their own, since each is a model call: the next pause in typing asks afresh, nothing is sent to a stopped worker, and turning suggestions on starts it again (#2598).

**Streams.** `Stream<T>` is work that sends several updates through a `Sink` and then ends, a staged update's build first (#2062). It is spawned with a `Start` and on a thread named after it, like a job. `poll` gives one update at a time, `Pending` while it is still at work, `Ended` once its work returned, or `Died` when its thread ended before that; after either end the caller drops it. A stream watches its own thread, as a worker does, because a helper thread of the work's own can hold a clone of its sink and keep the channel open after the work crashed; a helper's update sent after the work returned may never be read, so work waits for its helpers first. A staged build whose thread crashed ends as a failed one, for "the update's thread crashed", so the spinner stops and the popup offers Retry, and a drift rebuild's does the same with the updater chord ready to rebuild again; the status line is left to the crash notice, as for a job; both used to spin for good, with every try answered "croft is already updating in the background" (#2604). The remote install session is the `remote-install` stream: an install whose thread crashed fails the connect, its dialog saying "the install's thread crashed", where it used to show the install under way for good, and the install waits for its log and launch forwarders before its outcome, so its last lines and its launch signal come first (#2605).

### keymap.rs

User key bindings from `~/.config/croft/keybindings.json`. It maps a normalized `Shortcut` (one chord, or two starting with `mod+k`) to a palette command id. The shortcut recorder checks user bindings and built-in hints before offering to reassign a key. It rechecks the file on Enter and preserves comments and pane-specific overrides when updating the JSONC array.

**User chords are consulted at the top of `handle_key`, ahead of the built-in chords** — only off the terminal, and only for modifier/function-key chords.

**The parser is tolerant JSONC** (it strips `//` comments), and it reloads on save.

### ext_manifest/config.rs

Per-language LSP config for basedpyright, ruff, ty, vtsls, rust-analyzer and gopls. The `ServerConfig` factories are the executable spec that the bundled manifests reproduce.

**Language is an open newtype — an interned `lsp_id`, not a closed enum** — so an extension can contribute a new language with no Rust change. Per-language data (filenames, extensions, first-line patterns, root markers and family) lives in the language table.

**Detecting a language.** An explicit file association takes priority. After filenames and known extensions, the first 512 bytes of the opening line can match a `first_line` regex on a `[[languages]]` manifest entry. For example, `first_line = '^#!/usr/bin/env python3$'` identifies an extensionless script. The built-in manifests also cover shell startup files and common `env` wrappers. The status bar and Command Palette open the same filterable **Change Language Mode** picker. A manual choice follows the tab until **Auto Detect** or reopen. The sync snapshot records the effective language alongside the edit sequence, and a change closes the previous LSP document before reopening on the selected server family. **Plain Text** suppresses the server. Manual modes bypass the path-and-content semantic cache.

### lsp/install.rs

Croft-managed server provisioning: lazy background installs into `~/.croft/servers` through four backends. npm covers vtsls, the ESLint language server, JSON/HTML/CSS, yaml and bash; uv covers ty, ruff and rumdl, including the uv bootstrap, and is rerouted to Termux's `pkg` on Android, or, for a tool Termux does not package (`termux_pkg = false`, rumdl), left to a copy on PATH; Binary covers clangd, taplo, rust-analyzer and marksman, downloading a host-agnostic per-platform release asset and unzipping, gunzipping, untarring or (for marksman's bare executables) writing it as-is, PATH-first including `~/.cargo/bin`. A manifest that pins SHA-256 digests has each download checked before anything is written or marked executable. Go covers gopls: a copy on PATH or in `~/go/bin` wins, else croft runs the user's own `go install <module>@<pin>` with `GOBIN` at `~/.croft/servers/<name>/<pin>`, so the server is built by the toolchain it analyses and a bumped pin installs afresh. With no `go` on PATH no install is tried (`missing_installer`), and the manager reports the language as having no server.

**A Binary can carry a `termux_pkg`.** On Android the glibc release can't run on bionic, so such a backend reroutes to `pkg`, as rust-analyzer does.

**A rustup proxy is only a copy if its toolchain has the component.** rustup puts a `rust-analyzer` proxy in `~/.cargo/bin` for every toolchain, but its default profile installs no rust-analyzer behind it. The manager asks `rustup which` from the project root; when the answer is no, `resolve_managed_instead` serves croft's download, and the status line names `rustup component add rust-analyzer --toolchain <the project's>`, also when that download fails (#927). The answer is asked again after 30 s, so once the component is added rustup's own server takes over without a restart, and a rustup too slow to answer once is not trusted for good.

### lsp/semantic_cache.rs

A content-keyed disk cache of semantic-token batches at `~/.croft/sem-cache`.

**Only a batch whose `seq` still matches the live buffer is applied OR stored.** A reply can sit in the request retry backoff while an external tool rewrites the file; decoding it over the new lines would both mis-colour the buffer and persist that result under the NEW content's key, replaying it on every future open.

### mcp/registry.rs

Data-driven MCP registration. `contributed_commands_in_dir()` does eager palette registration and skips disabled entries; `resolve_command_in_dir()` is lazy, yielding a tool plus a spawnable server with a pinned `Provision`, with the app passing the config dir it carries and its own disabled set, the one the Extensions panel shows and saves to the active profile (#2076). Both read the `[[commands]]` and `[[mcp_servers]]` manifests.

**Viewers come from the same manifest path.** `contributed_viewer_commands_in_dir()` and `viewer_for_path_in_dir()` read `[[viewers]]`, which is a terminal program run on a file in its own pane.

### media.rs

The audio/video view recognizes MP3, WAV, FLAC, MP4/MOV, Matroska, WebM, Ogg (Vorbis or Opus), AVI, AAC, AIFF, M4B, 3GP and MPEG transport streams. The editor checks signatures on its existing read for misnamed files and distinguishes MPEG `.ts` from TypeScript (#1590).

**Bounded header reads.** The Rust parsers read WAV fmt, FLAC STREAMINFO, MP3 ID3v2 tags and MPEG frames, and MP4/MOV `mvhd` and `tkhd` boxes. The movie reader follows validated 32-bit, 64-bit and to-end box lengths. It skips `mdat` and reads only fixed-size header fields, with a limit of 256 extra seeks. During startup, a miss in the first 512 KiB schedules the remaining probe after the first frame (#1111, #1112).

**Stream details and video posters (#1590).** The first card uses header data, including MP4 sample types from `stsd`. A cancellable worker runs after the first frame. Optional `ffprobe` adds duration, bitrate and per-stream codecs, rates, sizes and languages. Optional `ffmpeg` extracts a cached poster. Both tools have time and output limits and accept local files in known formats. Closing or replacing the card cancels this work. The card uses the Markdown preview with `doc_path` and media flags for theme changes.

**Junk wearing a media extension falls through to the binary path.**

### notifications.rs

Notification sinks, configured under the `notifications` config key: one delivery worker fed by a bounded queue, pure request builders for ntfy and webhooks, and `termux-notification` and `command` sinks that pass the payload in `CROFT_*` environment variables.

**Events arrive from three sources**: the finished-command drain, the OSC 9 drain, and the Test Explorer's once-per-run failed latch.

### outline_syntax.rs

The tree-sitter outline provider. It extracts the OUTLINE panel's symbol tree — functions, structs, methods, fields and so on — directly from the buffer's syntax tree using hand-written per-language queries.

**Tree-sitter first, LSP second.** The panel paints instantly instead of waiting for a cold language server to answer `documentSymbol`; the LSP reply supersedes the syntax-tree outline when it arrives. This is the same approach Zed and aerial.nvim take. Rust, Python, JS, TS, TSX, Go, Lua, CodeQL, C, C++, Java, Ruby and C# are covered by queries; for Java, Ruby and C#, which croft bundles no language server for, the query is the only outline, so Go to Symbol, the OUTLINE panel, breadcrumbs and sticky scroll all read it. For a language that an extension's program reads (#3095), the program is asked instead, on the `outline-parse` job. Other languages fall back to the LSP outline.

### src/output.rs

The in-process OUTPUT bus behind the panel group's OUTPUT tab. It holds named channels — one per language server, plus Debug Adapter, Debug Console (the Run and Debug console mirrored at full width), Git, Server Provisioning and Navigator (the resident AI pair programmer's commentary) — each a capped ring buffer of levelled lines.

**Producers push here and mirror to disk.** Code across the codebase writes to the bus while also mirroring to the on-disk `lsp.log`. A generation counter lets the widget re-pull only when something actually changed.

### plot.rs

`croft plot` reads numbers, CSV/TSV or JSON lines on stdin — delimiter and header auto-detected, with `--x`/`--y` picking columns — and draws them as a line, bar, spark or histogram chart.

**Image output, with a text fallback.** An SVG in the theme's colours is rasterised through `svg.rs` and emitted with the previews' inline-image escape. iTerm2/Kitty are detected from the environment; the sixel probe needs a raw tty on stdin, which here is the data pipe. With no image protocol, or with `--text`, the same data renders as braille (line/spark) or block (bar/hist) characters. Multi-series lines include a legend with ranges. A terminal gets matching colours unless `NO_COLOR` is set. Piped output remains plain.

**Inside a croft pane.** A pane is croft's emulator, not the host's, so it sets `TERM_PROGRAM=croft` and `TERM_PROGRAM_VERSION`, and drops host-only variables such as `KITTY_WINDOW_ID`, `GHOSTTY_RESOURCES_DIR` and `LC_TERMINAL` (#1453). The pane captures OSC 1337 and draws it through the outer terminal, so `TERM_PROGRAM=croft` means iTerm2 images, but only when the pane's `CROFT_INLINE_IMAGES` is `1`, which croft sets when the outer terminal draws images at all. Otherwise the chart is text, never blank rows.

**Long series are bucketed to the pixel/dot width.** That keeps 10k rows linear.

**Interactive charts.** `crates/croft-software-formats/src/plot/interactive.rs` translates datasets into ECharts options for the grid and `src/cli/plot/options.rs`. The grid picker in `src/app/web_preview/documents/grid.rs` binds a choice to the source tab, worksheet, page, revision and column. The editor copies a bounded snapshot of the loaded cells. A render job classifies numeric columns and preserves gaps for null cells. The preview tracks the sheet revision and page offset alongside the editor's edit sequence. A failed render replaces stale numbers with a diagnostic. No file or database is reopened.

**PNG chart export.** `src/cli/plot/png.rs` sends one bounded ECharts option to `tg chart` over stdin. The child's stdout is a private pipe. Croft checks the exit status, decodes the PNG within the requested size and verifies its dimensions before publishing a new owner-only file or writing to redirected stdout. This path bypasses the editor socket. Generated charts omit the toolbox and zoom slider. A static heatmap uses the same number formatting as axis ticks.

**Streaming plots.** `live.rs` sends them over the existing view socket after the host accepts a plot request. The renderer receives only chart data. A reader coalesces updates off the UI thread and closes with the tab. The first window opens a chart, subsequent windows merge without resetting zoom, and a full redraw bounds TGK's replay history. Outside Croft, `tg chart` reads the initial option from an owner-only staging file and live updates from a pipe.

### prefs.rs

Durable user preferences — color theme, Customize Layout chrome, format-on-save, auto-save — persisted at `~/.config/croft/config.json`. The searchable "Preferences: Open Settings" hub toggles these and links to the raw JSON.

**`host_accents` dresses terminal panes per host.** Its rules ({pattern glob, accent hex, badge}) are compiled to globset matchers in the App and re-read whenever `config.json` is saved.

### settings_table.rs

The Settings hub and editor share searchable titles, descriptions and JSON keys. Only rows with `Help` appear. Layout and consent records still merge and round-trip through their own controls. A `disable_*` setting presents the positive feature name and inverts the displayed value, leaving the stored flag unchanged (#1555).

What serde cannot say about a setting, one row per key of `Prefs`: its `Scope` (whether a repo-controlled layer may set it), when a change `Applies`, the title and description shown in Settings, and its `Values` (a fixed list, the shipped themes, the catalog languages, or an optional text or number). The keys a workspace may set, the settings read only at start, the optional settings' kinds and the choice lists used to be four lists beside `Prefs`, each kept by hand, and #2908 was a setting missing from one of them. They are read from this table now.

**A setting cannot be added without a row.** A test compares the rows with `Prefs`'s serialized keys, so a new field fails until it says who may set it, when it applies and what it takes. Making a setting `Workspace` is a deliberate review decision, made on its row.

**Start and reload apply settings in one step.** `App::new` builds the App with the defaults and then runs the step every reload runs, `apply_merged_settings`, so a setting read at start and missed on reload is missed at start too, where it shows. Only the `NextStart` rows are read from the loaded settings directly, and four settings hold their loaded value while the App is built (`settings_to_build_with` says which and why). A test reads `App::new` and fails when it reads any other setting itself.

### snippets.rs

User snippets loaded from `~/.config/croft/snippets.json` in VS Code format: prefix as a string or array, body as a string or array, and an optional language scope. Entries load one by one, so a malformed one is skipped and reported instead of emptying the set. It reloads on save.

**`parse_body` turns tab-stop syntax into stops the editor drives.** A body's `$1`/`$0`/`${1:placeholder}` syntax becomes insert text plus ordered stops that the editor walks on Tab.

**Variables resolve at expansion, from whoever knows them.** `parse_body` takes a resolver: the editor answers for its buffer (`TM_FILENAME`, `TM_CURRENT_LINE`, `LINE_COMMENT`, …), the App for the workspace and clipboard (`RELATIVE_FILEPATH`, `CLIPBOARD`), and `clock_var` for the date, time and random ids. A known variable with no value inserts its default, and an unknown one becomes a placeholder numbered after the body's own stops, as in VS Code (#914).

**Snippets also reach the completion popup.** Matching snippets are injected as `CompletionItem.is_snippet` and expanded on accept — the same path LSP snippet completions take.

### spreadsheet_tables/workbook.rs

How the program of the `spreadsheets` extension reads and writes workbooks. calamine reads the values, and quick-xml what it leaves out: an ODS's repeats before they expand, the result ranges of array formulas, number formats, and formulas with no cached result, which show as `=SUM(B3:B4)`.

**A small file can ask for a huge grid.** Two values at opposite corners, a repeat attribute or a shared formula expand a few hundred bytes to gigabytes, so the extent is measured first and refused past 10 million cells, and formula text has a budget of its own (#1156).

**A save patches, it does not rewrite.** Only the edited cells' XML changes; every other part of the zip is copied as it is. A formula cell is left alone until the reader confirms. Once a cell is written, every formula loses its cached result and the workbook is marked to recalculate, since croft cannot and an old total would read as current (#1125).

**Where the table starts.** A table begins at the first used cell, not at A1. The program tells croft that place, which maps unsaved cells kept by a croft that read workbooks itself, by their place in the file, to rows of the table.

### sqlite_tables/database.rs

How the program of the `sqlite` extension reads a database. Every table and view becomes a worksheet of croft's sheet grid, so navigation, the cell cursor and Tab table-switching are all reused; a view's sheet is labelled `(view)`, and one over a dropped table names its error instead of failing the open. Rows come a page of 500 at a time with the true count beside them, and cells are typed (blobs summarised). A NULL is an empty cell that the answer marks as null, so the grid draws it as a dimmed `NULL` apart from `''`. croft asks the extension about a file by its first bytes, whatever its name (`src/app/wanted_viewers.rs`).

**Read-only over the bundled sqlite3.** It opens with `SQLITE_OPEN_READONLY` over the BUNDLED sqlite3, so there is no system dependency, and a live application database is never locked, mutated, or created. Locked or corrupt files surface their error.

### startup_gate.rs

Holds a launch's background work until its first frame is up. Started all at once, the highlight prewarm (hundreds of milliseconds of CPU on its own), the Cmd+P index walk, git status, the file watcher, the extension index and update downloads, the drift probe, the js-debug reaper and the icon and logo bakes outnumbered the cores, and the UI thread spent most of its way to the first frame runnable but not running: five milliseconds of work took tens.

**One call at the top of each job.** `startup_gate::wait()` returns at once unless `app::run` has `arm`ed the gate and `main_loop` has not yet `open`ed it after flushing the first frame. Nothing else arms it, so outside a launch, and under test, no job ever waits. A first frame that never comes releases the jobs after a second.

**Async jobs wait without holding a thread.** The LSP worker's `ensure_clients` calls `startup_gate::wait_async` before it resolves and spawns a language's servers, so a file restored at launch, or a restored extra root, starts its servers (and the `rustup` that finds rust-analyzer) after the first frame; the wait runs on tokio's blocking pool, never on a runtime worker or the UI thread.

**What does not wait.** Whatever the first frame reads: the bundled manifests (the language table and server registry are built from them in `App::new`), the built-in secret rules (a restored pane with text is masked in the first frame), and the pane's own shell and reader.

### startup_trace.rs

Where a launch's time goes. `main` starts the clock, a handful of `mark`s through `Cli::run`, `app::run` and `App::new` note when each startup step finished and how much of it this thread spent computing, and `finish`, called the moment the first frame is flushed, writes the list to `~/.cache/croft/startup-trace.txt` (`CROFT_STARTUP_TRACE=<file>` moves it).

**The first frame is split too (#1973).** Getting from "screen set up" to the frame on screen is the main loop's first pass over every poll and drain, then the draw, and a launch that spent seconds there said only that. The pass (`tick_background`, in `app/tick.rs`) runs in named steps and marks the end of each (file changes, background results, collaborators, panes and saves, language servers, the Explorer's views, AI tools, and so on) and `render` marks each part of the screen it draws, so a slow first frame names the group or the part that held it. The loop and the render keep running after the frame, where `mark` finds the trace finished and costs one load.

**Always on.** A launch from Croft.app or a Dock icon carries no environment of ours, so a switch would never reach the launch that most needs measuring. A mark is a clock read and a push, a few dozen per launch, and the file goes out after the frame.

**The processes before croft head it.** From Croft.app, Ghostty is a new process too, started by `open -na`, and its own startup and its `login` wrapper count toward the wait as much as croft's code. `lineage` walks the parent chain (`proc_pidinfo` on macOS, to the microsecond; `/proc` on Linux, in clock ticks) and the trace lists when each began, so a slow launch says whether the time went to the terminal or to croft.

### testing/failure_site.rs

Works out where a failing test actually failed. It parses libtest panic lines (both the current and the pre-2023 shapes), pytest traceback frames, and jest/vitest stack frames down to a `file:line`.

**Only locations in the user's own code count.** A location under `.cargo/registry`, `node_modules`, `site-packages` or the standard library is rejected rather than offered, because a breakpoint there fires before the interesting state exists.

**The LAST location in a failure block wins.** Every runner prints outward-in.

### testing/registry.rs

A data-driven test-runner registry. It maps a workspace root to a Runner using the `[[test_runners]]` blocks in the bundled and user manifests, matching on marker files and/or `package.json` (dev)dependency names.

**Manifests replaced a hardcoded ladder.** This supersedes the old hardcoded `runner_for` ladder, and it skips runners whose extension is disabled in the Extensions panel. The run mechanisms — commands, parsers, binary resolution — stay native, like the debug adapters.

### widgets/dependencies.rs

A collapsible, language-aware DEPENDENCIES section, offered as a ⋯-menu Explorer sub-view and display-only. It detects the workspace's package ecosystem(s) from manifest files at the root (`Cargo.toml`→Rust via `cargo metadata`, `pyproject.toml`/`requirements.txt`→Python, `package.json`→Node, `go.mod`→Go), resolves the packages off-thread, and labels the header for what it found ("RUST DEPENDENCIES" and so on).

**Gated on detection.** A folder with no manifest shows no dependency view and drops it from the ⋯ menu. The App holds the detected ecosystems in `dep_ecosystems`, recomputed on every re-root.

### widgets/editor_find.rs

A VS Code-style inline Find bar (Cmd+F) with an active-match orange highlight, Enter / Shift+Enter to walk matches, and case-sensitive / whole-word / regex toggles. The Replace row (Cmd+Opt+F) adds Tab to switch field, Enter to replace-and-advance, and Cmd+Opt+Enter to replace all in one undo step. Editor Find, terminal Find and the Search sidebar each remember their own modes. The two find bars share chip layout for painting, clicks and tooltips. The Replace row also offers Preserve Case.

**Replace All uses the same enumeration as the display.** It walks matches via the same `split_for_highlight` that the count, paint and navigation use, so it never touches what the bar cannot show, and it recounts afterwards. Code: `replace_all_in_lines_in` in `src/find.rs`, over `split_for_highlight` in the search engine.

**Regex replacements expand `$n` captures** plus VS Code's `\n`/`\t` escapes, where a replacement newline splits the line.

### widgets/history_popup.rs

The Ctrl+Shift+H command-history popup over `command_history.rs`: a query line with a caret, newest-first deduped results (green/red exit dot, plus duration, cwd and non-zero exit meta), and Ctrl+R to cycle the scope filter.

**A pure widget.** The App runs the search on each edit and types the pick via `paste_input`.

### widgets/output.rs

The panel group's OUTPUT tab: a read-only viewer over the `output.rs` bus with a channel dropdown, a minimum-level filter, an RPC trace toggle, and a clear action. It renders the selected channel's level-coloured tail and auto-follows new lines until the user scrolls up.

**The open dropdown windows its list when the channels outnumber the body rows** (`dropdown_scroll`). It opens at the current selection, the wheel and PageUp/Down scroll the window instead of the log, and a one-column scrollbar (click-to-jump) marks the truncation. Before this, overflow channels were unreachable by any gesture.

### widgets/workspace_symbols.rs

VS Code's "Go to Symbol in Workspace", reached with `#` in Quick Open. The query box's text fans out to every running server as `workspace/symbol`. Rows show a kind icon, the name and the workspace-relative path; Enter opens the file at the definition.

**Requests are debounced per keystroke burst and keyed by request id,** so stale replies are dropped. Selection restarts at the top on each reply.

### File encoding

How croft decodes a file on open, re-encodes it on save, and what it does when the buffer holds characters the target encoding cannot represent.

**Re-encoding on save.** Saves re-encode through `Editor::encode_for_disk`, which re-emits the file's byte-order mark and hand-rolls UTF-16. `encoding_rs` is decode-only for UTF-16 by the WHATWG spec, so `Encoding::encode` silently falls back to UTF-8. Taking its output at face value wrote a file that disagreed with the encoding the status bar reported.

**BOM before the binary check.** UTF-16 output always carries its BOM, and `open` sniffs the BOM before the `is_binary` heuristic. UTF-16 text is half NUL bytes, so the heuristic would otherwise reject it as binary. Without both halves, croft could write UTF-16 it could never reopen.

**Sticky encoding choice.** `reopen_with_encoding` records the encoding `decode` actually used, which a BOM overrides, and that choice sticks across a same-path reload. `open` is also the FS-sync sweep and every revert, so re-detecting there would decode the file as UTF-8 and hand the next save the mojibake to write back.

**Reopening a dirty buffer.** "Reopen with Encoding" refuses on a dirty buffer and points at undo, never at saving. The buffer may hold mojibake from a wrong decode, and saving would write those replacement chars over the real bytes.

**Save with Encoding.** The status bar and Command Palette offer both actions. Conversion writes the current text without whitespace cleanup, adds a BOM for UTF-16, and remembers the new encoding only after a successful write. A conflict, write error or unrepresentable character restores the original encoding and BOM. In the lossy-save prompt, `U` converts to UTF-8 when the problem is an unrepresentable character. The option stays hidden for invalid input bytes because converting cannot recover those bytes.

**Refusing a lossy save.** A save whose encoding cannot represent the buffer is refused (`SaveOutcome::EncodingLoss`). `encoding_rs` substitutes HTML numeric character references (`&#26085;`), not `?`, so the write would be silent irreversible loss.

**One-shot, named consent.** The refusal latches (`encoding_loss`), so auto save stops retrying. An explicit save asks in a modal (`pending_lossy_save`, #1053) that names the doomed characters, or the invalid bytes that would become U+FFFD; only S there arms the one-shot consent (`lossy_save_armed`) and saves. It was a second `Cmd+S` warned about in the status bar, but the status bar trims a long message from the middle, which cut out exactly the warning, so the reflex retry destroyed the data unwarned. Esc, Enter and N keep the file, and drop a disk-conflict overwrite consented to on the way. Any edit revokes both flags (`mark_buffer_changed`), because consent named the characters at prompt time, so a changed buffer re-prompts. Force save (disk-conflict overwrite) does not bypass the guard; only the armed consent does.


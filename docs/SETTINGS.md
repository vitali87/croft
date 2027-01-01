# Settings

croft's settings are JSON files merged as a chain of layers. Later layers win,
key by key:

1. **Built-in defaults** — what a fresh install behaves like.
2. **User** — `~/.config/croft/config.json` (or `$XDG_CONFIG_HOME/croft/`).
   The file every toggle and the theme picker write to.
   - **Synced** — `~/.config/croft/config.synced.json`. Written by config
     sync when you `croft remote` here from another machine (see below).
     - It holds that machine's theme and editor toggles, limited to the same
       allowlist as a workspace layer.
     - It wins over this machine's `config.json`, so your theme follows you,
       and loses to `config.local.json`.
3. **User, machine-local** — `~/.config/croft/config.local.json`. Overrides
   for this machine only; keep `config.json` in your dotfiles repo and put
   the per-box exceptions here.
4. **`.vscode/settings.json`** — a small mapped subset (see below), so a repo
   configured for VS Code behaves sensibly without duplication.
5. **Workspace** — `<root>/.croft/config.json`, committed. Team settings
   every collaborator gets on opening the repo.
6. **Workspace, local** — `<root>/.croft/config.local.json`, never committed.
   croft writes `config.local.json` into `.croft/.gitignore` before it ever
   creates the file.

The font and text size of [croft's own window](APP.md#font-and-size) are in a file
of their own, `~/.config/croft/window.toml`; in a terminal, the terminal sets them.

### Opening and reloading layers

- Open any layer from **Preferences: Open Settings** (the hub lists all four
  editable layers).
- Or the palette commands "Preferences: Open Settings (JSON)" and
  "Preferences: Open Workspace Settings (JSON) / — Local (JSON)".
- Saving a layer file applies live: theme, editor toggles, save behavior
  and host accents re-merge on the spot.
- `terminal_scrollback`, `terminal_rewind_mb` and `terminal_persistent_panes`
  apply to the next terminal pane you open.
- Five settings are read once, when croft starts, and need a relaunch.
  They are `disable_editor_restore`, `layout`, `locale`, `disabled_extensions` (the Extensions view's own
  switches apply at once) and `tour_done` (whether the welcome page offers
  its tour). Settings (UI) says so when you save one.
- Set `disable_editor_restore` to `true` in your user settings to start at
  Welcome on a normal launch. By default, reopening a workspace restores
  the saved tabs, caret, scroll positions and expanded Explorer folders.
  An explicit file takes priority. Bookmarks, crash recovery and in-place
  updates still work with this setting enabled.
- A layer, or a file one `extends`, changed outside croft (a `git pull`, an
  edit in the terminal, a dotfiles sync, another croft window) applies
  within about two seconds.
- The hub shows where a value came from (`· workspace`, `· user-local`, …)
  whenever a layer other than your own user config decided it.

### The settings editor

Use **Preferences: Open Settings** (Ctrl+, or Cmd+, on macOS) for quick
toggles and shortcuts to individual settings. Choose **Browse all settings
and edit layers** or run **Preferences: Open Settings (UI)** for the full
editor. Internal state such as the saved layout, extension list and MCP
permissions stays in its own controls.

- Search by title, description or JSON key. For example, `files.exclude` and
  `files_exclude` both find **Exclude files**. The selected row shows its
  key and description. **On** means the feature is enabled, including for
  keys such as `disable_bracket_colors`.
- Enter flips a switch, asks for text or a number, or opens a list of
  choices. Type to filter the choices, then press Enter to confirm or Esc
  to cancel. Shift+Enter cycles to the next choice.
- Lists and objects open the target JSON file at the setting when present.
- Tab switches which layer the change is written to: your user config or the
  workspace.
- Del resets the selected setting: it removes the key from that layer's
  file, falling back to the layers below or croft's default.
- A dot marks every setting whose value differs from croft's default.

![Settings editor: search a setting, flip a toggle, set a number, then write to the workspace layer](images/settings-editor.gif)

In a multi-root workspace the workspace layers come from the **primary**
root. Re-rooting re-merges against the new primary.

## Merge rules

- **Objects deep-merge.** `{"explorer_views": {"timeline": false}}` in one
  layer and `{"explorer_views": {"outline": false}}` in a later one yields
  both; untouched keys keep their earlier values.
- **Arrays and scalars replace.** A later `host_accents` list replaces the
  whole earlier list. Lists never concatenate, so a layer can narrow as well
  as extend. The two exclusion lists are the exception (see
  [Project exclusions](#project-exclusions)), and so is `mcp_consented`: an
  extension allowed in `config.json` or in `config.local.json` is allowed,
  and croft records a new consent in `config.json`, with the version of the
  extension you allowed in `mcp_consented_manifests`: when the extension's
  manifest changes, croft asks again in every profile. An id you add to
  `mcp_consented` yourself counts only for an extension you put in the folder
  yourself; for one that croft installed, add its version too. Uninstalling an
  extension takes its consent out of every one of your settings files that
  lists it, platform blocks and `extends` files included.
- **Comments are fine.** All layer files tolerate `//` and `/* */` comments
  and trailing commas (JSONC), like `.vscode/tasks.json`.
- **A mistyped value only loses itself.** `"terminal_scrollback": "lots"`
  drops that one key with a warning; every other setting still applies.

Warnings — refused keys, parse failures, `extends` cycles — go to the
**OUTPUT · Settings** channel, and the status bar counts them on reload.

## `extends`

Any croft layer may compose other JSON files:

```jsonc
{
  "extends": ["~/dotfiles/croft-base.json", "./theme-overrides.json"],
  "format_on_save": true
}
```

- Bases merge first, in listed order; the file's own keys win over them.
- Paths resolve relative to the extending file.
- `~/` expands to your home directory.
- A cycle stops with a warning instead of hanging.

## Platform scopes

Top-level `"macos"`, `"linux"`, and `"android"` blocks merge over the layer's
flat keys on the matching platform only:

```jsonc
{
  "theme": "black",
  "linux": { "theme": "nord" }
}
```

A remote croft is a real Linux build, so the `"linux"` block is also what
applies over `croft remote`.

## Word wrap and the minimap

In **Preferences → Open Settings**, search for **Word Wrap** or **Minimap**.
Word Wrap cycles through `auto` (wrap Markdown only), `on` and `off`.
Set `"word_wrap": "on"` to wrap long lines by default. A language block
can override this. Alt+Z toggles wrapping for the active tab until you
reopen the file or change its default.

The Minimap row and Customize Layout share `layout.minimap` in your user
settings. To start with the minimap hidden, set `"layout": {"minimap": false}`.
The profile importer maps VS Code's `editor.minimap.enabled` there and
keeps any existing choice. Workspace files cannot change your layout.

## What workspace layers may set

Workspace files (4–6 above) are repo-controlled input: cloning a repo must
never change what croft trusts or executes. They are limited to an explicit
allowlist — appearance and editor/terminal behavior:

`theme`, `format_on_save`, `code_actions_on_save`, `default_formatter`, `language_formatters` (the formatter a project names,
which croft runs only when it has it), `tab_size`, `insert_spaces`, `detect_indentation`, `insert_final_newline`, `trim_trailing_whitespace`, `trim_final_newlines`, `format_on_type`, `auto_save`, `auto_save_on_focus_change`,
`word_wrap`, `render_whitespace`, `rulers`, `word_based_suggestions`, `disable_inline_blame`, `disable_auto_close_pairs`, `disable_paste_reindent`, `disable_quick_suggestions`,
`disable_inline_values`, `disable_save_before_debug`, `quick_open_preview`, `disable_bracket_colors`, `disable_indent_guides`, `line_numbers`,
`disable_inlay_hints`, `copy_on_select`, `disable_log_highlight`, `explorer_views`,
`disable_compact_folders`, `files_exclude`, `search_exclude`, `files_associations`, `languages` (only its
per-language editor keys; see below), `files_encoding`, `json_schemas` and `yaml_schemas`.

Everything else — `disabled_extensions`, `push_follow_tags`, `mcp_consented`, `mcp_consented_manifests`, `disable_remote_offer`, `remote_offer_excluded_hosts`, `config_sync_excluded_hosts`, `config_sync_excluded_files`, `fleet_groups`, `fleet_timeout_secs`, `code_scanning`, `lane_agent`,
`mcp_tool_fingerprints`, `host_accents`, `notifications`, `http_request_timeout_secs`, `screen_reader`, `screen_reader_command`, `software_cursor_blink`, `pointer_shape_names`, `codeql_cli_path`, `locale`, `terminal_multiline_paste_warning`,
`python_interpreter`, `disable_secret_redaction` (a repo cannot turn off the masking of secrets in your terminal), and any future key not explicitly
allowlisted — is ignored from workspace layers with a visible warning.
Extending the allowlist is a deliberate review decision, not a default.

## Following tags on push

Set `"push_follow_tags": true` in your user settings to add `--follow-tags` to
Push, Push to, Publish Branch, Sync, Commit & Push and Commit & Sync. Git sends
missing annotated tags reachable from the commits you push, even when the
branch is already up to date. Lightweight tags stay local until you use
**Push Tags**, which sends all tags. Force pushes keep their usual behavior.

The default (`false`) leaves Git's own `push.followTags` configuration in effect.
A workspace cannot opt you in.

## Fleet Run

Set `fleet_timeout_secs` in your user settings to change the 30-second limit per host. Use `0` for no deadline. The **Terminal: Fleet Run** prompt accepts an optional duration, for example `web,db [2m]: uptime` or `localhost [0]: make test`. Use seconds (`45` or `45s`), minutes or hours, up to 24 hours per run. The override applies only to that run. Press `c` in the Fleet tab to cancel and keep partial output. SSH runs in a remote terminal with empty stdin. After cancellation or a timeout, check the host before retrying since detached processes can outlive the connection.

## The `.vscode/settings.json` subset

When present, croft maps the keys below and nothing more (broad VS Code
settings compatibility is a non-goal).

It is the table `croft import-vscode` uses for your user-level
`settings.json`, filtered to the keys a workspace layer may set, so a VS Code
setting means the same thing on either path.

| VS Code | croft |
|---------|-------|
| `json.schemas` | `json_schemas` |
| `yaml.schemas` | `yaml_schemas` |
| `editor.formatOnSave` | `format_on_save` |
| `editor.codeActionsOnSave` | `code_actions_on_save` |
| `editor.defaultFormatter` | `default_formatter` (an extension id such as `biomejs.biome`; inside a `"[typescript]"` block it sets that language's entry in `language_formatters`) |
| `editor.formatOnType` | `format_on_type` |
| `editor.tabSize` | `tab_size` (1–16, unset keeps croft's language default) |
| `editor.insertSpaces` | `insert_spaces` |
| `editor.detectIndentation` | `detect_indentation` |
| `files.insertFinalNewline` | `insert_final_newline` |
| `files.trimTrailingWhitespace` | `trim_trailing_whitespace` |
| `files.trimFinalNewlines` | `trim_final_newlines` |
| `files.autoSave: "afterDelay"` | `auto_save: true` |
| `files.autoSave: "onFocusChange"` / `"onWindowChange"` | `auto_save_on_focus_change: true` |
| `files.autoSave: "off"` | both auto-save modes off |
| `editor.wordWrap` | `word_wrap` (`on` or `off`) |
| `editor.renderWhitespace` | `render_whitespace` (`none` / `selection` / `all`; VS Code's `boundary` and `trailing` have no croft mode and map to `none`) |
| `editor.rulers` | `rulers` (columns such as `[80, 100]`; the object form `{ "column": 100, "color": … }` keeps its column, and croft draws every ruler in one colour) |
| `editor.wordBasedSuggestions` | `word_based_suggestions` (`off` / `currentDocument` / `matchingDocuments` / `allDocuments`; the older `true` / `false` map to `matchingDocuments` / `off`) |
| `editor.bracketPairColorization.enabled` | `disable_bracket_colors` (negated) |
| `editor.guides.indentation` | `disable_indent_guides` (negated) |
| `editor.lineNumbers` | `line_numbers` (`on` / `relative` / `interval` / `off`) |
| `editor.inlayHints.enabled` | `disable_inlay_hints` (negated) |
| `editor.autoClosingBrackets: "never"` | `disable_auto_close_pairs` |
| `debug.inlineValues` | `disable_inline_values` (`false` or `"off"` turns them off) |
| `debug.saveBeforeStart: "none"` | `disable_save_before_debug` (every other value saves before a launch, a task or a Testing run) |
| `workbench.editor.enablePreviewFromQuickOpen` | `quick_open_preview` (off by default, so Quick Open pins its picks) |
| `terminal.integrated.copyOnSelection` | `copy_on_select` |
| `explorer.compactFolders` | `disable_compact_folders` (negated) |
| `files.exclude` | `files_exclude` (see below) |
| `search.exclude` | `search_exclude` (same) |
| `files.associations` | `files_associations` (ids normalised, so `jsonc` becomes `json`; an entry naming a language croft has neither a grammar nor a server for is left out) |
| `files.encoding` | `files_encoding` (when croft knows the encoding) |

`files.exclude` and `search.exclude`:

- The globs set to `true` are kept.
- A glob set to `false` becomes `!glob`, which takes it back from an earlier
  layer.
- `when` clauses are left out.
- VS Code reads a bare glob such as `build` from the workspace root, so it
  arrives anchored, as `/build`, and `scripts/build/` stays visible.

Keys croft honours only as user config (a terminal scrollback, say) are
mapped by `croft import-vscode` but ignored here, since a workspace may not
set them.

The mapped values sit **below** `.croft/config.json` in the chain, so a
croft-native workspace file always wins over the VS Code one.

## Project ESLint

Open a JavaScript, JSX, TypeScript or TSX file in a project with ESLint
installed in `node_modules`. Croft looks for `eslint.config.js` and its
module or TypeScript variants, a legacy `.eslintrc` file, or an
`eslintConfig` object in `package.json`. It also finds dependencies
installed higher up in the same workspace folder.

ESLint can run the project's code, configuration and plugins. Choose
**Run ESLint for this session** only in a project you trust. Keeping it
off or pressing Esc leaves vtsls running. Restart all language servers
to reconsider the choice. Croft provisions the language server and
uses the project's own ESLint and plugins.

After approval, lint errors appear alongside type diagnostics in Problems.
Use Quick Fix for the rule under the caret, Source Action for the whole
file, or `source.fixAll.eslint` below to apply safe fixes on explicit save.
The ESLint version installed in the project determines which configuration
formats it supports.

## Whole-project checks

Use **Problems: Check Whole Project** in a trusted project. Croft runs the
matching tools in the primary folder. These commands can run project code,
including Cargo build scripts and ESLint plugins.

| Files at the project root | Commands |
| --- | --- |
| `tsconfig.json` | `tsc --noEmit`, including referenced projects |
| ESLint configuration or an `eslint` dependency in `package.json` | The project's `node_modules/.bin/eslint --format stylish --no-color .` |
| `pyproject.toml`, `ruff.toml`, `.ruff.toml`, `ty.toml`, `setup.cfg` or `setup.py` | `ruff check --no-fix --no-fix-only --output-format=concise .` and `ty check --output-format concise .` when available |
| `Cargo.toml` | `cargo check --workspace --message-format=short` |
| `go.mod` | `go vet ./...` |

Python checks prefer `.venv` and `venv`, followed by your PATH and
Croft's managed tools. The status line shows a count or failure for
each checker when several apply. A failed tool leaves the other results
visible. Automatic checks on open and save (`problems_project_scope`)
run TypeScript only. The explicit command runs even when that setting
is `off`.

**Problems: Toggle Scope (Open Files / Whole Project)** changes which
results appear in Problems. In Whole Project scope, Croft asks the ty
language server for diagnostics in unopened files. An explicit
`lsp.ty.settings.ty.diagnosticMode` overrides that default. Changing
the effective mode restarts the affected Python servers. Until a workspace
report or an explicit check completes, an empty panel says that the report
is still pending.

## Source actions on save

To run language server actions before formatting a file, set
`code_actions_on_save` globally or for a language. Croft also reads
`editor.codeActionsOnSave` in `.vscode/settings.json`.

```json
{
  "code_actions_on_save": {
    "source.fixAll.eslint": "explicit",
    "source.organizeImports": "always"
  },
  "languages": {
    "typescript": { "code_actions_on_save": { "source.addMissingImports": true } }
  }
}
```

- `"explicit"` and `true` apply to Save and Save All. `"always"` adds
  focus-change saves. A delayed auto-save skips this work.
- `"never"` and `false` disable a kind. A language overrides each kind
  individually. All kinds start disabled.
- Fix All runs first, followed by other requested kinds and Organize
  Imports. Each request sees the previous action's changes. The server
  must support the requested kind.
- Saving applies only text edits to the saving tab. Use **Source Action…**
  to review actions that run a command or change other files.

## Per-language settings

`languages` overrides a few editor settings for one language, keyed by VS
Code's language id (`python`, `c`, `cpp`, `rust`, `markdown`,
`shellscript`, `typescriptreact`, `makefile`, …).

- A value set there wins over the global one for a file in that language.
- Anything a block leaves out falls back to the global setting.

```json
{
  "format_on_save": true,
  "languages": {
    "markdown": { "format_on_save": false },
    "python": { "render_whitespace": "all", "disable_inlay_hints": true }
  }
}
```

- A block may set `tab_size`, `insert_spaces`, `detect_indentation`,
  `insert_final_newline`, `trim_trailing_whitespace`, `trim_final_newlines`,
  `format_on_save`, `code_actions_on_save`, `format_on_type`, `word_wrap`, `render_whitespace`,
  `disable_inlay_hints` and `disable_auto_close_pairs`; any other key in it
  is ignored.
- Blocks merge across layers a setting at a time: a workspace's
  `languages.python.format_on_save` leaves your own
  `languages.python.render_whitespace` in place.

### VS Code language blocks

- VS Code's `"[python]": { … }` blocks map here, from a repo's
  `.vscode/settings.json` and in `croft import-vscode`, with the table above
  applied to the keys inside.
- `"[javascript][typescript]"` sets both.
- A key inside a block that croft has only globally, or not at all, is
  listed by `import-vscode` with its block, as `[python] editor.rulers`.

## Indentation

Three settings control default indentation when no `.editorconfig` rule or
status-bar override is active.

| Setting | Default | Effect |
|---------|---------|--------|
| `tab_size` | unset (2 for YAML, 4 otherwise) | indentation width in spaces (1–16) |
| `insert_spaces` | `true` | Tab and Enter insert spaces by default. Set to `false` to insert a literal tab |
| `detect_indentation` | `true` | when `true`, existing indentation in a file overrides `tab_size` / `insert_spaces`. When `false`, the settings apply even to indented files |

- `.editorconfig` (`indent_style`, `indent_size`, `tab_width`) still wins over
  both detection and settings, and the status-bar indent picker overrides
  everything for the current tab.
- All three may be set per language inside `languages.<id>` (or VS Code's
  `"[<id>]"` blocks).

## Clean-up on save

Three settings act on every save (explicit, auto-save, format-on-save, Save
All). All are off by default, as in VS Code, and need no `.editorconfig`:

| Setting | Effect |
|---------|--------|
| `insert_final_newline` | ends the file with a newline |
| `trim_trailing_whitespace` | strips trailing spaces and tabs, sparing the lines a caret is on so auto-save never eats a space just typed |
| `trim_final_newlines` | drops the empty lines after the last line of text, keeping the newline that ends it and any line a caret is on |

- A `.editorconfig` `insert_final_newline` or `trim_trailing_whitespace`
  wins over the setting for its files, whether it turns the clean-up on or
  off.
- All three appear in **Preferences: Open Settings (UI)**.

## HTTP requests

`http_request_timeout_secs` sets a deadline in whole seconds for a `.http` or
`.rest` request. The default is 30. Use `0` to disable the deadline. Positive
values are capped at 86,400 seconds (one day). This setting applies to the
next request and belongs in your user settings.

Put `# @timeout 120` above the request line in a `###` block for a two-minute
deadline on that request alone. The last valid directive in the block wins.
To stop waiting, press `Esc` in the editor, click **Sending** in the status bar
or run **HTTP: Cancel Request**. Cancelling disconnects the client. The
server may already have acted on the request.

## Column Select chords

`column_select_mode` picks which keys select a column, expand the selection
and copy a line. The two schemes trade the same chords:

| `column_select_mode` | Column Select | Expand / Shrink Selection | Copy Line Up / Down |
|---|---|---|---|
| `"vscode"` (default) | `Cmd/Ctrl+Shift+Alt` + arrows, `PageUp`, `PageDown` | `Shift+Alt+Right` / `Left` | `Shift+Alt+Up` / `Down` |
| `"shift_alt"` (Visual Studio) | `Shift+Alt` + arrows, `PageUp`, `PageDown` | `Cmd/Ctrl+Shift+Alt+Right` / `Left` | `Cmd/Ctrl+Shift+Up` / `Down` |

The Command Palette hints and the F1 shortcuts list show the default
scheme; in `shift_alt` mode, rebind or check the table above. Column
Selection Mode (plain `Shift`+arrows) works in both.

## Language server settings

Use `lsp.<server>.settings` in your user config to send a server the
sections it reads. Changes take effect on reload, including removal.
Each server sees only its own object. For example, to run Clippy on check
and enable one Cargo feature, use the following settings.

```json
{
  "lsp": {
    "rust-analyzer": {
      "settings": {
        "rust-analyzer": {
          "cargo": { "features": ["logging"] },
          "check": { "command": "clippy" }
        }
      }
    }
  }
}
```

`croft import-vscode` expands dotted keys such as `rust-analyzer.cargo.features`
and `python.analysis.typeCheckingMode` into sections for their respective
servers. Only your own settings may supply arbitrary server options. A
workspace can associate schemas through `json_schemas` and `yaml_schemas`,
or the corresponding VS Code keys. Relative paths start at the workspace root.

```json
{
  "json_schemas": [{ "fileMatch": ["app.json"], "url": "./schema.json" }],
  "yaml_schemas": { "./deployment.schema.json": "deploy/*.yaml" }
}
```

The JSON server loads schemas on demand for package, TypeScript, JavaScript,
ESLint, Prettier, Babel and Composer configuration files. Croft caches those
downloads for a day and keeps the last valid copy if a refresh fails. An
explicit file match takes priority. To skip the default associations, set
`json.schemaDownload.enable` to `false` in the JSON server's settings,
as in `{"lsp":{"vscode-json-language-server":{"settings":{"json":{"schemaDownload":{"enable":false}}}}}}`.
YAML uses its server's own SchemaStore discovery.

## Language server arguments

`lsp.<server>.args` adds command-line arguments to a language server, after
the ones croft starts it with. They apply the next time the server starts
(the Restart Language Server command does it at once) and only from your own
`config.json` or `config.local.json`. A repository's
layers cannot choose what a server is run with.

```json
{ "lsp": { "clangd": { "args": ["--background-index", "--query-driver=/usr/bin/*-g++"] } } }
```

clangd formats with the style in the project's `.clang-format`; for the files
that have none, `--fallback-style=LLVM` (or `Google`, `Mozilla`, `WebKit`,
`Microsoft`, `GNU`, or `file:<path>`) picks one.

clangd has clang-format built in, so formatting needs no separate
`clang-format` install. A `.clang-format` at the project root, found from the
file upward, looks like this (every
[option](https://clang.llvm.org/docs/ClangFormatStyleOptions.html) goes in it):

```yaml
---
Language: Cpp
BasedOnStyle: LLVM
IndentWidth: 4
UseTab: Never
ColumnLimit: 100
BreakBeforeBraces: Attach
AllowShortFunctionsOnASingleLine: Inline
AllowShortIfStatementsOnASingleLine: Never
PointerAlignment: Left
AccessModifierOffset: -4
IndentCaseLabels: true
SortIncludes: CaseSensitive
IncludeBlocks: Regroup
IncludeCategories:
  - Regex: '^<.*\.h>'
    Priority: 1
  - Regex: '^<.*>'
    Priority: 2
  - Regex: '.*'
    Priority: 3
...
```

`ColumnLimit: 0` turns line wrapping off, and `SortIncludes: Never` leaves
`#include` lines alone. `clang-format --dump-config` (if installed) prints the
style a project ends up with.

## Python interpreters

Use **Python: Select Interpreter** or click the interpreter in the status bar of a Python file.
Choose a discovered environment or enter a path to an executable or environment folder.
Croft keeps the choice for this workspace in `python_interpreters.json` in your user config
directory. **Use auto-detected interpreter** clears it. Python language servers restart
when the choice changes. Use **Notebook: Restart Kernel** on a running notebook to move its kernel to the new
environment.

A workspace choice overrides local virtual environments, including nested ones.
Discovery never runs code from the folder you open. It looks for `.venv`, `venv` and `.env`, then Poetry, Pipenv, Hatch,
pyenv and named conda environments, and finally an activated shell environment.
Set `"python_interpreter": "~/envs/shared/bin/python"` in your **user** config
to supply a fallback before the system `python3`. Workspace settings cannot choose
an arbitrary executable for you.

## Project exclusions

`files_exclude` and `search_exclude` are lists of globs, matched against
workspace-relative paths, as in the Search panel's exclude box:

- A glob that matches a folder hides everything inside it.
- A pattern with no `/` matches at any depth.
- A leading `/` anchors a glob to the workspace root, as in `.gitignore`:
  `/build` hides the top-level `build/` only, and its `*` stays within one
  folder.

```json
{ "files_exclude": ["**/generated"], "search_exclude": ["**/tests/fixtures"] }
```

| Setting | Explorer | Go to File | Search and Replace All |
|---------|----------|------------|------------------------|
| `files_exclude` | hidden | skipped | skipped |
| `search_exclude` | listed | skipped | skipped |

### Merging across layers

- Every layer adds to these two lists instead of replacing them, as VS Code
  merges `files.exclude` across user and workspace.
- So a user `**/tests`, a `.vscode` `"**/dist": true` and a `.croft`
  `**/generated` all apply.
- To take an earlier layer's glob back, list it with a leading `!`
  (`"!**/tests"`), or set it to `false` in `.vscode/settings.json`.
- A later layer can add it again.
- A glob that really starts with `!` is escaped with a backslash: `\!draft`,
  which is `"\\!draft"` in JSON.

### In Search

- Search adds what you type in "files to exclude" to these.
- With the box open, a `[x] project excludes: ...` row under it names the
  active globs.
- Click it to search every folder for a while (VS Code's "Use Exclude
  Settings and Ignore Files"), and again to turn them back on.

## File associations

`files_associations` maps a glob to the language a file opens in (VS Code's
`files.associations`). Use it for templates and configs with an extension
croft does not know, or knows as something else:

```json
{ "files_associations": { "*.tpl": "html", "**/templates/*.txt": "html", "*.json5": "json" } }
```

- A glob without a `/` matches the file name; one with a `/` matches the
  path from the workspace root.
- When several match, a path glob beats a name glob, and a longer glob beats
  a shorter one.
- Values are VS Code language ids (`html`, `typescriptreact`,
  `shellscript`); `plaintext` turns highlighting off.
- The language server follows the same choice.
- User and workspace entries merge glob by glob, the workspace winning.
- Open tabs follow a change, except one whose language was picked from the
  status bar.

## File encoding

A file with a byte-order mark always opens in the encoding the mark names.
A file without one opens in, first to last:

1. the encoding last picked for that file with the status bar's encoding
   menu (Reopen with Encoding), remembered in `~/.cache/croft/encodings.json`;
2. the `.editorconfig` `charset` for the file (`latin1`, `utf-8`,
   `utf-8-bom`, `utf-16le`, `utf-16be`);
3. `files_encoding`, VS Code's `files.encoding` ids such as `windows1252`,
   `iso88591`, `shiftjis`, `gbk`, `utf16le` or `utf8bom`;
4. UTF-8.

```json
{ "files_encoding": "windows1252" }
```

- `latin1` and `iso88591` decode as windows-1252, as browsers and
  `encoding_rs` do.
- `utf-8-bom` and `utf8bom` also add the mark on the next save.
- A value croft has no encoding for is ignored.
- Changing the setting applies to files opened afterwards; open tabs keep
  their encoding.

## Config sync to remotes

`croft remote <host>` pushes your `keybindings.json`, `snippets.json`,
`triggers.json`, `matchers.json` and `macros.json` to the remote's
`~/.config/croft/` on connect, only when their content differs (#262).

### Dev containers

`croft devcontainer` sends the same five files and the filtered
`config.synced.json` layer on each attach, before `postAttachCommand`.
The receiver runs as `remoteUser` or the container's default user. It
writes to that user's croft config directory, respecting `XDG_CONFIG_HOME`.
A dismissed terminal warning stays dismissed for this terminal session.
MCP consent, tool fingerprints and the original `config.json` stay on the host.

Existing files that differ on first attach and files edited in the container
are kept. To accept the host copy, move the container copy aside and
reattach. Croft checks again on each attach. Deleting a file on the host
does not delete a container copy.

To opt out, add `"devcontainer"` to `config_sync_excluded_hosts`.
`config_sync_excluded_files` applies here too. Excluding `config.synced.json`
also keeps the terminal warning preference local.

### Theme and editor toggles

Your theme and editor toggles travel too, but `config.json` itself never
does: it carries MCP consent and tool fingerprints, which must be granted
per machine.

- croft sends a projection instead: the keys a workspace layer may set (see
  the allowlist above), read from your `config.json`'s top level.
- It lands as the remote's `config.synced.json`, a layer of its own, so it
  never touches the remote's `config.json` and whatever was granted there.
- The remote refuses any other key in it.
- It applies on arrival and is re-sent when `config.json` changes during
  the session.
- To keep a different theme on one box, set it in that box's
  `config.local.json`, or exclude `config.synced.json` for everyone.

### Extensions

The extensions croft added here from its extension index are added on the
remote as well, with the program for that machine.

- This happens in the background after the session has opened, so an extension
  shows there after the remote croft restarts. `croft sync-config <host>` does
  it at once.
- The remote's croft checks each against the signed index, and asks there before
  it runs anything.
- Each version is sent once. An extension you remove on the remote stays
  removed until this machine has another version of it. If the
  connection was lost while the remote installed one, croft can't tell the two
  apart: `croft sync-config <host>` sends it again.
- Extensions disabled here and your own are not sent. One that is disabled on
  the remote stays disabled, and one of your own there is left alone.
- The extension index has only the newest version of each. A remote without the
  extension gets that one; a version it already has is replaced only by the
  one this machine has.
- Removing an extension here does not remove it there.
- `~/.cache/croft/config-sync.log` says what was sent.

### Opting out

Two user-layer settings opt out:

```jsonc
{
  // Never push to these hosts, extensions included (ssh config aliases, case-insensitive).
  "config_sync_excluded_hosts": ["shared-box"],
  // Never push these files to any host.
  "config_sync_excluded_files": ["keybindings.json"]
}
```

The connect output says what was pushed, what was skipped and why.

### Conflicts

A file edited on the remote since croft last pushed it is never overwritten.
It is left alone, and the output names it along with the commands that settle it:

```sh
croft sync-config devbox --diff keybindings.json         # remote vs local, + is what a push brings
croft sync-config devbox --take-local keybindings.json   # push yours over it
croft sync-config devbox --keep-remote keybindings.json  # keep theirs until either side changes
```

- `croft sync-config <host>` on its own pushes now, as a connect does.
- The **Remote: Sync Config Now** palette command runs it in a terminal
  pane.
- What was last pushed to each host is recorded in croft's cache dir.
- If that record is lost, the next push asks about any remote copy that
  differs rather than replacing it.

## GitHub code scanning

`code_scanning` controls whether croft loads the repository's GitHub code
scanning results into the SARIF viewer by itself, through `gh`:

```jsonc
{
  // "off" (default): only when asked. "on": load the current branch's
  // results, and again after checking out another branch or a detached
  // HEAD. "prompt": say they are there and wait.
  "code_scanning": "prompt"
}
```

- It loads the newest analysis per tool at the nearest scanned commit in the
  branch's history, so a branch whose latest commits are not scanned yet
  still gets results.
- **SARIF: Load Code Scanning Results for This Branch** loads them whatever
  the setting.
- **SARIF: Open GitHub Code Scanning Analysis** picks any one analysis by
  hand.

## The CodeQL CLI

CodeQL is not built in: add it from the Extensions view, where it waits under
AVAILABLE, to get its side bar and "CodeQL:" commands.

`codeql_cli_path` names the CodeQL CLI croft runs, such as
`"~/tools/codeql/codeql"`. When it is unset or not a file, croft uses, in
order:

1. `codeql` on `PATH`;
2. the newest CLI it downloaded itself into
   `~/.cache/croft/codeql/cli/<version>/`.

With none of them, running a query downloads the CLI first, then runs the
query. **CodeQL: Cancel Running Query** drops the waiting query.

Commands:

- **CodeQL: Download CLI** downloads GitHub's release for this platform
  (Linux x64, macOS or Windows x64) and switches to it, unless
  `codeql_cli_path` is set: that one always wins.
- **CodeQL: Check for CLI Updates** compares the latest release with the CLI
  in use; a newer one is what the next download installs.
- **CodeQL: Run Variant Analysis with Published Pack** (`Cmd+K` `Shift+Y` or
  `Ctrl+K` `Shift+Y`) runs the alert queries of a pack from the registry on
  the repositories selected in the side bar.
  `codeql/python-queries` runs the pack's default suite, and
  `codeql/python-queries:Security/CWE-078` only the queries in that folder.

User config only: it names a program to run.

## Persistent terminal panes

`"terminal_persistent_panes": true` keeps each terminal pane's shell in a
process of its own, `croft pane-host` (#694), instead of in croft.

- When croft is killed or crashes, the shells and whatever they are running
  carry on. (The OOM killer tends to pick croft, being the largest process.)
- The next croft in the workspace reattaches to them: the same shell, with
  its screen and recent scrollback redrawn, including what it printed while
  croft was down.
- Closing a pane, or quitting croft normally, still ends its shell.
- A host no croft has reattached to for a week ends its shell.
- It applies to shell panes opened after the change, not to task or run
  panes, on Linux and macOS.
- A pane whose host cannot start is an ordinary pane.

## Multi-line paste warning

A paste with a line break, into a terminal pane whose program has not turned
on bracketed paste, would run each line the moment it lands. Examples:
sh/dash, Python's REPL before 3.13, psql, a remote bash with it off.

croft asks first (#1274):

- **Y**/Enter pastes as is.
- **L** pastes the lines joined by spaces, with no final line break.
- **N**/Esc cancels.

A shell that brackets pastes (croft's default bash and zsh) gets the paste
straight away, since nothing in it runs until you press Enter.

```json
{
  "terminal_multiline_paste_warning": "auto"
}
```

- `"auto"` (the default) asks only in that case.
- `"always"` asks before every multi-line paste.
- `"never"` never asks.

User config only: a cloned repo cannot turn the warning off.

## Mouse pointer shape names

In kitty, Ghostty and any terminal that answers the OSC 22 launch query, croft
draws an I-beam over text, a hand over a navigator's comment box, a double
arrow over the seams that resize a split, and an arrow elsewhere. Terminals
disagree on what the shapes are called, so the names are a setting:

```json
{
  "pointer_shape_names": "css"
}
```

`"css"` (the default) asks by the CSS cursor names of [kitty's pointer-shapes
specification](https://sw.kovidgoyal.net/kitty/pointer-shapes/) (`text`,
`default`, `pointer`, `ew-resize`, `ns-resize`), the only ones Ghostty knows.
`"x11"` asks by X11 cursor-font name (`xterm`, `left_ptr`, `hand2`,
`sb_h_double_arrow`, `sb_v_double_arrow`), as xterm's original proposal does.
User config only. Takes effect without a restart.

## Notification sinks

A `notifications` list forwards events croft already notices to somewhere
you will see them away from the terminal. Each entry names a sink and,
optionally, which events it takes:

```json
{
  "notifications": [
    { "kind": "ntfy", "topic": "my-croft", "events": ["command_finished", "tests_failed"], "min_duration_secs": 30 },
    { "kind": "webhook", "url": "https://hooks.example.org/croft", "headers": { "authorization": "Bearer …" } },
    { "kind": "termux" },
    { "kind": "command", "argv": ["/usr/bin/osascript", "-e", "display notification (system attribute \"CROFT_BODY\")"] }
  ]
}
```

### Events

- `command_finished` — a command in a pane you are not focused on, lasting
  at least `min_duration_secs` (default 10).
- `tests_failed` — once per red Test Explorer run.
- `osc9` — a terminal's own notification.
- `approval_pending` — an agent's edit waits in the approval popup.
- `agent_waiting` — reserved.
- An empty `events` takes all of them.

### Sinks

- `ntfy` posts to `server` (default `https://ntfy.sh`) under `topic`.
- `webhook` posts JSON `{event, title, body, workspace, host, link, actions}`
  with your `headers`.
- Both `ntfy` and `webhook` endpoints must be `https`, or `http` only to
  localhost — a plain-http endpoint across a network is refused and named in
  the channel.
- `termux` runs `termux-notification`.
- `command` runs `argv` with the notification in `CROFT_TITLE`, `CROFT_BODY`,
  `CROFT_LINK`, and `CROFT_EVENT`.

### Delivery

- Delivery is off the render path, on one worker with a bounded queue and
  one retry for transient failures.
- What finally fails appears in the **Notifications** OUTPUT channel, naming
  only a URL's host.
- The key is user-config only, and a webhook's headers belong in
  `config.local.json`.

### Answering approvals from the phone

An `approval_pending` notification can be answered from the phone:

- Its link (`croft://attach?…&focus=approval`) opens the session with the
  popup up.
- Its **Approve** and **Deny** buttons are
  `croft://decide?host=…&path=…&token=…&decision=allow|deny` links: ntfy
  action buttons, termux `--button1`/`--button2`, a webhook's `actions`
  array, `CROFT_APPROVE_LINK`/`CROFT_DENY_LINK` for a command.
- `croft open-link` runs `croft decide` for them, over ssh when the host is
  not this machine. That answers the agent without attaching.
- The token is random and belongs to that one edit. It stops working once
  the edit is answered anywhere or its 120 s window passes.
- Links open through `croft install-link-handler`, as for attach links.

## Profiles

A profile is a named set of settings, keybindings and snippets you can switch between (for example "Python" and "Writing"). **Profiles: Switch Profile** in the palette lists them:

* **New Profile from Current Setup** copies the settings, keybindings and snippets now in effect into a new profile and switches to it.
* Choosing a profile (or **Default**) switches to it. Keybindings and snippets apply at once; settings apply the next time croft starts.
* **Use the Active Profile for This Workspace** writes `.croft/profile`, so this folder always opens with that profile, whatever the global choice.

Profiles live in `~/.config/croft/profiles/<name>/`. History, macros and sessions are shared by every profile.


## Accessibility and language

All four settings below are user-config only.

### `screen_reader`

`"screen_reader": true` (or **Accessibility: Toggle Screen Reader Mode**,
also in Settings):

- Stops the caret blinking.
- Keeps the real cursor on the focused text: the editor caret, the shell
  cursor in a terminal, or the status bar when a picker, menu, dialog or the
  Explorer has focus.
- The status bar describes each change in one line: the line the caret
  moved to, the diagnostic under it, the highlighted completion, palette
  entry or file, focus changes and status messages.
- Whatever has focus, it also describes each debugger pause (why, file, line
  and its text) and each finished test run's outcome.
- A dialog that waits for a key is read when it opens: its title, what it
  says, and which key does what. Examples: Unsaved Changes, Discard Changes,
  Replace All, the Settings editor, a one-line prompt.
- Terminal screen readers (VoiceOver, Orca, NVDA over WSL) read it from
  there.

### `screen_reader_command`

`"screen_reader_command": "spd-say"` (or `"say"` on macOS) also speaks each
line through that program, with the line as its last argument.

### `software_cursor_blink`

`"software_cursor_blink": true` makes croft blink the caret itself,
redrawing the screen twice a second.

- By default (`false`) croft sets the terminal's blinking caret and redraws
  nothing while idle, which saves the CPU.
- The blink then follows your terminal's own "blinking cursor" setting, so a
  terminal with that off shows a steady caret.
- Screen reader mode always keeps the caret steady.

### `locale`

`"locale": "de"` picks the UI language.

- Unset, croft follows `LC_ALL`, `LC_MESSAGES` or `LANG`, but only into a
  language whose built-in catalog translates at least 95% of the strings
  `croft locale-template` lists, or one you have a `locales/<lang>.json`
  for.
- So a partial catalog never mixes two languages on screen unasked.
- Menus, palette titles, status messages and the side bar, panel and prompt
  titles are translated where the catalog has an entry.
- The palette matches queries in either language.
- German (`de`) and Spanish (`es`) ship as starter catalogs, so they are
  opt-in: set `"locale"` to use them.

To add a language or fix a translation:

- Run `croft locale-template <lang> --write` and fill in the values it
  leaves empty in `~/.config/croft/locales/<lang>.json`.
- Entries there override the built-in ones.
- Run it again after an upgrade to add new strings: it keeps every value you
  already wrote.
- Don't redirect the plain command onto that file: the shell empties the
  file before croft can read it.
- A key with `{}` is a pattern: `"Saved {}": "Gespeichert: {}"`.

## Terminal colour depth

Themes are written in 24-bit colour. On a terminal that only understands 256
or 16 colours, croft converts every colour to the nearest one the terminal
can show. No stray escape codes or wrong colours.

croft picks the depth on its own:

- 24-bit when `COLORTERM` is `truecolor` or `24bit`.
- 24-bit when `TERM_PROGRAM` names a terminal known to support it (iTerm2,
  WezTerm, Ghostty, VS Code, tmux and others) or `TERM` does (kitty,
  alacritty, foot and others).
- Otherwise 256 colours when `TERM` contains `256color`.
- Else 16.

When the guess is wrong, for example inside an ssh session or `screen` that
drops `COLORTERM`, set it yourself:

* `"color_depth": "truecolor"` (also `"24bit"`), `"256"` or `"16"`.

User-config only; it is read at startup.

### Underline colours

Some underlines are coloured: the active tab's name and some underlines in
the editor.

- A terminal that cannot read underline colours misreads them, and xterm hid
  the rest of the screen (#2661), so croft sends them only to terminals known
  to read them: iTerm2, WezTerm, Ghostty, kitty, Alacritty, foot, VS Code's
  terminal, tmux, croft's own terminal, GNOME Terminal and other VTE
  terminals, and a few others.
- Elsewhere the underline is drawn in the text's colour.
- Over SSH and in a dev container croft carries the answer along; in a
  persistent remote session, which terminals from different machines may
  attach to over its life, each attached terminal gets underline colours only
  if it reads them.
- For a terminal left off the list that does read them, set
  `CROFT_UNDERLINE_COLORS=1` in its environment (`0` turns them off).

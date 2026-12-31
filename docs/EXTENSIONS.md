# Extensions: a small core, features on demand

This is the plan for tenet 8, **one binary for the core; extensions arrive in one
click**.

* The core binary carries only what every session needs.
* Everything else becomes an extension. croft downloads, verifies and installs it
  when someone adds it in the Extensions view.

Three aims, none of which may cost correctness:

1. **A smaller download.** Users who never open a SQLite file or a CodeQL
   database should not carry the code for them.
2. **Faster builds.** A one-line change should not wait for code it does not
   touch, and a release should not take a quarter of an hour.
3. **A faster croft.** Less code in the core means less to load, and an
   extension that is not in use costs nothing.

Each step below is measured against those three before it lands. A step lands
only if the existing tests pass unchanged.

## Where we start

Measured on 2026-10-31 on a 4-core Linux machine at v0.2.99:

| Part | Time | Binary share (63.5 MB) |
|---|---|---|
| Release build, from scratch | 14 min | |
| ... croft's own code, one crate | 11 min 52 s | most of it |
| ... every dependency, mostly in parallel | about 2 min | |
| ... the 25 tree-sitter grammars | 30 s | about 24 MB (compiled archives) |
| ... bundled SQLite | 49 s | about 3 MB |
| Debug build, from scratch | 3 min | |
| Debug rebuild after a one-file change | 14 s | |

What the table shows:

* **Build time is croft's own code.** About 271,000 non-test lines compile as a
  single crate. The release profile (`codegen-units = 1`) optimises that crate
  on one core. Moving dependencies out barely changes the build.
* **Binary size is mostly grammars.** They are over a third of the binary, and
  most files a user opens need only a handful of them.
* **The code is tightly knotted.** Only about 25,000 of the 271,000 lines sit in
  modules that reach nothing else in the crate. The rest form one cycle through
  `app`, `widgets`, `lsp` and `prefs`. So splitting starts with untangling, not
  with moving files.
* **Natural extensions are about 37,000 lines** in their own modules, more with
  their side bars and app wiring: CodeQL, SARIF, the file viewers, the AI seats
  and agent hooks, VS Code import, voice and a few others. Moving them out
  shrinks the core by a sixth to a fifth.
* **Build speed needs both moves:** extensions out **and** the remaining core
  split into crates that compile in parallel.

## What an extension is today

An extension is an `extension.toml` manifest, data only (see
`crates/croft-software-lang/src/ext_manifest.rs`).

* **Some manifests point at a program croft runs:** a language server, a debug
  adapter, an MCP server, a terminal viewer such as csvlens.
* **Others switch on native code already in the binary.** CodeQL is the clearest
  case: adding it from the signed index writes a manifest, and
  `App::is_extension_enabled("codeql")` then shows a side bar that was compiled
  in all along.
* **The bundled ones** (`assets/extensions/`) are baked in and toggled.

## What an extension becomes

**An extension is a manifest plus, optionally, a program built for each
platform.**

* The program runs as its own process, started the first time it is needed.
* It talks to croft over stdin and stdout with JSON messages, the same shape
  croft already speaks to language servers and MCP servers.
* croft draws everything itself, with building blocks it already has.

Why a separate process, rather than loading code into croft:

* **Linux releases are static musl binaries, and a static binary cannot load a
  shared library.** Native plugins would work on macOS and Android and fail on
  Linux, which tenet 4 forbids.
* **Rust has no stable ABI.** A plugin library built against a different croft
  version is undefined behaviour, not an error message.
* **An embedded WebAssembly runtime would add megabytes and minutes of build to
  the core,** the opposite of the goal.
* **A crash or a hang stays in the extension.** croft reports it and carries on.

### Delivery

* **The signed index gains a `payloads` table** for each entry: one file per
  target triple, with its URL, size and sha256. The ed25519 signature
  (`src/mcp/registry_index.rs`) covers it, so the host serving the files stays
  untrusted, as the manifests are today.
* **Adding an extension:**
  * downloads the payload for the running target;
  * checks its sha256 against the signed index;
  * unpacks it under `~/.croft/extensions/<id>/<version>-<hash>/` (beside the
    managed language servers in `~/.croft/servers/`), where the hash is the start
    of the manifest's sha256;
  * only then writes the manifest into the user extensions folder
    (`~/.config/croft/extensions/<id>/`).

  An interrupted or failed download leaves nothing installed. The download code
  already exists for language servers (`Provision::Binary` in
  `src/lsp/install.rs`) and is reused.
* **Remote parity.** `croft remote` installs the payload for the server's own
  target as an offline bundle, so an extension works the same over SSH.
* **Offline machines** install from a bundle: `croft extension install
  <bundle>`.
  * A fresh offline machine has no cached index, so the bundle carries the
    manifest and payload together with `index.json` and its signature.
  * croft verifies the signature against the baked key and the payload against
    the signed sha256, exactly as an online install does.
  * It refuses a bundle that fails either check.
* **Versions.** The manifest's `api_version` names the protocol version the
  program speaks. The index offers only payloads this croft can talk to, as it
  already hides manifests it cannot read.
* **The manifest names the exact payload it runs.** `api_version` is the
  protocol, not the payload's identity, so the manifest also carries:
  * the extension's `version` (the same version the signed index entry lists);
  * the program's path inside the payload.

  Install writes the manifest only after that version is unpacked and the named
  program exists in it. Launch runs only
  `~/.croft/extensions/<id>/<version>-<hash>/<path>` for the installed manifest,
  so replacing the manifest is what switches programs, also between two of the
  same version. A missing or incomplete payload is reported; nothing else is started.
* **Upgrades** unpack the new version beside the old one and replace the
  manifest last. A failed upgrade leaves the old version installed and working.
  The old version's folder is removed once nothing runs from it.
* **Start-up.** No extension starts before the first frame (tenet 1). A program
  starts when its feature is first used: opening a SQLite file, clicking the
  CodeQL icon.

### What exists so far

* **Manifest:** `version` and `[runtime] program` name the program. A manifest
  with a `[runtime]` needs `api_version = 2`.
* **Index:** an entry's `payloads` maps a target triple to `url`, `size` and
  `sha256`. An entry with no payload for this machine is not offered.
* **Install:** `src/ext_payload.rs` in `croft-software-lang` checks and unpacks
  a payload; the manifest is written last. A different manifest under an id
  the user had approved asks for that approval again.
* **Bundles:** `croft extension bundle` and `croft extension install`
  (docs/CLI.md).
* **Running:** `src/ext_host.rs` in `croft-software-lang` starts a program the
  first time it is asked something, and again if it crashed, hung or was
  upgraded. Until it answers again, its row in the Extensions view says why it
  stopped.
* **Updates:** the Extensions view offers a newer version that the index lists,
  and shows downloads and failures on the row. It offers none for a manifest
  that croft did not install.
* **Tables:** a program that names file extensions in `tables` is offered for
  those files in the Explorer's menu and the Command Palette, and croft shows
  what it reads in the grid that CSV files use.
* **Files only an extension reads:** croft reads no SQLite file, no Word or
  OpenDocument text, no workbook and no archive itself. It knows a SQLite file, an
  Excel workbook or an archive by what is in it, whatever its name, and the others
  by their names too. It shows such a file's bytes and asks the extension's
  program, whose tables, text or tree take their place in the same tab. Without
  the extension, croft offers it, once in a session.
* **Editing tables:** a program can say that a table is `editable`. Its cells are
  then edited as a CSV file's are, on any page. Save has the program write
  all of them to a new file, which croft puts in the place of the old one. If the
  file changed on disk meanwhile, croft asks first. Unsaved cells come back
  after a crash, as other unsaved edits do. Undo reaches back to the last save
  or turned page.
* **Documents:** the same for the file extensions in `documents`, which croft
  shows as formatted text with its pictures.
* **Trees:** the same for the file extensions in `trees`: what the file is made
  of, as branches that open and close. A node may hold a file, as an archive's
  members do. Enter opens it in a tab of its own, read-only, and E extracts it to
  a folder.
* **Old versions:** an upgrade deletes the folder of the version it replaced. If
  a croft still runs a program from it, it goes the next time the new version
  starts.
* **Remotes:** `croft remote` sends the extensions croft added here to the
  server as bundles, each once (docs/SETTINGS.md, "Config sync to remotes").
* **Built with each release:** the extensions for SQLite files, archives, Word
  and OpenDocument texts, and spreadsheets, for every target (below).
  Arduino, CUDA, Cake and HiveQL code is colored by one more.
* **Problems:** for the file extensions in `problems`, a program finds what is
  wrong in a file, and croft lists it in PROBLEMS. "Check with" in the Command
  Palette runs it; once the user has allowed it, each save does too.
* **Progress:** a program that takes long says how far it is, and croft shows it
  in the status bar.
* **Colors:** a program colors the code of the languages in `syntax`, outlines it
  and knows its parts for Expand Selection ("Adding a syntax grammar" below).

### Where extensions are built

* Extension programs live in this repository, so they share CI, tests and review
  with the core. Each has a folder in `extensions/` with its manifest. Their
  programs are in `crates/croft-software-formats/examples/`, and the one that
  colors code in `crates/croft-software-lang/examples/`: a program is an
  example of a crate because `cargo install --git` refuses a repository in which
  two packages have binaries.
* `.github/workflows/extensions.yml` builds each one for every target and
  `scripts/pack_extension.py` packs it. The release workflow attaches the archives
  to the GitHub release, with an `extensions.json` that has each one's URL, size
  and sha256. The signed `SHA256SUMS` has the sums of the archives and of that
  file.
* The index build in
  [croft-extensions](https://codeberg.org/vitali87/croft-extensions) signs what
  that file says with the rest of the index. It has to check the signature of
  `SHA256SUMS` first (docs/INSTALL.md has the command), and the sum of
  `extensions.json` in it.

### The protocol

Version 2, which is the manifest's `api_version`. `src/ext_proto.rs` in
`croft-software-core` has it as Rust types, and a `serve` function that is a Rust
program's whole `main`. In any language it is this:

* croft starts the program with no arguments, a small environment (`PATH`,
  `HOME`, `TMPDIR`, the locale and `TZ`) and its own folder as the working
  directory.
* croft writes one JSON-RPC 2.0 request per line to its stdin and reads one
  answer per line from its stdout, one request at a time.
* stderr is for logging. If the program dies, croft shows its last line.
* Closed stdin means croft is done: exit.
* **Every request stands alone,** so nothing has to be remembered between them.
  croft cancels a request by stopping the program and starting it again for the
  next one. It does the same after a minute without an answer.
* One answer is at most 64 MiB, and fills at most two million cells: its rows,
  each as wide as `columns`, counted over every table in it. Tables that do not
  fit may come with a `first` that has no `columns` and `more` true: croft asks
  for such a table's first page when the reader comes to it.

| Request | Params | Result |
|---|---|---|
| `initialize` | `protocol`, `croft` (its version) | `protocol` |
| `tables/open` | `path` | `page_rows`, `tables`: each `name`, `first` (a page), and optionally `label`, `error`, `editable` (whether its cells can be edited), `starts` and `size` (below) |
| `tables/page` | `path`, `table`, `page` (from 0) | a page: `columns`, `rows`, `more`, and optionally `stored` (below) |
| `tables/last_page` | `path`, `table` | `page` |
| `tables/save` | `path`, `cells`: each `table`, `row` (from 0, over the whole table), `column` (from 0) and `value`; `to`, `confirmed` | `{}`, once the file with those cells changed is written to `to`; or only `confirm` (below) |
| `documents/open` | `path`, and usually `pictures` | `markdown`, at most 4 MiB |
| `trees/open` | `path` | `nodes`, each before what is under it: `id`, `label`, `depth` (0 at the top), and optionally `detail` (a few words, such as a size) and `file` |
| `trees/save` | `path`, `node` (an `id`), `to` | `{}`, once what that node holds is written to `to` |
| `problems/check` | `path` | `problems`, all of the file's: each `line` (from 1), `message`, and optionally `column` (from 1, in characters) and `severity` (`error`, `warning` or `info`) |
| `syntax/highlight` | `language` (a `[[grammars]]` id), `text`, and in a long text `within`: `[start, end]`, the bytes in view | `spans`, in order and none over another: each `[start, end, name]`, in bytes of the text |
| `syntax/outline` | `language`, `text` | `symbols`, each before those it holds: `name`, `kind`, `at` (`[start, end]`, the bytes of its name), `range` (the bytes of all of it) and `depth` (how many symbols it is in) |
| `syntax/selection_ranges` | `language`, `text`, `selections`: each `[start, end]`, in bytes, the same number twice for a caret | `ranges`: for each selection the parts of the code that hold it and more, each `[start, end]`, the smallest first |

croft asks `trees/save` only for a node with `file` set to true. `to` is a new
file in a folder of croft's own; croft moves it to where the reader wants it,
named after the last part of the `label`. A tree has at most 200,000 nodes.

`pictures` is an empty folder of croft's own. A program writes the document's
pictures there and names them in the Markdown by their file names:
`![the logo](logo.png)`. croft shows PNG, JPEG, GIF, WebP and BMP files, each up
to 25 MB, and deletes the folder when it is done with it.

While it works on a request, a program may send `progress`, a message without an
`id`: `message` (a few words) and optionally `percent` (0 to 100). A program that
says nothing for 60 seconds is stopped; one that reports progress has up to 30
minutes.

croft asks `tables/save` only for a table with `editable` set to true. The program
leaves the file at `path` as it is and writes a whole new one to `to`, in a folder
of croft's own; croft gives it the old one's permissions and its place. When the
user should know something first, such as that a formula will be lost, the program
writes nothing and answers with `confirm`, a sentence. croft shows it, and if the
user saves the same cells again, asks with `confirmed` set to true.

A page's `stored` has what the file holds for the cells it shows otherwise: each
`[row, column, value]`, counted from 0 on that page, such as `[0, 1, "0.21"]` for a
cell that shows `21%`. Editing the cell starts from that value.

`starts` is `[row, column]`, from 0: where in the file a table's first header cell
is. Without it croft does not know, and keeps back the unsaved cells that an older
croft counted from the file's first cell. `size` is `[rows, columns]`, over all of
a table's pages: when a table has shrunk, croft keeps back the unsaved cells beyond
it instead of having them saved. A `first` page with no
`columns` and `more` set to true is one not read yet: croft asks for it with
`tables/page` when the reader comes to that table.

A cell is a string, or `null` for a missing value. An `error` answer's `message`
is shown to the reader.

Croft draws file viewers using the editor's themes, shortcuts and accessibility
settings (tenets 5 and 6). Extension authors can also offer a webview and
provide their own layout and keyboard controls.

### Extension webviews

A webview is an optional HTML, CSS and JavaScript panel in an editor split.
Install [TGK with Ladybird](KEYBINDINGS.md#interactive-previews) alongside Croft.
Choose **Extensions: Open Webview**, then select a panel. Croft shows the
executable path and permissions before the first request in each tab.
Cancelling starts nothing. Only approve extensions and content you trust.
The program runs with your user permissions and the page can access the
network. On SSH both run on the session host.

Declare each panel in the program's manifest. The ID must be unique within
the extension, up to 64 ASCII letters, digits, dots, underscores or hyphens.
Give it a single-line title up to 80 characters.

```toml
[runtime]
program = "bin/build_monitor"

[[runtime.webviews]]
id = "history"
title = "Build history"
messages = true
```

The usual version 2 handshake precedes any requests. The examples below show
the JSON-RPC method, parameters and result. The instance is opaque. Each tab
gets a fresh one and F5 requests a new document with a new instance.

| Method | Example params | Example result |
|---|---|---|
| `webviews/open` | `{"panel":"history","instance":"a1"}` | `{"html":"<h1>Builds</h1>"}` |
| `webviews/message` | `{"panel":"history","instance":"a1","body":818}` | `{"body":{"seconds":[102,42,9]}}` |

Return up to 4 MiB of nonblank HTML. Inline styles and scripts can live
in this document. A panel receives no editor path, selection or buffer.
By default the page has no messaging API. With `messages = true`,
`await window.croft.postMessage(value)` sends one JSON value to the
extension and resolves to its reply body. Handle rejections from the host,
timeouts and program errors. Each direction allows 8 KiB of encoded JSON.
At most eight calls can be pending per page, served in order.

Validate input in the program, including the panel ID. Keep operations
narrow and treat scripts imported by the page as equally able to send
messages. Croft supplies no JavaScript API for reading files, starting
processes or calling other extensions. Fragment links such as `#history`
keep messaging active. Navigating to a different document ends the panel.
Closing the tab cancels pending work. Disabling the extension stops its
panels. Opening a panel grants no permission to run its other commands.

#### Try the sample

The [Build Monitor example](../crates/croft-software-formats/examples/build_monitor)
shows how the Rust `FileSource` methods `open_webview` and `webview_message`
serve an interactive view. Its sample data is local and needs no web server.
Run these commands from the repository root to install a development copy
in an unused extension directory.

```sh
cargo build -p croft-software-formats --example build_monitor
sample=crates/croft-software-formats/examples/build_monitor
config="${XDG_CONFIG_HOME:-$HOME/.config}/croft/extensions/build-monitor"
mkdir -p "$config"
cp "$sample/extension.toml" "$config/"
hash=$(shasum -a 256 "$config/extension.toml" | cut -c1-16)
dest="$HOME/.croft/extensions/build-monitor/0.1.0-$hash/bin"
mkdir -p "$dest"
cp target/debug/examples/build_monitor "$dest/"
```

Open **Extensions: Open Webview**, select **Build history** and review
the prompt. Select **#819** or **#820**. The page sends the run number to
Rust and redraws the duration and stage bars using the reply. To remove
the example, close the tab and remove the sample's manifest and binary.

### Try a program of your own

`crates/croft-software-formats/examples/sqlite_tables/` is a complete program
that shows SQLite files. To run it from a checkout as an extension for
`.gpkg` files:

```sh
cargo build --release -p croft-software-formats --example sqlite_tables
manifest=~/.config/croft/extensions/sqlite-tables/extension.toml
mkdir -p "$(dirname "$manifest")"
cat > "$manifest" <<'END'
id = "sqlite-tables"
name = "SQLite tables"
version = "0.1.0"
api_version = 2

[runtime]
program = "bin/sqlite_tables"
tables = ["gpkg"]
END
hash=$(shasum -a 256 "$manifest" | cut -c1-16)
to=~/.croft/extensions/sqlite-tables/0.1.0-$hash/bin
mkdir -p "$to"
cp target/release/examples/sqlite_tables "$to/"
```

Restart croft, right-click a `.gpkg` file in the Explorer and choose **Open with
SQLite tables**. croft asks once before it runs the program, and does not ask
again when you copy a new build over it: only a program that croft unpacked is
recorded by its archive.
The program's folder is named for the manifest's hash, so after editing the
manifest, run the last four lines again.

## Grammars

Grammars move out last among the size wins, because highlighting sits on the
typing path. The plan:

* **Keep a small core set built in,** chosen by how often each language's files
  are opened, so most sessions never fetch one.
* **Serve the rest from a syntax extension:** a process that holds the parse
  tree, takes edits as they happen, and returns highlight spans for the visible
  lines, plus the outline and folding ranges. Same grammars, same queries, so
  the colours do not change.
* **Measure keystroke-to-paint latency before and after.** The move lands only
  if typing in an extension-highlighted file stays inside the frame budget.

`scripts/measure_typing.py` does that measurement in the real croft. It types a
word in a C++ file and times its last letter, which makes the word a keyword:
first until the letter shows, then until the word has its new color. On a Linux
machine with 4 cores, in milliseconds (median, and what 95% stay within):

| Lines | Colored by | Letter shown | Word colored |
|---|---|---|---|
| 200 | croft | 3.8, 4.4 | 3.8, 4.4 |
| 200 | an extension | 4.9, 5.3 | 4.9, 5.3 |
| 2,000 | croft | 2.1, 10.5 | 20.4, 26.9 |
| 2,000 | an extension | 1.9, 2.4 | 19.6, 23.3 |
| 20,000 | croft | 4.8, 5.6 | 94.4, 125.3 |
| 20,000 | an extension | 4.9, 5.9 | 97.4, 146.9 |

A frame at 60 Hz is 16.7 ms, so the letter shows in time either way. The color
takes about as long from an extension as from croft itself. Both were built for
release, without the profile-guided steps of a published version.

Largest grammar sources today: C# (29 MB of C), SQL and C++ (17 MB each), Ruby
(15 MB), Bash (10 MB), TypeScript (9 MB), Rust (7 MB).

### Adding a syntax grammar

Put an `extension.toml` under `~/.config/croft/extensions/<id>/`. Reload the
extension or restart Croft, then open a matching file. A grammar contributes
a language ID, a status bar label, file extensions, optional filename patterns
and token rules. The first line and block delimiters also drive the comment
commands.

```toml
id = "lang-gleam"
name = "Gleam"
api_version = 1

[[grammars]]
id = "gleam"
name = "Gleam"
extensions = ["gleam"]
filenames = ["Gleamfile"]
line_comments = ["//"]
keywords = ["pub", "fn", "let", "case", "type"]
types = ["Int", "String", "Float"]
constants = ["True", "False"]
```

For a dialect of a bundled language, reuse its parser and supply a
Tree-sitter highlight query. A manifest may contain multiple grammar blocks.

```toml
[[grammars]]
id = "invoice"
name = "Invoice"
extensions = ["invoice"]
parser = "json"
highlights = "colors.scm"
```

Save `(number) @keyword` in `colors.scm` beside the manifest. Numbers in an
`.invoice` file now use the theme’s keyword colour. Query files must stay
inside the extension directory, including through symlinks. When a query
is missing or invalid, Croft can use token rules in the same block.

A program (above) can color a language instead: name the grammar in the
manifest's `syntax`, and answer `syntax/highlight`.

```toml
[runtime]
program = "bin/colors"
syntax = ["gleam"]
```

* croft asks once **Color code with** the extension's name was chosen and
  allowed, from the Command Palette or the Explorer's menu. From then on it
  does so for every file of the language.
* A span's name is a Tree-sitter capture such as `keyword`, `string`, `comment`,
  `type`, `function` or `number`. The theme has the colors.
* From 4,000 lines or 256 KB on, croft asks about the part in view, and again as
  the reader scrolls. An answer may leave out what lies outside `within`, except
  strings and comments: croft matches brackets with those.
* croft asks again after each edit, with the whole text. It does so off the
  keyboard's path: typing never waits longer than for a built-in language, 8 ms.
* For OUTLINE and the breadcrumbs croft asks `syntax/outline`, also after each
  edit. A `kind` is `function`, `method`, `constructor`, `class`, `struct`,
  `interface`, `enum`, `enum_member`, `field`, `property`, `variable`, `constant`,
  `key`, `module` or `namespace`.
* For **Expand Selection** it asks `syntax/selection_ranges`. A language server, if
  there is one for the language, is asked first in both cases.
* A program may answer these two with an error. The outline is then empty, and
  Expand Selection selects the line and then the whole text.
* The rules in the grammar's block color the code until the program is allowed,
  for files over 1 MB, and after the program crashed or took over 5 seconds.
  Choosing **Color code with** again starts it afresh.

`crates/croft-software-lang/examples/syntax_colors.rs` is such a program. It
keeps the parse tree of the last text, so an edit costs it a small part of the
first reading.

The rules and queries of a grammar are data only. They work on static Linux
builds and do not load native libraries. The token grammars provide highlighting, comments
and string boundaries. Structural parser features require a compatible
bundled parser.

## Splitting the core

* The core becomes a Cargo workspace of crates by area, compiled in parallel.
* Thin LTO stays on, so code is still inlined across crates and croft runs no
  slower.
* `cargo install croft-software` builds from crates.io, so every library crate
  the binary depends on has to be published there too.
* `cargo publish --workspace` publishes them in order. Each new crate name needs
  one first publish by the owner before crates.io Trusted Publishing can be set
  up for it.
* Extension programs are not dependencies of the binary and are never published
  to crates.io.

## Phases

Each phase is a series of small pull requests. Each reports the binary size,
release build time, time to first frame and keystroke latency before and after.

### Phase 1: Untangle

Break the cycles that keep modules from standing alone, with no change in
behaviour. A module that reaches into `app` or `widgets` for one helper gets
that helper moved down to where both can reach it.

### Phase 2: Workspace

Turn the repository into a workspace and move the first library crates out,
leaves first. Needs the crates.io setup above.

### Phase 3: Extension host

* The protocol.
* Payload download and verification.
* The index's `payloads` table (a change in croft-extensions too).
* Install from a file, and remote install.
* Extensions view states for downloads, updates, failures and crashes.

### Phase 4: File viewers out

SQLite, the Word and OpenDocument texts, workbooks and archives are out; CSV and
TSV files stay. So do log colouring, whose libraries croft uses anyway, and
notebooks, which use no library of their own: taking them out would make croft
no smaller.

### Phase 5: Grammars out

Programs can color, outline and select code, behind the latency check above, but
no built-in grammar has left. Their tables are compressed (see
`croft-software-ts-pack`), so C#, Ruby and SQL together take up about 0.7 MB of
croft, less than the download of a program would be worth.

### Phase 6: Features with their own screens out

* CodeQL and SARIF.
* The AI seats (the MCP collab agent and the `croft pair` navigator) and agent
  edit approvals.
* VS Code import, voice, `croft web`, and the rest that most sessions never
  open.

In croft 0.2.354, a program of 51.5 MB on Linux, the code of CodeQL and SARIF is
2.2 MB, that of the AI seats 0.75 MB, and the rest of the list 0.4 MB.

Shared sessions and `--solo` viewports are not on this list. They are how
`croft attach` works (see COLLABORATION.md), so they stay with the session host
in the core, and the AI seats keep joining them as guests.

## What stays in the core

* The editor, the terminal, the Explorer, Search, Source Control.
* The LSP and DAP clients, tasks, the Testing view's runner host.
* Settings and themes.
* `croft remote`, and `croft attach` with its shared sessions and `--solo`
  viewports.
* The extension host itself.

## Open questions

* **Where payloads are hosted.** GitHub release assets or croft's own domain;
  either works, since the signed hash, not the host, is what is trusted.
* **Crates.io.** Publishing a library crate per area, or a smaller number of
  larger ones to keep the one-time setup short.

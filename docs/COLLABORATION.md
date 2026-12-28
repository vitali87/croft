# Collaboration: persistent sessions, live co-editing, and the AI seat

User guide for `croft attach`, `--solo` viewports, the MCP collab agent, and the
resident navigator. For the design and internals behind all of this, see
[MULTIPLAYER.md](MULTIPLAYER.md).

## Persistent sessions (`croft attach`)

```bash
croft attach                     # open the current folder as a persistent session
croft attach ~/projects          # ...for a specific folder
croft ls                         # list running persistent sessions
```

* `croft attach` runs the session under croft's built-in session host.
* Its terminals, language servers, debugger, and open files keep running after
  you close the window (or lose the SSH connection).
* **Detach:** close the window.
* **Reattach:** run `croft attach` again in the same folder; you are back where
  you left off.
* This is the persistence `croft remote` gives you over SSH, available locally
  with no external dependency.
* Sessions started by an older croft under dtach keep reattaching through dtach
  until they end.

### Navigator memory

`croft pair` keeps the navigator's conversation between runs, per workspace and seat name. A
`local` model gets its last three exchanges back (stored under croft's state directory, in
`pair/`); older ones are dropped because each carried a now-stale copy of the buffer. The `claude`
provider resumes its own session, so the CLI's usual context management applies. Set
`CROFT_PAIR_HISTORY=fresh` to discard it and start over, or `CROFT_PAIR_HISTORY=off` to disable it.

Local conversations are kept separately for each server. Older conversations have no
server address and may contain source code. To import one, start Croft in that workspace
with `CROFT_PAIR_HISTORY_FROM` set to the original server's base URL, including any path.
Use the same seat name and server as before the upgrade. Remove the variable after the
first launch. An existing conversation for that server always takes precedence.

## Shared sessions

Several people (or several of your own windows) can `croft attach` the same
folder and share the session live.

* **Write control:** the first attacher holds it. Later attachers join as
  read-only observers. A **View only** banner appears on their own screen,
  and the host tells them when it blocks input.
* **Request control** with `Ctrl+K A` or `Cmd+K A` while viewing. A browser
  also has a **Request control** button. The holder can grant or deny the
  request. Deny is selected initially. If nobody holds control, requesting
  it fills the vacancy. To leave without taking control, use `Ctrl+K Shift+Q`
  while viewing, or **Detach** in the browser.
* **Window size:** everyone's window is sized to the smallest participant.
* **Badge:** the status bar shows "N attached" whenever someone else is on.
* **Session: Participants** (`Cmd+K A`) lists everyone, so you can grant or
  revoke write control or disconnect a participant.
* **Session: Detach** (`Cmd+K Shift+Q`) leaves the session without ending it,
  from any client, read-only ones included.
* **Carets:** when several people hold control and take turns typing, each keeps
  their own caret. croft parks the previous typist's cursor, restores the new
  typist's, and shows everyone else's position as a colored ghost caret in the
  editor.

## Independent viewports (`--solo`)

```bash
croft attach --solo ~/projects            # locally
croft remote <host> <path> --solo         # over SSH
```

`--solo` opens an independent viewport on the same workspace: your own croft
process, scrolling and navigating freely.

* **Edits replicate live:** edits to shared files replicate between participants
  and always converge (a CRDT under the hood, no central server).
* **Peers' cursors** appear as colored ghost carets wearing their owner's name
  while they move (VS Code Live Share style).
* **One writer to disk:** the session owner, so saves, history, and the file
  watcher see one author.
* **Undo is your own:** Ctrl+Z takes back your last change and keeps what your
  partners typed since. They see your undo as an ordinary edit.
* **Except a navigator's edit:** it undoes in one step, so you can reject it.

## An AI seat via MCP

Register croft's collab agent as an MCP server, for example with Claude Code:

```sh
claude mcp add croft-collab -- croft collab-agent --workspace /abs/path/to/project
```

* **The seat needs croft to host the workspace as a session:** open it with
  `croft attach /abs/path/to/project`.
* A plain `croft` window does not serve agents, and `collab_open` says so rather
  than waiting on it.
* The agent joins the running session as a guest with `collab_open` /
  `collab_read` / `collab_replace` / `collab_caret` / `collab_status` tools.
* Its edits stream into your editor live.
* Its caret shows up named (default `claude`, `--name` overrides).
* It can never write your disk — the session owner persists what lands.
* Croft ships no LLM; any MCP-speaking agent can drive the seat.

## Agents: edit approvals through croft

Claude Code can hold every Edit, Write and MultiEdit until croft answers:

```sh
croft hook install            # this project: ./.claude/settings.json
croft hook install --global   # every project: ~/.claude/settings.json
croft hook install --uninstall
```

### Installing and uninstalling the hook

* `install` prints the settings diff, then adds one `PreToolUse` entry that runs
  `croft hook claude-code`. Nothing else in the file changes.
* `--uninstall` takes out that entry and nothing else.
* If the file is still exactly what `install` wrote, uninstalling puts back the
  original bytes, and deletes the file if `install` created it.

### How the hook asks croft

For each edit, the hook:

1. finds the croft whose workspace encloses Claude Code's working directory
   (socket `<hash>.hook.sock` beside the session sockets);
2. sends croft the tool name and input as one JSON line;
3. waits up to 120 s for `{"decision": "allow" | "deny" | "ask", "reason": ...}`.

- **No croft open:** the hook prints nothing and exits at once. Claude Code's
  own permission prompt decides, so a closed editor never stalls an agent and
  never approves an edit nobody saw.
- **No answer in time, or an unreadable one:** the hook answers `ask` and
  Claude Code's prompt takes over.

The request carries no Claude-specific fields, so another agent with a hook
system needs only a settings writer and its own reply shape.

### The approval popup

* Each proposal opens a popup over everything else.
* The title reads `claude-code wants to edit src/foo.rs`.
* The body is the change as a unified diff against the file on disk.
* More than one proposal queues in arrival order, and the title counts the ones
  waiting (`· 2 pending`).

### Diagnostics before you approve

When the file's language has a server, croft sends it the proposed text as the
file's content while the popup is up, so problems the edit introduces show
before you approve.

* A line above the diff says what the servers found: still checking, nothing,
  or how many errors and warnings with the first one.
* A proposed row a problem names carries it at its end.
* Those diagnostics belong to the proposal. The editor and PROBLEMS keep the
  buffer's own.
* When the proposal is answered or leaves, the server gets the file back: an
  open tab's text is sent again, and a file no tab holds is closed.
* Edits to that tab meanwhile are sent once the check ends.

### Popup keys

| Key | Does |
|---|---|
| `Enter` | approve |
| `Esc` | deny |
| `r` | deny with a reason: type it, `Enter` sends it to the agent, `Esc` goes back |
| `e` | edit, then approve: the proposed file opens as a scratch tab; saving it approves your version, closing it unsaved returns to the popup |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | scroll the diff |

* **400 ms key guard:** for its first 400 ms the popup ignores keys, so an
  `Enter` meant for the pane you were typing in cannot approve an edit you have
  not seen.
* **croft writes nothing:** approving only answers the agent, which then makes
  the edit itself.
* **Edited approvals** go back as Claude Code's `updatedInput`, in the shape the
  tool already takes:
  * a `Write` carries your text as its content;
  * an `Edit` becomes one replacement of the file's current text with yours;
  * an `Edit` of an empty file cannot carry an edited version, so `e` refuses
    it.

### When the file has unsaved edits in croft

An agent's proposal is computed from the file on disk, so it knows nothing of
your unsaved edits. Approving it as proposed would put the agent's write under
them.

* For such a file the popup says so.
* `Enter` or `e` opens a three-way merge instead: the disk text both started
  from, your edits as Current, and the agent's as Incoming.
* Changes only one side made are applied automatically.
* Saving approves the result once no conflict is left. Your tab takes the same
  text, one Undo away from your edits.
* Approve-all (`a`) never auto-approves such a file.

### Edits croft cannot show

* If an edit can't be worked out against the file on disk (its text is missing,
  or ambiguous without `replace_all`), croft answers `ask` without showing the
  popup.
* A proposal still waiting when the hook's 120 s run out leaves the queue.

## The resident navigator

A driver/navigator pair-programming seat that croft itself hosts, with no second
terminal to babysit:

```sh
croft pair --workspace /abs/path/to/project --model claude-haiku-4-5-20251001 --name navigator
```

* The command records the activation and exits.
* The running croft (or the next one you start there) seats the pilot within a
  second and wears a `◆ navigator seated` badge.
* While seated it keeps its own orange caret in the file: parked wherever you
  last engaged it, at every comment it leaves, and riding its edits as they
  stream.

Inside the editor:

- **Ask it** about a line or a selection:
  - right-click the gutter ("Ask Navigator");
  - right-click a selection ("Ask Navigator About Selection");
  - or press `Cmd+K Q`.
  - With a selection, only the selected lines (numbered by their real file rows)
    go to the model, not the whole file: handy for local models and big files.
    Set `CROFT_PAIR_CONTEXT=buffer` to send the whole buffer as before.
  - A selection in a file OUTSIDE the workspace (a system header, a dependency)
    can be asked about too: it goes out read-only, the model answers in plain
    prose, and the answer appears in the OUTPUT panel (there is no buffer to pin
    a comment box to).
  - From the CAPTURES panel, `n` on a captured line asks about that line with
    the pane rows around it.
  - From the PROBLEMS panel, right-click a diagnostic → **Fix with Navigator**
    (also the last row of the `Cmd+.` Quick Fix picker). It sends the diagnostic
    with the server's quick fixes as hints. The row wears a spinner until the
    turn ends, and `Cmd+K X` cancels and reverts.
  - Its edits stream into the buffer **token by token**, the way a human types,
    with a named caret riding the stream.
- **Yield it the turn** with `Cmd+K Y`: it reviews the active file
  *comment-only*.
  - Everything it says appears as **comment boxes** in the file: unnumbered
    blocks between the lines they belong to (never part of the buffer, never
    saved).
  - Each box carries a reply field and an **Ignore** button. Type back and press
    `Enter` to continue the conversation in place, or dismiss it and keep
    working.
  - A reply is your turn: ask for the change a box proposes ("correct this") and
    the edit streams in, exactly as for `Cmd+K Q`.
  - `F4` hops to the next box, `Shift+F4` ignores one.
  - Any edit it attempts on a yielded turn is discarded by the host, not just
    discouraged.
- **Cancel a stream mid-run**: click the orange `■` stop button in the gutter or
  press `Cmd+K X`. The streamed text is reverted and the conversation stays
  alive for your next instruction.
- **It re-engages on its own**: once it has seen a file, finishing a new
  function, struct, or markdown section and pausing hands it another
  comment-only look — a pair partner glancing over, never able to edit
  uninvited. Turn it off with "Navigator: Toggle Proactive Comments".

Safety and switching off:

* The model's toolbox is read-only (`Read`/`Grep`/`Glob` plus a read-only collab
  seat).
* The only way it can change a buffer is the visible, cancellable stream.
* `croft pair --off` (or the "Navigator: Activate or Deactivate" palette entry)
  unseats it.

### Local models

The navigator is not claude-only. Point it at any local Anthropic-compatible
endpoint — Ollama, LM Studio, llama.cpp, vLLM — and your own open-weight model
takes the seat: same fences, same streaming, same cancel.

```sh
croft pair --provider local --model qwen3-coder:30b          # Ollama on localhost:11434
croft pair --base-url http://box:8080 --model qwen3-coder:30b # any compatible server (implies ollama)
```

A server that only speaks the OpenAI wire (FastFlowLM, which runs models on AMD NPUs, and others)
needs nothing extra: when `/v1/messages` answers a plain 404 ("Not Found", no model named in the
body), croft retries the turn on `/v1/chat/completions` and remembers that for the session.
`CROFT_PAIR_API=openai` (or `anthropic`) pins the wire and skips the probe. Reasoning models'
`reasoning_content` is ignored; only the answer is fenced.

**OpenCode gateway.** `https://opencode.ai/inference/go` (with or without `/v1`; a base that already has a version, like Gemini's `.../v1beta/openai`, is used as given) needs
`ANTHROPIC_AUTH_TOKEN` (the only thing that stays in the environment) and `--api openai`. The gateway also demands an `x-opencode-session` header
(without it: `MissingSessionID`); croft sends one opaque id per run to `opencode.ai` hosts only.
Reasoning models spend the reply budget on hidden thinking; when a turn ends with "reply truncated", raise the
cap with `--max-tokens` (default 8192, range 256-200000). `--api` and `--max-tokens` are saved in the workspace's
`pair.json` (`~/.local/state/croft/pair/`); `CROFT_PAIR_API` / `CROFT_PAIR_MAX_TOKENS` override them for one run.

**Model list.** The endpoint's own `GET /v1/models` is used two ways. The palette command **Navigator: Choose Model**
lists the chat models it offers (context and output limits, `free`, and a warning when the provider trains on your
requests) and reseats the navigator on the one you pick. And each turn reads the chosen model's entry: when the list
names the model's wire and base URL (OpenCode does) croft uses them, and without an explicit `--max-tokens` it asks for
the model's own output room (up to 65536) so reasoning does not eat the reply. A model on a wire croft does not speak
(`responses`, `interactions`) is refused with a clear message. A plain OpenAI-style list (ids only) changes nothing.
`CROFT_PAIR_MODELS=off` skips the lookup.

**Servers list.** Write the servers once in `providers.toml` in croft's config directory (`~/.config/croft/` unless
`XDG_CONFIG_HOME` says otherwise):

```toml
[fastflow]
base_url = "http://127.0.0.1:52625/v1"
timeout = 3600

[opencode]
base_url = "https://opencode.ai/inference/go/v1"
key_env = "OPENCODE_API_KEY"   # the NAME of the variable that holds the key, never the key
max_tokens = 16384
```

Each entry may also set `api` (`openai` or `anthropic`), `reasoning`, `timeout` and `context`. `croft pair --endpoint
opencode --model glm-5.3-flash` seats the navigator on that server with its settings; flags given alongside win.
**Navigator: Choose Model** then lists every server's models in one picker, each row led by its server's name, and
choosing one moves the seat to that server's address and limits. With the file present, `croft pair` is not needed first: the pick creates and enables the seat, and **Navigator: Toggle**
opens the picker instead of seating the claude CLI. A server's `key_env` key goes only to that server (by
scheme, host and port); a server without one falls back to `ANTHROPIC_AUTH_TOKEN`. Without the file nothing changes.

**Timeouts.** A turn has one total ceiling, ten minutes by default, plus a fixed five-second connect timeout (the model
list lookup uses 5 s to connect and 10 s overall). `croft pair --timeout <seconds>` (or `CROFT_PAIR_TIMEOUT`, recorded
with the workspace) changes the ceiling: raise it for a slow local model, lower it for a cloud endpoint so a dead
connection is given up on sooner. There is no separate idle or first-token timeout yet.

**Reasoning.** `croft pair --reasoning low|high|...` (or `CROFT_PAIR_REASONING`) sends `reasoning_effort` on the OpenAI
wire and `output_config.effort` on the Anthropic wire (a server that rejects that field needs it left unset); `low` answers faster and leaves more of the reply cap for the answer. It is recorded with the workspace.

**Wires and sampling.** Each wire gets its own request, built in one place: the OpenAI wire (`/v1/chat/completions`)
carries the system prompt as the first message and never a top-level `system`; the Anthropic wire (`/v1/messages`)
carries it top-level with only user/assistant messages, `max_tokens`, and `anthropic-version` as a header. A route-level
404 on `/v1/messages` rebuilds the whole request for the OpenAI wire (pin it with `api = "openai"` / `--api openai` to
skip the probe). Sampler settings are sent only when set — in an entry of `providers.toml`, as a flag, or as
`CROFT_PAIR_<NAME>` — and each wire receives only what it supports:

| setting | flag / env suffix | OpenAI wire | Anthropic wire |
|---|---|---|---|
| `temperature` | `--temperature` / `TEMPERATURE` | yes | yes (capped at 1) |
| `top_p` | `--top-p` / `TOP_P` | yes | yes |
| `top_k` | `--top-k` / `TOP_K` | only when set (non-standard) | yes |
| `seed` | `--seed` / `SEED` | yes, best effort | no |
| `presence_penalty`, `frequency_penalty` | `--presence-penalty`, `--frequency-penalty` | yes | no |

Nothing is sent by default, so a server keeps its own defaults; `temperature = 0` in a server's entry makes its turns
as repeatable as the server allows (a seed is best effort, not a guarantee).

**Raw replies.** `CROFT_PAIR_LOG=/path/to/file` appends every local-model reply, exactly as streamed and before
the fence parser sees it, preceded by the request's last user message (question plus buffer), with the endpoint
and the turn's outcome; the system prompt is written once per run. Use it to see how a model deviates from the
`<<<NOTE>>>` / `<<<EDIT>>>` protocol.

**Context window.** A local model has a fixed window (whatever the server was started with) and
croft cannot read it from every server, so declare it: `croft pair --provider local --model <m>
--context 131072` (kept in the pair record; later `croft pair` runs inherit it). croft then keeps
the conversation inside it: it estimates tokens pessimistically (about 3 bytes per token), drops the
oldest exchanges first (whole, newest turn kept), reports the trim and a "context is N% full" warning
at 80% in the OUTPUT panel, and refuses a single turn that cannot fit even alone, telling you to ask
about a smaller selection or raise the
limit. Room for the answer (up to 8192 tokens, a quarter of a small window) is always kept free.

* Local turns go straight to `/v1/messages` with a minimal payload. The claude
  CLI's ~213 KB tool-schema prefill is exactly what local servers choke on.
* The badge names who is typing: `◆ local (qwen3-coder:30b) seated`.

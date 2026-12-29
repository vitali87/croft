# croft on Linux

Setup notes for running croft on Linux, locally and as the remote target of `croft remote <host>`. For what croft does and the full keyboard surface, see the [README](../README.md) and [KEYBINDINGS.md](KEYBINDINGS.md).

Linux is a first-class target: a session on a Linux box over SSH behaves exactly like a local Mac one. There is no second-class remote mode. The Linux-specific parts are getting croft onto the box and the keyboard modifier.

In [croft's own window](APP.md) every shortcut reaches croft, icons and pictures included, so the terminal notes below don't apply.

## The command modifier

croft follows VS Code's Linux convention: the command modifier is `Ctrl`.

* A `Cmd` chord from the [keybindings reference](KEYBINDINGS.md) works as the same chord with `Ctrl` (`Ctrl`+`P` for Quick Open, `Ctrl`+`F` for Find). Some terminals — notably **Ghostty**, **kitty**, and **WezTerm** — bind several `Ctrl+Shift` chords by default (like `Ctrl+Shift+P` and `Ctrl+Shift+E`); in those, either press `Super+Shift+<key>` (zero setup) or forward them (see [below](#super-and-the-kitty-keyboard-protocol)).
* The Command Palette, the Keyboard Shortcuts view, the right-click menus and the Customize Layout popup spell chords that way (`Ctrl+/`, not `Cmd+/` or `⌘/`), and use `Super` for the few chords below with no `Ctrl` form.

The `Cmd+K` chords follow suit: `Ctrl`+`K` is the leader (`Ctrl`+`K` `B` opens Testing, `Ctrl`+`K` `Ctrl`+`S` the Keyboard Shortcuts editor). Two places keep `Ctrl`+`K` for themselves:

* the terminal pane, where it goes to the shell (readline's kill-line), and
* the editor while vim mode is on, where it kills to the end of the line.

Outside vim mode, the editor's kill-to-end-of-line is the Command Palette's "Kill to End of Line". To give the key back to it, bind `ctrl+k` to `kill_to_end_of_line` in `keybindings.json`.

A few chords have no `Ctrl` form, or one a legacy terminal cannot send, because in a terminal that key is taken or indistinguishable from another:

| Chord | Why not `Ctrl` | Without `Super` |
|-------|----------------|-----------------|
| `Cmd`+`\` split editor | `Ctrl`+`\` is the shell's quit signal | Command Palette "View: Split Editor" |
| `Cmd`+`Shift`+`\` / `Cmd`+`Opt`+`\` go to / select to bracket | a legacy terminal cannot send `Shift` or `Alt` with `Ctrl`+`\` | Command Palette "Go to Bracket" / "Select to Bracket" |
| `Cmd`+`Opt`+`←` / `→` focus the left / right editor group | `Ctrl`+`Alt`+arrows switch desktop workspaces | Command Palette "View: Focus Left Editor Group" / "View: Focus Right Editor Group" |
| `Cmd`+`]` / `Cmd`+`[` next / previous terminal | `Ctrl`+`[` is `Esc` | Command Palette "Terminal: Focus Next Terminal" / "Terminal: Focus Previous Terminal" |
| `Cmd`+`Shift`+`T` focus the terminal | `Ctrl`+`Shift`+`T` opens another terminal | `Ctrl`+`J` shows and focuses a hidden terminal (on a showing one it hides it: press it twice) |
| `Cmd`+`C` / `Cmd`+`W` copy the selection / close the active terminal, in the terminal pane | `Ctrl`+`C` and `Ctrl`+`W` go to the shell (interrupt, delete a word) | the pane's right-click menu: Copy / Kill Terminal; or the Settings toggle Terminal: Copy on Selection, and the pane's `-` button. `Ctrl`+`Shift`+`C` / `Ctrl`+`Shift`+`W` where the host terminal passes them on (below) |
| `Cmd`+`T` split terminal | `Ctrl`+`T` opens workspace symbols in the editor and goes to the shell in a terminal | the pane's right-click menu: Split Terminal; the pane's `+` button; or Command Palette "Terminal: Create New Terminal". `Ctrl`+`Shift`+`T` where the host terminal passes it on (below) |
| `Cmd`+`F12` go to implementations | `Ctrl`+`F12` is Go to Type Definition | Command Palette "Go to Implementations" |
| `Cmd`+`Enter` run the Markdown code block under the caret | `Ctrl`+`Enter` runs it too where the terminal reports it (the kitty keyboard protocol, tmux `extended-keys`), but a legacy terminal sends it as a bare `Enter` | Command Palette "Markdown: Run Code Block at Cursor" |
| `Cmd`+`E` toggle vim mode | `Ctrl`+`E` opens Quick Open in the editor | Command Palette "Toggle Vim Mode" |
| `Cmd+K` chords typed in the terminal pane | `Ctrl`+`K` goes to the shell | the ones that act on the active terminal (`R`, `K`, `M`, `D`) work as `Ctrl`+`K` chords from any other pane |

### Editing text

In the editor, `Ctrl+A` selects all, `Ctrl+Y` redoes the last undone edit, `Ctrl+T` searches workspace symbols and `Ctrl+E` opens Quick Open. Use `Home` and `End` for line navigation, `Alt+T` to transpose characters and `Super+Y` then `Y` to yank a line. Terminal panes keep their shell bindings.

`Ctrl+H` opens Replace in File when the terminal sends a Ctrl+H key event. Backspace still deletes text, including on legacy terminals configured with `stty erase ^H`. `Ctrl+Alt+F` also opens Replace. Search the palette or use the editor context menu for Cut, Copy, Paste and Select All.

### `Super` and the kitty keyboard protocol

`Cmd` is `Super`, and it reaches croft only over the kitty keyboard protocol.

* kitty, Ghostty, WezTerm, and Alacritty deliver it natively, so these chords work there.
* In GNOME Terminal, Konsole, xterm, or tmux, use the right-hand column.
* Or give its palette command a chord of your own: pick the command in the Keyboard Shortcuts view (`Ctrl`+`K` `Ctrl`+`S`) and press the chord. Confirm with Enter to write it to `keybindings.json`.

GNOME Terminal and Konsole keep `Ctrl`+`Shift`+`C`, `W` and `T` as their own Copy, Close Tab and New Tab, so there the chord never reaches croft.

* `Ctrl`+`Shift`+`W` closes (or offers to close) the tab croft runs in, not one terminal pane.
* Use the pane's right-click menu instead (Copy, Split Terminal, Kill Terminal), or turn on "Terminal: Copy on Selection" in Settings so a drag-selection copies itself.
* kitty, Ghostty and WezTerm bind the same three chords by default, but `Super` reaches croft in them, so `Cmd`+`C` / `W` / `T` work as the left-hand column says.

#### Ghostty, kitty, and WezTerm default `Ctrl+Shift` binds

On Linux, Ghostty (and similarly kitty and WezTerm) binds several `Ctrl+Shift` chords by default before they can reach croft — for example, in Ghostty `Ctrl+Shift+P` opens Ghostty's palette, `Ctrl+Shift+E` / `O` split the window, `Ctrl+Shift+F` searches scrollback, `Ctrl+Shift+V` pastes from the clipboard, `Ctrl+Shift+N` opens a new window, `Ctrl+Shift+Enter` zooms a split, and `Ctrl+Shift+J` writes the screen to a file.

Two ways to reach those croft chords:

* **Zero setup (`Super+Shift+<key>`):** Ghostty, kitty, and WezTerm have no default `Super+Shift+<letter>` binds on Linux and deliver `Super` natively over the kitty keyboard protocol, so `Super+Shift+P` (Command Palette), `Super+Shift+E` (Explorer), `Super+Shift+F` (Search), `Super+Shift+V` (Markdown preview), `Super+Shift+O` (Go to Symbol), `Super+Shift+N` (New Folder), and `Super+Shift+Enter` (Insert Line Above) work as-is.
* **Opt-in forwarding in Ghostty (`croft setup-ghostty`):** prints the Ghostty default actions you would give up, asks to confirm, and adds a managed block of `csi:` forwards (`ctrl+shift+p=csi:80;6u`, `ctrl+shift+e=csi:69;6u`, `ctrl+shift+f=csi:70;6u`, `ctrl+shift+o=csi:79;6u`, `ctrl+shift+n=csi:78;6u`, `ctrl+shift+enter=csi:13;6u`, `ctrl+shift+j=csi:74;6u`) to your Ghostty config (`$XDG_CONFIG_HOME/ghostty/config.ghostty` or `config`, default `~/.config/ghostty/config`). `Ctrl+Shift+V` stays Ghostty's clipboard paste and `Ctrl+Alt+V` forwards `Ctrl+Shift+V` (`csi:86;6u`) to croft — never use `keybind = ctrl+shift+v=unbind`, which removes paste and sends raw `Ctrl+V` to the shell. `Ctrl+Shift+C` / `T` / `W` stay on Ghostty as well. Reload Ghostty's config (`Ctrl+Shift+,`) or restart Ghostty afterwards.

The same protocol tells `Ctrl`+`Shift`+a letter from `Ctrl`+that letter. Without it both send one control byte, so `Ctrl`+`Shift`+`S` arrives as `Ctrl`+`S` and saves instead of jumping to Source Control. Use the activity bar icon or the palette's "View: Show Source Control" instead.

### tmux

tmux does not speak the kitty protocol. Inside it, `Shift` reaches croft only through tmux's own extended keys, and only in one setup:

* **tmux 3.2 to 3.4 with `set -g extended-keys always`:** the chord arrives as `CSI 83;6u` and jumps to Source Control.
* **`extended-keys on`:** tmux sends extended keys only to a program that asks for xterm's modifyOtherKeys, which croft does not, so tmux 3.2 to 3.4 drop the chord.
* **tmux 3.5 and later:** the chord arrives as the plain `Ctrl`+`S` byte whatever `extended-keys` says, so it saves.

## Nerd Font

Explorer icons and the activity bar are Private Use Area Nerd Font glyphs (Codicons plus file-type icons). Without a Nerd Font they render as `[?]` boxes. Install one and set it as your terminal font:

```bash
# Example: Meslo, the family croft uses elsewhere
mkdir -p ~/.local/share/fonts
cd ~/.local/share/fonts
curl -fLO https://github.com/ryanoasis/nerd-fonts/releases/latest/download/Meslo.zip
unzip -o Meslo.zip && fc-cache -f
```

Then select "MesloLGS Nerd Font Mono" (or any Nerd Font) as your terminal profile's font. kitty, Ghostty, WezTerm, and most modern terminals fall back to an installed Nerd Font for PUA glyphs automatically.

## Inline previews

* **kitty and Ghostty:** inline image, PDF, and spreadsheet previews via the Kitty graphics protocol.
* **Sixel-capable terminals** (detected at startup via a DA1 probe): DEC sixel.
* **Other terminals:** a metadata header line.

Multi-page PDF preview needs `pdftoppm` from poppler-utils:

```bash
sudo apt install poppler-utils      # Debian / Ubuntu
sudo dnf install poppler-utils      # Fedora
sudo pacman -S poppler              # Arch
```

## Language servers

* **`rust-analyzer`:** auto-provisioned on first use, downloading the official release binary into `~/.croft/servers`.
  * A copy on your `PATH` or in `~/.cargo/bin` wins, so it matches your toolchain.
  * Exception: rustup's proxy for a toolchain without the `rust-analyzer` component. rustup's default profile leaves it out; `rustup component add rust-analyzer` adds it.
* **`gopls`:** picked up from `PATH` (or `~/go/bin`). Without one, croft builds a pinned gopls with your own `go install` when `go` is on `PATH`.
* **`vtsls`** (TypeScript / JavaScript): auto-installed on first use where `node` + `npm` are present.
* **Python (`ty`, `ruff`):** provisioned via `uv`.

These bundled extensions use a program on your `PATH`. Install it on
the machine running Croft, including when editing over SSH. If it is missing,
syntax highlighting still works. Croft names the missing command once per
session in the status bar and in **Output → Server Provisioning**.

| Files | Server command | Project markers |
| --- | --- | --- |
| Java | [`jdtls`](https://github.com/eclipse-jdtls/eclipse.jdt.ls) | `pom.xml`, `build.gradle`, `settings.gradle` and their Gradle Kotlin variants |
| Ruby, `Gemfile`, `Rakefile` | [`ruby-lsp`](https://github.com/Shopify/ruby-lsp) | `Gemfile` |
| C# scripts and source | [`csharp-ls`](https://github.com/razzmatazz/csharp-language-server) | `*.csproj`, `*.sln`, `*.slnx`, `global.json`, `Directory.Build.props` |
| SQL | [`sqls`](https://github.com/sqls-server/sqls) | Workspace root |
| `Dockerfile`, `Containerfile` and their stage variants | [`docker-langserver --stdio`](https://github.com/rcjsuen/dockerfile-language-server) | Workspace root |
| Makefiles and `*.mk`, `*.mak` | [`make-ls`](https://github.com/owenrumney/make-ls) | `Makefile`, `makefile`, `GNUmakefile` |

You can still install distro packages; a PATH copy takes precedence:

```bash
sudo apt install rust-analyzer gopls nodejs npm   # adjust per distro; rust-analyzer optional
```

### Angular and Tailwind CSS

Open an Angular template or component under `angular.json`, `.angular-cli.json`
or a package declaring `@angular/core`. Croft starts `ngserver` with the
project, workspace and server installation paths for TypeScript and Angular.

Tailwind class completions, hover and colour previews activate under
`tailwind.config.{js,cjs,mjs,ts,cts,mts}` or a package declaring `tailwindcss`,
`@tailwindcss/vite`, `@tailwindcss/postcss` or `@tailwindcss/cli`. This includes
Tailwind 4 projects without a configuration file. Configure your stylesheets
and content paths as usual.

Both extensions use npm for the server and keep the usual HTML, CSS and
TypeScript tools available. Disable either extension in Extensions.

## .NET projects

Install an SDK that can build your project. With a C# source file active,
Run Active File runs `dotnet run --project` on the nearest `.csproj` inside
the workspace. For editing, Croft also checks `~/.dotnet/tools` for
`csharp-ls` installed as a global tool.

Open Testing in a project or solution folder to discover VSTest cases.
Discovery calls `dotnet test --list-tests`, which can restore packages and
build the project. A run on a parameterized test selects all rows of its
method. Disable **.NET Test Runner** to turn off discovery.

Put [netcoredbg](https://github.com/Samsung/netcoredbg/releases) on PATH
to debug. F5 builds the nearest C# project in Debug mode in the background
and launches its DLL. For multiple target frameworks or a custom build,
point `program` at the built assembly in `.croft/launch.json`.

```json
{
  "configurations": [
    {
      "name": "Storefront",
      "type": "coreclr",
      "request": "launch",
      "program": "${workspaceFolder}/bin/Debug/net10.0/Storefront.dll",
      "cwd": "${workspaceFolder}",
      "stopAtEntry": true
    }
  ]
}
```

For a running process, use `"request": "attach"` and a numeric `processId`
or `"${command:pickProcess}"` in place of `program`.

## Remote: `croft remote <host>`

`croft remote <host>` launches croft over SSH on a Linux server. It installs itself on first connect, with no manual prep. `<host>` comes from your `~/.ssh/config`. The install takes the first of these that works:

1. **The release binary.** For a croft from crates.io (`cargo install croft-software`):
   * Your machine downloads that version's `croft-<target>.tar.gz` and `SHA256SUMS` from the GitHub release.
   * If [`cosign`](https://docs.sigstore.dev/cosign/system_config/installation/) is installed, it first checks that `SHA256SUMS` was signed by croft's release workflow for that exact tag, and refuses the release if not.
   * Without `cosign`, the file is trusted over HTTPS, and the install log says the signature was not checked.
   * It then checks the digest, caches the binary under `~/.cache/croft/prebuilt/`, and copies it over.
   * The server needs no internet access and no toolchain.
   * A version with no release assets skips this step.
2. **A cross-compile.** croft builds a static musl binary on your machine and copies it over. This needs the musl target installed locally (`croft setup-cross`).
3. **A build on the host.** croft compiles on the server, first installing a C toolchain and `pkg-config` with whichever package manager the box has: `apt`, `dnf`/`yum`, `apk`, `pacman`, or `zypper`.

`croft remote <host> --build` skips the release binary and builds from source. Each connect logs the path it took, and why it skipped the others, to `~/.cache/croft/install.log` on your machine. While you work on the remote, its status bar names the step the update is at: `building it where you connect from` means there was no release binary to send.

A stock cloud image works as-is. Behaviour, keybindings, latency, and the filesystem-sync invariants are identical to a local session.

The **launching** machine needs `rsync` on its `PATH` to sync the source tree to the host. macOS and most Linux installs ship it; a stock Termux does not (`pkg install rsync`). Without it the connect fails with `running rsync to remote: spawning streaming subprocess: No such file or directory`.

Only the first connect waits for the install. Later connects attach immediately.

* If your local source is newer, the cross-build and ship run in the background while you work.
* `Ctrl+Shift+F9` (or a click on the status bar's "Update ready" pill) relaunches into the new binary once it lands.
* Self-updates use a dedicated throttled SSH lane, so install bytes never queue ahead of live keystrokes. Input latency stays at zero while a newer binary streams in.

### "Background croft update failed; staying on current version"

This is a refusal, not a crash. It happens when you are already attached to the remote croft *and* the fast cross-build path is unavailable. The only route left would be compiling on the box you are typing into, so croft declines to spend its cores on an unrequested build. You stay on the running binary; nothing is half-installed.

The reason is logged on the **launching** machine (the one you connected *from*, not the server in the message). Read it **before** reconnecting: each connect truncates the file.

```bash
tail ~/.cache/croft/install.log
```

Look for the missing piece. Every line carries a Unix timestamp:

```
[1788730108] Local cross-build skipped: rustup target `x86_64-unknown-linux-musl` missing (run `rustup target add x86_64-unknown-linux-musl` once to enable the fast path)
[1788730108] Update NOT installed: cross-build unavailable (rustup target `x86_64-unknown-linux-musl` missing (…)). Run `croft setup-cross` on this machine, then reconnect — updates then ship a prebuilt binary in seconds.
```

The prerequisites are `zig`, `cargo-zigbuild`, and both musl rustup targets (`x86_64-` and `aarch64-unknown-linux-musl`). Install them on the launching machine:

```bash
croft setup-cross          # prints a plan, then asks to confirm
croft setup-cross --yes    # skip the prompt
```

* It is idempotent and reports what it skips.
* Answering anything but `y` prints `Aborted.` and exits 0, so read the output rather than the exit code.
* Then **reconnect**: a declined update is not retried on the running session.

Two things catch people out:

* **Rustup targets are per-toolchain.** This repo pins its channel in `rust-toolchain.toml`, so `rustup target list --installed` run from a croft checkout only answers for the pinned toolchain. A channel bump orphans every target you added.
* **Connecting with the dialog still up** (no session attached) asks whether to compile on the host instead, since there is no live session to disturb.

### Surviving sleep and network drops

A remote session runs under [`dtach`](https://github.com/crigler/dtach), so closing your laptop or changing networks does not kill it.

* When the SSH transport dies (its keepalive gives up after ~30s of no response), croft keeps running on the host inside its dtach session.
* croft auto-reconnects (showing `Reconnecting to <host>…`, Ctrl+C to stop) and reattaches with your tabs, layout, and terminals intact.

Why dtach, not tmux:

* dtach is transparent to the byte stream. croft's inline images (iTerm2 OSC-1337 and the Kitty graphics protocol used by Ghostty/Kitty/WezTerm) pass through untouched; tmux corrupts the Kitty protocol.
* The session is launched with `dtach -A -E -z -r winch`, so dtach never steals croft's `Ctrl` chords and fires a redraw on reattach.

Installing dtach:

* The session name is keyed to the workspace path, so reconnecting to the same directory resumes the same session.
* The from-source install path provisions dtach automatically.
* On a host installed via the fast cross-build path, install it once (`sudo apt install dtach`, or your package manager's equivalent).
* Without dtach, croft shows an orange `⚠ Persistence off: install dtach` badge on its status line for the whole session, so you know a transport drop will end it.

#### Several clients, one session

The session name is keyed to the workspace path, not the SSH connection. A second connection to the **same host and same directory** does not start a fresh croft: it attaches to the running one.

* dtach allows several clients on one socket, so both mirror a single process.
* Example: connect from your phone and raise the on-screen keyboard, then connect from your laptop to the same directory. The laptop sees that process with the keyboard still up.
* The most recently attached client drives the terminal dimensions (dtach sizes the PTY to the latest attacher and fires the `winch` redraw).
* For an independent session on the same host, open a different workspace path; it hashes to a different socket.
* To take sole control, disconnect the other client.

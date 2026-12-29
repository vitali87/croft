# croft in its own window

croft runs in a terminal, and it also comes as an app: a window of its own on macOS and Linux, with no terminal needed. It is the same croft, with the same settings, extensions and sessions.

![croft in its own window on Linux: the Explorer, a Rust file and the terminal pane](images/own-window.png)

What the window changes:

* **Every shortcut reaches croft.** No terminal takes `Cmd` or `Ctrl+Shift` chords first, so there is nothing to set up and nothing to give up.
* **Icons and pictures** show without a Nerd Font or a terminal that draws images: the icon font comes with the app.
* **Closing the window** keeps what is unsaved for the next launch, as [hot exit](LAYOUT.md#hot-exit) does.
* **`Cmd+K` `O`** opens the active file in another window, on Linux too.

## Build it

The app is built from a checkout of this repository, with [Rust](INSTALL.md#install-rust) installed:

```bash
git clone https://github.com/vitali87/croft.git
cd croft
scripts/build_app.sh
```

* **macOS:** makes `target/app/Croft.app`. Move it to `/Applications`. It is signed for the machine that built it only, so macOS refuses a copy sent to another Mac. The [Ghostty launcher](MACOS.md#one-click-launcher-croftapp) has the same name: replace it, or keep the app in another folder.
* **Linux:** makes `target/app/croft-app.tar.gz`. Unpack it into `~/.local`, and croft is in the desktop's menu:

  ```bash
  tar xzf target/app/croft-app.tar.gz -C ~/.local
  ```

  It runs on X11 and Wayland. On X11 it needs `libxkbcommon-x11`, which most desktops have (`sudo apt install libxkbcommon-x11-0`).

The app holds the `croft` it runs. To run another one in it, set `CROFT_BIN` to that program.

## Start it

From the Dock or the desktop's menu, croft opens your home folder's welcome page, with your shell's `PATH` and settings. From a shell, `croft-app` takes what `croft` takes:

```bash
croft-app ~/code/project
croft-app remote devbox
```

On macOS the program is `/Applications/Croft.app/Contents/MacOS/croft-app`.

## Font and size

The window uses the first of these it finds: JetBrains Mono, SF Mono, Menlo, Ubuntu Mono, DejaVu Sans Mono, Noto Sans Mono, Liberation Mono. To use another, name it in `~/.config/croft/window.toml` and open a new window:

```toml
font = "Fira Code"
font_size = 14
```

| Keys | Action |
|------|--------|
| `Cmd`+`=` / `Cmd`+`-` (Linux: `Ctrl`+`Alt`+`=` / `Ctrl`+`Alt`+`-`) | Larger or smaller text, in this window |
| `Shift`+`Insert` | Paste, as in a terminal |

On macOS the left `Option` key is croft's `Alt`; the right one types the characters it has on your keyboard.

Everything else is croft's own: see [KEYBINDINGS.md](KEYBINDINGS.md).

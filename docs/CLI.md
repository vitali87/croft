# Running croft

The `croft` command line: opening a workspace, running croft on a remote host or in a dev
container, persistent sessions, and the subcommands you use from inside a pane. The
[README](../README.md#run) keeps the short version; `croft --help` lists every subcommand and
flag.

## Opening a workspace

```bash
croft                                # opens the current directory
croft ~/projects                     # opens a specific folder
croft ~/proj --open-file a.rs        # opens a folder with a file already open
croft ~/proj --open-file a.rs --zen  # ...focused on just the file (no sidebar/terminal)
```

A relative `--open-file` path starts in the workspace folder, or the first
folder in a `.code-workspace` file. For example, `croft ~/proj --open-file
src/main.rs:12:3` opens line 12, column 3 in `~/proj/src/main.rs`. Use an
absolute path for a file elsewhere. A new file in an existing folder stays
in memory until you save it.

## Remote hosts and dev containers

```bash
croft remote <host>          # launch croft over SSH on a Linux server (host from ~/.ssh/config)
croft devcontainer [folder]              # open a folder inside its dev container
croft devcontainer --config native       # the `.devcontainer/native` config, from this folder
```

`croft remote <host>` installs itself on the box on first connect with no manual prep, and a stock cloud image works as-is. See [LINUX.md](LINUX.md#remote-croft-remote-host) for how the cross-compile and host provisioning work.

`croft devcontainer` builds or pulls the image in `devcontainer.json`, starts the container with the folder mounted, runs `postCreateCommand` once, installs croft into it the same way, and runs `postAttachCommand` before opening croft on every attach. The hook runs in the container workspace as the configured remote user. Strings run through the shell, arrays preserve individual arguments, and object entries run in parallel.

- A single `.devcontainer/devcontainer.json` or `.devcontainer.json` is used as before. Several configs live in `.devcontainer/<name>/devcontainer.json` (for example `native` and `cross`); pass `--config <name>`. With no name, the names are listed and nothing is started. Each name keeps its own container.
- `initializeCommand` runs on the host in the workspace directory before Docker on each invocation. A string runs through the shell, an array supplies executable arguments, and an object runs its commands in parallel. If initialization fails, Croft stops.
- Supported keys: `image`, `build`, `mounts`, `forwardPorts`, `initializeCommand`, `postCreateCommand`, `postAttachCommand`, `workspaceFolder`, `containerEnv`, `containerUser`, `remoteUser`, `updateRemoteUserUID` and `runArgs`.
- On Linux, new containers match the named remote user’s UID and primary GID to the host user for bind-mounted files. Without `remoteUser`, Croft uses the effective container user (`runArgs --user` or `-u`, then `containerUser`, then the image’s `USER`). Set `"updateRemoteUserUID": false` to preserve the image IDs.
- Croft skips the update for root or numeric accounts, an occupied host UID, or an image or runtime user that pins the account’s old numeric UID. Images with `ONBUILD` triggers and launches that enforce Docker Content Trust use the original image.
- Croft keeps the original primary GID if the host GID is occupied, another account shares the original group as a primary or supplementary member, or a user specification pins a numeric group (for example, `dev:1000`). In the account’s home, only matching owner and group IDs are updated. Croft follows a symlink to the home directory itself and skips traversal through symlinks inside it.
- When UID mapping prepares an image, `--platform` in `runArgs` selects the platform for pulls, image inspection, and builds. Platform-specific inspection requires Docker API 1.49 or newer.
- On each attach, croft copies [shared settings and shortcuts](SETTINGS.md#dev-containers) as the container user before `postAttachCommand`. Add `"devcontainer"` to `config_sync_excluded_hosts` to opt out.
- The next run reuses the container.
- If `devcontainer.json` has changed since (comments and formatting don't count), it keeps the container and says so, since replacing it discards everything made inside it.
- `--rebuild` replaces it, and refuses while croft is still running in it from another terminal.

## Persistent sessions

```bash
croft attach                    # open the current folder as a persistent session (survives closing the window)
croft attach ~/projects         # ...for a specific folder
croft attach --solo ~/projects  # join a shared folder in your own viewport (live co-editing)
croft ls                        # list running persistent sessions
```

See [COLLABORATION.md](COLLABORATION.md) for sessions, viewports, and the AI seat.

## From inside a pane

```bash
croft view report.pdf        # from any pane: open a file in the croft you are sitting in
cat data.csv | croft view -  # ...or pipe it in (staged to ~/.cache/croft, 0600, swept at the next launch once a day old)
```

## `croft://` links

```bash
croft open-link 'croft://attach?host=devbox&path=/srv/app'  # what a croft:// link runs (croft install-link-handler registers them)
croft open-link 'croft://decide?host=devbox&path=/srv/app&token=…&decision=allow'  # a notification's Approve: answers the agent's edit without attaching
```

## Themes, translations, and config sync

```bash
croft theme-import theme.json                   # use a VS Code colour theme in croft
croft theme-import dracula-theme.theme-dracula  # ...or fetch one from the marketplace
croft locale-template fr --write                # start or update a translation of croft's UI (see SETTINGS.md)
croft sync-config devbox                        # push your keybindings, snippets, triggers and extensions to a host now (never over its own edits)
```

## Extensions on a machine with no network

```bash
croft extension bundle codeql                       # with a network: write codeql.croft-extension
croft extension install codeql.croft-extension      # without one: add it from that file
croft extension bundle codeql --target aarch64-unknown-linux-musl  # for another kind of machine
```

The file carries croft's signed index beside the extension, so installing makes
the same checks as adding it from the Extensions panel. Installing a different
version over one you have asks again before it runs anything; a manifest you
edited yourself is left alone. Installing one you have disabled turns it on,
unless you pass `--keep-disabled`. `croft remote` numbers the bundles it sends
(`--in-order`), so one that arrives late never replaces a later one.

## Guided tour

```bash
croft demo  # a guided tour in a throwaway sample project (--tour my.json runs your own steps)
```

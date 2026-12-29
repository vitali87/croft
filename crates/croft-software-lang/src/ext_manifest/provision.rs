//! How croft can install a server that a manifest names: plain data, which
//! [`crate::lsp::install`] acts on.

/// How croft obtains a server it manages itself. Each variant maps to one
/// ecosystem installer. `version` pins an exact release for reproducibility;
/// `None` tracks latest (what the fast-moving Astral servers want, since they
/// are backward-compatible LSP daemons and a stale pin would just fail to
/// install).
#[derive(Debug, Clone, PartialEq)]
pub enum Provision {
    /// An npm package installed under `~/.croft/servers/<name>` and invoked via
    /// the discovered `node`. `bin` is the executable npm drops in
    /// `node_modules/.bin`.
    Npm {
        package: &'static str,
        version: Option<&'static str>,
        bin: &'static str,
    },
    /// A PyPI tool installed with `uv tool install` into croft's own uv tool
    /// dir (`~/.croft/servers/uv`). `bin` is the entry-point uv writes into
    /// `UV_TOOL_BIN_DIR`.
    Uv {
        package: &'static str,
        version: Option<&'static str>,
        bin: &'static str,
        /// The Termux package the install reroutes to on Android, where uv
        /// cannot run. Termux packages ty and ruff under their PyPI names, so
        /// a manifest that says nothing gets `package`; `None` is a tool
        /// Termux does not package at all (rumdl, #851), which is left to a
        /// copy on PATH rather than sent to a `pkg install` bound to fail.
        termux_pkg: Option<&'static str>,
    },
    /// A prebuilt binary downloaded from a release URL and unpacked under
    /// `~/.croft/servers/<name>/`. Host-agnostic: each `targets` entry is a full
    /// literal URL (GitHub, Codeberg, GitLab, or any host), so neither the host
    /// nor the project's asset-naming scheme is baked into croft. This is how
    /// VS Code, Zed and Mason provision servers that ship as native binaries
    /// (clangd, taplo) rather than npm/PyPI packages.
    Binary {
        /// Supported platforms mapped to their literal download URL. Keys are
        /// `"<os>-<arch>"` (e.g. `linux-x86_64`) or a bare `"<os>"` (e.g.
        /// `macos` for a universal build that serves every arch), using Rust's
        /// `target_os`/`target_arch` tokens. Resolution tries the specific
        /// `os-arch` key first, then the bare `os`. A platform absent from the
        /// map is unsupported for managed install and falls back to PATH — this
        /// is how an irregular matrix (clangd: universal mac, x86_64-only linux,
        /// no linux-aarch64) is expressed exactly.
        targets: &'static [(&'static str, &'static str)],
        /// Executable name croft invokes after unpacking (also the PATH-probe
        /// name for a user-installed copy).
        bin: &'static str,
        /// Archive format of the downloaded asset.
        archive: ArchiveKind,
        /// Literal path to the executable inside the unpacked archive, relative
        /// to `~/.croft/servers/<name>/`. `None` for a single-file `.gz` whose
        /// decompressed bytes ARE the binary, or a raw asset that is the binary
        /// itself (either is placed at `<name>/<bin>`). Set for
        /// `.zip` payloads that carry sibling files the binary needs at a fixed
        /// relative path (e.g. clangd's `clangd_<ver>/bin/clangd` beside `lib/`).
        bin_path: Option<&'static str>,
        /// Termux/Android package name for `pkg install`. Set for a native
        /// binary whose cross-distro release can't run on Android's bionic libc
        /// (and whose `android` arch is therefore absent from `targets`): on
        /// Termux the install reroutes to `pkg install <termux_pkg>`, which
        /// lands the server in the always-on-PATH `$PREFIX/bin`. `None` leaves
        /// an unsupported platform to fall back to PATH (clangd's linux-aarch64,
        /// which has no Termux package either).
        termux_pkg: Option<&'static str>,
        /// Per-platform SHA-256 of the asset, keyed like `targets`. Three
        /// outcomes: an empty map installs unverified (the pre-existing state
        /// of every older binary provision); a platform with an entry has its
        /// download verified before anything is unpacked or marked executable;
        /// a non-empty map with no entry for this platform refuses to install,
        /// since a partial map is a mistake in the manifest, not a licence to
        /// skip the gate.
        sha256: &'static [(&'static str, &'static str)],
    },
    /// A Go command built with the user's own `go install <package>@<version>`
    /// into `~/.croft/servers/<name>/<version>/` (gopls, #930), so the server
    /// is compiled by the toolchain it will analyse. The version is part of
    /// the path, so a bumped pin installs afresh. Needs `go` on PATH; without
    /// it no install is tried and the language reports that it has no server.
    Go {
        package: &'static str,
        version: Option<&'static str>,
        bin: &'static str,
    },
}

/// Archive format of a [`Provision::Binary`] download.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArchiveKind {
    /// A single gzip-compressed executable; decompressed bytes are the binary.
    Gz,
    /// A zip holding the binary plus any sibling files it needs; extracted whole.
    Zip,
    /// A `.tar.xz` (cargo-dist's archive) holding the binary, usually inside a
    /// per-target folder; extracted whole, then the named binary is placed at
    /// `<name>/<bin>` wherever it sat in the tree.
    TarXz,
    /// No archive: the downloaded asset IS the executable (marksman publishes
    /// bare per-platform binaries). Written as-is and marked executable.
    Raw,
}

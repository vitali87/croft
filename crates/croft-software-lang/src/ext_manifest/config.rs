/// A language identity, represented by its LSP `languageId` (interned to
/// `&'static`). Formerly a closed enum; now an open newtype so a declarative
/// extension can contribute a brand-new language (e.g. Zig) with no Rust
/// change. The per-language data the enum used to hardcode — file extensions,
/// project-root markers, the server family — lives in the language table built
/// from extension manifests (see [`crate::ext_manifest::languages`]); the constants
/// below name the first-party languages for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Language(pub &'static str);

// Production resolves every language through the manifest-built table, so
// the first-party names exist for tests only.
#[cfg(any(test, feature = "test-hooks"))]
impl Language {
    pub const PYTHON: Language = Language("python");
    pub const TYPESCRIPT: Language = Language("typescript");
    pub const TSX: Language = Language("typescriptreact");
    pub const JAVASCRIPT: Language = Language("javascript");
    pub const JSX: Language = Language("javascriptreact");
    pub const RUST: Language = Language("rust");
    pub const GO: Language = Language("go");
    pub const JSON: Language = Language("json");
    pub const YAML: Language = Language("yaml");
    pub const TOML: Language = Language("toml");
    pub const MARKDOWN: Language = Language("markdown");
    pub const HTML: Language = Language("html");
    pub const CSS: Language = Language("css");
    pub const C: Language = Language("c");
    pub const CPP: Language = Language("cpp");
    pub const LUA: Language = Language("lua");
}

impl Language {
    /// Shell scripts. Named outside tests too: the app tells the user when
    /// bash-language-server's shfmt or shellcheck is missing (#1511).
    pub const BASH: Language = Language("shellscript");
}

impl Language {
    /// The language whose manifests map this file extension, or `None`.
    /// Data-driven: the mapping comes from every loaded extension's
    /// `[[languages]]` blocks. Production resolves files through
    /// [`Language::from_path`], which also honours file-name patterns.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn from_extension(ext: &str) -> Option<Self> {
        crate::ext_manifest::languages::from_extension(ext)
    }

    /// The language a file maps to by its name, then its extension (#1084).
    /// croft's own settings, keybindings and snippets files take comments
    /// and trailing commas, so a JSON file under its config directory is
    /// JSON with comments.
    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        let lang = crate::ext_manifest::languages::from_path(path)?;
        if lang.lsp_id() == "json" && path.starts_with(crate::paths::config_dir()) {
            return crate::ext_manifest::languages::resolve("jsonc").or(Some(lang));
        }
        Some(lang)
    }

    /// [`Self::from_path`], falling back to the file's first line (shebang,
    /// #1066) when neither filename nor extension matched.
    pub fn from_path_and_first_line(
        path: &std::path::Path,
        first_line: Option<&str>,
    ) -> Option<Self> {
        Self::from_path(path)
            .or_else(|| first_line.and_then(crate::ext_manifest::languages::from_first_line))
    }

    /// The LSP `languageId` sent in `initialize`/`didOpen`.
    pub fn lsp_id(&self) -> &'static str {
        self.0
    }

    /// Resolve an LSP `languageId` string to a known language, or `None` if no
    /// loaded extension contributes it.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn from_lsp_id(id: &str) -> Option<Self> {
        crate::ext_manifest::languages::resolve(id)
    }

    /// Project-manifest filenames that anchor this language's server at the
    /// right sub-project root. Empty slice means "use the workspace root".
    pub fn root_markers(&self) -> &'static [&'static str] {
        crate::ext_manifest::languages::root_markers(*self)
    }

    /// The language this one shares a managed server with (e.g. `typescriptreact`
    /// -> `typescript`); itself when it is its own family.
    pub fn server_family(&self) -> Self {
        crate::ext_manifest::languages::server_family(*self)
    }
}

// `Eq` is intentionally not derived: `initialization_options` is a
// `serde_json::Value`, which is only `PartialEq` (floats break total
// equality). `ServerConfig` is never used as a map key, so `PartialEq` is all
// the call sites and tests need.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    pub name: &'static str,
    pub command: String,
    pub args: Vec<String>,
    pub language: Language,
    /// Server-specific `initializationOptions` sent in the LSP `initialize`
    /// request. `None` for servers that need none (the common case).
    pub initialization_options: Option<serde_json::Value>,
    /// How croft installs this server itself when it isn't already on the
    /// user's PATH. `None` means PATH-only (croft never provisions it). When
    /// `Some`, [`crate::lsp::manager`]'s resolver dispatches to the matching
    /// backend and kicks off a lazy background install on first miss.
    pub provision: Option<crate::ext_manifest::provision::Provision>,
}

/// Extra arguments the user set per server (`lsp.<server>.args`), by server
/// name; read as each server starts. Thread-local under `cfg(test)` so parallel
/// tests calling `apply_merged_settings` cannot wipe another test's entries.
static USER_ARGS: std::sync::RwLock<std::collections::BTreeMap<String, Vec<String>>> =
    std::sync::RwLock::new(std::collections::BTreeMap::new());
#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static USER_ARGS_FOR_TEST: std::cell::RefCell<std::collections::BTreeMap<String, Vec<String>>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// Replace the user's per-server arguments with what the settings now say.
/// Running servers keep the arguments they started with.
pub fn set_user_args(lsp: &std::collections::BTreeMap<String, crate::prefs::LspServerPrefs>) {
    let args = lsp
        .iter()
        .filter(|(_, p)| !p.args.is_empty())
        .map(|(name, p)| (name.clone(), p.args.clone()))
        .collect();
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        USER_ARGS_FOR_TEST.with(|user| *user.borrow_mut() = args);
        return;
    }
    if let Ok(mut user) = USER_ARGS.write() {
        *user = args;
    }
}

impl ServerConfig {
    /// This server's config with the user's `lsp.<name>.args` after its own.
    pub fn with_user_args(mut self) -> Self {
        #[cfg(any(test, feature = "test-hooks"))]
        if crate::in_test_harness() {
            USER_ARGS_FOR_TEST.with(|user| {
                if let Some(extra) = user.borrow().get(self.name) {
                    self.args.extend(extra.iter().cloned());
                }
            });
            return self;
        }
        if let Ok(user) = USER_ARGS.read()
            && let Some(extra) = user.get(self.name)
        {
            self.args.extend(extra.iter().cloned());
        }
        self
    }
}

/// rust-analyzer release `.gz` assets (tag `2026-06-22`) keyed by Rust's
/// `target_os`-`target_arch`. Listed in `BTreeMap` key order so this slice
/// compares equal, by value, to the one the bundled `lsp-rust` manifest interns
/// — the `reproduce_the_hardcoded_configs_exactly` invariant. Android is absent
/// on purpose: the linux-gnu build can't run on bionic, so Termux installs via
/// `pkg` instead (the `termux_pkg` field on the provision). Bump the tag in
/// both this const and `assets/extensions/lsp-rust/extension.toml` together.
#[cfg(any(test, feature = "test-hooks"))]
const RUST_ANALYZER_TARGETS: &[(&str, &str)] = &[
    (
        "linux-aarch64",
        "https://github.com/rust-lang/rust-analyzer/releases/download/2026-06-22/rust-analyzer-aarch64-unknown-linux-gnu.gz",
    ),
    (
        "linux-x86_64",
        "https://github.com/rust-lang/rust-analyzer/releases/download/2026-06-22/rust-analyzer-x86_64-unknown-linux-gnu.gz",
    ),
    (
        "macos-aarch64",
        "https://github.com/rust-lang/rust-analyzer/releases/download/2026-06-22/rust-analyzer-aarch64-apple-darwin.gz",
    ),
    (
        "macos-x86_64",
        "https://github.com/rust-lang/rust-analyzer/releases/download/2026-06-22/rust-analyzer-x86_64-apple-darwin.gz",
    ),
];

// The executable spec the bundled manifests reproduce (the
// `bundled_manifests_reproduce_the_hardcoded_configs_exactly` test). Production
// builds its servers from those manifests, so these compile for tests only.
#[cfg(any(test, feature = "test-hooks"))]
impl ServerConfig {
    pub fn ty() -> Self {
        Self {
            name: "ty",
            command: "ty".into(),
            args: vec!["server".into()],
            language: Language::PYTHON,
            initialization_options: None,
            // Astral's type server is on PyPI; uv installs it (and pulls a
            // Python interpreter) with no node dependency. Latest, not pinned:
            // ty is fast-moving and a stale pin would just fail to install.
            provision: Some(crate::ext_manifest::provision::Provision::Uv {
                package: "ty",
                version: None,
                bin: "ty",
                termux_pkg: Some("ty"),
            }),
        }
    }

    pub fn basedpyright() -> Self {
        Self {
            name: "basedpyright",
            command: "basedpyright-langserver".into(),
            args: vec!["--stdio".into()],
            language: Language::PYTHON,
            initialization_options: None,
            // PATH-only: the registered fallback for the few capabilities `ty`
            // doesn't advertise. croft provisions `ty`/`ruff` for Python; a user
            // who wants basedpyright too can install it themselves.
            provision: None,
        }
    }

    pub fn pyright() -> Self {
        Self {
            name: "pyright",
            command: "pyright-langserver".into(),
            args: vec!["--stdio".into()],
            language: Language::PYTHON,
            initialization_options: None,
            provision: None,
        }
    }

    pub fn ruff() -> Self {
        Self {
            name: "ruff",
            command: "ruff".into(),
            args: vec!["server".into()],
            language: Language::PYTHON,
            initialization_options: None,
            // Ruff's linter LSP, installed from PyPI via uv alongside `ty`.
            provision: Some(crate::ext_manifest::provision::Provision::Uv {
                package: "ruff",
                version: None,
                bin: "ruff",
                termux_pkg: Some("ruff"),
            }),
        }
    }

    pub fn vtsls() -> Self {
        Self {
            name: "vtsls",
            command: "vtsls".into(),
            args: vec!["--stdio".into()],
            language: Language::TYPESCRIPT,
            initialization_options: None,
            // croft owns an npm-installed copy pinned for local/remote parity;
            // a globally-installed `vtsls` is the fallback.
            provision: Some(crate::ext_manifest::provision::Provision::Npm {
                package: "@vtsls/language-server",
                version: Some("0.3.0"),
                bin: "vtsls",
            }),
        }
    }

    pub fn rust_analyzer() -> Self {
        Self {
            name: "rust-analyzer",
            command: "rust-analyzer".into(),
            args: vec![],
            language: Language::RUST,
            // No `cargo.targetDir` isolation: rust-analyzer shares the default
            // `target/`, reusing the warm build-script / proc-macro / dep
            // artifacts the user's own `cargo build` already produced, so the
            // crate-graph prime takes seconds. An isolated `target/rust-analyzer/`
            // (tried in 19df82c) is always cold on a large crate, so the prime
            // never finishes and every hover / completion / semantic-token
            // response comes back empty.
            initialization_options: None,
            // rust-analyzer ships as a single gzipped native binary per platform
            // (the same asset VS Code's extension downloads). resolve_config
            // probes PATH + ~/.cargo/bin BEFORE this, so a toolchain
            // rust-analyzer matching the user's rustc always wins and cargo
            // stays reachable; croft downloads its own copy only when none
            // exists anywhere, or the one there is a rustup proxy whose
            // toolchain lacks the component (#927) — which is what makes
            // "open a .rs → get LSP" hold on a fresh box. On Termux the linux-gnu build can't run on bionic
            // libc, so the install reroutes to `pkg install rust-analyzer`.
            provision: Some(crate::ext_manifest::provision::Provision::Binary {
                targets: RUST_ANALYZER_TARGETS,
                bin: "rust-analyzer",
                archive: crate::ext_manifest::provision::ArchiveKind::Gz,
                bin_path: None,
                termux_pkg: Some("rust-analyzer"),
                sha256: &[],
            }),
        }
    }

    pub fn gopls() -> Self {
        Self {
            name: "gopls",
            command: "gopls".into(),
            args: vec!["serve".into()],
            language: Language::GO,
            initialization_options: None,
            // Built with the user's own `go install` when no gopls is on PATH
            // (#930), so it matches the toolchain it analyses.
            provision: Some(crate::ext_manifest::provision::Provision::Go {
                package: "golang.org/x/tools/gopls",
                version: Some("v0.23.0"),
                bin: "gopls",
            }),
        }
    }

    pub fn lua_language_server() -> Self {
        Self {
            name: "lua-language-server",
            command: "lua-language-server".into(),
            args: Vec::new(),
            language: Language::LUA,
            initialization_options: None,
            provision: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext_manifest::provision::{ArchiveKind, Provision};
    use crate::prefs::LspServerPrefs;

    #[test]
    fn user_args_follow_a_servers_own() {
        let mut cfg = ServerConfig::ty();
        cfg.name = "zz-user-args-test";
        let plain = cfg.clone();
        let mut lsp = std::collections::BTreeMap::new();
        lsp.insert(
            "zz-user-args-test".to_string(),
            LspServerPrefs {
                args: vec!["--one".into(), "--two=2".into()],
                ..Default::default()
            },
        );
        set_user_args(&lsp);
        let with = cfg.clone().with_user_args();
        assert_eq!(with.args, ["server", "--one", "--two=2"]);
        // Another server is untouched, and clearing the setting clears it.
        let mut other = plain.clone();
        other.name = "zz-other";
        assert_eq!(other.with_user_args().args, ["server"]);
        set_user_args(&Default::default());
        assert_eq!(cfg.with_user_args().args, ["server"]);
    }

    /// #1084: croft's own settings, keybindings and snippets files, under
    /// its config directory or a profile, take comments, so they are JSON
    /// with comments. JSON beside that directory, and other files in it,
    /// keep their language.
    #[test]
    fn croft_config_files_are_json_with_comments() {
        let jsonc = Language::from_lsp_id("jsonc");
        let dir = crate::paths::config_dir();
        for name in ["config.json", "keybindings.json", "snippets.json"] {
            assert_eq!(Language::from_path(&dir.join(name)), jsonc, "{name}");
        }
        let profile = crate::profiles::profiles_dir().join("work/keybindings.json");
        assert_eq!(Language::from_path(&profile), jsonc);
        let beside = dir.with_file_name("other-app").join("config.json");
        assert_eq!(Language::from_path(&beside), Some(Language::JSON));
        assert_eq!(
            Language::from_path(&dir.join("init.lua")),
            Some(Language::LUA)
        );
        assert_eq!(Language::from_path(&dir.join("profile")), None);
    }

    /// Extension lookup handles known/case-insensitive/unknown extensions and
    /// `from_lsp_id` round-trips every first-party wire `languageId`.
    #[test]
    fn language_extension_and_lsp_id_lookups() {
        for (ext, expected) in [
            ("py", Some(Language::PYTHON)),
            ("PY", Some(Language::PYTHON)),
            ("pyi", Some(Language::PYTHON)),
            ("ts", Some(Language::TYPESCRIPT)),
            ("mts", Some(Language::TYPESCRIPT)),
            ("cts", Some(Language::TYPESCRIPT)),
            ("tsx", Some(Language::TSX)),
            ("js", Some(Language::JAVASCRIPT)),
            ("mjs", Some(Language::JAVASCRIPT)),
            ("jsx", Some(Language::JSX)),
            ("rs", Some(Language::RUST)),
            ("go", Some(Language::GO)),
            ("yml", Some(Language::YAML)),
            ("lua", Some(Language::LUA)),
            ("xyz", None),
            ("", None),
        ] {
            assert_eq!(Language::from_extension(ext), expected, "ext={ext:?}");
        }

        assert_eq!(Language::TSX.lsp_id(), "typescriptreact");
        assert_eq!(Language::JSX.lsp_id(), "javascriptreact");
        for lang in [
            Language::PYTHON,
            Language::TYPESCRIPT,
            Language::TSX,
            Language::JAVASCRIPT,
            Language::JSX,
            Language::RUST,
            Language::GO,
            Language::JSON,
            Language::YAML,
            Language::TOML,
            Language::BASH,
            Language::MARKDOWN,
            Language::HTML,
            Language::CSS,
        ] {
            assert_eq!(Language::from_lsp_id(lang.lsp_id()), Some(lang), "{lang:?}");
        }
        assert_eq!(Language::from_lsp_id("nonesuch"), None);
    }

    /// Executable spec invariants for first-party server configs (#927, #930):
    /// commands/args/languages, provisioning backends, Termux fallback without
    /// Android glibc target, and no isolated `cargo.targetDir` init options.
    #[test]
    fn server_config_spec_invariants() {
        let ty = ServerConfig::ty();
        let basedpyright = ServerConfig::basedpyright();
        let ruff = ServerConfig::ruff();
        let vtsls = ServerConfig::vtsls();
        let ra = ServerConfig::rust_analyzer();
        let gopls = ServerConfig::gopls();

        for (cfg, name, command, args, lang) in [
            (&ty, "ty", "ty", &["server"][..], Language::PYTHON),
            (
                &basedpyright,
                "basedpyright",
                "basedpyright-langserver",
                &["--stdio"][..],
                Language::PYTHON,
            ),
            (&ruff, "ruff", "ruff", &["server"][..], Language::PYTHON),
            (
                &vtsls,
                "vtsls",
                "vtsls",
                &["--stdio"][..],
                Language::TYPESCRIPT,
            ),
            (
                &ra,
                "rust-analyzer",
                "rust-analyzer",
                &[][..],
                Language::RUST,
            ),
            (&gopls, "gopls", "gopls", &["serve"][..], Language::GO),
        ] {
            assert_eq!(cfg.name, name);
            assert_eq!(cfg.command, command, "{name}");
            assert_eq!(cfg.args, args, "{name}");
            assert_eq!(cfg.language, lang, "{name}");
        }

        // rust-analyzer must share the default `target/` (no `cargo.targetDir`
        // isolation), and default servers send no initializationOptions.
        assert!(
            ra.initialization_options.is_none(),
            "rust-analyzer must not send cargo.targetDir (the isolated dir never primes on a big crate)"
        );
        assert!(ty.initialization_options.is_none());
        assert!(gopls.initialization_options.is_none());

        assert_eq!(
            ty.provision,
            Some(Provision::Uv {
                package: "ty",
                version: None,
                bin: "ty",
                termux_pkg: Some("ty"),
            })
        );
        assert!(basedpyright.provision.is_none());
        assert_eq!(
            vtsls.provision,
            Some(Provision::Npm {
                package: "@vtsls/language-server",
                version: Some("0.3.0"),
                bin: "vtsls",
            })
        );
        // #930: without a gopls on PATH, croft builds a pinned one with `go`.
        assert_eq!(
            gopls.provision,
            Some(Provision::Go {
                package: "golang.org/x/tools/gopls",
                version: Some("v0.23.0"),
                bin: "gopls",
            })
        );

        // #927: rust-analyzer downloads the release `.gz`, with Termux pkg
        // fallback and no glibc `android` target.
        let Some(Provision::Binary {
            bin,
            archive,
            bin_path,
            termux_pkg,
            targets,
            ..
        }) = ra.provision
        else {
            panic!("rust-analyzer must carry a Binary provision");
        };
        assert_eq!(bin, "rust-analyzer");
        assert_eq!(archive, ArchiveKind::Gz);
        assert_eq!(bin_path, None);
        assert_eq!(termux_pkg, Some("rust-analyzer"));
        assert!(!targets.iter().any(|(k, _)| k.starts_with("android")));
        assert!(targets.iter().any(|(k, _)| *k == "linux-x86_64"));
    }
}

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ext_manifest::config::{Language, ServerConfig};
use crate::ext_manifest::{self as manifest, ServerActivation};

pub struct ServerRegistry {
    by_language: HashMap<Language, Vec<ServerConfig>>,
    activations: HashMap<Language, Vec<ServerActivation>>,
}

impl ServerRegistry {
    pub fn new() -> Self {
        Self {
            by_language: HashMap::new(),
            activations: HashMap::new(),
        }
    }

    /// Build the registry from the bundled extension manifests. The manifests
    /// encode the same policy the hardcoded version did: ty (Astral) is
    /// registered first (priority 0) so every per-capability selector picks it
    /// for the features it advertises (completion, hover, definition,
    /// declaration, type-definition, references, rename, semantic tokens,
    /// diagnostics) — ty answers in tens of ms even on a huge cold workspace
    /// where basedpyright pays a slow whole-tree enumeration. basedpyright
    /// (priority 1) is the fallback for what ty doesn't advertise yet
    /// (go-to-implementation, inlay hints); ruff (priority 2) lints. Servers are
    /// registered in ascending priority so the registry's first-registered-wins
    /// rule matches that policy.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_defaults() -> Self {
        Self::with_user_extensions(&[])
    }

    /// Build the registry from the bundled manifests plus user extension
    /// sources (read from `~/.config/croft/extensions`). User servers register
    /// after the bundled ones at equal priority, so a user extension extends
    /// the language coverage without displacing a first-party server.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_user_extensions(user_sources: &[&str]) -> Self {
        let mut sources: Vec<&str> = manifest::BUNDLED_MANIFESTS.to_vec();
        sources.extend_from_slice(user_sources);
        Self::from_manifest_sources(&sources)
    }

    /// Like [`with_user_extensions`], but skip the servers contributed by any
    /// extension whose id is in `disabled` (the Extensions panel's disable set).
    /// Only server *registration* is gated: the language table is built
    /// separately and keeps every language identity, so a disabled `lsp-rust`
    /// still recognises `.rs` (and its highlighting) while no rust-analyzer
    /// spawns. An unparseable bundled source is kept rather than silently
    /// dropped, so it fails loudly; a user's serves nothing, as the language
    /// table and the installed set already skip it, since the registry is
    /// rebuilt mid-session whenever an extension changes (#1842).
    pub fn with_user_extensions_filtered(
        user_sources: &[&str],
        disabled: &std::collections::BTreeSet<String>,
    ) -> Self {
        let mut enabled: Vec<&str> = manifest::BUNDLED_MANIFESTS
            .iter()
            .copied()
            .filter(|s| {
                manifest::parse_shared(s)
                    .map(|m| !disabled.contains(&m.id))
                    .unwrap_or(true)
            })
            .collect();
        enabled.extend(
            user_sources
                .iter()
                .copied()
                .filter(|s| manifest::parse_shared(s).is_ok_and(|m| !disabled.contains(&m.id))),
        );
        Self::from_manifest_sources(&enabled)
    }

    /// Build a registry from a set of `extension.toml` sources. Servers are
    /// registered per language in ascending `priority` (stable within a
    /// priority, so a manifest's declaration order breaks ties).
    pub fn from_manifest_sources(sources: &[&str]) -> Self {
        let mut entries: Vec<manifest::ServerEntry> = Vec::new();
        for src in sources {
            let parsed = manifest::parse_shared(src).expect("bundled manifest must parse");
            entries.extend(manifest::entries(&parsed));
        }
        entries.sort_by_key(|e| e.priority);
        let mut r = Self::new();
        for entry in entries {
            r.register_with_activation(entry.language, entry.config, entry.activation);
        }
        r
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn register(&mut self, language: Language, config: ServerConfig) {
        self.register_with_activation(language, config, ServerActivation::default());
    }

    /// Register `config` for `language` with an explicit [`ServerActivation`]
    /// policy (additive fan-out and/or project-root gating, #2276).
    pub(super) fn register_with_activation(
        &mut self,
        language: Language,
        config: ServerConfig,
        activation: ServerActivation,
    ) {
        self.by_language.entry(language).or_default().push(config);
        self.activations
            .entry(language)
            .or_default()
            .push(activation);
    }

    /// Languages in a family share a process only when the entire ordered
    /// configuration agrees. A TSX-only extension or different server args
    /// must leave TypeScript's clients and capabilities alone (#1061).
    pub(super) fn server_language(&self, lang: Language) -> Language {
        let family = lang.server_family();
        if lang != family
            && !self.for_language(lang).is_empty()
            && self.for_language(lang) == self.for_language(family)
            && self.activations.get(&lang) == self.activations.get(&family)
        {
            family
        } else {
            lang
        }
    }

    /// Snapshot the worker's keys for cheap UI-side capability lookups.
    pub(super) fn server_languages(&self) -> HashMap<Language, Language> {
        self.languages()
            .map(|lang| (lang, self.server_language(lang)))
            .collect()
    }

    pub fn for_language(&self, language: Language) -> &[ServerConfig] {
        self.by_language
            .get(&language)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The servers for `language` that activate for `root`, paired with their
    /// `additive` flag (#2276). Unconditional servers always match; conditional
    /// servers (Angular, Tailwind CSS) match only when `root` has one of their
    /// workspace markers or package dependencies.
    #[cfg(test)]
    pub fn configs_for_root(&self, language: Language, root: &Path) -> Vec<(ServerConfig, bool)> {
        self.configs_for_root_within(language, root, root)
    }

    /// Like [`configs_for_root`], walking ancestors from `root` up to `bound`
    /// (inclusive) so hoisted workspace configs (e.g. root `angular.json` /
    /// `package.json` in an Nx or Angular CLI monorepo) activate for
    /// sub-projects rooted at a nested `tsconfig.json` (#2276).
    pub fn configs_for_root_within(
        &self,
        language: Language,
        root: &Path,
        bound: &Path,
    ) -> Vec<(ServerConfig, bool)> {
        let configs = self.for_language(language);
        let acts = self
            .activations
            .get(&language)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        configs
            .iter()
            .enumerate()
            .filter_map(|(i, cfg)| {
                let act = acts.get(i);
                let matches = act.is_none_or(|a| a.matches_within(root, bound));
                let additive = act.is_some_and(|a| a.additive);
                matches.then(|| (cfg.clone(), additive))
            })
            .collect()
    }

    /// A manifest reload can change its activation rules alone.
    pub(super) fn activation_changed(&self, previous: &Self, lang: Language) -> bool {
        self.activations.get(&lang) != previous.activations.get(&lang)
    }

    /// Whether the server `name` of `language` runs only in projects that ask
    /// for it, by a workspace marker or a package dependency.
    pub(super) fn is_conditional(&self, language: Language, name: &str) -> bool {
        let servers = self.for_language(language).iter();
        let activations = self.activations.get(&language).into_iter().flatten();
        servers
            .zip(activations)
            .any(|(server, activation)| server.name == name && activation.is_conditional())
    }

    /// Nearest ancestor between `path.parent()` and `bound` (inclusive) that
    /// satisfies any conditional server registered for `language` (#2276).
    /// Used when `language` has no `root_markers` of its own (e.g. HTML/CSS in
    /// a monorepo whose Angular/Tailwind app lives in a subfolder).
    pub fn conditional_root_for(
        &self,
        language: Language,
        path: &Path,
        bound: &Path,
    ) -> Option<PathBuf> {
        let acts = self.activations.get(&language)?;
        let conditional: Vec<&ServerActivation> =
            acts.iter().filter(|a| a.is_conditional()).collect();
        if conditional.is_empty() {
            return None;
        }
        let mut dir = path.parent();
        while let Some(d) = dir {
            if !d.starts_with(bound) {
                break;
            }
            if conditional.iter().any(|a| a.matches_root(d)) {
                return Some(d.to_path_buf());
            }
            if d == bound {
                break;
            }
            dir = d.parent();
        }
        None
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn for_extension(&self, ext: &str) -> &[ServerConfig] {
        match Language::from_extension(ext) {
            Some(lang) => self.for_language(lang),
            None => &[],
        }
    }

    /// Every language with at least one server registered.
    pub fn languages(&self) -> impl Iterator<Item = Language> + '_ {
        self.by_language.keys().copied()
    }
}

impl Default for ServerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::install::{ArchiveKind, Provision};
    use std::collections::BTreeSet;

    const CODEQL: &str = crate::mcp::registry_index::CODEQL_MANIFEST;

    #[test]
    fn only_identical_server_configurations_share_a_family() {
        let mut registry = ServerRegistry::with_defaults();
        assert_eq!(
            registry.server_language(Language::TSX),
            Language::TYPESCRIPT
        );
        registry.register(Language::TSX, ServerConfig::ruff());
        assert_eq!(registry.server_language(Language::TSX), Language::TSX);
        assert_eq!(
            registry.server_language(Language::JSX),
            Language::TYPESCRIPT
        );

        let mut registry = ServerRegistry::new();
        let mut custom = ServerConfig::vtsls();
        custom.args.push("--custom".to_owned());
        registry.register(Language::TYPESCRIPT, ServerConfig::vtsls());
        registry.register(Language::TSX, custom);
        assert_eq!(registry.server_languages()[&Language::TSX], Language::TSX);
    }

    /// Empty registry, manual `register` appending, and extension lookup on
    /// default bundled servers (including unknown/empty extensions).
    #[test]
    fn empty_register_and_extension_lookup() {
        let mut empty = ServerRegistry::new();
        assert!(empty.for_extension("py").is_empty());
        assert!(empty.for_language(Language::PYTHON).is_empty());

        empty.register(Language::PYTHON, ServerConfig::pyright());
        empty.register(Language::PYTHON, ServerConfig::ruff());
        assert_eq!(empty.for_language(Language::PYTHON).len(), 2);

        let r = ServerRegistry::with_defaults();
        let py_names: Vec<_> = r.for_extension("py").iter().map(|s| s.name).collect();
        assert_eq!(py_names, ["ty", "basedpyright", "ruff"]);
        assert_eq!(r.for_extension("tsx").len(), 4);
        assert_eq!(r.for_extension("tsx")[0].name, "vtsls");
        assert_eq!(r.for_extension("rs")[0].name, "rust-analyzer");
        assert_eq!(r.for_extension("go")[0].name, "gopls");
        assert!(r.for_extension("xyz").is_empty());
        assert!(r.for_extension("").is_empty());
    }

    /// Bundled manifests reproduce the founding Rust factory `ServerConfig`s
    /// byte-for-byte across Python, TS/JS, Rust, Go, and Lua.
    #[test]
    fn bundled_manifests_reproduce_the_hardcoded_configs_exactly() {
        let r = ServerRegistry::with_defaults();
        assert_eq!(
            r.for_language(Language::PYTHON),
            &[
                ServerConfig::ty(),
                ServerConfig::basedpyright(),
                ServerConfig::ruff(),
            ]
        );
        for lang in [
            Language::TYPESCRIPT,
            Language::TSX,
            Language::JAVASCRIPT,
            Language::JSX,
        ] {
            let servers = r.for_language(lang);
            assert_eq!(servers.len(), 4);
            assert_eq!(servers[0], ServerConfig::vtsls());
            assert_eq!(servers[2].name, "angular-language-server");
            assert_eq!(servers[3].name, "tailwindcss-language-server");
            let eslint = &servers[1];
            assert_eq!(eslint.name, "vscode-eslint-language-server");
            assert_eq!(eslint.command, eslint.name);
            assert_eq!(eslint.args, ["--stdio"]);
            assert!(matches!(
                &eslint.provision,
                Some(Provision::Npm {
                    package: "@t1ckbase/vscode-langservers-extracted",
                    version: Some("2.0.1"),
                    bin: "vscode-eslint-language-server"
                })
            ));
        }
        assert_eq!(
            r.for_language(Language::RUST),
            &[ServerConfig::rust_analyzer()]
        );
        assert_eq!(r.for_language(Language::GO), &[ServerConfig::gopls()]);
        assert_eq!(
            r.for_language(Language::LUA),
            &[ServerConfig::lua_language_server()]
        );
    }

    /// Bundled `@t1ckbase/vscode-langservers-extracted` manifests cover JSON,
    /// JSONC (#1084), HTML, and CSS/SCSS/LESS (excluding SASS, #1532) with
    /// formatter support enabled (#1083).
    #[test]
    fn bundled_manifests_register_web_servers_and_language_families() {
        let r = ServerRegistry::with_defaults();
        for (lang, ext, server_bin) in [
            (Language::JSON, "json", "vscode-json-language-server"),
            (Language::HTML, "html", "vscode-html-language-server"),
            (Language::CSS, "css", "vscode-css-language-server"),
        ] {
            let servers = r.for_language(lang);
            assert_eq!(
                servers.len(),
                match ext {
                    "html" => 3,
                    "css" => 2,
                    _ => 1,
                },
                "registered servers for {ext}"
            );
            let s = &servers[0];
            assert_eq!(s.name, server_bin);
            assert_eq!(s.command, server_bin);
            assert_eq!(s.args, ["--stdio"]);
            assert!(
                matches!(
                    s.provision,
                    Some(Provision::Npm {
                        package: "@t1ckbase/vscode-langservers-extracted",
                        ..
                    })
                ),
                "{ext} server installs from @t1ckbase/vscode-langservers-extracted"
            );
            assert_eq!(r.for_extension(ext)[0].name, server_bin);
            assert_eq!(
                s.initialization_options,
                Some(serde_json::json!({ "provideFormatter": true })),
                "{ext} server is asked for its formatter"
            );
        }

        // #1084: JSON with comments shares the JSON server.
        let jsonc = Language::from_lsp_id("jsonc").expect("jsonc is a language");
        let jsonc_servers = r.for_language(jsonc);
        assert_eq!(jsonc_servers.len(), 1, "exactly one server for jsonc");
        assert_eq!(jsonc_servers[0].name, "vscode-json-language-server");
        assert_eq!(
            r.for_extension("jsonc")[0].name,
            "vscode-json-language-server"
        );
        assert_eq!(r.for_language(Language::JSON).len(), 1);

        // #1532: CSS server serves SCSS and LESS (in CSS family), not indented SASS.
        for ext in ["scss", "less"] {
            let servers = r.for_extension(ext);
            assert_eq!(servers.len(), 2, "registered servers for .{ext}");
            assert_eq!(servers[0].name, "vscode-css-language-server", ".{ext}");
            let lang = Language::from_extension(ext).unwrap();
            assert_eq!(lang.lsp_id(), ext, "didOpen says {ext}");
            assert_eq!(lang.server_family(), Language::CSS, ".{ext} family");
        }
        assert!(r.for_extension("sass").is_empty(), ".sass gets no server");
        assert_eq!(Language::CSS.server_family(), Language::CSS);
    }

    /// Bundled YAML and Bash manifests register their npm-provisioned servers
    /// and expected stdio/start invocations across their file extensions.
    #[test]
    fn bundled_manifests_register_yaml_and_bash_npm_servers() {
        let r = ServerRegistry::with_defaults();

        let yaml = r.for_language(Language::YAML);
        assert_eq!(yaml.len(), 1, "exactly one server for YAML");
        assert_eq!(yaml[0].name, "yaml-language-server");
        assert_eq!(yaml[0].command, "yaml-language-server");
        assert_eq!(yaml[0].args, ["--stdio"]);
        assert!(matches!(
            yaml[0].provision,
            Some(Provision::Npm {
                bin: "yaml-language-server",
                ..
            })
        ));
        for ext in ["yaml", "yml"] {
            assert_eq!(r.for_extension(ext)[0].name, "yaml-language-server");
        }

        let bash = r.for_language(Language::BASH);
        assert_eq!(bash.len(), 1, "exactly one server for bash");
        assert_eq!(bash[0].name, "bash-language-server");
        assert_eq!(bash[0].command, "bash-language-server");
        assert_eq!(bash[0].args, ["start"]);
        assert!(matches!(
            bash[0].provision,
            Some(Provision::Npm {
                package: "bash-language-server",
                ..
            })
        ));
        for ext in ["sh", "bash"] {
            assert_eq!(r.for_extension(ext)[0].name, "bash-language-server");
        }
    }

    /// Bundled binary-provisioned servers: taplo (TOML gz), clangd (C/C++ zip),
    /// and rust-analyzer (desktop gz targets plus Termux `pkg` fallback).
    #[test]
    fn bundled_manifests_register_binary_provisioned_servers() {
        let r = ServerRegistry::with_defaults();

        let toml = r.for_language(Language::TOML);
        assert_eq!(toml.len(), 1, "one server for toml");
        assert_eq!(toml[0].name, "taplo");
        assert_eq!(toml[0].command, "taplo");
        assert_eq!(toml[0].args, ["lsp", "stdio"]);
        assert!(matches!(
            toml[0].provision,
            Some(Provision::Binary {
                bin: "taplo",
                archive: ArchiveKind::Gz,
                ..
            })
        ));
        assert_eq!(r.for_extension("toml")[0].name, "taplo");

        for (lang, ext) in [(Language::C, "c"), (Language::CPP, "cpp")] {
            let s = r.for_language(lang);
            assert_eq!(s.len(), 1, "one server for {ext}");
            assert_eq!(s[0].name, "clangd");
            assert!(matches!(
                s[0].provision,
                Some(Provision::Binary {
                    bin: "clangd",
                    archive: ArchiveKind::Zip,
                    ..
                })
            ));
            assert_eq!(r.for_extension(ext)[0].name, "clangd");
        }

        let rust = r.for_language(Language::RUST);
        assert_eq!(rust.len(), 1, "one server for rust");
        assert_eq!(rust[0].name, "rust-analyzer");
        assert_eq!(rust[0].command, "rust-analyzer");
        let Some(Provision::Binary {
            bin,
            archive,
            bin_path,
            termux_pkg,
            targets,
            ..
        }) = &rust[0].provision
        else {
            panic!("rust-analyzer must carry a Binary provision");
        };
        assert_eq!(*bin, "rust-analyzer");
        assert_eq!(*archive, ArchiveKind::Gz);
        assert_eq!(*bin_path, None);
        assert_eq!(*termux_pkg, Some("rust-analyzer"));
        for key in [
            "macos-aarch64",
            "macos-x86_64",
            "linux-x86_64",
            "linux-aarch64",
        ] {
            assert!(
                targets
                    .iter()
                    .any(|(k, url)| *k == key && url.ends_with(".gz")),
                "rust-analyzer must have a .gz target for {key}"
            );
        }
        assert!(
            !targets.iter().any(|(k, _)| k.starts_with("android")),
            "android uses Termux pkg instead of a download target"
        );
    }

    /// Markdown registers marksman first (pinned raw binary with per-target
    /// sha256 digests, #834) beside rumdl (pinned uv tool with no default line
    /// length unless the project sets one, #851/#1158).
    #[test]
    fn bundled_manifests_register_markdown_marksman_and_rumdl() {
        let r = ServerRegistry::with_defaults();
        let md = r.for_language(Language::MARKDOWN);
        let names: Vec<&str> = md.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            ["marksman", "rumdl"],
            "marksman first, so it keeps shared capabilities"
        );

        let marksman = &md[0];
        assert_eq!(marksman.command, "marksman");
        assert_eq!(marksman.args, ["server"]);
        assert_eq!(marksman.initialization_options, None);
        let Some(Provision::Binary {
            bin,
            archive,
            bin_path,
            termux_pkg,
            targets,
            sha256,
        }) = &marksman.provision
        else {
            panic!("marksman must carry a Binary provision");
        };
        assert_eq!(*bin, "marksman");
        assert_eq!(*archive, ArchiveKind::Raw);
        assert_eq!(*bin_path, None);
        assert_eq!(*termux_pkg, Some("marksman"));
        let keys: Vec<&str> = targets.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["linux-aarch64", "linux-x86_64", "macos"]);
        for (key, _) in targets.iter() {
            let digest = sha256.iter().find(|(k, _)| k == key).map(|(_, d)| *d);
            assert!(
                digest.is_some_and(|d| d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit())),
                "{key} must pin a sha256: {digest:?}"
            );
        }
        assert_eq!(sha256.len(), targets.len());
        for ext in ["md", "markdown"] {
            assert_eq!(r.for_extension(ext)[0].name, "marksman");
        }

        let rumdl = &md[1];
        assert_eq!(rumdl.command, "rumdl");
        assert_eq!(rumdl.args, ["server"]);
        assert_eq!(rumdl.name, crate::markdown_lint::SUPERSEDED_BY);
        assert_eq!(
            rumdl.provision,
            Some(Provision::Uv {
                package: "rumdl",
                version: Some("0.2.77"),
                bin: "rumdl",
                termux_pkg: None,
            })
        );
        assert_eq!(
            rumdl.initialization_options,
            Some(serde_json::json!({
                "configurationPreference": "filesystemFirst",
                "settings": { "lineLength": 0 }
            }))
        );
    }

    /// User manifests register new languages with zero Rust changes, and CodeQL
    /// is opt-in (#578/#1842) using the PATH-only CodeQL CLI language server.
    #[test]
    fn user_manifests_extend_and_codeql_is_opt_in() {
        const ZIG: &str = r#"
id = "lsp-zig"
name = "Zig"
api_version = 1
[[languages]]
id = "zig"
extensions = ["zig", "zon"]
root_markers = ["build.zig", "build.zig.zon"]
[[language_servers]]
name = "zls"
command = "zls"
args = []
language = "zig"
priority = 0
"#;
        let only_zig = ServerRegistry::from_manifest_sources(&[ZIG]);
        let zig = only_zig.for_language(Language("zig"));
        assert_eq!(zig.len(), 1);
        assert_eq!(zig[0].name, "zls");
        assert_eq!(zig[0].command, "zls");

        let mixed = ServerRegistry::with_user_extensions(&[ZIG]);
        assert_eq!(mixed.for_language(Language("zig"))[0].name, "zls");
        assert_eq!(mixed.for_language(Language::RUST)[0].name, "rust-analyzer");

        // CodeQL is absent until added as a user extension (#1842).
        let base = ServerRegistry::with_user_extensions(&[]);
        assert!(base.for_language(Language("ql")).is_empty());
        assert!(base.for_extension("ql").is_empty());

        let with_ql = ServerRegistry::with_user_extensions(&[CODEQL]);
        let ql = with_ql.for_language(Language("ql"));
        assert_eq!(ql.len(), 1, "exactly one server for ql");
        assert_eq!(ql[0].name, "codeql");
        assert_eq!(ql[0].command, "codeql");
        assert_eq!(
            ql[0].args,
            ["execute", "language-server", "--check-errors", "ON_CHANGE"]
        );
        assert!(ql[0].provision.is_none(), "the CodeQL CLI is PATH-only");
    }

    /// `with_user_extensions_filtered` drops disabled bundled or user
    /// extensions without affecting others, and skips unparseable user
    /// manifests without panicking (#1842).
    #[test]
    fn filtered_registry_skips_disabled_and_unparseable_extensions() {
        let disabled_py = BTreeSet::from(["lsp-python".to_string()]);
        let r = ServerRegistry::with_user_extensions_filtered(&[], &disabled_py);
        assert!(
            r.for_language(Language::PYTHON).is_empty(),
            "disabled lsp-python must register no Python server"
        );
        assert_eq!(
            r.for_language(Language::RUST)[0].name,
            "rust-analyzer",
            "disabling one extension must not affect others"
        );

        let disabled_ql = BTreeSet::from(["codeql".to_string()]);
        let r = ServerRegistry::with_user_extensions_filtered(&[CODEQL], &disabled_ql);
        assert!(r.for_language(Language("ql")).is_empty());

        let r = ServerRegistry::with_user_extensions_filtered(
            &["id = \"half-written\"\n[[language_servers]"],
            &BTreeSet::new(),
        );
        let py_names: Vec<_> = r
            .for_language(Language::PYTHON)
            .iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(py_names, ["ty", "basedpyright", "ruff"]);
    }

    /// #2276: Angular language server activates as an additive server on HTML
    /// and TypeScript only in Angular workspaces (angular.json, .angular-cli.json,
    /// or `@angular/core` in package.json), and stays silent in plain workspaces.
    #[test]
    fn bundled_manifest_gates_angular_language_server_by_workspace() {
        let r = ServerRegistry::with_defaults();
        let plain = tempfile::tempdir().unwrap();
        let plain_html: Vec<&str> = r
            .configs_for_root(Language::HTML, plain.path())
            .into_iter()
            .map(|(c, _)| c.name)
            .collect();
        assert_eq!(plain_html, vec!["vscode-html-language-server"]);

        let ng_marker = tempfile::tempdir().unwrap();
        std::fs::write(ng_marker.path().join("angular.json"), "{}").unwrap();
        let html_active = r.configs_for_root(Language::HTML, ng_marker.path());
        assert_eq!(
            html_active
                .iter()
                .map(|(c, add)| (c.name, *add))
                .collect::<Vec<_>>(),
            vec![
                ("vscode-html-language-server", false),
                ("angular-language-server", true),
            ]
        );
        let ts_active = r.configs_for_root(Language::TYPESCRIPT, ng_marker.path());
        assert_eq!(
            ts_active
                .iter()
                .map(|(c, add)| (c.name, *add))
                .collect::<Vec<_>>(),
            vec![
                ("vtsls", false),
                ("vscode-eslint-language-server", false),
                ("angular-language-server", true)
            ]
        );
        let ng = &html_active[1].0;
        assert_eq!(ng.command, "ngserver");
        assert!(ng.args.contains(&"--stdio".to_string()));
        assert!(ng.args.contains(&"--tsProbeLocations".to_string()));
        assert!(ng.args.contains(&"--ngProbeLocations".to_string()));
        assert!(matches!(
            ng.provision,
            Some(crate::lsp::install::Provision::Npm {
                package: "@angular/language-server",
                bin: "ngserver",
                ..
            })
        ));

        // package.json `@angular/core` also activates without angular.json
        // (e.g. library packages or Vite/Analog Angular apps).
        let ng_pkg = tempfile::tempdir().unwrap();
        std::fs::write(
            ng_pkg.path().join("package.json"),
            r#"{"dependencies":{"@angular/core":"^21.0.0"}}"#,
        )
        .unwrap();
        assert!(
            r.configs_for_root(Language::HTML, ng_pkg.path())
                .iter()
                .any(|(c, add)| c.name == "angular-language-server" && *add)
        );

        // Disabling `lsp-angular` drops it even inside an Angular project.
        let mut disabled = std::collections::BTreeSet::new();
        disabled.insert("lsp-angular".to_string());
        let filtered = ServerRegistry::with_user_extensions_filtered(&[], &disabled);
        assert!(
            !filtered
                .configs_for_root(Language::HTML, ng_marker.path())
                .iter()
                .any(|(c, _)| c.name == "angular-language-server")
        );
    }

    /// Keep framework probes inside the owning workspace. Missing or malformed
    /// manifests and folders with marker names must not opt the user in.
    #[test]
    fn framework_detection_is_bounded_and_uses_exact_dependencies() {
        let root = tempfile::tempdir().unwrap();
        let inner = root.path().join("site");
        std::fs::create_dir_all(inner.join("tailwind.config.js")).unwrap();
        std::fs::write(root.path().join("angular.json"), "{}").unwrap();
        let registry = ServerRegistry::with_defaults();
        for contents in [
            "{",
            r#"{"scripts":{"build":"tailwindcss"},"devDependencies":{"tailwindcss-animate":"*"}} "#,
        ] {
            std::fs::write(inner.join("package.json"), contents).unwrap();
            assert_eq!(registry.configs_for_root(Language::HTML, &inner).len(), 1);
            assert_eq!(
                registry
                    .configs_for_root_within(Language::HTML, root.path(), &inner)
                    .len(),
                1
            );
        }
        std::fs::write(
            inner.join("package.json"),
            r#"{"optionalDependencies":{"tailwindcss":"4"}}"#,
        )
        .unwrap();
        let enabled = registry.configs_for_root(Language::HTML, &inner);
        assert_eq!(enabled.len(), 2);
        assert_eq!(enabled[1].0.name, "tailwindcss-language-server");
        let disabled = BTreeSet::from(["lsp-tailwindcss".to_owned()]);
        let filtered = ServerRegistry::with_user_extensions_filtered(&[], &disabled);
        assert_eq!(filtered.configs_for_root(Language::HTML, &inner).len(), 1);
    }

    /// #2276: Tailwind CSS language server activates as an additive server on
    /// HTML/CSS/SCSS/LESS/JS/JSX/TS/TSX/Vue/Svelte when `tailwind.config.*` or
    /// a `tailwindcss` package dependency exists (covering v3 and v4), and
    /// supports monorepo ancestor rooting.
    #[test]
    fn bundled_manifest_gates_tailwindcss_language_server_for_v3_v4_and_monorepos() {
        let r = ServerRegistry::with_defaults();
        let plain = tempfile::tempdir().unwrap();
        assert!(
            !r.configs_for_root(Language::CSS, plain.path())
                .iter()
                .any(|(c, _)| c.name == "tailwindcss-language-server")
        );

        // Tailwind v3 via tailwind.config.ts
        let tw3 = tempfile::tempdir().unwrap();
        std::fs::write(tw3.path().join("tailwind.config.ts"), "export default {}").unwrap();
        for lang in [
            Language::HTML,
            Language::CSS,
            Language("scss"),
            Language("less"),
            Language::JAVASCRIPT,
            Language::JSX,
            Language::TYPESCRIPT,
            Language::TSX,
            Language("vue"),
            Language("svelte"),
        ] {
            let active = r.configs_for_root(lang, tw3.path());
            let tw = active
                .iter()
                .find(|(c, _)| c.name == "tailwindcss-language-server")
                .unwrap_or_else(|| panic!("tailwind missing for {}", lang.lsp_id()));
            assert!(tw.1, "tailwind must be additive for {}", lang.lsp_id());
            assert!(matches!(
                tw.0.provision,
                Some(crate::lsp::install::Provision::Npm {
                    package: "@tailwindcss/language-server",
                    bin: "tailwindcss-language-server",
                    ..
                })
            ));
        }

        // Tailwind v4 via package.json (`tailwindcss` / `@tailwindcss/vite`, no config file)
        let tw4 = tempfile::tempdir().unwrap();
        std::fs::write(
            tw4.path().join("package.json"),
            r#"{"devDependencies":{"@tailwindcss/vite":"^4.0.0"}}"#,
        )
        .unwrap();
        assert!(
            r.configs_for_root(Language::TSX, tw4.path())
                .iter()
                .any(|(c, add)| c.name == "tailwindcss-language-server" && *add)
        );

        // Angular + Tailwind together on HTML: primary HTML + Angular + Tailwind.
        let both = tempfile::tempdir().unwrap();
        std::fs::write(both.path().join("angular.json"), "{}").unwrap();
        std::fs::write(
            both.path().join("package.json"),
            r#"{"dependencies":{"@angular/core":"^21.0.0","tailwindcss":"^4.0.0"}}"#,
        )
        .unwrap();
        let names: Vec<(&str, bool)> = r
            .configs_for_root(Language::HTML, both.path())
            .into_iter()
            .map(|(c, add)| (c.name, add))
            .collect();
        assert_eq!(
            names,
            vec![
                ("vscode-html-language-server", false),
                ("angular-language-server", true),
                ("tailwindcss-language-server", true),
            ]
        );

        // Monorepo: sub-app `apps/web` has angular.json while workspace root doesn't;
        // conditional_root_for anchors HTML inside apps/web, and hoisted root
        // matches via configs_for_root_within.
        let mono = tempfile::tempdir().unwrap();
        let web = mono.path().join("apps").join("web");
        let tpl = web.join("src").join("app.component.html");
        std::fs::create_dir_all(tpl.parent().unwrap()).unwrap();
        std::fs::write(web.join("angular.json"), "{}").unwrap();
        assert_eq!(
            r.conditional_root_for(Language::HTML, &tpl, mono.path()),
            Some(web.clone())
        );

        let hoisted = tempfile::tempdir().unwrap();
        let pkg = hoisted.path().join("projects").join("admin");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(hoisted.path().join("angular.json"), "{}").unwrap();
        assert!(
            r.configs_for_root_within(Language::TYPESCRIPT, &pkg, hoisted.path())
                .iter()
                .any(|(c, _)| c.name == "angular-language-server")
        );
    }
}

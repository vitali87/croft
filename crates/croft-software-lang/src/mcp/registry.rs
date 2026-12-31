//! Data-driven MCP command/server registry.
//!
//! Mirrors `lsp::registry` and `dap::registry`: the palette commands a sidecar
//! extension contributes, and the servers that back them, are read from
//! `[[commands]]` / `[[mcp_servers]]` blocks in the bundled + user extension
//! manifests, skipping any extension disabled in the Extensions panel.
//!
//! Two reads serve two phases. [`contributed_commands_in_dir`] is the eager list the
//! command palette registers at startup (so a command is discoverable before its
//! server ever spawns). [`resolve_command_in_dir`] is the lazy lookup the app runs when
//! a command is invoked: it returns the tool to call plus the spawn intent for
//! its server (program/args/env and the pinned [`Provision`]), which the app
//! then ensures-installed and spawns. A command whose extension is disabled
//! resolves to nothing.
//!
//! Which extensions are disabled is the caller's: the app passes its own set,
//! the one the Extensions panel shows and saves to the active profile, so the
//! palette, the Explorer's viewer row and running a command all agree with the
//! panel (#2076).

use std::collections::BTreeSet;
use std::path::Path;

use crate::ext_manifest::{self as manifest, CommandDecl, ExtensionManifest, McpServerDecl};
use crate::lsp::install::Provision;

/// A contributed palette command's identity, for eager registration. The
/// `ext_id` is the contributing extension (the disabled-toggle key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributedCommand {
    pub ext_id: String,
    pub id: String,
    pub title: String,
}

/// How to spawn a contributed command's MCP server: the program line, the
/// least-privilege env, and the pinned provisioning when it isn't on PATH.
#[derive(Debug, Clone)]
pub struct ServerSpawn {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
    pub provision: Option<Provision>,
}

/// A fully-resolved command ready to execute: which tool to call on which
/// (spawnable) server, and whether to collect a prompt argument first.
#[derive(Debug, Clone)]
pub struct ResolvedCommand {
    pub ext_id: String,
    pub command_id: String,
    pub title: String,
    pub tool: String,
    /// The tool argument name the collected input fills (paired with `prompt`).
    pub arg: Option<String>,
    pub prompt: Option<String>,
    pub server: ServerSpawn,
    /// The sha256 of the manifest this was read from: what a consent is given
    /// for.
    pub manifest_sha256: String,
}

fn server_spawn(decl: &McpServerDecl) -> ServerSpawn {
    ServerSpawn {
        id: decl.id.clone(),
        command: decl.command.clone(),
        args: decl.args.clone(),
        env: decl.env.clone(),
        provision: decl.provision.as_ref().map(|p| p.to_provision()),
    }
}

/// Every manifest source, with the user extensions read from under an
/// explicit config dir: the app carries the dir it was built with, so a
/// test can seed a scratch dir instead of mutating the process-wide
/// environment (which races sibling tests).
///
/// Under test the developer's own config dir gives no user extensions: an
/// app a test builds carries that dir, and an extension the developer
/// installed must never steer a test's palette, menus or snapshots (#624,
/// #2218). A test that wants one seeds a scratch dir.
fn all_sources_in_dir(config_dir: &Path) -> Vec<String> {
    let mut sources: Vec<String> = manifest::BUNDLED_MANIFESTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    if crate::in_test_harness() && config_dir == crate::paths::config_dir() {
        return sources;
    }
    sources.extend(manifest::read_extension_sources(
        &config_dir.join("extensions"),
    ));
    sources
}

/// Pure: every contributed command across `sources` whose extension is enabled,
/// in source order (bundled before user).
fn contributed_in(sources: &[String], disabled: &BTreeSet<String>) -> Vec<ContributedCommand> {
    sources
        .iter()
        .filter_map(|s| manifest::parse(s).ok())
        .filter(|m| !disabled.contains(&m.id))
        .flat_map(|m| {
            let ext_id = m.id;
            m.commands.into_iter().map(move |c| ContributedCommand {
                ext_id: ext_id.clone(),
                id: c.id,
                title: c.title,
            })
        })
        .collect()
}

/// Pure: resolve `command_id` to its tool + spawnable server, skipping disabled
/// extensions. The server is looked up by id within the SAME manifest that
/// declares the command (an extension backs its own commands). First match wins.
fn resolve_in(
    sources: &[String],
    disabled: &BTreeSet<String>,
    command_id: &str,
) -> Option<ResolvedCommand> {
    for src in sources {
        let Ok(m) = manifest::parse(src) else {
            continue;
        };
        if disabled.contains(&m.id) {
            continue;
        }
        let Some(cmd) = m.commands.iter().find(|c| c.id == command_id) else {
            continue;
        };
        let server = m.mcp_servers.iter().find(|s| s.id == cmd.server)?;
        return Some(resolved(src, &m.id, cmd, server));
    }
    None
}

fn resolved(src: &str, ext_id: &str, cmd: &CommandDecl, server: &McpServerDecl) -> ResolvedCommand {
    ResolvedCommand {
        ext_id: ext_id.to_string(),
        command_id: cmd.id.clone(),
        title: cmd.title.clone(),
        tool: cmd.tool.clone(),
        arg: cmd.arg.clone(),
        prompt: cmd.prompt.clone(),
        server: server_spawn(server),
        manifest_sha256: crate::net::sha256_hex(src.as_bytes()),
    }
}

/// One `[[viewers]]` entry from an enabled extension (#465): a terminal
/// program that opens a file kind in a pane of its own.
#[derive(Clone)]
pub struct ContributedViewer {
    pub ext_id: String,
    pub id: String,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub extensions: Vec<String>,
    pub provision: Option<crate::lsp::install::Provision>,
    /// Set when it is the extension's own program (#3095), which opens the
    /// file in croft instead of running in a pane: as a document or a tree if
    /// `id` is [`DOCUMENT_VIEWER`] or [`TREE_VIEWER`], and as tables otherwise.
    /// The ones with [`CHECKER`] and [`COLORER`] open nothing: they report a
    /// file's problems, and color its code.
    pub program: Option<ExtensionManifest>,
    /// As in [`ResolvedCommand`].
    pub manifest_sha256: String,
}

/// The ids of the viewers an extension's program is, beside its `[[viewers]]`.
const TABLE_VIEWER: &str = "tables";
pub const DOCUMENT_VIEWER: &str = "documents";
pub const TREE_VIEWER: &str = "trees";
pub const CHECKER: &str = "problems";
pub const COLORER: &str = "syntax";

/// The viewers `m`'s own program is, `sha256` being its manifest's: one for the
/// files it opens as tables, one for documents and one for trees,
/// the checker of those it finds problems in, and the colorer of those written
/// in its languages.
fn program_viewers(m: &ExtensionManifest, sha256: &str) -> Vec<ContributedViewer> {
    let Some(runtime) = &m.runtime else {
        return Vec::new();
    };
    let colored = (m.grammars.iter()).filter(|g| runtime.syntax.contains(&g.id));
    let code: Vec<String> = colored.flat_map(|g| g.extensions.clone()).collect();
    let kinds = [
        (TABLE_VIEWER, &runtime.tables),
        (DOCUMENT_VIEWER, &runtime.documents),
        (TREE_VIEWER, &runtime.trees),
        (CHECKER, &runtime.problems),
        (COLORER, &code),
    ];
    let opens_some =
        |(id, opens): &&(&str, &Vec<String>)| ![CHECKER, COLORER].contains(id) && !opens.is_empty();
    let several = kinds.iter().filter(opens_some).count() > 1;
    let opened = kinds.into_iter().filter(|(_, opens)| !opens.is_empty());
    let viewer = |(id, opens): (&str, &Vec<String>)| ContributedViewer {
        ext_id: m.id.clone(),
        id: String::from(id),
        // The palette lists each.
        label: match id {
            DOCUMENT_VIEWER if several => format!("Open with {} as a document", m.name),
            CHECKER => format!("Check with {}", m.name),
            COLORER => format!("Color code with {}", m.name),
            TREE_VIEWER if several => format!("Open with {} as a tree", m.name),
            _ => format!("Open with {}", m.name),
        },
        command: runtime.program.clone(),
        args: vec![String::from("{file}")],
        extensions: opens.iter().map(|e| e.to_lowercase()).collect(),
        provision: None,
        program: Some(m.clone()),
        manifest_sha256: sha256.to_string(),
    };
    opened.map(viewer).collect()
}

impl ContributedViewer {
    /// The viewer's identity across extensions: `<extension id>/<viewer id>`.
    /// Two extensions may both declare a viewer called `csvlens`; the palette
    /// row, the dispatch and the managed install are keyed on this so they
    /// cannot collide or share state.
    pub fn key(&self) -> String {
        format!("{}/{}", self.ext_id, self.id)
    }

    /// The program that will run, for the consent prompt to name: the whole
    /// path of an extension's own, which is under `store` once it is installed.
    pub fn program_path(&self, store: &Path) -> Result<String, String> {
        let Some(manifest) = &self.program else {
            return Ok(self.command.clone());
        };
        crate::ext_payload::program(store, manifest, &self.manifest_sha256)
            .map(|path| crate::paths::abbreviate_home(&path))
            .map_err(|e| e.to_string())
    }

    /// The name croft's managed install of this viewer's binary lives under
    /// (`~/.croft/servers/<name>/`): the key itself, so the install dir is
    /// nested `<extension>/<viewer>` and two extensions' same-named viewers
    /// never share one. Unambiguous because ids may not contain `/` (the
    /// manifest parser refuses them), which a joined-with-a-hyphen name was
    /// not: `alpha-x`/`y` and `alpha`/`x-y` folded into one directory.
    pub fn install_name(&self) -> String {
        self.key()
    }
}

/// One explicitly opened panel. Keep the exact manifest behind a picker row
/// even when two installed extensions contribute the same panel name.
#[derive(Clone)]
pub struct ContributedWebview {
    pub manifest: std::sync::Arc<ExtensionManifest>,
    pub manifest_sha256: String,
    pub panel: manifest::WebviewDecl,
}

/// Enumerate enabled panels without loading or starting the programs.
pub fn webviews_in_dir(config_dir: &Path, disabled: &BTreeSet<String>) -> Vec<ContributedWebview> {
    let mut rows = Vec::new();
    for source in all_sources_in_dir(config_dir) {
        let Ok(manifest) = manifest::parse_shared(&source) else {
            continue;
        };
        let Some(runtime) = &manifest.runtime else {
            continue;
        };
        if disabled.contains(&manifest.id) || runtime.webviews.is_empty() {
            continue;
        }
        let sha = crate::net::sha256_hex(source.as_bytes());
        for panel in &runtime.webviews {
            rows.push(ContributedWebview {
                manifest: manifest.clone(),
                manifest_sha256: sha.clone(),
                panel: panel.clone(),
            });
        }
    }
    rows
}

/// Palette command id for a viewer: `viewer:<extension id>/<viewer id>`.
pub const VIEWER_COMMAND_PREFIX: &str = "viewer:";

/// Pure: every viewer across `sources` whose extension is enabled, in
/// source order. Extensions are lower-cased once here so a lookup is a
/// plain comparison.
fn viewers_in(sources: &[String], disabled: &BTreeSet<String>) -> Vec<ContributedViewer> {
    sources
        .iter()
        .filter_map(|s| Some((s, manifest::parse(s).ok()?)))
        .filter(|(_, m)| !disabled.contains(&m.id))
        .filter(|(_, m)| !m.viewers.is_empty() || m.runtime.is_some())
        .flat_map(|(s, m)| {
            let sha256 = crate::net::sha256_hex(s.as_bytes());
            let program = program_viewers(&m, &sha256);
            let ext_id = m.id;
            let panes = m.viewers.into_iter().map(move |v| ContributedViewer {
                ext_id: ext_id.clone(),
                id: v.id,
                label: v.label,
                command: v.command,
                // The tool must always be handed the file: an arg list with
                // no `{file}` gets it appended, and no args at all means just
                // the file, so a manifest cannot open a pane and omit the
                // document the user chose.
                args: {
                    let mut args = v.args;
                    if !args.iter().any(|a| a.contains("{file}")) {
                        args.push(String::from("{file}"));
                    }
                    args
                },
                extensions: v.extensions.iter().map(|e| e.to_lowercase()).collect(),
                provision: v.provision.as_ref().map(|p| p.to_provision()),
                program: None,
                manifest_sha256: sha256.clone(),
            });
            program.into_iter().chain(panes)
        })
        .collect()
}

/// Pure: the first enabled viewer offered for `path`'s extension, compared
/// case-insensitively (`data.CSV` is a CSV).
fn viewer_for_path_in(
    sources: &[String],
    disabled: &BTreeSet<String>,
    path: &std::path::Path,
) -> Option<ContributedViewer> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    viewers_in(sources, disabled)
        .into_iter()
        .find(|v| v.extensions.contains(&ext))
}

/// Pure: the palette rows for every enabled viewer, titled
/// `<extension id>: <label>` with id `viewer:<extension id>/<viewer id>`.
fn viewer_commands_in(sources: &[String], disabled: &BTreeSet<String>) -> Vec<ContributedCommand> {
    viewers_in(sources, disabled)
        .into_iter()
        .map(|v| ContributedCommand {
            title: format!("{}: {}", v.ext_id, v.label),
            id: format!("{VIEWER_COMMAND_PREFIX}{}", v.key()),
            ext_id: v.ext_id,
        })
        .collect()
}

/// The enabled viewer for `path`, if any extension contributes one.
/// `disabled` is the app's own set, the one the Extensions panel shows and
/// saves to the active profile (#2076); the extensions are read from under
/// `config_dir`.
pub fn viewer_for_path_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
    path: &Path,
) -> Option<ContributedViewer> {
    viewer_for_path_in(&all_sources_in_dir(config_dir), disabled, path)
}

/// The enabled programs that check `path` for problems; `disabled` as for
/// [`viewer_for_path_in_dir`]. Asked at each save, so only the manifests that
/// name the word are read as TOML.
pub fn checkers_for_path_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
    path: &Path,
) -> Vec<ContributedViewer> {
    let Some(ext) = path.extension() else {
        return Vec::new();
    };
    let ext = ext.to_string_lossy().to_lowercase();
    let mut sources = all_sources_in_dir(config_dir);
    sources.retain(|s| s.contains(CHECKER));
    let mut found = viewers_in(&sources, disabled);
    found.retain(|v| v.program.is_some() && v.id == CHECKER && v.extensions.contains(&ext));
    found
}

/// Pure: the enabled viewer whose [`ContributedViewer::key`] is `key`.
fn viewer_by_key_in(
    sources: &[String],
    disabled: &BTreeSet<String>,
    key: &str,
) -> Option<ContributedViewer> {
    viewers_in(sources, disabled)
        .into_iter()
        .find(|v| v.key() == key)
}

/// The enabled viewer with this key (`<extension id>/<viewer id>`), if any,
/// read from under an explicit config dir; `disabled` as for
/// [`viewer_for_path_in_dir`].
pub fn viewer_by_id_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
    key: &str,
) -> Option<ContributedViewer> {
    viewer_by_key_in(&all_sources_in_dir(config_dir), disabled, key)
}

/// Palette rows for the enabled viewers; `disabled` as for
/// [`viewer_for_path_in_dir`].
pub fn contributed_viewer_commands_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
) -> Vec<ContributedCommand> {
    viewer_commands_in(&all_sources_in_dir(config_dir), disabled)
}

/// The contributed commands to register eagerly in the palette (enabled
/// extensions only), with the manifests read fresh from under `config_dir`;
/// `disabled` as for [`viewer_for_path_in_dir`], so the palette lists what
/// [`resolve_command_in_dir`] runs. Invoked when the palette is built, not
/// on a hot path.
pub fn contributed_commands_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
) -> Vec<ContributedCommand> {
    contributed_in(&all_sources_in_dir(config_dir), disabled)
}

/// The ids of the commands extension `ext_id` declares, enabled or not,
/// read from under an explicit config dir.
pub fn command_ids_of_in_dir(config_dir: &Path, ext_id: &str) -> Vec<String> {
    contributed_in(&all_sources_in_dir(config_dir), &BTreeSet::new())
        .into_iter()
        .filter(|c| c.ext_id == ext_id)
        .map(|c| c.id)
        .collect()
}

/// Everything the extension with the manifest of this `sha256` can start, for one
/// that brings a program of its own (in `store`): a consent covers the whole
/// extension, so the question names them all. Empty for the others, whose
/// question names what it is about.
pub fn all_it_runs_in_dir(config_dir: &Path, sha256: &str, store: &Path) -> Vec<String> {
    // Two manifests can have one id, and the consent is for one of them.
    let sources = all_sources_in_dir(config_dir);
    let Some((source, m)) = (sources.iter())
        .find(|s| crate::net::sha256_hex(s.as_bytes()) == sha256)
        .and_then(|s| Some((s, manifest::parse(s).ok()?)))
        .filter(|(_, m)| m.runtime.is_some())
    else {
        return Vec::new();
    };
    let line = |command: &str, args: &[String], provision: Option<&Provision>| {
        let line = (std::iter::once(command).chain(args.iter().map(String::as_str)))
            .collect::<Vec<_>>()
            .join(" ");
        match provision {
            Some(p) => format!("{line} (runs {})", crate::lsp::install::origin(p)),
            None => line,
        }
    };
    let servers = m.mcp_servers.iter().map(|s| {
        let provision = s.provision.as_ref().map(|p| p.to_provision());
        line(&s.command, &s.args, provision.as_ref())
    });
    let viewers = viewers_in(std::slice::from_ref(source), &BTreeSet::new());
    let viewers = viewers.iter().map(|v| {
        // Its whole path also while an install has it out of its place: a yes
        // is for it too.
        let program = (v.program.as_ref())
            .and_then(|m| crate::ext_payload::place(store, m, &v.manifest_sha256).ok())
            .map_or_else(|| v.command.clone(), |p| crate::paths::abbreviate_home(&p));
        // Its own program is told the file later, not started with it.
        let args = if v.program.is_some() {
            &[][..]
        } else {
            &v.args
        };
        line(&program, args, v.provision.as_ref())
    });
    let mut all: Vec<String> = servers.chain(viewers).collect();
    // A program may supply only webviews, with no file viewer.
    if m.runtime.as_ref().is_some_and(|r| !r.webviews.is_empty())
        && let Ok(path) = crate::ext_payload::place(store, &m, sha256)
    {
        let display = crate::paths::abbreviate_home(&path);
        if !all.contains(&display) {
            all.push(display);
        }
    }
    // A program that shows files in several ways is one program.
    all.dedup();
    all
}

/// Resolve a palette command id to its server and tool, reading the
/// extensions under an explicit config dir; `disabled` as for
/// [`viewer_for_path_in_dir`].
pub fn resolve_command_in_dir(
    config_dir: &Path,
    disabled: &BTreeSet<String>,
    command_id: &str,
) -> Option<ResolvedCommand> {
    resolve_in(&all_sources_in_dir(config_dir), disabled, command_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSVLENS: &str = r#"id = "csvlens"
name = "csvlens"
description = "Browse CSV and TSV files in csvlens, a terminal spreadsheet viewer."
builtin = false
api_version = 1

[[viewers]]
id = "csvlens"
label = "Open in csvlens"
command = "csvlens"
args = ["{file}"]
extensions = ["csv", "tsv"]
provision = { kind = "binary", bin = "csvlens", archive = "tar.xz", targets = { "macos-aarch64" = "https://example.invalid/csvlens-aarch64-apple-darwin.tar.xz" } }
"#;

    /// Two enabled extensions may both declare a viewer called `csvlens`
    /// (#485 review): their palette rows, dispatch keys and install names
    /// must stay distinct, or picking the second runs the first.
    #[test]
    fn viewers_from_two_extensions_with_the_same_id_stay_distinct() {
        let alpha = CSVLENS.replace("id = \"csvlens\"\nname", "id = \"alpha\"\nname");
        let beta = CSVLENS
            .replace("id = \"csvlens\"\nname", "id = \"beta\"\nname")
            .replace("command = \"csvlens\"", "command = \"beta-bin\"")
            .replace("bin = \"csvlens\"", "bin = \"beta-bin\"");
        let sources = vec![alpha, beta];
        let none = BTreeSet::new();
        let ids: Vec<String> = viewer_commands_in(&sources, &none)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, vec!["viewer:alpha/csvlens", "viewer:beta/csvlens"]);
        let picked = viewer_by_key_in(&sources, &none, "beta/csvlens").expect("beta's viewer");
        assert_eq!(
            picked.command, "beta-bin",
            "the second row runs the second extension's tool"
        );
        let keys: BTreeSet<String> = viewers_in(&sources, &none)
            .iter()
            .map(|v| v.key())
            .collect();
        assert_eq!(
            keys.len(),
            2,
            "install and dispatch identities do not collide"
        );
    }

    /// The managed install dir must be unambiguous across extensions:
    /// `alpha-x`/`y` and `alpha`/`x-y` are different viewers and must not
    /// share a directory, however their ids are spelled.
    #[test]
    fn install_names_cannot_collide_across_extensions() {
        let mk = |ext: &str, id: &str| ContributedViewer {
            ext_id: ext.into(),
            id: id.into(),
            label: String::new(),
            command: String::new(),
            args: Vec::new(),
            extensions: Vec::new(),
            provision: None,
            program: None,
            manifest_sha256: String::new(),
        };
        assert_ne!(
            mk("alpha-x", "y").install_name(),
            mk("alpha", "x-y").install_name(),
            "hyphenated ids do not fold into one name"
        );
    }

    /// A viewer whose args name no `{file}` would open its pane without the
    /// document (#485 review): the file is appended so the tool always gets
    /// it, and an empty arg list means just the file.
    #[test]
    fn a_viewer_without_a_file_placeholder_gets_the_file_appended() {
        let none = BTreeSet::new();
        let bare = CSVLENS.replace("args = [\"{file}\"]\n", "");
        let v = &viewers_in(&[bare], &none)[0];
        assert_eq!(
            v.args,
            vec!["{file}"],
            "no args at all means the file alone"
        );
        let flagged = CSVLENS.replace("args = [\"{file}\"]", "args = [\"--no-headers\"]");
        let v = &viewers_in(&[flagged], &none)[0];
        assert_eq!(
            v.args,
            vec!["--no-headers", "{file}"],
            "the file follows the declared flags"
        );
    }

    /// #465: a viewer is offered for its file kinds, case-insensitively, and
    /// only while its extension is enabled; it reaches the palette as one row.
    #[test]
    fn an_enabled_viewer_is_offered_for_its_file_kinds_and_a_disabled_one_is_not() {
        let sources = vec![CSVLENS.to_string()];
        let none = BTreeSet::new();
        let v = viewer_for_path_in(&sources, &none, std::path::Path::new("/tmp/data.CSV"))
            .expect("csv is one of the viewer's kinds");
        assert_eq!(
            (v.ext_id.as_str(), v.id.as_str(), v.command.as_str()),
            ("csvlens", "csvlens", "csvlens")
        );
        assert_eq!(v.args, vec!["{file}"]);
        assert!(
            viewer_for_path_in(&sources, &none, std::path::Path::new("/tmp/notes.md")).is_none(),
            "a kind no viewer claims gets nothing"
        );
        let disabled: BTreeSet<String> = ["csvlens".to_string()].into_iter().collect();
        assert!(
            viewer_for_path_in(&sources, &disabled, std::path::Path::new("/tmp/data.csv"))
                .is_none(),
            "a disabled extension contributes nothing"
        );
        let cmds = viewer_commands_in(&sources, &none);
        assert_eq!(cmds.len(), 1, "one palette row per viewer");
        assert_eq!(
            (
                cmds[0].ext_id.as_str(),
                cmds[0].id.as_str(),
                cmds[0].title.as_str()
            ),
            (
                "csvlens",
                "viewer:csvlens/csvlens",
                "csvlens: Open in csvlens"
            )
        );
        assert!(viewer_commands_in(&sources, &disabled).is_empty());
    }

    const FETCH: &str = r#"
id = "mcp-fetch"
name = "Fetch"
api_version = 1
[[mcp_servers]]
id = "fetch"
command = "mcp-server-fetch"
provision = { kind = "uv", package = "mcp-server-fetch", version = "0.1.0", bin = "mcp-server-fetch" }
[[commands]]
id = "fetch.url"
title = "Fetch: URL to Markdown"
server = "fetch"
tool = "fetch"
prompt = "URL"
"#;

    #[test]
    fn webviews_follow_manifest_identity_and_disabled_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let ext = config.join("extensions/metrics");
        std::fs::create_dir_all(&ext).unwrap();
        let manifest = "id='metrics'\nname='Metrics'\nversion='1.0'\napi_version=2\n[runtime]\nprogram='run'\n[[runtime.webviews]]\nid='summary'\ntitle='Summary'\n[[runtime.webviews]]\nid='details'\ntitle='Details'\nmessages=true\n";
        let sha = crate::net::sha256_hex(manifest.as_bytes());
        std::fs::write(ext.join("extension.toml"), manifest).unwrap();
        let found = webviews_in_dir(config, &BTreeSet::new());
        let rows: Vec<_> = found
            .iter()
            .filter(|v| v.manifest.id == "metrics")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].manifest_sha256, sha);
        assert_eq!(rows[0].panel.id, "summary");
        assert!(!rows[0].panel.messages);
        assert!(rows[1].panel.messages);
        let disabled = BTreeSet::from(["metrics".to_string()]);
        assert!(
            !webviews_in_dir(config, &disabled)
                .iter()
                .any(|v| v.manifest.id == "metrics")
        );
        let runs = all_it_runs_in_dir(config, &sha, &config.join("store"));
        assert_eq!(runs.len(), 1);
        assert!(runs[0].ends_with("/run"));
    }

    fn sources() -> Vec<String> {
        vec![FETCH.to_string()]
    }

    /// #2218: an app a test builds carries the developer's real config dir,
    /// so that dir must give no user extensions under test, while a scratch
    /// dir a test seeds still does.
    #[test]
    fn under_test_only_a_scratch_config_dir_gives_user_extensions() {
        let bundled = manifest::BUNDLED_MANIFESTS.len();
        assert_eq!(
            all_sources_in_dir(&crate::paths::config_dir()).len(),
            bundled
        );
        let scratch = tempfile::tempdir().unwrap();
        let ext = scratch.path().join("extensions").join("mcp-fetch");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join("extension.toml"), FETCH).unwrap();
        assert_eq!(all_sources_in_dir(scratch.path()).len(), bundled + 1);
    }

    #[test]
    fn contributed_lists_enabled_commands_and_skips_disabled() {
        let s = sources();
        let none = BTreeSet::new();
        let cmds = contributed_in(&s, &none);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].id, "fetch.url");
        assert_eq!(cmds[0].title, "Fetch: URL to Markdown");
        assert_eq!(cmds[0].ext_id, "mcp-fetch");

        let mut disabled = BTreeSet::new();
        disabled.insert("mcp-fetch".to_string());
        assert!(contributed_in(&s, &disabled).is_empty());
    }

    #[test]
    fn resolve_returns_tool_prompt_and_spawnable_server() {
        let s = sources();
        let none = BTreeSet::new();
        let r = resolve_in(&s, &none, "fetch.url").expect("resolves");
        assert_eq!(r.tool, "fetch");
        assert_eq!(r.prompt.as_deref(), Some("URL"));
        assert_eq!(r.server.id, "fetch");
        assert_eq!(r.server.command, "mcp-server-fetch");
        // The provision decl maps to a real uv Provision (pinned, host-managed).
        assert!(matches!(r.server.provision, Some(Provision::Uv { .. })));
    }

    #[test]
    fn resolve_skips_disabled_and_unknown() {
        let s = sources();
        let mut disabled = BTreeSet::new();
        disabled.insert("mcp-fetch".to_string());
        assert!(resolve_in(&s, &disabled, "fetch.url").is_none());

        let none = BTreeSet::new();
        assert!(resolve_in(&s, &none, "nope.command").is_none());
    }

    #[test]
    fn resolve_returns_none_when_command_references_an_absent_server() {
        let src = r#"
id = "mcp-broken"
name = "Broken"
api_version = 1
[[commands]]
id = "x.run"
title = "X"
server = "missing"
tool = "t"
"#;
        let s = vec![src.to_string()];
        let none = BTreeSet::new();
        assert!(resolve_in(&s, &none, "x.run").is_none());
    }

    /// #3095: an extension's program is offered for the files it reads, and
    /// one that opens none is not a viewer.
    #[test]
    fn an_extensions_program_is_a_viewer_of_its_files() {
        let toml = crate::ext_host::script_manifest_for_test("lite");
        let none = BTreeSet::new();
        let v = viewer_for_path_in(std::slice::from_ref(&toml), &none, Path::new("/tmp/A.TBL"))
            .unwrap();
        assert_eq!(
            (v.key().as_str(), v.label.as_str()),
            ("lite/tables", "Open with Tables")
        );
        assert_eq!(v.program.unwrap().id, "lite");
        let v = viewer_for_path_in(std::slice::from_ref(&toml), &none, Path::new("/tmp/a.dtx"));
        assert_eq!(v.unwrap().key(), "lite/documents");
        let v = viewer_for_path_in(std::slice::from_ref(&toml), &none, Path::new("/tmp/a.box"));
        let v = v.unwrap();
        assert_eq!(
            (v.key().as_str(), v.label.as_str()),
            ("lite/trees", "Open with Tables as a tree")
        );
        let v = viewer_for_path_in(std::slice::from_ref(&toml), &none, Path::new("/tmp/a.chk"));
        let v = v.unwrap();
        assert_eq!(
            (v.key().as_str(), v.label.as_str()),
            ("lite/problems", "Check with Tables")
        );
        let silent = toml.replace("tables = [\"tbl\"]\n", "");
        assert!(viewer_for_path_in(&[silent], &none, Path::new("/tmp/a.tbl")).is_none());
    }
}

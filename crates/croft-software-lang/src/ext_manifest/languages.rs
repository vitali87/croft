//! The language table: the data-driven replacement for the old closed
//! `Language` enum's hardcoded match arms.
//!
//! Every loaded extension's `[[languages]]` blocks are merged into one table
//! mapping file extension -> language, plus per-language project-root markers
//! and the server "family". [`crate::ext_manifest::config::Language`]'s resolution
//! methods read this table, so adding a language is pure data — a new
//! `[[languages]]` block in some extension's manifest, no Rust change.
//!
//! The table holds the bundled manifests plus the user-installed ones. It is
//! rebuilt whenever the installed set changes, so an extension added
//! mid-session resolves its files at once (#1842).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use crate::ext_manifest as manifest;
use crate::ext_manifest::config::Language;

struct LangRecord {
    root_markers: &'static [&'static str],
    family: Option<&'static str>,
}

/// A manifest's `first_line` regex, compiled when a file first needs it.
struct FirstLinePattern {
    source: String,
    compiled: OnceLock<Option<regex::Regex>>,
}

impl FirstLinePattern {
    /// Whether it matches `line`. A pattern that does not compile never does.
    fn is_match(&self, line: &str) -> bool {
        self.compiled
            .get_or_init(|| regex::Regex::new(&self.source).ok())
            .as_ref()
            .is_some_and(|re| re.is_match(line))
    }
}

struct LangTable {
    by_ext: HashMap<String, Language>,
    /// File-name patterns, split on `/`, checked before `by_ext`.
    by_name: Vec<(Vec<String>, Language)>,
    /// First-line regexes (e.g. `#!` shebangs, #1066), checked after `by_name`
    /// and `by_ext`. Each compiles on its first lookup: the table is built
    /// before the first frame, which must not wait on a regex no open file
    /// needs.
    by_first_line: Vec<(FirstLinePattern, Language)>,
    records: HashMap<&'static str, LangRecord>,
}

/// The root-marker slices handed out by [`intern_markers`], so a rebuilt
/// table reuses the slice each language got the first time.
static INTERNED_MARKERS: Mutex<BTreeSet<&'static [&'static str]>> = Mutex::new(BTreeSet::new());

/// A `&'static [&'static str]` for a language's root markers, leaked at most
/// once per distinct list. Sound because a language identity lives for the
/// whole process; bounded by the distinct lists the manifests carry, not by
/// how often the table is rebuilt.
fn intern_markers(markers: &[String]) -> &'static [&'static str] {
    let markers: Vec<&'static str> = markers.iter().map(|m| manifest::intern(m)).collect();
    let mut set = INTERNED_MARKERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = set.get(markers.as_slice()) {
        return existing;
    }
    let leaked: &'static [&'static str] = Box::leak(markers.into_boxed_slice());
    set.insert(leaked);
    leaked
}

impl LangTable {
    fn from_sources(sources: &[&str]) -> Self {
        let mut by_ext = HashMap::new();
        let mut by_name = Vec::new();
        let mut by_first_line = Vec::new();
        let mut records = HashMap::new();
        for src in sources {
            let Ok(m) = manifest::parse_shared(src) else {
                continue;
            };
            for decl in &m.languages {
                let id = manifest::intern(&decl.id);
                let lang = Language(id);
                for ext in &decl.extensions {
                    by_ext.insert(ext.to_ascii_lowercase(), lang);
                }
                for pattern in &decl.filenames {
                    let parts = pattern.split('/').map(str::to_string).collect();
                    by_name.push((parts, lang));
                }
                if let Some(pat) = decl.first_line.as_deref() {
                    let pattern = FirstLinePattern {
                        source: pat.to_string(),
                        compiled: OnceLock::new(),
                    };
                    by_first_line.push((pattern, lang));
                }
                records.insert(
                    id,
                    LangRecord {
                        root_markers: intern_markers(&decl.root_markers),
                        family: decl.family.as_deref().map(manifest::intern),
                    },
                );
            }
        }
        LangTable {
            by_ext,
            by_name,
            by_first_line,
            records,
        }
    }
}

/// The active table. Readers take a snapshot, so a rebuild never waits on
/// a lookup in progress, and a lookup that calls another sees one table.
static TABLE: RwLock<Option<Arc<LangTable>>> = RwLock::new(None);

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// The table [`reload_with_user_sources`] built on this test thread.
    static TABLE_FOR_THIS_TEST_THREAD: std::cell::RefCell<Option<Arc<LangTable>>> =
        const { std::cell::RefCell::new(None) };
}

/// The active table. Lazily built from the bundled manifests only if
/// [`reload_with_user_sources`] was never called (the case on a test's LSP
/// worker, which keeps resolution there hermetic — no disk, no user state).
fn table() -> Arc<LangTable> {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness()
        && let Some(table) = TABLE_FOR_THIS_TEST_THREAD.with(|t| t.borrow().clone())
    {
        return table;
    }
    if let Some(table) = TABLE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        return table.clone();
    }
    TABLE
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(|| Arc::new(LangTable::from_sources(manifest::BUNDLED_MANIFESTS)))
        .clone()
}

/// Rebuild the table from the bundled manifests plus `user`, the extensions
/// installed now. Called when the LSP manager starts and again whenever an
/// extension is added or removed (#1842), so the added one's files resolve
/// from then on and the removed one's stop. Under test the table serves only
/// the calling thread: a test that adds an extension must not change what
/// the tests running beside it resolve.
pub fn reload_with_user_sources(user: &[&str]) {
    let mut sources: Vec<&str> = manifest::BUNDLED_MANIFESTS.to_vec();
    sources.extend_from_slice(user);
    let table = Arc::new(LangTable::from_sources(&sources));
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        TABLE_FOR_THIS_TEST_THREAD.with(|t| *t.borrow_mut() = Some(table));
        return;
    }
    *TABLE.write().unwrap_or_else(PoisonError::into_inner) = Some(table);
}

/// The language a file extension maps to, or `None` if no extension claims it.
pub fn from_extension(ext: &str) -> Option<Language> {
    // The table's keys are lower case; most extensions already are, so the
    // copy is made only for one that is not (#2062).
    let by_ext = &table().by_ext;
    if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        by_ext.get(&ext.to_ascii_lowercase()).copied()
    } else {
        by_ext.get(ext).copied()
    }
}

/// The language a file maps to: a file-name pattern first, then its
/// extension.
pub fn from_path(path: &Path) -> Option<Language> {
    // The path's names, last first, walked in place rather than gathered.
    let names = || path.components().filter_map(|c| c.as_os_str().to_str());
    let count = names().count();
    table()
        .by_name
        .iter()
        .find(|(parts, _)| {
            parts.len() <= count
                && parts
                    .iter()
                    .rev()
                    .zip(names().rev())
                    .all(|(pattern, name)| wildcard_match(pattern, name))
        })
        .map(|(_, lang)| *lang)
        .or_else(|| {
            path.extension()
                .and_then(|e| e.to_str())
                .and_then(from_extension)
        })
}

/// The language whose `first_line` pattern matches the opening line of a file
/// (such as a `#!` shebang, #1066), or `None`. Bounded to the first 512 bytes
/// so a huge single-line file never slows detection.
pub fn from_first_line(first_line: &str) -> Option<Language> {
    // Bound both the search for a newline and the regex input, including
    // on a file whose first line is several megabytes of minified text.
    let line = first_line.trim_start_matches('\u{feff}');
    let prefix = line[..line.floor_char_boundary(512)]
        .split(['\n', '\r'])
        .next()
        .unwrap_or("");
    if prefix.is_empty() {
        return None;
    }
    table()
        .by_first_line
        .iter()
        .find(|(pattern, _)| pattern.is_match(prefix))
        .map(|(_, lang)| *lang)
}

/// Whether `name` matches `pattern`, where `*` stands for any run of
/// characters and everything else matches itself. An extension supplies the
/// pattern and every opened file is a name, so each part between two stars
/// takes the first place it fits, with no going back: a later place would
/// leave the parts after it less room.
pub(crate) fn wildcard_match(pattern: &str, name: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let (middle, tail) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut left) = name
        .strip_prefix(head)
        .and_then(|name| name.strip_suffix(tail))
    else {
        return false;
    };
    middle.split('*').all(|part| match left.split_once(part) {
        Some((_, after)) => {
            left = after;
            true
        }
        None => false,
    })
}

/// Resolve an LSP `languageId` to a known language, or `None`.
pub fn resolve(id: &str) -> Option<Language> {
    table().records.get_key_value(id).map(|(k, _)| Language(k))
}

/// Project-root markers for a language (empty slice when none / unknown).
pub fn root_markers(lang: Language) -> &'static [&'static str] {
    table()
        .records
        .get(lang.lsp_id())
        .map(|r| r.root_markers)
        .unwrap_or(&[])
}

/// Match literal markers with a single metadata lookup as before. For
/// project names like `Demo.csproj`, read only this directory, once for
/// all suffixes. A folder with that suffix is not a project file.
pub(crate) fn has_root_marker(dir: &std::path::Path, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|m| !m.starts_with("*.") && dir.join(m).exists())
        || has_suffix_marker(dir, markers)
}

/// Check all `*.ext` file markers in one pass, shared with test discovery.
pub fn has_suffix_marker(dir: &std::path::Path, markers: &[impl AsRef<str>]) -> bool {
    markers.iter().any(|m| m.as_ref().starts_with("*."))
        && std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let name = entry.file_name();
                markers
                    .iter()
                    .map(AsRef::as_ref)
                    .filter(|m| m.starts_with("*."))
                    .any(|m| name.as_encoded_bytes().ends_with(&m.as_bytes()[1..]))
                    && entry.path().is_file()
            })
        })
}

/// Languages whose project-root markers sit directly in `dir` — the
/// workspace-open equivalent of VS Code's `workspaceContains` activation.
/// Used to pre-warm the evident language servers at startup so their cold
/// indexing overlaps with the user browsing the tree instead of starting
/// only when the first file opens (#27). Deliberately non-recursive: the
/// scan is a handful of stat calls, never a walk.
pub fn languages_evident_in(dir: &std::path::Path) -> Vec<Language> {
    let mut out: Vec<Language> = table()
        .records
        .keys()
        .filter_map(|id| resolve(id))
        .filter(|&lang| has_root_marker(dir, root_markers(lang)))
        .collect();
    // The table is a HashMap; a stable order keeps spawn logs and tests
    // deterministic.
    out.sort_by_key(|l| l.lsp_id());
    out.dedup();
    out
}

/// The server family a language belongs to; itself when it has no `family`.
pub fn server_family(lang: Language) -> Language {
    table()
        .records
        .get(lang.lsp_id())
        .and_then(|r| r.family)
        .map(Language)
        .unwrap_or(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_extensions_map_to_languages() {
        assert_eq!(from_extension("py"), Some(Language::PYTHON));
        assert_eq!(from_extension("PY"), Some(Language::PYTHON));
        assert_eq!(from_extension("rs"), Some(Language::RUST));
        assert_eq!(from_extension("yml"), Some(Language::YAML));
        assert_eq!(from_extension("xyz"), None);
    }

    /// #578: the CodeQL extension maps `.ql` queries and `.qll` libraries
    /// to the `ql` language, rooted at the nearest pack file. It is not
    /// built in (#1842), so only once it is added, and from the moment it
    /// is: the table is rebuilt, not fixed at the first lookup.
    #[test]
    fn codeql_sources_map_to_the_ql_language_once_added() {
        assert_eq!(from_extension("ql"), None, "not built in");
        reload_with_user_sources(&[crate::mcp::registry_index::CODEQL_MANIFEST]);
        assert_eq!(from_extension("ql"), Some(Language("ql")));
        assert_eq!(from_extension("qll"), Some(Language("ql")));
        assert_eq!(resolve("ql"), Some(Language("ql")));
        assert_eq!(
            root_markers(Language("ql")),
            &["qlpack.yml", "codeql-pack.yml"]
        );
        // Uninstalled, its files stop resolving.
        reload_with_user_sources(&[]);
        assert_eq!(from_extension("ql"), None);
        assert_eq!(resolve("ql"), None);
    }

    /// Rebuilding the table as extensions come and go hands back what the
    /// last build leaked rather than leaking it again.
    #[test]
    fn a_rebuilt_table_leaks_nothing_new() {
        reload_with_user_sources(&[]);
        let markers = root_markers(Language::LUA);
        let id = resolve("lua").expect("bundled").lsp_id();
        reload_with_user_sources(&[]);
        assert!(std::ptr::eq(markers, root_markers(Language::LUA)));
        assert!(std::ptr::eq(id, resolve("lua").expect("bundled").lsp_id()));
    }

    /// #27: the workspace-open scan behind server pre-warm. A marker at
    /// the root makes its language evident; nothing recurses, so a marker
    /// buried in a subdirectory does not.
    #[test]
    fn languages_evident_in_reads_root_markers_non_recursively() {
        let dir = tempfile::tempdir().unwrap();
        assert!(languages_evident_in(dir.path()).is_empty());
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        assert_eq!(languages_evident_in(dir.path()), vec![Language::RUST]);
        std::fs::write(dir.path().join("go.mod"), "module x\n").unwrap();
        let both = languages_evident_in(dir.path());
        assert!(both.contains(&Language::RUST) && both.contains(&Language::GO));
        // Buried markers stay invisible: the scan is stat calls, not a walk.
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("pyproject.toml"), "").unwrap();
        assert!(!languages_evident_in(dir.path()).contains(&Language::PYTHON));
    }

    #[test]
    fn bundled_root_markers_and_family() {
        assert_eq!(root_markers(Language::RUST), &["Cargo.toml"]);
        assert_eq!(root_markers(Language::GO), &["go.mod"]);
        assert_eq!(
            root_markers(Language::LUA),
            &[
                ".luarc.json",
                // lua-language-server reads the JSONC spelling too, and a
                // project carrying only that one would otherwise fall through
                // to the linter/formatter markers or get no root at all.
                ".luarc.jsonc",
                ".luacheckrc",
                ".stylua.toml",
                "stylua.toml",
                "selene.toml"
            ]
        );
        assert!(root_markers(Language::JSON).is_empty());
        // vtsls family: the React/JS ids collapse onto TypeScript; TypeScript
        // is its own family.
        assert_eq!(server_family(Language::TSX), Language::TYPESCRIPT);
        assert_eq!(server_family(Language::JSX), Language::TYPESCRIPT);
        assert_eq!(server_family(Language::JAVASCRIPT), Language::TYPESCRIPT);
        assert_eq!(server_family(Language::TYPESCRIPT), Language::TYPESCRIPT);
        assert_eq!(server_family(Language::RUST), Language::RUST);
        assert_eq!(server_family(Language::LUA), Language::LUA);
    }

    const ZIG_MANIFEST: &str = r#"
id = "lsp-zig"
name = "Zig"
api_version = 1
[[languages]]
id = "zig"
extensions = ["zig", "zon"]
root_markers = ["build.zig", "build.zig.zon"]
"#;

    #[test]
    fn a_user_manifest_contributes_a_new_language_with_zero_rust() {
        // Built locally (not the global table) so the test stays hermetic, but
        // exercises the exact code path init_with_user_sources uses at startup.
        let t = LangTable::from_sources(&[ZIG_MANIFEST]);
        let zig = Language("zig");
        assert_eq!(t.by_ext.get("zig"), Some(&zig));
        assert_eq!(t.by_ext.get("zon"), Some(&zig));
        let rec = t.records.get("zig").expect("zig language recorded");
        assert_eq!(rec.root_markers, &["build.zig", "build.zig.zon"]);
        assert!(rec.family.is_none());
    }

    /// #1084: the files whose format is JSON with comments open as `jsonc`,
    /// by name or by the directory they sit in, and share the JSON server.
    #[test]
    fn json_with_comments_files_map_to_jsonc() {
        let jsonc = Language("jsonc");
        for path in [
            "/repo/tsconfig.json",
            "/repo/packages/web/tsconfig.app.json",
            "/repo/tsconfig-base.json",
            "/repo/jsconfig.json",
            "/repo/.vscode/tasks.json",
            "/repo/.vscode/settings.json",
            "/repo/.devcontainer/devcontainer.json",
            "/repo/app.code-workspace",
            "/repo/.eslintrc",
            "/repo/.eslintrc.json",
            "/repo/.babelrc",
            "/repo/.prettierrc",
            "/repo/.prettierrc.json",
            "/repo/packages/app/babel.config.json",
            "/repo/.croft/config.json",
            "/repo/notes.jsonc",
            "/repo/NOTES.JSONC",
        ] {
            assert_eq!(from_path(Path::new(path)), Some(jsonc), "{path}");
        }
        assert_eq!(server_family(jsonc), Language::JSON);
    }

    /// The patterns stay narrow: plain JSON, a near-miss name, a file a
    /// level below `.vscode`, and other languages keep their own ids.
    #[test]
    fn other_json_files_stay_json() {
        for path in [
            "/repo/package.json",
            "/repo/my-tsconfig.json",
            "/repo/vscode/tasks.json",
            "/repo/.vscode/sub/tasks.json",
            "/repo/.vscode.json",
            "tsconfig/package.json",
        ] {
            assert_eq!(from_path(Path::new(path)), Some(Language::JSON), "{path}");
        }
        assert_eq!(from_path(Path::new("/repo/main.rs")), Some(Language::RUST));
        assert_eq!(
            from_path(Path::new("/repo/.eslintrc.js")),
            Some(Language::JAVASCRIPT)
        );
        assert_eq!(from_path(Path::new("/repo/README")), None);
        assert_eq!(from_path(Path::new("/repo/.vscode")), None);
    }

    #[test]
    fn wildcards_match_any_run_of_characters() {
        assert!(wildcard_match("tsconfig.*.json", "tsconfig.app.json"));
        assert!(wildcard_match("*.json", ".json"));
        assert!(wildcard_match("*", ""));
        assert!(wildcard_match("a*b*c", "a-b-b-c"));
        assert!(wildcard_match("*é.json", "café.json"));
        assert!(!wildcard_match("tsconfig.*.json", "tsconfig.json"));
        assert!(wildcard_match("a**c", "abc") && wildcard_match("*b*", "abc"));
        assert!(!wildcard_match("a*b*b*c", "a-b-c"));
        assert!(!wildcard_match("ab*ba", "aba"), "the ends may not overlap");
        // Tried every way, this one would not finish.
        assert!(!wildcard_match(
            &"*a".repeat(60),
            &format!("{}b", "a".repeat(200))
        ));
        assert!(!wildcard_match("a*b*c", "a-c-b"));
        assert!(!wildcard_match(".babelrc", ".babelrc.js"));
    }

    /// #1066: shell dotfiles, `.zsh`, and `#!` shebangs resolve to their
    /// language ids through the manifest table, with filename/extension taking
    /// precedence over `first_line`.
    #[test]
    fn shell_dotfiles_and_shebangs_resolve_to_languages() {
        for path in [
            "/home/u/.bashrc",
            "/home/u/.bash_profile",
            "/home/u/.profile",
            "/home/u/.zshrc",
            "/home/u/.zshenv",
            "/repo/.envrc",
            "/repo/init.zsh",
        ] {
            assert_eq!(from_path(Path::new(path)), Some(Language::BASH), "{path}");
        }
        assert_eq!(
            Language::from_path_and_first_line(Path::new("/repo/bin/deploy"), Some("#!/bin/bash")),
            Some(Language::BASH)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/bin/deploy"),
                Some("#!/usr/bin/env -S bash -eu")
            ),
            Some(Language::BASH)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/bin/run"),
                Some("#!/usr/bin/env python3")
            ),
            Some(Language::PYTHON)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/bin/cli"),
                Some("#!/usr/bin/env node")
            ),
            Some(Language::JAVASCRIPT)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/bin/cli"),
                Some("#!/usr/bin/env tsx")
            ),
            Some(Language::TYPESCRIPT)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/bin/tool"),
                Some("#!/usr/bin/env lua")
            ),
            Some(Language::LUA)
        );
        // Extension beats shebang, and non-matching shebangs stay None.
        assert_eq!(
            Language::from_path_and_first_line(Path::new("/repo/main.rs"), Some("#!/bin/bash")),
            Some(Language::RUST)
        );
        assert_eq!(
            Language::from_path_and_first_line(
                Path::new("/repo/notes"),
                Some("#!/usr/bin/env pythonic")
            ),
            None
        );
        assert_eq!(
            Language::from_path_and_first_line(Path::new("/repo/notes"), Some("just plain text")),
            None
        );
    }
}

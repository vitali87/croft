//! Localization (#621): a catalog of UI strings keyed by their English text.
//!
//! Menus, command palette titles, status messages and the frame's own
//! titles (side bar, panel tabs, prompts) pass through [`tr`].
//! With no catalog loaded (English, or no locale set) it returns its input
//! unchanged at the cost of one atomic load, so untranslated croft pays for
//! nothing.
//!
//! A catalog is a JSON object mapping English to the translation. A key
//! with one `{}` is a pattern: `"Saved {}": "Gespeichert: {}"` translates
//! every status that starts with `Saved ` and carries the variable part
//! across. The locale is the `locale` setting, else `LC_ALL`,
//! `LC_MESSAGES` or `LANG` (`de_DE.UTF-8` reads as `de`); the environment
//! only switches to a language whose catalog is near complete, or that the
//! user has a catalog file for (#1629). Built-in
//! catalogs ship in `assets/i18n/`; a file at `<config>/locales/<lang>.json`
//! adds to or overrides one, which is also how a new language starts.
//! `croft locale-template <lang>` prints every translatable string, and
//! `--write` brings `locales/<lang>.json` up to date in place.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Catalogs compiled in, by language code.
const BUILT_IN: &[(&str, &str)] = &[
    ("de", include_str!("../assets/i18n/de.json")),
    ("es", include_str!("../assets/i18n/es.json")),
];

#[derive(Default)]
pub struct Catalog {
    exact: HashMap<String, String>,
    /// `(prefix, suffix, translation)` for keys holding one `{}`.
    patterns: Vec<(String, String, String)>,
}

impl Catalog {
    /// Merge `json` (an object of English to translation) into this one;
    /// later entries win. Malformed text is ignored.
    pub fn add_json(&mut self, json: &str) {
        let Ok(map) = serde_json::from_str::<HashMap<String, String>>(json) else {
            return;
        };
        for (k, v) in map {
            if v.is_empty() {
                continue;
            }
            match k.split_once("{}") {
                Some((pre, suf)) if !suf.contains("{}") => {
                    self.patterns
                        .retain(|(p, s, _)| (p, s) != (&pre.to_string(), &suf.to_string()));
                    self.patterns.push((pre.to_string(), suf.to_string(), v));
                }
                _ => {
                    self.exact.insert(k, v);
                }
            }
        }
        // Longest fixed text first, so the most specific pattern wins.
        self.patterns
            .sort_by_key(|(p, s, _)| std::cmp::Reverse(p.len() + s.len()));
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.patterns.is_empty()
    }

    pub fn lookup<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if let Some(t) = self.exact.get(s) {
            return Cow::Owned(t.clone());
        }
        for (pre, suf, t) in &self.patterns {
            if s.len() > pre.len() + suf.len()
                && s.starts_with(pre.as_str())
                && s.ends_with(suf.as_str())
            {
                let middle = &s[pre.len()..s.len() - suf.len()];
                return Cow::Owned(t.replacen("{}", middle, 1));
            }
        }
        Cow::Borrowed(s)
    }
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// A catalog for this test thread only, so a test can render translated
    /// chrome without loading one for every other test in the process.
    static TEST_CATALOG: std::cell::RefCell<Option<Catalog>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` with `json` as the active catalog on this thread.
#[cfg(any(test, feature = "test-hooks"))]
pub fn with_test_catalog<R>(json: &str, f: impl FnOnce() -> R) -> R {
    let mut c = Catalog::default();
    c.add_json(json);
    TEST_CATALOG.with(|t| *t.borrow_mut() = Some(c));
    let out = f();
    TEST_CATALOG.with(|t| *t.borrow_mut() = None);
    out
}

/// The language code for a locale string: `de_DE.UTF-8` -> `de`. `C`,
/// `POSIX` and English read as `None` (no translation).
pub fn language_of(locale: &str) -> Option<String> {
    let lang = locale
        .split(['_', '.', '@', '-'])
        .next()?
        .trim()
        .to_ascii_lowercase();
    if lang.is_empty() || lang == "c" || lang == "posix" || lang == "en" {
        return None;
    }
    lang.chars()
        .all(|c| c.is_ascii_alphabetic())
        .then_some(lang)
}

/// The language croft should use: the setting, else the environment.
pub fn pick_language(
    setting: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if let Some(s) = setting.filter(|s| !s.trim().is_empty()) {
        return language_of(s);
    }
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| env(k).filter(|v| !v.is_empty()))
        .next()
        .and_then(|v| language_of(&v))
}

/// Build the catalog for `lang` from the built-in one plus the user's file.
pub fn catalog_for(lang: &str, user_file: Option<&str>) -> Catalog {
    let mut c = Catalog::default();
    if let Some((_, json)) = BUILT_IN.iter().find(|(l, _)| *l == lang) {
        c.add_json(json);
    }
    if let Some(json) = user_file {
        c.add_json(json);
    }
    c
}

/// Every language croft can be shown in, for the Settings editor's
/// `locale` row (#1555): English, the built-in catalogs and the user's
/// `<config>/locales/<lang>.json`, sorted.
pub fn languages(config_dir: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = std::iter::once("en")
        .chain(BUILT_IN.iter().map(|(lang, _)| *lang))
        .map(String::from)
        .collect();
    if let Ok(dir) = std::fs::read_dir(config_dir.join("locales")) {
        out.extend(dir.flatten().filter_map(|e| {
            let path = e.path();
            (path.extension()? == "json").then_some(path.file_stem()?.to_str()?.to_string())
        }));
    }
    out.sort();
    out.dedup();
    out
}

/// The share of [`template`]'s strings a built-in catalog must translate
/// before croft switches to it just because the system locale names its
/// language (#1629). Below it the UI would flip language from one palette
/// row to the next, so it stays English until the user asks.
pub const FOLLOW_ENVIRONMENT_COVERAGE: f64 = 0.95;

/// How many of the strings `croft locale-template` lists the built-in
/// catalog for `lang` translates, and how many it lists.
pub fn built_in_coverage(lang: &str) -> (usize, usize) {
    let catalog = catalog_for(lang, None);
    let keys = template_keys(TRANSLATABLE, None);
    let done = keys
        .iter()
        .filter(|k| catalog.lookup(k) != k.as_str())
        .count();
    (done, keys.len())
}

/// The catalog croft starts with, if any. An explicit `locale` setting
/// always loads its catalog. A language taken from the environment loads
/// only when the user has a catalog file for it (they opted in) or the
/// built-in catalog is near complete (#1629): a starter catalog would mix
/// two languages on every screen of someone who never asked for it.
pub fn startup_catalog(
    setting: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    user_file_for: &dyn Fn(&str) -> Option<String>,
) -> Option<Catalog> {
    let lang = pick_language(setting, env)?;
    let explicit = setting.is_some_and(|s| !s.trim().is_empty());
    let user = user_file_for(&lang);
    if !explicit && user.is_none() {
        let (done, total) = built_in_coverage(&lang);
        if total == 0 || (done as f64) < FOLLOW_ENVIRONMENT_COVERAGE * total as f64 {
            return None;
        }
    }
    Some(catalog_for(&lang, user.as_deref())).filter(|c| !c.is_empty())
}

/// Load the catalog once at startup. Later calls are no-ops.
pub fn init(setting: Option<&str>) {
    let user_file_for = |lang: &str| {
        std::fs::read_to_string(
            crate::paths::config_dir()
                .join("locales")
                .join(format!("{lang}.json")),
        )
        .ok()
    };
    if let Some(catalog) = startup_catalog(setting, &|k| std::env::var(k).ok(), &user_file_for) {
        let _ = CATALOG.set(catalog);
    }
}

/// `s` in the active language, or `s` itself.
pub fn tr(s: &str) -> Cow<'_, str> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(t) = TEST_CATALOG.with(|t| t.borrow().as_ref().map(|c| c.lookup(s).into_owned())) {
        return Cow::Owned(t);
    }
    match CATALOG.get() {
        Some(c) => c.lookup(s),
        None => Cow::Borrowed(s),
    }
}

/// Whether a catalog is active.
pub fn active() -> bool {
    CATALOG.get().is_some()
}

/// Every string [`tr`] translates outside the command palette, in English:
/// context-menu labels (`ContextMenu::localize` runs each one through `tr`)
/// and the literals handed to `tr` directly. The one list of them:
/// `croft locale-template` passes it as `extra`, so a new language's
/// template offers every one, and a test reads the sources and fails on any
/// such string that is neither here nor a palette title (#849).
pub const TRANSLATABLE: &[&str] = &[
    "({}) was pressed. Waiting for second key of chord...",
    "Add Folder to Workspace",
    "Add to Watch",
    "Arrows, scroll. Escape or F1, close",
    "Ask Navigator",
    "Ask Navigator About Selection",
    "Ask Navigator About This Line",
    "Attach to Python Process",
    "Checkout / Create Branch",
    "Choose an existing branch",
    "Command History",
    "Connect to",
    "Create Branch from",
    "Create branch",
    "Delete Branch",
    "Drop stash?",
    "Each line break is an Enter here, so the lines run as they land",
    "Enter or Escape, close",
    "Escape, cancel. L, show the log",
    "Go to line",
    "Jump to Cursor",
    "Jump to Directory",
    "Keyboard Shortcuts",
    "Merge Branch",
    "Rebase onto Branch",
    "This permanently deletes the stash.",
    "Type a line number",
    "Type the answer. Enter, send. Escape, cancel",
    "Y or Enter, paste. L, paste as one line. N or Escape, cancel",
    "Y, yes, drop it",
    "blank",
    "CAPTURES",
    "Change All Occurrences",
    "Checkout (Detached)",
    "Cherry-Pick",
    "Close",
    "Close All",
    "Close Others",
    "Close Saved",
    "Close to the Right",
    "CodeQL",
    "Color Theme",
    "Command Palette",
    "Command Palette — Esc to close, ↑/↓ to navigate, Enter to run",
    "Compare Selected",
    "Copy Commit Hash",
    "Copy Commit Message",
    "Copy as Expression",
    "Copy Call Stack",
    "Copy Expression",
    "Copy Message",
    "Copy into New Window",
    "Copy Path",
    "Copy Permalink",
    "Copy Relative Path",
    "Create Branch Here...",
    "Create Tag Here...",
    "Copy Value",
    "Customize Layout",
    "DISCARD CHANGES?",
    "Editor",
    "EXPLORER",
    "Explorer",
    "Extensions",
    "Find in Folder\u{2026}",
    "Fix with Navigator",
    "Focus Left Group",
    "Focus Right Group",
    "Go to Symbol",
    "Hard (discard changes)",
    "Keep Open",
    "Line",
    "Make root",
    "Menu",
    "Mixed (keep changes unstaged)",
    "Move Above",
    "Move Below",
    "Move into New Window",
    "Move Left",
    "Move Right",
    "New File",
    "New Folder",
    "Next Bookmark",
    "Open in Integrated Terminal",
    "Open Symbol in Its Own Tab",
    "Open to the Side",
    "OUTLINE",
    "OUTPUT",
    "Open on Remote",
    "Output",
    "Panel Alignment",
    "Pin",
    "Previous Bookmark",
    "PORTS",
    "Primary Side Bar Position",
    "PROBLEMS",
    "Quick Input Position",
    "Remote",
    "Remove Expression",
    "Remove Folder from Workspace",
    "Rename",
    "Reopen with Encoding",
    "Reset Current Branch to Here",
    "Reveal in Explorer View",
    "Reveal in Finder",
    "Revert",
    "Run and Debug",
    "Run to Cursor",
    "S, save anyway",
    "Save with Encoding",
    "Search",
    "Select for Compare",
    "Set Value",
    "Show Incoming Calls",
    "Show Outgoing Calls",
    "Side",
    "Soft (keep changes staged)",
    "SOURCE CONTROL",
    "Source Control",
    "Split & Move",
    "Split Down",
    "Split in Group",
    "Split Left",
    "Split Right",
    "Split Up",
    "TERMINAL",
    "Terminal",
    "Testing",
    "The key combination ({}) is not a command.",
    "This tab has unsaved changes:",
    "This will overwrite your local changes from HEAD.",
    "This will permanently delete the file from disk.",
    "TIMELINE",
    "Toggle Bookmark",
    "Unpin",
    "UNSAVED CHANGES",
    "Untitled",
    "Any key dismisses. D, don't show again",
    "Enter or Y, replace. Escape, cancel",
    "Escape closes. C copies",
    "Escape, cancel",
    "Every keystroke and paste will go to",
    "Files are rewritten on disk",
    "N or Escape, no",
    "No matching setting",
    "Settings, writing to user",
    "Settings, writing to workspace",
    "This URL will open in YOUR LOCAL MAC's browser via the croft relay.",
    "This will undo the change hunk under the cursor on disk.",
    "Y, yes once. A, always for this session",
    "at",
    "in",
    "in pane",
    "line into the terminal?",
    "lines into the terminal?",
    "terminal panes at once",
];

/// A JSON template for translating into `lang`: every palette title, every
/// key of every built-in catalog, the given extra strings and every key of
/// the user's own file, each mapped to the user's translation, else the
/// built-in one, else `""`.
///
/// The keys come from ALL the built-in catalogs, not only `lang`'s: they are
/// the one list of the strings `tr` translates outside the palette (Close,
/// New File, `Saved {}`, ...), so a language with no catalog of its own got
/// none of them (#849).
pub fn template(lang: &str, user_file: Option<&str>, extra: &[&str]) -> String {
    let catalog = catalog_for(lang, None);
    let user: serde_json::Map<String, serde_json::Value> = user_file
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let keys = template_keys(extra, Some(&user));
    let map: serde_json::Map<String, serde_json::Value> = keys
        .into_iter()
        .map(|k| {
            let own = user
                .get(&k)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty());
            let v = match own {
                Some(v) => v.to_string(),
                None => {
                    let v = catalog.lookup(&k);
                    if v == k {
                        String::new()
                    } else {
                        v.into_owned()
                    }
                }
            };
            (k, serde_json::Value::String(v))
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_default()
}

/// The strings a template lists, sorted and once each: every palette title,
/// `extra`, every key of every built-in catalog and of the user's file.
fn template_keys(
    extra: &[&str],
    user: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Vec<String> {
    let built_in_keys = BUILT_IN.iter().flat_map(|(_, json)| {
        serde_json::from_str::<HashMap<String, String>>(json)
            .map(|map| map.into_keys().collect::<Vec<_>>())
            .unwrap_or_default()
    });
    let mut keys: Vec<String> = crate::command_registry::ALL_COMMANDS
        .iter()
        .map(|c| c.title().to_string())
        .chain(extra.iter().map(|s| s.to_string()))
        .chain(built_in_keys)
        .chain(user.into_iter().flat_map(|u| u.keys().cloned()))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// `croft locale-template <lang> --write` (#1148): bring the translation at
/// `path` up to date in place, keeping every value already in it and adding
/// the strings it lacks as `""`. A file that isn't a JSON object of strings
/// is refused, never replaced. The new file goes to a sibling of its own,
/// created with the old file's permissions, and is renamed over the old
/// one, so a failed write leaves the old file whole. Returns how many
/// strings the file holds and how many are still untranslated.
pub fn write_template(path: &std::path::Path, lang: &str) -> std::io::Result<(usize, usize)> {
    use std::io::{Error, ErrorKind};
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let existing = existing.filter(|t| !t.trim().is_empty());
    if let Some(text) = &existing
        && serde_json::from_str::<HashMap<String, String>>(text).is_err()
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} isn't a JSON object of strings; fix it or move it aside, then run this again",
                path.display()
            ),
        ));
    }
    let text = template(lang, existing.as_deref(), TRANSLATABLE);
    let map: HashMap<String, String> = serde_json::from_str(&text).unwrap_or_default();
    let todo = map.values().filter(|v| v.is_empty()).count();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Each run writes its own sibling, created fresh: a shared name let an
    // overlapping run rename this one's half-written file into place.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.croft-tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let written = crate::prefs::write_keeping_mode(&tmp, path, format!("{text}\n").as_bytes())
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| (map.len(), todo))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `write_template` keeps existing translations, leaves another run's temp
    /// file untouched, and leaves no temp file behind after writing (#1148).
    #[test]
    fn write_template_is_atomic_and_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fr.json");
        std::fs::write(&path, "{\"File: Save\": \"Enregistrer\"}").unwrap();
        let other = dir.path().join("fr.json.croft-tmp");
        std::fs::write(&other, "half written by another run").unwrap();
        write_template(&path, "fr").unwrap();
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "half written by another run"
        );
        let map: HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(map["File: Save"], "Enregistrer");

        let clean = dir.path().join("clean");
        let fresh = clean.join("fr.json");
        write_template(&fresh, "fr").unwrap();
        write_template(&fresh, "fr").unwrap();
        let names: Vec<_> = std::fs::read_dir(&clean)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["fr.json"]);
    }

    /// `write_template` never follows symlinks planted at predictable temp
    /// names and preserves existing file permissions on Unix (#1148).
    #[cfg(unix)]
    #[test]
    fn write_template_keeps_mode_and_refuses_temp_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();

        let path = dir.path().join("fr.json");
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "untouched").unwrap();
        for name in [
            "fr.json.croft-tmp".to_string(),
            format!("fr.json.{}.croft-tmp", std::process::id()),
        ] {
            std::os::unix::fs::symlink(&target, dir.path().join(name)).unwrap();
        }
        write_template(&path, "fr").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("File: Save")
        );

        let keep = dir.path().join("keep.json");
        std::fs::write(&keep, "{}").unwrap();
        std::fs::set_permissions(&keep, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_template(&keep, "fr").unwrap();
        let mode = std::fs::metadata(&keep).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// Locale strings normalize to a language code (`en`/`C`/`POSIX` -> `None`),
    /// and an explicit `locale` setting overrides the environment.
    #[test]
    fn locale_parsing_and_language_selection() {
        for (raw, want) in [
            ("de_DE.UTF-8", Some("de")),
            ("es", Some("es")),
            ("pt-BR", Some("pt")),
            ("en_US.UTF-8", None),
            ("C.UTF-8", None),
            ("POSIX", None),
        ] {
            assert_eq!(language_of(raw).as_deref(), want, "{raw}");
        }
        let env = |k: &str| match k {
            "LANG" => Some("es_ES.UTF-8".to_string()),
            "LC_ALL" => Some(String::new()),
            _ => None,
        };
        assert_eq!(pick_language(None, &env).as_deref(), Some("es"));
        assert_eq!(pick_language(Some("de"), &env).as_deref(), Some("de"));
        assert_eq!(pick_language(Some("en"), &env), None);
    }

    /// #1629: environment locales do not activate partial starter catalogs,
    /// while explicit settings and user catalog files do; English/C/POSIX and
    /// unset locales load nothing, and coverage matches the template size.
    #[test]
    fn startup_catalog_policy_and_coverage_gate() {
        let german_env = |k: &str| (k == "LANG").then(|| String::from("de_DE.UTF-8"));
        let spanish_env = |k: &str| (k == "LC_ALL").then(|| String::from("es_ES.UTF-8"));
        let no_user_file = |_: &str| None;
        let tr_in = |c: Option<&Catalog>, s: &str| {
            c.map_or_else(|| s.to_string(), |c| c.lookup(s).into_owned())
        };

        // Environment alone stays English for starter catalogs.
        let c = startup_catalog(None, &german_env, &no_user_file);
        assert!(c.is_none(), "an 18% catalog must not load from LANG alone");
        assert_eq!(tr_in(c.as_ref(), "File: Save"), "File: Save");
        assert_eq!(tr_in(c.as_ref(), "View: Pin Editor"), "View: Pin Editor");
        assert!(startup_catalog(Some(""), &spanish_env, &no_user_file).is_none());

        // Explicit setting loads the starter catalog.
        let c = startup_catalog(Some("de"), &german_env, &no_user_file);
        assert_eq!(tr_in(c.as_ref(), "File: Save"), "Datei: Speichern");
        assert!(startup_catalog(Some("es"), &|_| None, &no_user_file).is_some());

        // User catalog file for the environment's language opts in over built-in entries.
        let user = |lang: &str| {
            (lang == "de")
                .then(|| String::from(r#"{"View: Pin Editor": "Ansicht: Editor anheften"}"#))
        };
        let c = startup_catalog(None, &german_env, &user);
        assert_eq!(
            tr_in(c.as_ref(), "View: Pin Editor"),
            "Ansicht: Editor anheften"
        );
        assert_eq!(tr_in(c.as_ref(), "File: Save"), "Datei: Speichern");

        // English, C, POSIX, and unset locales load nothing either way.
        for value in ["en_US.UTF-8", "C", "POSIX"] {
            let env = |k: &str| (k == "LANG").then(|| value.to_string());
            assert!(
                startup_catalog(None, &env, &no_user_file).is_none(),
                "{value}"
            );
        }
        assert!(startup_catalog(None, &|_| None, &no_user_file).is_none());
        assert!(startup_catalog(Some("en"), &german_env, &no_user_file).is_none());

        // Coverage is measured against the template, and starter catalogs sit below the gate.
        for lang in ["de", "es"] {
            let (done, total) = built_in_coverage(lang);
            assert!(done > 0 && total > done, "{lang}: {done}/{total}");
            assert!(
                (done as f64) < FOLLOW_ENVIRONMENT_COVERAGE * total as f64,
                "{lang} is a starter catalog: {done}/{total}"
            );
        }
        assert_eq!(built_in_coverage("fr").0, 0, "no French catalog ships");
        let total = built_in_coverage("de").1;
        let tmpl: HashMap<String, String> =
            serde_json::from_str(&template("de", None, TRANSLATABLE)).unwrap();
        assert_eq!(tmpl.len(), total, "the same strings locale-template lists");
    }

    /// Catalog lookup handles exact keys, `{}` patterns, empty/unknown
    /// pass-through, user overrides, and thread-local test isolation (#1583).
    #[test]
    fn catalog_lookup_overrides_and_thread_local_isolation() {
        let mut c = Catalog::default();
        c.add_json(r#"{"New File": "Neue Datei", "Saved {}": "Gespeichert: {}", "Empty": ""}"#);
        for (input, want, msg) in [
            ("New File", "Neue Datei", "exact match"),
            ("Saved main.rs", "Gespeichert: main.rs", "pattern match"),
            ("Saved ", "Saved ", "a pattern needs its variable part"),
            ("Empty", "Empty", "an empty translation is untranslated"),
            ("Something else", "Something else", "unknown passes through"),
        ] {
            assert_eq!(c.lookup(input), want, "{msg}");
        }

        let overridden = catalog_for("de", Some(r#"{"New File": "Datei anlegen"}"#));
        assert_eq!(overridden.lookup("New File"), "Datei anlegen");
        assert_ne!(
            overridden.lookup("New Folder"),
            "New Folder",
            "built-in entries remain"
        );

        let inside = with_test_catalog(r#"{"PROBLEMS": "PROBLEME"}"#, || {
            tr("PROBLEMS").into_owned()
        });
        assert_eq!(inside, "PROBLEME");
        assert_eq!(tr("PROBLEMS"), "PROBLEMS");
        let other = with_test_catalog(r#"{"PROBLEMS": "PROBLEME"}"#, || {
            std::thread::spawn(|| tr("PROBLEMS").into_owned())
                .join()
                .unwrap()
        });
        assert_eq!(other, "PROBLEMS");
    }

    /// Built-in catalogs parse with matching `{}` placeholder counts, and
    /// `TRANSLATABLE` has no duplicates, palette titles, or blank/padded entries (#849).
    #[test]
    fn built_in_catalogs_and_translatable_list_invariants() {
        for (lang, json) in BUILT_IN {
            let map: HashMap<String, String> =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{lang}: {e}"));
            assert!(!map.is_empty(), "{lang} is empty");
            for (k, v) in &map {
                assert_eq!(
                    k.matches("{}").count(),
                    v.matches("{}").count(),
                    "{lang}: {k} -> {v}"
                );
            }
        }

        let palette: std::collections::HashSet<&str> = crate::command_registry::ALL_COMMANDS
            .iter()
            .map(|c| c.title())
            .collect();
        let mut seen = std::collections::HashSet::new();
        for s in TRANSLATABLE {
            assert!(seen.insert(*s), "{s:?} is listed twice");
            assert!(
                !palette.contains(s),
                "{s:?} is a palette title, already in every template"
            );
            assert!(!s.is_empty() && s.trim() == *s, "{s:?} is blank or padded");
        }
    }

    /// #849/#1583: templates list palette titles, every built-in key, and frame
    /// titles, leaving unknown languages blank and prefilling each built-in
    /// language only from its own exact translations.
    #[test]
    fn template_completeness_and_language_isolation() {
        let fresh_base: HashMap<String, String> =
            serde_json::from_str(&template("xx", None, &[])).unwrap();
        assert!(fresh_base.contains_key("File: Save"));
        for (lang, json) in BUILT_IN {
            let map: HashMap<String, String> = serde_json::from_str(json).unwrap();
            for key in map.keys() {
                assert!(
                    fresh_base.contains_key(key),
                    "{lang}'s {key:?} is missing from a new language's template"
                );
            }
        }
        assert!(
            fresh_base.values().all(String::is_empty),
            "a language with no catalog has nothing to fill in"
        );
        let de_base: HashMap<String, String> =
            serde_json::from_str(&template("de", None, &[])).unwrap();
        assert_eq!(
            de_base.len(),
            fresh_base.len(),
            "every language's template lists the same strings"
        );

        let fresh_all: HashMap<String, String> =
            serde_json::from_str(&template("xx", None, TRANSLATABLE)).unwrap();
        for s in TRANSLATABLE {
            assert_eq!(fresh_all.get(*s).map(String::as_str), Some(""), "{s:?}");
        }
        assert!(fresh_all.values().all(String::is_empty));
        for title in [
            "EXPLORER",
            "OUTLINE",
            "SOURCE CONTROL",
            "PROBLEMS",
            "OUTPUT",
            "UNSAVED CHANGES",
            "DISCARD CHANGES?",
            "Command Palette — Esc to close, ↑/↓ to navigate, Enter to run",
        ] {
            assert!(fresh_all.contains_key(title), "{title:?}");
        }

        for (lang, json) in BUILT_IN {
            let own: HashMap<String, String> = serde_json::from_str(json).unwrap();
            let t_base: HashMap<String, String> =
                serde_json::from_str(&template(lang, None, &[])).unwrap();
            for (key, translation) in &own {
                let want = if translation == key { "" } else { translation };
                assert_eq!(
                    t_base.get(key).map(String::as_str),
                    Some(want),
                    "{lang}'s own {key:?}"
                );
            }
            for (other, other_json) in BUILT_IN.iter().filter(|(l, _)| l != lang) {
                let theirs: HashMap<String, String> = serde_json::from_str(other_json).unwrap();
                for key in theirs.keys().filter(|k| !own.contains_key(*k)) {
                    assert_eq!(
                        t_base.get(key).map(String::as_str),
                        Some(""),
                        "{lang}'s template must offer {other}'s {key:?} blank"
                    );
                }
            }
            let t_all: HashMap<String, String> =
                serde_json::from_str(&template(lang, None, TRANSLATABLE)).unwrap();
            for s in TRANSLATABLE {
                let want = own
                    .get(*s)
                    .filter(|v| v.as_str() != *s)
                    .map_or("", String::as_str);
                assert_eq!(
                    t_all.get(*s).map(String::as_str),
                    Some(want),
                    "{lang}: {s:?}"
                );
            }
        }

        let de_all: HashMap<String, String> =
            serde_json::from_str(&template("de", None, TRANSLATABLE)).unwrap();
        assert_eq!(de_all["New File"], "Neue Datei");
        assert_eq!(de_all["PROBLEMS"], "PROBLEME");
        assert_eq!(de_all["OUTPUT"], "AUSGABE");
        assert_eq!(de_all["OUTLINE"], "GLIEDERUNG");
    }
}

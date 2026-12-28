//! What each VS Code setting means in croft: one mapping for `croft
//! import-vscode` ([`crate::import_vscode`]) and for the
//! `.vscode/settings.json` layer ([`crate::config_layers`]).

use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// One VS Code settings key croft understands, and how it lands.
pub(crate) struct SettingMap {
    pub(crate) vscode: &'static str,
    /// Croft pref key, or `None` when the source key sets more than one.
    pub(crate) croft: &'static str,
    convert: fn(&Value) -> Option<Value>,
}

fn as_bool(v: &Value) -> Option<Value> {
    v.as_bool().map(Value::from)
}

fn negated(v: &Value) -> Option<Value> {
    v.as_bool().map(|b| Value::from(!b))
}

/// VS Code writes this one as a bool OR as `"on"` / `"off"` / `"auto"`
/// depending on the setting's age.
fn off_means_disabled(v: &Value) -> Option<Value> {
    match v {
        Value::Bool(b) => Some(Value::from(!*b)),
        Value::String(s) => Some(Value::from(s == "off")),
        _ => None,
    }
}

fn never_means_disabled(v: &Value) -> Option<Value> {
    v.as_str().map(|s| Value::from(s == "never"))
}

fn none_means_disabled(v: &Value) -> Option<Value> {
    v.as_str().map(|s| Value::from(s == "none"))
}

fn as_word_suggestions(v: &Value) -> Option<Value> {
    // VS Code took a boolean before 1.84 (`true` was matching documents) and
    // takes one of four ids since; croft keeps the ids.
    let mapped = match v {
        Value::Bool(true) => "matchingDocuments",
        Value::Bool(false) => "off",
        Value::String(s) => match s.as_str() {
            "off" | "currentDocument" | "matchingDocuments" | "allDocuments" => s.as_str(),
            _ => return None,
        },
        _ => return None,
    };
    Some(Value::String(mapped.to_string()))
}

fn as_whitespace_mode(v: &Value) -> Option<Value> {
    // VS Code has five whitespace modes; croft has three (WhitespaceMode:
    // none, selection, all). Only ids croft can actually represent are
    // emitted.
    //
    // An earlier version mapped `selection` and `trailing` onto "boundary",
    // which croft has NO variant for. `selection` still behaved correctly by
    // ACCIDENT: `WhitespaceMode::from_pref` sends anything unrecognised to
    // Selection, so a wrong id landed on the right mode and would have broken
    // the moment that fallback changed.
    let s = v.as_str()?;
    let mapped = match s {
        "none" | "selection" | "all" => s,
        // Neither has a croft mode: `boundary` marks whitespace BETWEEN words
        // and `trailing` only at line ends, so rendering either as `all`
        // would mark whitespace the user deliberately kept. The honest
        // nearest is none, and the caller reports the loss.
        "boundary" | "trailing" => "none",
        _ => return None,
    };
    Some(Value::from(mapped))
}

/// VS Code's `editor.rulers` (#1524): each ruler is a column number or an
/// object with a `column` (and a `color` croft does not carry). An entry
/// that is neither, or not a usable column, is left out.
fn as_rulers(v: &Value) -> Option<Value> {
    let columns: Vec<u16> = v
        .as_array()?
        .iter()
        .filter_map(|r| r.as_u64().or_else(|| r.get("column")?.as_u64()))
        .filter_map(|c| u16::try_from(c).ok())
        .filter(|&c| c > 0)
        .collect();
    Some(Value::from(columns))
}

/// `editor.lineNumbers` (#1576): VS Code's four modes are croft's.
fn as_line_numbers(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| matches!(*s, "on" | "off" | "relative" | "interval"))
        .map(Value::from)
}

fn as_scrollback(v: &Value) -> Option<Value> {
    v.as_u64().map(Value::from)
}

/// `editor.tabSize` (#1553): positive tab width (1..=16); 0 or non-integers
/// are rejected rather than imported as an unusable width.
fn as_tab_size(v: &Value) -> Option<Value> {
    v.as_u64()
        .filter(|&n| (1..=16).contains(&n))
        .map(Value::from)
}

/// VS Code's `files.exclude` / `search.exclude` object (#1345): the globs
/// set to `true`. A `when` clause hides a file only next to a sibling croft
/// does not look for, so it is left out: a dropped entry shows a file, a
/// misread one would hide it.
///
/// VS Code matches these globs against the workspace-relative path, so a
/// bare `build` is the root's `build` only, where croft's own bare glob
/// matches at any depth and hid `scripts/build/` too (#1479). Such a glob
/// crosses anchored, as `/build`. A glob that already starts with `/`
/// matches no workspace-relative path in VS Code, so it is left out rather
/// than read as croft's root anchor, which would hide a file VS Code shows.
///
/// A glob set to `false` takes back the same glob from a lower layer, as in
/// VS Code, so it crosses as `!glob` (#1494). A glob that itself starts
/// with `!` is a literal one in VS Code, so it crosses escaped, as `\!glob`.
fn as_enabled_globs(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    Some(Value::from(
        obj.iter()
            .filter(|(glob, on)| on.as_bool().is_some() && !glob.starts_with('/'))
            .map(|(glob, on)| {
                let glob = if glob.starts_with('!') && glob.contains('/') {
                    format!("\\{glob}")
                } else if glob.contains('/') || glob.starts_with("**") {
                    glob.clone()
                } else {
                    format!("/{glob}")
                };
                if on.as_bool() == Some(true) {
                    glob
                } else {
                    format!("!{glob}")
                }
            })
            .collect::<Vec<String>>(),
    ))
}

/// A non-empty string, or an explicit `null`, which VS Code accepts for
/// `editor.defaultFormatter` to clear one named in a lower layer.
fn as_string(v: &Value) -> Option<Value> {
    if v.is_null() {
        return Some(Value::Null);
    }
    v.as_str().filter(|s| !s.is_empty()).map(Value::from)
}

/// VS Code's `files.associations` object (#1574): each glob with the
/// language id it names, kept where croft can highlight or serve that
/// language (or it is `plaintext`). An entry naming a language croft has
/// neither is left out, so the file keeps the language croft picks for it.
fn as_associations(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    let kept: Map<String, Value> = obj
        .iter()
        .filter_map(|(glob, id)| {
            let id = crate::highlight::normalised_language_id(id.as_str()?);
            crate::highlight::known_language_id(&id).then(|| (glob.clone(), Value::from(id)))
        })
        .collect();
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// The `files.associations` entries [`as_associations`] leaves out, one
/// report line each, so the import lists every language croft lacks.
fn rejected_associations(v: &Value) -> Vec<String> {
    let Some(obj) = v.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter(|(_, id)| {
            id.as_str().is_none_or(|id| {
                !crate::highlight::known_language_id(&crate::highlight::normalised_language_id(id))
            })
        })
        .map(|(glob, id)| format!("files.associations {glob} (croft has no language {id})"))
        .collect()
}

/// `files.encoding` (#1432), kept as written when croft can decode it, so
/// an id croft has no encoding for is reported rather than imported.
fn as_encoding(v: &Value) -> Option<Value> {
    let id = v.as_str()?;
    crate::file_encoding::parse(id).map(|_| Value::from(id))
}

/// The croft settings a VS Code `settings.json` key maps to, for telling a
/// user who wrote the VS Code name in croft's config which keys to use
/// (#1607). `files.autoSave` sets two: its focus and window modes are
/// `auto_save_on_focus_change`, not a delayed `auto_save`.
pub fn croft_keys_for(vscode_key: &str) -> Option<&'static [&'static str]> {
    match vscode_key {
        "files.autoSave" => Some(&["auto_save", "auto_save_on_focus_change"]),
        "workbench.colorTheme" => Some(&["theme"]),
        _ => SETTINGS
            .iter()
            .find(|m| m.vscode == vscode_key)
            .map(|m| std::slice::from_ref(&m.croft)),
    }
}

pub(crate) const SETTINGS: &[SettingMap] = &[
    SettingMap {
        vscode: "json.schemas",
        croft: "json_schemas",
        convert: |v| v.is_array().then(|| v.clone()),
    },
    SettingMap {
        vscode: "yaml.schemas",
        croft: "yaml_schemas",
        convert: |v| v.is_object().then(|| v.clone()),
    },
    SettingMap {
        vscode: "editor.formatOnSave",
        croft: "format_on_save",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.codeActionsOnSave",
        croft: "code_actions_on_save",
        convert: |v| v.is_object().then(|| v.clone()),
    },
    SettingMap {
        vscode: "editor.defaultFormatter",
        croft: "default_formatter",
        convert: as_string,
    },
    SettingMap {
        vscode: "editor.tabSize",
        croft: "tab_size",
        convert: as_tab_size,
    },
    SettingMap {
        vscode: "editor.insertSpaces",
        croft: "insert_spaces",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.detectIndentation",
        croft: "detect_indentation",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.insertFinalNewline",
        croft: "insert_final_newline",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.trimTrailingWhitespace",
        croft: "trim_trailing_whitespace",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.trimFinalNewlines",
        croft: "trim_final_newlines",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.formatOnType",
        croft: "format_on_type",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.bracketPairColorization.enabled",
        croft: "disable_bracket_colors",
        convert: negated,
    },
    SettingMap {
        vscode: "editor.guides.indentation",
        croft: "disable_indent_guides",
        convert: negated,
    },
    SettingMap {
        vscode: "editor.lineNumbers",
        croft: "line_numbers",
        convert: as_line_numbers,
    },
    SettingMap {
        vscode: "editor.inlayHints.enabled",
        croft: "disable_inlay_hints",
        convert: off_means_disabled,
    },
    SettingMap {
        vscode: "editor.autoClosingBrackets",
        croft: "disable_auto_close_pairs",
        convert: never_means_disabled,
    },
    SettingMap {
        vscode: "debug.inlineValues",
        croft: "disable_inline_values",
        convert: off_means_disabled,
    },
    SettingMap {
        vscode: "debug.saveBeforeStart",
        croft: "disable_save_before_debug",
        convert: none_means_disabled,
    },
    SettingMap {
        vscode: "workbench.editor.enablePreviewFromQuickOpen",
        croft: "quick_open_preview",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.wordWrap",
        croft: "word_wrap",
        convert: |v| match v.as_str()? {
            "on" | "off" => Some(v.clone()),
            _ => None,
        },
    },
    SettingMap {
        vscode: "editor.minimap.enabled",
        croft: "layout",
        convert: |v| Some(serde_json::json!({"minimap": v.as_bool()?})),
    },
    SettingMap {
        vscode: "editor.renderWhitespace",
        croft: "render_whitespace",
        convert: as_whitespace_mode,
    },
    SettingMap {
        vscode: "editor.rulers",
        croft: "rulers",
        convert: as_rulers,
    },
    SettingMap {
        vscode: "editor.wordBasedSuggestions",
        croft: "word_based_suggestions",
        convert: as_word_suggestions,
    },
    SettingMap {
        vscode: "terminal.integrated.scrollback",
        croft: "terminal_scrollback",
        convert: as_scrollback,
    },
    SettingMap {
        vscode: "terminal.integrated.copyOnSelection",
        croft: "copy_on_select",
        convert: as_bool,
    },
    SettingMap {
        vscode: "explorer.compactFolders",
        croft: "disable_compact_folders",
        convert: negated,
    },
    SettingMap {
        vscode: "files.exclude",
        croft: "files_exclude",
        convert: as_enabled_globs,
    },
    SettingMap {
        vscode: "search.exclude",
        croft: "search_exclude",
        convert: as_enabled_globs,
    },
    SettingMap {
        vscode: "files.associations",
        croft: "files_associations",
        convert: as_associations,
    },
    SettingMap {
        vscode: "files.encoding",
        croft: "files_encoding",
        convert: as_encoding,
    },
];

/// Map a VS Code settings object onto croft's keys.
///
/// THE mapping, used by both callers: this importer and the
/// `.vscode/settings.json` workspace layer in [`crate::config_layers`].
/// They had a table each, and the tables had already drifted (one treated
/// `files.autoSave: "onWindowChange"` as a save-on-focus-change, the other
/// ignored it), so the same file meant different things depending on which
/// path read it.
///
/// Returns the croft settings, the VS Code keys with no croft equivalent,
/// and any lossy conversions worth reporting.
pub fn map_settings(
    obj: &Map<String, Value>,
) -> (BTreeMap<String, Value>, Vec<String>, Vec<String>) {
    let mut settings: BTreeMap<String, Value> = BTreeMap::new();
    let mut unmapped: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for (key, value) in obj {
        if let Some(ids) = language_block_ids(key) {
            // `"[typescript]": { "editor.defaultFormatter": … }`, also as
            // `"[javascript][typescript]"` (#1499): the formatter each
            // language names. A grouped block keeps its whole key
            // (`javascript][typescript`) so a layer's grouped block does
            // not overwrite another layer's single-language one, which
            // VS Code ranks above it. An explicit `null` is kept as "" so
            // it still shadows the formatter named for every file. The
            // block's other keys map per language (#1440).
            let mut block = value.clone();
            if let Some(formatter) = block.get("editor.defaultFormatter").and_then(as_string) {
                if let Some(b) = block.as_object_mut() {
                    b.remove("editor.defaultFormatter");
                }
                let formatter = if formatter.is_null() {
                    Value::from("")
                } else {
                    formatter
                };
                let map = settings
                    .entry(String::from("language_formatters"))
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(map) = map.as_object_mut() {
                    map.insert(ids.join("]["), formatter);
                }
            }
            map_language_block(
                key,
                &ids,
                &block,
                &mut settings,
                &mut unmapped,
                &mut warnings,
            );
            continue;
        }
        if key == "files.associations" {
            let rejected = rejected_associations(value);
            if !rejected.is_empty() {
                let none_kept = as_associations(value).is_none();
                unmapped.extend(rejected);
                if none_kept {
                    continue;
                }
            }
        }
        match SETTINGS.iter().find(|m| m.vscode == key) {
            Some(map) => match (map.convert)(value) {
                Some(converted) => {
                    if key == "editor.renderWhitespace" && converted != *value {
                        warnings.push(format!(
                            "editor.renderWhitespace {value} has no croft mode; using {converted}"
                        ));
                    }
                    settings.insert(map.croft.to_string(), converted);
                }
                None => unmapped.push(format!(
                    "{key} (croft has {}, but not for this value: {value})",
                    map.croft
                )),
            },
            None => {
                // `files.autoSave` sets two croft prefs, so it is handled
                // here rather than in the one-to-one table.
                if let Some(mode) = value.as_str().filter(|_| key == "files.autoSave") {
                    // Only the values VS Code actually defines are
                    // authoritative. Treating any string as one meant a TYPO
                    // ("afterDelayy") emitted `false, false` and silently
                    // turned the user's auto-save off through the workspace
                    // layer; the mapper this replaced matched three values and
                    // emitted nothing for anything else.
                    let (delay, focus) = match mode {
                        "afterDelay" => (true, false),
                        "onFocusChange" | "onWindowChange" => (false, true),
                        "off" => (false, false),
                        _ => {
                            unmapped.push(format!("{key} (unrecognised value: {value})"));
                            continue;
                        }
                    };
                    settings.insert(String::from("auto_save"), Value::from(delay));
                    settings.insert(
                        String::from("auto_save_on_focus_change"),
                        Value::from(focus),
                    );
                    continue;
                }
                if crate::lsp::settings::import_section(&mut settings, key, value) {
                    continue;
                }
                unmapped.push(key.clone());
            }
        }
    }
    unmapped.sort();
    unmapped.dedup();
    (settings, unmapped, warnings)
}

/// The language ids of a VS Code language block key (#1440): `[python]` is
/// `python`, `[javascript][typescript]` both. `None` for any other key.
fn language_block_ids(key: &str) -> Option<Vec<String>> {
    let inner = key.strip_prefix('[')?.strip_suffix(']')?;
    let ids: Vec<String> = inner.split("][").map(str::trim).map(String::from).collect();
    ids.iter()
        .all(|id| !id.is_empty() && !id.contains(['[', ']']))
        .then_some(ids)
}

/// Map one `"[id]": { … }` block (#1440) into `languages.<id>`, for each of
/// its ids. croft keys languages by VS Code's own ids, so they carry over
/// as they are. A key inside that croft maps but only globally, or does not
/// map at all, is reported with its block, as `[python] editor.rulers`.
fn map_language_block(
    key: &str,
    ids: &[String],
    value: &Value,
    settings: &mut BTreeMap<String, Value>,
    unmapped: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    let Some(inner) = value.as_object() else {
        unmapped.push(format!("{key} (not an object: {value})"));
        return;
    };
    let (mapped, inner_unmapped, inner_warnings) = map_settings(inner);
    unmapped.extend(inner_unmapped.into_iter().map(|k| format!("{key} {k}")));
    warnings.extend(inner_warnings.into_iter().map(|w| format!("{key} {w}")));
    let mut block = Map::new();
    for (croft_key, v) in mapped {
        if crate::prefs::LANGUAGE_KEYS.contains(&croft_key.as_str()) {
            block.insert(croft_key, v);
        } else {
            let vscode = SETTINGS.iter().find(|m| m.croft == croft_key).map_or(
                if croft_key.starts_with("auto_save") {
                    "files.autoSave"
                } else {
                    croft_key.as_str()
                },
                |m| m.vscode,
            );
            unmapped.push(format!(
                "{key} {vscode} (croft has {croft_key} only for every language)"
            ));
        }
    }
    if block.is_empty() {
        return;
    }
    let languages = settings
        .entry(String::from("languages"))
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(languages) = languages {
        for id in ids {
            let entry = languages
                .entry(id.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(entry) = entry {
                entry.extend(block.clone());
            }
        }
    }
}

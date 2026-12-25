//! Settings editor model (#612): each user-facing setting, its effective
//! value, which layer set it, and how it is edited in place.
//!
//! The rows come from the merged view [`crate::config_layers`] builds, so a
//! workspace override shows as the value in force with its layer named.
//! Writing goes to one layer file at a time with [`set_key`]; the caller
//! re-merges afterwards.

use crate::config_layers::LayerKind;
use crate::settings_table::Values;
use serde_json::Value;
use std::collections::BTreeMap;

/// How a setting is edited in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Enter flips it.
    Bool,
    /// Enter chooses from these values. Shift+Enter steps through them.
    Choice(Vec<String>),
    /// Enter asks for a number.
    Number,
    /// Enter asks for text.
    Text,
    /// Objects and arrays: edited in the JSON file.
    Json,
}

/// One setting as the editor lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub help: crate::settings_table::Help,
    pub default: Value,
    pub value: Value,
    pub kind: Kind,
    pub layer: LayerKind,
    /// The value differs from croft's built-in default (#1655), whichever
    /// layer set it: what "what have I changed?" lists.
    pub modified: bool,
}

/// The string settings whose values come from a fixed set
/// ([`crate::settings_table::Values`]). An empty (default) value counts as
/// the first choice, so Enter moves it to the second. An optional setting's
/// first choice is the empty one, its default, which Enter writes as no
/// value at all (#1555).
pub fn choices(key: &str) -> Option<Vec<String>> {
    let fixed = match crate::settings_table::values(key) {
        Values::OneOf(fixed) | Values::OptionalOneOf(fixed) => fixed,
        Values::Language => {
            let langs = crate::i18n::languages(&crate::paths::config_dir());
            return Some(std::iter::once(String::new()).chain(langs).collect());
        }
        Values::Theme => {
            return Some(
                crate::theme::Theme::all()
                    .iter()
                    .map(|t| t.id().to_string())
                    .collect(),
            );
        }
        Values::Any | Values::OptionalText | Values::OptionalNumber => return None,
    };
    Some(fixed.iter().map(|c| c.to_string()).collect())
}

/// The optional settings (#1555): unset, their value is `null`. Text and
/// Number rows of these take an empty entry as unset.
fn is_optional(key: &str) -> bool {
    crate::settings_table::values(key).optional()
}

/// How an unset (`null`) setting is edited: its declared kind, since `null`
/// says nothing of its type, or, for a setting with no declaration, the JSON
/// file.
fn unset_kind(key: &str) -> Kind {
    match crate::settings_table::values(key) {
        Values::OptionalText => Kind::Text,
        Values::OptionalNumber => Kind::Number,
        _ => choices(key).map_or(Kind::Json, Kind::Choice),
    }
}

/// Every editable setting of `prefs` in key order, with the layer
/// `provenance` says set it.
pub fn rows(prefs: &crate::prefs::Prefs, provenance: &BTreeMap<String, LayerKind>) -> Vec<Row> {
    let Ok(Value::Object(mut map)) = serde_json::to_value(prefs) else {
        return Vec::new();
    };
    let mut defaults = match serde_json::to_value(crate::prefs::Prefs::default()) {
        Ok(Value::Object(d)) => d,
        _ => serde_json::Map::new(),
    };
    let mut out: Vec<Row> = crate::settings_table::SETTINGS
        .iter()
        .filter_map(|setting| {
            let help = crate::settings_table::help(setting.key)?;
            let key = setting.key.to_string();
            // Map settings (`languages`, `lsp`) use `skip_serializing_if = "BTreeMap::is_empty"`,
            // so their empty defaults are omitted from serialized `Prefs`.
            let default = defaults
                .remove(setting.key)
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            let value = map.remove(setting.key).unwrap_or_else(|| default.clone());
            let kind = match &value {
                Value::Bool(_) => Kind::Bool,
                Value::Number(_) => Kind::Number,
                Value::String(_) => choices(&key).map(Kind::Choice).unwrap_or(Kind::Text),
                Value::Null => unset_kind(&key),
                _ => Kind::Json,
            };
            let layer = crate::config_layers::layer_of(provenance, &key);
            Some(Row {
                key,
                help,
                modified: default != value,
                default,
                value,
                kind,
                layer,
            })
        })
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// What a row shows for a setting at its default: an empty string, or an
/// optional setting that is unset.
pub const DEFAULT_LABEL: &str = "(default)";

/// A value as one line: strings bare, `(default)` for an empty one or an
/// unset optional one, objects and arrays as compact JSON.
pub fn display(value: &Value) -> String {
    match value {
        Value::String(s) if s.is_empty() => String::from(DEFAULT_LABEL),
        Value::Null => String::from(DEFAULT_LABEL),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl Row {
    /// The human label names the feature. A `disable_*` flag therefore
    /// reads as on when its stored value is false. Editing still uses the
    /// original key and value.
    pub fn label(&self, value: &Value) -> String {
        match value {
            Value::Bool(b) => {
                let enabled = *b != self.key.starts_with("disable_");
                String::from(if enabled { "On" } else { "Off" })
            }
            Value::Number(n) if self.key == "terminal_scrollback" && n.as_u64() == Some(0) => {
                String::from("5000")
            }
            Value::Null if self.key == "locale" => String::from("System language"),
            Value::Null if self.key == "color_depth" => String::from("Terminal default"),
            _ => display(value),
        }
    }
}

/// Match each word against the title, help, displayed value or JSON key.
/// Accept familiar spellings such as `files.exclude` and `files exclude`.
pub fn matches(row: &Row, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {} {} {}",
        row.key,
        row.key.replace('_', " "),
        row.help.title,
        row.help.description,
        row.label(&row.value),
        display(&row.value)
    )
    .to_lowercase();
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        hay.contains(&word) || (word.contains('.') && row.key.contains(&word.replace('.', "_")))
    })
}

/// The next Bool or Choice value when stepping, or `None` for other kinds.
pub fn next_value(row: &Row) -> Option<Value> {
    match (&row.kind, &row.value) {
        (Kind::Bool, Value::Bool(b)) => Some(Value::Bool(!b)),
        (Kind::Choice(c), v) if !c.is_empty() => {
            let now = v.as_str().unwrap_or_default();
            let at = c.iter().position(|x| x == now).unwrap_or(0);
            let next = &c[(at + 1) % c.len()];
            Some(if next.is_empty() && is_optional(&row.key) {
                Value::Null
            } else {
                Value::String(next.clone())
            })
        }
        _ => None,
    }
}

/// The value typed into a Number or Text row's prompt (#1555). A Number
/// must be a whole number. An optional setting left empty, or given back
/// `(default)`, is unset, except `review_ai_prefix`, whose empty value is
/// itself a setting (no marker); any other text setting's `(default)` is
/// its empty default.
pub fn typed_value(row: &Row, text: &str) -> Result<Value, String> {
    let t = text.trim();
    let optional = is_optional(&row.key);
    if t == DEFAULT_LABEL {
        return Ok(if optional {
            Value::Null
        } else {
            Value::from("")
        });
    }
    match row.kind {
        Kind::Number if t.is_empty() && optional => Ok(Value::Null),
        Kind::Number => t
            .parse::<u64>()
            .map(Value::from)
            .map_err(|_| format!("{} needs a whole number, not \"{t}\"", row.key)),
        _ if t.is_empty() && optional && row.key != "review_ai_prefix" => Ok(Value::Null),
        _ => Ok(Value::from(t)),
    }
}

/// Whether `key` may be set to `value` (#1555): the settings, with it set,
/// still read back as croft's settings. A value of the wrong type, or a
/// word an enum setting doesn't know, would otherwise be saved, reported as
/// saved, and then ignored.
pub fn check(prefs: &crate::prefs::Prefs, key: &str, value: &Value) -> Result<(), String> {
    if key == "tab_size"
        && !value.is_null()
        && !value.as_u64().is_some_and(|n| (1..=16).contains(&n))
    {
        return Err(format!("{key} must be between 1 and 16"));
    }
    let Ok(Value::Object(mut map)) = serde_json::to_value(prefs) else {
        return Ok(());
    };
    map.insert(key.to_string(), value.clone());
    serde_json::from_value::<crate::prefs::Prefs>(Value::Object(map))
        .map(|_| ())
        .map_err(|_| format!("{key} can't be {}", display(value)))
}

/// The 0-based line of top-level `key` in a layer file's `text`, for
/// opening a JSON-only setting where it is written (#1555).
pub fn key_line(text: &str, key: &str) -> Option<usize> {
    let quoted = format!("\"{key}\"");
    text.lines().position(|l| {
        l.trim_start()
            .strip_prefix(&quoted)
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
    })
}

/// `text` (a layer file's JSONC object, or empty) with `key` set to
/// `value`; every other key keeps its value and its place, and a new key
/// goes last. A `null` value takes the key out instead, so the setting
/// falls back to its default (#1555). Read as JSONC like the layer loader,
/// and edited in place, so the file's comments and layout survive
/// ([`written`], #2904). An error when the text is not a JSON object.
pub fn set_key(text: &str, key: &str, value: Value) -> Result<String, String> {
    let mut map = if text.trim().is_empty() {
        serde_json::Map::new()
    } else {
        parse_layer(text)?
    };
    if value.is_null() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), value);
    }
    written(text, map)
}

/// Like [`set_key`], and also drops `key` from the active `platform` block
/// (`"macos"` / `"linux"` / `"android"`) when present so a platform-scoped
/// entry in the same file cannot shadow the newly written flat value (#1055).
pub fn set_key_for_platform(
    text: &str,
    key: &str,
    value: Value,
    platform: &str,
) -> Result<String, String> {
    let mut map = if text.trim().is_empty() {
        serde_json::Map::new()
    } else {
        parse_layer(text)?
    };
    if let Some(Value::Object(block)) = map.get_mut(platform) {
        block.remove(key);
    }
    if value.is_null() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), value);
    }
    written(text, map)
}

/// A layer file's text as its JSON object, read as JSONC like the layer
/// loader: comments and trailing commas are allowed, as in VS Code's
/// `settings.json` and in the file Open Settings (JSON) creates.
fn parse_layer(text: &str) -> Result<serde_json::Map<String, Value>, String> {
    match serde_json::from_str::<Value>(&crate::jsonc::strip_jsonc(text)) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(String::from("the settings file is not a JSON object")),
        Err(e) => Err(format!("the settings file does not parse: {e}")),
    }
}

/// What a layer file `text` becomes holding `map`: the file edited in place,
/// so its comments, layout and key order stay as the user wrote them, as
/// when croft saves a setting from anywhere else (#1129, #2904). Plain,
/// pretty-printed JSON only for a file there was none of, or one the
/// in-place edit cannot place.
fn written(text: &str, map: serde_json::Map<String, Value>) -> Result<String, String> {
    let new = Value::Object(map);
    if !text.trim().is_empty()
        && let Some(edited) = crate::jsonc_edit::update(text, &new)
    {
        return Ok(edited);
    }
    serde_json::to_string_pretty(&new)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}

/// `text` (a layer file's JSONC object) without `key` (#1655), written
/// like [`set_key`], in place; `Ok(None)` when the file does not set it,
/// so nothing is written. Also drops `key` from the active `platform`
/// scope block (`"linux"` / `"macos"` / `"android"`), which the loader
/// merges over the flat keys. An error when the text is not a JSON object.
pub fn remove_key(text: &str, key: &str, platform: &str) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut map = parse_layer(text)?;
    let mut removed = map.remove(key).is_some();
    if let Some(Value::Object(block)) = map.get_mut(platform) {
        removed |= block.remove(key).is_some();
    }
    if !removed {
        return Ok(None);
    }
    written(text, map).map(Some)
}

/// `text` (a layer file's JSONC object) with `item` taken out of the list
/// at `key`, at the top level and in every platform scope block, each of
/// which the loader merges over the flat keys on its platform; edited in
/// place like [`set_key`]. `Ok(None)` when no list there holds `item`, so
/// nothing is written. An error when the text is not a JSON object.
pub fn remove_from_list(text: &str, key: &str, item: &str) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut map = parse_layer(text)?;
    let mut removed = drop_list_item(&mut map, key, item);
    for platform in crate::config_layers::PLATFORM_KEYS {
        if let Some(Value::Object(block)) = map.get_mut(*platform) {
            removed |= drop_list_item(block, key, item);
        }
    }
    if !removed {
        return Ok(None);
    }
    written(text, map).map(Some)
}

/// Take `item` out of the list at `key` in `map`; whether it was there.
fn drop_list_item(map: &mut serde_json::Map<String, Value>, key: &str, item: &str) -> bool {
    let Some(Value::Array(list)) = map.get_mut(key) else {
        return false;
    };
    let before = list.len();
    list.retain(|v| v.as_str() != Some(item));
    list.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(key: &str, value: Value, kind: Kind) -> Row {
        Row {
            key: key.into(),
            help: crate::settings_table::Help {
                title: "",
                description: "",
            },
            default: Value::Null,
            value,
            kind,
            layer: LayerKind::Default,
            modified: false,
        }
    }

    /// #612, #1555, #2908: `rows` lists every editable setting in key order with its
    /// provenance and edit kind, every default-unset (`null`) setting has a
    /// declared non-JSON kind, and objects/lists stay `Kind::Json`.
    #[test]
    fn rows_cover_all_settings_with_kinds_layers_and_unset_invariant() {
        let prefs = crate::prefs::Prefs {
            auto_save: true,
            problems_scope: String::from("open_files"),
            ..Default::default()
        };
        let provenance = BTreeMap::from([(String::from("auto_save"), LayerKind::Workspace)]);
        let all = rows(&prefs, &provenance);
        let keys_to_hide = [
            "osk_split",
            "suppress_terminal_warning",
            "explorer_views",
            "disabled_extensions",
            "tour_done",
            "mcp_consented",
            "mcp_tool_fingerprints",
            "layout",
        ];
        let values = serde_json::to_value(&prefs).unwrap();
        for key in values.as_object().unwrap().keys() {
            assert_eq!(
                all.iter().any(|row| row.key == *key),
                !keys_to_hide.contains(&key.as_str()),
                "{key}"
            );
        }
        for row in &all {
            assert!(
                !row.help.title.is_empty() && !row.help.description.is_empty(),
                "{}",
                row.key
            );
        }
        let keys: Vec<&str> = all.iter().map(|r| r.key.as_str()).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted, "in key order");

        let get = |k: &str| all.iter().find(|r| r.key == k).unwrap();
        assert_eq!(get("auto_save").kind, Kind::Bool);
        assert_eq!(get("auto_save").value, json!(true));
        assert_eq!(get("auto_save").layer, LayerKind::Workspace);
        assert_eq!(get("copy_on_select").layer, LayerKind::Default);
        assert_eq!(
            get("problems_scope").kind,
            Kind::Choice(vec!["whole_project".into(), "open_files".into()])
        );
        assert!(matches!(get("theme").kind, Kind::Choice(ref c) if c.len() > 1));
        assert_eq!(get("files_exclude").kind, Kind::Json);
        assert_eq!(get("languages").kind, Kind::Json);
        assert_eq!(get("languages").default, json!({}));
        assert_eq!(get("languages").value, json!({}));
        assert!(!get("languages").modified);
        assert_eq!(get("lsp").kind, Kind::Json);
        assert_eq!(get("lsp").default, json!({}));
        assert!(!get("lsp").modified);
        let mut with_maps = crate::prefs::Prefs::default();
        with_maps.languages.insert(
            String::from("rust"),
            crate::prefs::LanguagePrefs {
                format_on_save: Some(true),
                ..Default::default()
            },
        );
        with_maps.lsp.insert(
            String::from("rust-analyzer"),
            crate::prefs::LspServerPrefs::default(),
        );
        let map_rows = rows(&with_maps, &BTreeMap::new());
        let lang_row = map_rows.iter().find(|r| r.key == "languages").unwrap();
        assert_eq!(lang_row.kind, Kind::Json);
        assert!(lang_row.modified);
        assert_eq!(lang_row.value["rust"]["format_on_save"], json!(true));
        let lsp_row = map_rows.iter().find(|r| r.key == "lsp").unwrap();
        assert_eq!(lsp_row.kind, Kind::Json);
        assert!(lsp_row.modified);
        assert_eq!(get("auto_save").default, json!(false));
        let blame = get("disable_inline_blame");
        assert_eq!(blame.label(&blame.value), "On");
        assert_eq!(blame.label(&json!(true)), "Off");
        assert!(matches(get("locale"), "language"));
        assert!(matches(get("files_exclude"), "files.exclude"));
        assert!(matches(get("search_exclude"), "search.exclude"));
        assert!(matches(get("disable_save_before_debug"), "save before"));
        assert!(matches(get("terminal_scrollback"), "lines of output"));

        // Default-unset optional settings (#1555, #2908).
        let defaults = rows(&crate::prefs::Prefs::default(), &BTreeMap::new());
        for r in &defaults {
            if r.value.is_null() {
                assert_ne!(r.kind, Kind::Json, "{} has no declared kind", r.key);
            }
        }
        let kind_of = |k: &str| defaults.iter().find(|r| r.key == k).unwrap().kind.clone();
        let Kind::Choice(langs) = kind_of("locale") else {
            panic!("locale is a choice: {:?}", kind_of("locale"));
        };
        assert_eq!(langs[0], "", "the first choice is the system's language");
        for lang in ["en", "de", "es"] {
            assert!(langs.iter().any(|l| l == lang), "{lang} in {langs:?}");
        }
        let Kind::Choice(depths) = kind_of("color_depth") else {
            panic!("color_depth is a choice: {:?}", kind_of("color_depth"));
        };
        assert_eq!(depths[0], "", "the first choice is the terminal's own");
        for depth in &depths[1..] {
            assert!(
                crate::color_depth::ColorDepth::from_setting(depth).is_some(),
                "{depth} is a depth croft reads"
            );
        }
        assert_eq!(kind_of("terminal_rewind_mb"), Kind::Number);
        for key in [
            "default_formatter",
            "codeql_cli_path",
            "python_interpreter",
            "lane_agent",
            "review_ai_prefix",
            "screen_reader_command",
        ] {
            assert_eq!(kind_of(key), Kind::Text, "{key}");
        }
        assert_eq!(
            kind_of("code_scanning"),
            Kind::Choice(vec!["off".into(), "on".into(), "prompt".into()])
        );
    }

    /// #612, #1555: single-line value display, underscore-aware search matching,
    /// and top-level `key_line` lookup.
    #[test]
    fn display_search_and_key_line_helpers() {
        for (val, expected) in [
            (json!("open_files"), "open_files"),
            (json!(""), "(default)"),
            (Value::Null, "(default)"),
            (json!(true), "true"),
            (json!(12), "12"),
            (json!({"a": 1}), "{\"a\":1}"),
        ] {
            assert_eq!(display(&val), expected, "{val}");
        }

        let r = row("format_on_save", json!(true), Kind::Bool);
        for (query, matched) in [
            ("format save", true),
            ("FORMAT_ON", true),
            ("true", true),
            ("format type", false),
        ] {
            assert_eq!(matches(&r, query), matched, "{query}");
        }

        let text = "{\n  \"files\": 1,\n  \"files_exclude\" : [],\n  \"x\": \"files_exclude\"\n}";
        assert_eq!(key_line(text, "files_exclude"), Some(2));
        assert_eq!(key_line(text, "files"), Some(1));
        assert_eq!(key_line(text, "search_exclude"), None);
    }

    /// #612, #1555, #2908: `next_value` flips bools, steps and wraps choices
    /// (treating empty/unknown as the first choice), unsets optional choices past
    /// their last entry, and returns `None` for non-steppable kinds.
    #[test]
    fn next_value_steps_bools_and_choices_including_optional_unset() {
        assert_eq!(
            next_value(&row("a", json!(false), Kind::Bool)),
            Some(json!(true))
        );
        let c = Kind::Choice(vec!["auto".into(), "on".into(), "off".into()]);
        assert_eq!(
            next_value(&row("p", json!("on"), c.clone())),
            Some(json!("off"))
        );
        assert_eq!(
            next_value(&row("p", json!("off"), c.clone())),
            Some(json!("auto"))
        );
        assert_eq!(next_value(&row("p", json!(""), c)), Some(json!("on")));
        assert_eq!(next_value(&row("n", json!(3), Kind::Number)), None);

        // Optional choices step from unset to the first real option and wrap back to `null`.
        let langs = Kind::Choice(vec!["".into(), "de".into(), "es".into()]);
        assert_eq!(
            next_value(&row("locale", Value::Null, langs.clone())),
            Some(json!("de"))
        );
        assert_eq!(
            next_value(&row("locale", json!("es"), langs)),
            Some(Value::Null)
        );
        let depth_kind = rows(&crate::prefs::Prefs::default(), &BTreeMap::new())
            .into_iter()
            .find(|r| r.key == "color_depth")
            .unwrap()
            .kind;
        assert_eq!(
            next_value(&row("color_depth", json!("16"), depth_kind)),
            Some(Value::Null)
        );
    }

    /// #1555: `typed_value` parses numbers and unsets only optional settings
    /// (keeping empty `review_ai_prefix` as `""`), and `check` refuses values
    /// that cannot deserialize into `Prefs`.
    #[test]
    fn typed_value_and_check_validate_and_unset_settings() {
        let rewind = row("terminal_rewind_mb", Value::Null, Kind::Number);
        assert_eq!(typed_value(&rewind, " 500 "), Ok(json!(500)));
        assert_eq!(typed_value(&rewind, ""), Ok(Value::Null));
        assert_eq!(typed_value(&rewind, "(default)"), Ok(Value::Null));
        assert!(typed_value(&rewind, "lots").unwrap_err().contains("number"));

        let codeql = row("codeql_cli_path", Value::Null, Kind::Text);
        assert_eq!(
            typed_value(&codeql, "/opt/codeql"),
            Ok(json!("/opt/codeql"))
        );
        assert_eq!(typed_value(&codeql, "  "), Ok(Value::Null));

        let scrollback = row("terminal_scrollback", json!(1000), Kind::Number);
        assert!(typed_value(&scrollback, "").is_err());

        let prefix = row("review_ai_prefix", Value::Null, Kind::Text);
        assert_eq!(typed_value(&prefix, ""), Ok(json!("")));
        assert_eq!(typed_value(&prefix, "(default)"), Ok(Value::Null));

        let plain_text = row("a_text_setting", json!(""), Kind::Text);
        assert_eq!(typed_value(&plain_text, "(default)"), Ok(json!("")));

        let prefs = crate::prefs::Prefs::default();
        assert!(check(&prefs, "code_scanning", &json!("enabled")).is_err());
        assert!(check(&prefs, "auto_save", &json!("yes")).is_err());
        assert_eq!(check(&prefs, "code_scanning", &json!("prompt")), Ok(()));
        assert_eq!(check(&prefs, "terminal_rewind_mb", &json!(500)), Ok(()));
        assert_eq!(check(&prefs, "locale", &Value::Null), Ok(()));
        for width in [json!(1), json!(16), Value::Null] {
            assert_eq!(check(&prefs, "tab_size", &width), Ok(()));
        }
        for width in [json!(0), json!(17), json!(2.5), json!("two")] {
            assert!(check(&prefs, "tab_size", &width).is_err());
        }
    }

    /// #612, #1555, #2904: `set_key` updates, inserts, and removes (`null`) keys
    /// in place while keeping JSONC comments and trailing commas, seeds empty
    /// files, and rejects non-object or malformed JSON.
    #[test]
    fn set_key_updates_adds_removes_and_preserves_jsonc_comments() {
        let out = set_key(
            "{\n  \"theme\": \"dark\",\n  \"auto_save\": false\n}",
            "auto_save",
            json!(true),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            json!({"theme": "dark", "auto_save": true})
        );
        let removed = set_key(
            "{\"locale\": \"de\", \"auto_save\": true}",
            "locale",
            Value::Null,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&removed).unwrap(),
            json!({"auto_save": true})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&set_key("", "k", json!(1)).unwrap()).unwrap(),
            json!({"k": 1})
        );
        assert!(set_key("[1, 2]", "k", json!(1)).is_err());
        assert!(set_key("{ broken", "k", json!(1)).is_err());

        // Commented JSONC edited in place (#2904).
        let text =
            "{\n  // mine\n  \"theme\": \"dark\", // the colours\n  \"auto_save\": false,\n}\n";
        let updated = set_key(text, "auto_save", json!(true)).unwrap();
        assert!(
            updated.contains("// mine") && updated.contains("// the colours"),
            "{updated}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&crate::jsonc::strip_jsonc(&updated)).unwrap(),
            json!({"theme": "dark", "auto_save": true})
        );
        let added = set_key(text, "format_on_save", json!(true)).unwrap();
        assert!(added.contains("// mine"), "{added}");
        let v: Value = serde_json::from_str(&crate::jsonc::strip_jsonc(&added)).unwrap();
        assert_eq!(v["format_on_save"], json!(true));
        assert_eq!(v["theme"], json!("dark"));
    }

    /// #1655, #2904, #2920: `remove_key` clears flat and active-platform entries
    /// in JSONC in place, and `remove_from_list` drops an item from top-level and
    /// every platform block while returning `Ok(None)` when untouched.
    #[test]
    fn remove_key_and_remove_from_list_handle_jsonc_and_platform_blocks() {
        let jsonc = "{\n  // mine\n  \"theme\": \"dark\",\n  \"auto_save\": true,\n}";
        let out = remove_key(jsonc, "auto_save", "linux").unwrap().unwrap();
        assert!(out.contains("// mine"), "{out}");
        assert_eq!(
            serde_json::from_str::<Value>(&crate::jsonc::strip_jsonc(&out)).unwrap(),
            json!({"theme": "dark"})
        );

        let scoped = r#"{"theme":"dark","linux":{"theme":"nord"},"macos":{"theme":"x"}}"#;
        let out = remove_key(scoped, "theme", "linux").unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            json!({"linux": {}, "macos": {"theme": "x"}})
        );

        let only_scoped = r#"{"linux":{"auto_save":true}}"#;
        let out = remove_key(only_scoped, "auto_save", "linux")
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            json!({"linux": {}})
        );
        assert_eq!(remove_key(only_scoped, "auto_save", "macos").unwrap(), None);
        assert_eq!(remove_key("", "k", "linux").unwrap(), None);
        assert!(remove_key("[1, 2]", "k", "linux").is_err());
        assert!(remove_key("{ broken", "k", "linux").is_err());

        // List removal across top-level and every platform block (#2920).
        let text = "{\n  // mine\n  \"theme\": \"nord\",\n  \"mcp_consented\": [\"a\", \"b\"],\n  \"linux\": { \"mcp_consented\": [\"a\"] },\n  \"macos\": { \"mcp_consented\": [\"c\", \"a\"] }\n}\n";
        let edited = remove_from_list(text, "mcp_consented", "a")
            .unwrap()
            .expect("the file lists it");
        let v: Value = serde_json::from_str(&crate::jsonc::strip_jsonc(&edited)).unwrap();
        assert_eq!(v["mcp_consented"], json!(["b"]));
        assert_eq!(v["linux"]["mcp_consented"], json!([]));
        assert_eq!(v["macos"]["mcp_consented"], json!(["c"]));
        assert!(
            edited.contains("// mine") && edited.contains("nord"),
            "{edited}"
        );
        assert_eq!(remove_from_list(&edited, "mcp_consented", "a"), Ok(None));
        assert_eq!(remove_from_list("", "mcp_consented", "a"), Ok(None));
    }
}

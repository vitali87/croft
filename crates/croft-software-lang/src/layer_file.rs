//! Reading and editing one settings layer file as text, so its comments and
//! layout survive. `prefs` and `settings_editor` both write through here.

use std::path::Path;

use serde_json::{Map, Value};

pub const PLATFORM_KEYS: &[&str] = &["macos", "linux", "android"];

/// A layer file's text as its JSON object, read as JSONC like the layer
/// loader: comments and trailing commas are allowed, as in VS Code's
/// `settings.json` and in the file Open Settings (JSON) creates.
pub fn parse_layer(text: &str) -> Result<serde_json::Map<String, Value>, String> {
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
pub fn written(text: &str, map: serde_json::Map<String, Value>) -> Result<String, String> {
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

/// `text` (a layer file's JSONC object) with `item` taken out of the list
/// at `key`, at the top level and in every platform scope block, each of
/// which the loader merges over the flat keys on its platform; edited in
/// place like `settings_editor::set_key`. `Ok(None)` when no list there holds `item`, so
/// nothing is written. An error when the text is not a JSON object.
pub fn remove_from_list(text: &str, key: &str, item: &str) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut map = parse_layer(text)?;
    let mut removed = drop_list_item(&mut map, key, item);
    for platform in PLATFORM_KEYS {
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

/// Largest layer file croft will read: layers are hand-written settings, so
/// anything past this is a mistake (or a hostile `extends` target such as
/// `/dev/zero`) and refusing beats an unbounded read.
pub(crate) const LAYER_FILE_MAX: u64 = 1024 * 1024;

/// Read a layer file's text, refusing non-regular files (a FIFO would block
/// startup, a device file would read forever) and oversized ones, both with
/// a warning. A missing file stays silent — absent layers are normal.
pub fn read_layer_file(path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return None;
        }
        // A file croft cannot even stat (a parent it may not search, a
        // symlink loop) is as unreadable as one it cannot open.
        Err(e) => {
            warnings.push(format!(
                "{}: could not be read ({e}) — layer ignored",
                path.display()
            ));
            return None;
        }
    };
    if !meta.is_file() {
        warnings.push(format!(
            "{}: not a regular file — layer ignored",
            path.display()
        ));
        return None;
    }
    if meta.len() > LAYER_FILE_MAX {
        warnings.push(format!(
            "{}: larger than {LAYER_FILE_MAX} bytes — layer ignored",
            path.display()
        ));
        return None;
    }
    // Unreadable (permissions, not UTF-8) is as broken as unparsable, and
    // was just as silent.
    std::fs::read_to_string(path)
        .map_err(|e| {
            warnings.push(format!(
                "{}: could not be read ({e}) — layer ignored",
                path.display()
            ));
        })
        .ok()
}

/// Deep-merge `over` into `base`: objects merge key-wise, everything else
/// (arrays included) replaces. The documented rule — arrays replace so a
/// workspace can *narrow* a list rather than only ever append.
pub(crate) fn deep_merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                deep_merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

/// The platform key active on this build, matching the scope-block names.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        "linux"
    }
}

/// The synced layer's file name (#262). Config sync pushes the projection
/// of the connecting machine's `config.json` here: a file of its own, so
/// the push can never overwrite consent or fingerprints the remote keeps in
/// its own `config.json`, and above that `config.json` in the merge, so the
/// theme follows the user. `config.local.json` still wins on the box.
pub const SYNCED_CONFIG_NAME: &str = "config.synced.json";

/// The keys of a `config.json` document that may travel to another machine
/// (#262): the appearance and editor toggles a workspace may also set
/// ([`crate::settings_table::Scope::Workspace`]), read from the flat top
/// level. `None` when the document has none of them, so a machine with
/// nothing to share pushes nothing.
pub fn synced_projection(doc: &Map<String, Value>) -> Option<Map<String, Value>> {
    let out: Map<String, Value> = doc
        .iter()
        .filter(|(k, _)| crate::settings_table::workspace_may_set(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// #2904, #2920: an item goes from the top-level list and every platform
    /// block's, and `Ok(None)` says that no list held it.
    #[test]
    fn remove_from_list_reads_jsonc_and_every_platform_block() {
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

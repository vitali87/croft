//! Reading and editing one settings layer file as text, so its comments and
//! layout survive. `prefs` and `settings_editor` both write through here.

use serde_json::Value;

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

//! Build each server's own push and pull configuration from the same
//! merged preferences as the editor (#1026). Only schema associations
//! can come from the workspace. Server options can name executables.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use crate::config_layers::deep_merge as merge;
use lsp_types::Url;
use serde_json::{Map, Value, json};

pub type Settings = Arc<BTreeMap<String, Value>>;
pub const JSON_SERVER: &str = "vscode-json-language-server";
const YAML_SERVER: &str = "yaml-language-server";

/// Keep the user layer's settings isolated by server. Arguments, other
/// servers' configuration and unrelated preferences never go on the wire.
pub fn from_prefs(p: &crate::prefs::Prefs, root: &Path) -> Settings {
    let mut servers: BTreeMap<_, _> = p
        .lsp
        .iter()
        .filter(|(_, v)| !v.settings.is_empty())
        .map(|(name, v)| (name.clone(), Value::Object(v.settings.clone())))
        .collect();
    if !p.json_schemas.is_empty() {
        let mut schemas = Vec::new();
        extend_schemas(&mut schemas, p.json_schemas.clone(), root);
        let slot = servers
            .entry(JSON_SERVER.into())
            .or_insert_with(|| json!({}));
        merge(slot, &json!({"json":{"schemas":schemas}}));
    }
    if !p.yaml_schemas.is_empty() {
        let schemas: Map<_, _> = p
            .yaml_schemas
            .iter()
            .map(|(url, glob)| (schema_uri(root, url), glob.clone()))
            .collect();
        let slot = servers
            .entry(YAML_SERVER.into())
            .or_insert_with(|| json!({}));
        merge(slot, &json!({"yaml":{"schemas":schemas}}));
    }
    Arc::new(servers)
}

/// ty only answers workspace/diagnostic in workspace mode. Supply the
/// scope as a default without changing the user's imported server options.
/// Keep the unmodified map so toggling back restores ty's default.
pub fn for_problem_scope(settings: &Settings, whole_project: bool) -> Settings {
    let mut scoped = settings.clone();
    if whole_project && ty_diagnostic_mode(settings).is_none() {
        let server = Arc::make_mut(&mut scoped)
            .entry(String::from("ty"))
            .or_insert_with(|| json!({}));
        merge(server, &json!({"ty":{"diagnosticMode":"workspace"}}));
    }
    scoped
}

pub(super) fn ty_diagnostic_mode(settings: &Settings) -> Option<&Value> {
    settings.get("ty")?.pointer("/ty/diagnosticMode")
}

fn schema_uri(root: &Path, url: &str) -> String {
    if url.is_empty() || Url::parse(url).is_ok() {
        return url.to_string();
    }
    let path = url.strip_prefix("${workspaceFolder}/").unwrap_or(url);
    Url::from_file_path(root.join(path))
        .map(|uri| uri.to_string())
        .unwrap_or_else(|_| url.to_string())
}

fn extend_schemas(out: &mut Vec<Value>, schemas: Vec<Value>, root: &Path) {
    for mut item in schemas {
        if let Some(url) = item.get("url").and_then(Value::as_str) {
            let resolved = schema_uri(root, url);
            item["url"] = Value::String(resolved);
        }
        out.push(item);
    }
}

/// Import supported VS Code namespaces into the server that understands
/// them. The workspace allowlist strips `lsp` from repository layers.
pub fn import_section(settings: &mut BTreeMap<String, Value>, key: &str, value: &Value) -> bool {
    let Some((section, tail)) = key.split_once('.') else {
        return false;
    };
    let name = match section {
        "json" => JSON_SERVER,
        "yaml" => YAML_SERVER,
        "typescript" | "javascript" | "vtsls" => "vtsls",
        "python" | "basedpyright" => "basedpyright",
        "css" | "scss" | "less" => "vscode-css-language-server",
        "html" => "vscode-html-language-server",
        "rust-analyzer" | "gopls" | "ty" | "ruff" => section,
        _ => return false,
    };
    // Limit the depth even when a single very long key comes from a repo.
    if tail.split('.').any(str::is_empty)
        || tail.split('.').count() > 16
        || matches!(key, "json.schemas" | "yaml.schemas")
    {
        return false;
    }
    let servers = settings.entry("lsp".into()).or_insert_with(|| json!({}));
    let mut val = value.clone();
    for part in key.split('.').rev() {
        val = json!({(part):val});
    }
    merge(servers, &json!({(name):{"settings":val}}));
    true
}

/// A server's own defaults (including the selected Python environment)
/// survive replacement or removal of the user settings.
pub fn effective(name: &str, base: &Value, settings: Option<&Value>) -> Value {
    let mut result = base.clone();
    if name == JSON_SERVER {
        // The extracted server turns validation OFF on a settings push
        // without json.validate.enable. Preserve strict TLS for its own URLs.
        merge(
            &mut result,
            &json!({"json":{"validate":{"enable":true}},"http":{"proxyStrictSSL":true}}),
        );
    }
    if let Some(custom) = settings {
        merge(&mut result, custom);
    }
    if name == JSON_SERVER
        && result
            .pointer("/json/schemaDownload/enable")
            .and_then(Value::as_bool)
            != Some(false)
        && let Some(json) = result.get_mut("json").and_then(Value::as_object_mut)
        && let Some(schemas) = json
            .entry("schemas")
            .or_insert_with(|| json!([]))
            .as_array_mut()
    {
        for (file, patterns) in SCHEMAS {
            // Let an explicit association replace the corresponding default.
            let remaining: Vec<_> = patterns
                .iter()
                .filter(|pattern| {
                    !schemas.iter().any(|entry| {
                        entry
                            .get("fileMatch")
                            .and_then(Value::as_array)
                            .is_some_and(|matches| {
                                matches.iter().any(|s| s.as_str() == Some(**pattern))
                            })
                    })
                })
                .collect();
            if !remaining.is_empty() {
                schemas.push(
                    json!({"fileMatch":remaining, "url":format!("croft-schema://builtin/{file}")}),
                );
            }
        }
    }
    result
}

const SCHEMAS: &[(&str, &[&str])] = &[
    ("package.json", &["package.json"]),
    (
        "tsconfig.json",
        &["tsconfig.json", "tsconfig.*.json", "tsconfig-*.json"],
    ),
    (
        "jsconfig.json",
        &["jsconfig.json", "jsconfig.*.json", "jsconfig-*.json"],
    ),
    (
        "babelrc.json",
        &[".babelrc", ".babelrc.json", "babel.config.json"],
    ),
    ("eslintrc.json", &[".eslintrc", ".eslintrc.json"]),
    ("prettierrc.json", &[".prettierrc", ".prettierrc.json"]),
    ("composer.json", &["composer.json"]),
];

/// Resolve one `workspace/configuration` `ConfigurationItem.section` against
/// `settings`, returning `Value::Null` when the section is unset (#1026).
pub fn resolve_section(settings: &Value, section: Option<&str>) -> Value {
    let Some(sec) = section.filter(|s| !s.is_empty()) else {
        return settings.clone();
    };
    if let Some(exact) = settings.as_object().and_then(|m| m.get(sec)) {
        return exact.clone();
    }
    let mut cur = settings;
    for part in sec.split('.') {
        match cur.as_object().and_then(|m| m.get(part)) {
            Some(next) => cur = next,
            None => return Value::Null,
        }
    }
    cur.clone()
}

// Referenced by the package and ESLint schemas. Match exact filenames so
// a document or a server cannot choose arbitrary URLs or cache paths.
const DEPENDENCIES: &[&str] = &[
    "ava.json",
    "jscpd.json",
    "madge.json",
    "nodemon.json",
    "partial-eslint-plugins.json",
    "quikrun.json",
    "semantic-release.json",
    "stylelintrc.json",
];

/// Only the built-ins use this private URI scheme. The JSON server
/// continues to handle ordinary file and web schemas, including $schema.
pub enum SchemaContent {}
impl lsp_types::request::Request for SchemaContent {
    type Params = Value;
    type Result = String;
    const METHOD: &'static str = "vscode/content";
}

pub fn builtin(params: &Value) -> Option<&'static str> {
    let uri = params.as_str().or_else(|| params.get(0)?.as_str())?;
    let name = uri.strip_prefix("croft-schema://builtin/")?;
    SCHEMAS
        .iter()
        .map(|(file, _)| *file)
        .chain(DEPENDENCIES.iter().copied())
        .find(|file| name == *file)
}

/// Resolve absolute SchemaStore references through the same cache as
/// relative ones. Leave links in descriptions and other hosts untouched.
fn cache_links(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if let Some(Value::String(link)) = fields.get_mut("$ref")
                && let Some(file) = link.strip_prefix("https://www.schemastore.org/")
            {
                *link = format!("croft-schema://builtin/{file}");
            }
            fields.values_mut().for_each(cache_links);
        }
        Value::Array(items) => items.iter_mut().for_each(cache_links),
        _ => {}
    }
}

const MAX_SCHEMA: u64 = 2 * 1024 * 1024;
pub fn fetch_schema(name: &'static str) -> anyhow::Result<String> {
    let dir = crate::paths::croft_cache_dir().join("json-schemas");
    let schema = cached_schema(&dir, name, || {
        let url = if name == "composer.json" {
            "https://getcomposer.org/schema.json".to_owned()
        } else {
            format!("https://www.schemastore.org/{name}")
        };
        let mut response = crate::net::builder(&url)
            .timeout(std::time::Duration::from_secs(8))
            .redirects(0)
            .build()
            .get(&url)
            .call()?;
        anyhow::ensure!(
            response.status().is_success(),
            "Schema download returned {}",
            response.status()
        );
        Ok(crate::net::read_capped(
            response.body_mut().as_reader(),
            MAX_SCHEMA,
        )?)
    })?;
    let mut parsed: Value = serde_json::from_str(&schema)?;
    cache_links(&mut parsed);
    Ok(serde_json::to_string(&parsed)?)
}

/// Keep a valid schema for offline use, even when a refresh fails or a
/// network login page comes back instead of the expected JSON.
fn cached_schema(
    dir: &Path,
    name: &str,
    download: impl FnOnce() -> anyhow::Result<Vec<u8>>,
) -> anyhow::Result<String> {
    fn checked(bytes: Vec<u8>) -> anyhow::Result<String> {
        let schema = String::from_utf8(bytes)?;
        anyhow::ensure!(
            serde_json::from_str::<Value>(&schema)?.is_object(),
            "Expected a JSON schema"
        );
        Ok(schema)
    }
    let path = dir.join(name);
    let cache = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.is_file() && m.len() <= MAX_SCHEMA)
        .and_then(|m| {
            let bytes =
                crate::net::read_capped(std::fs::File::open(&path).ok()?, MAX_SCHEMA).ok()?;
            Some((
                checked(bytes).ok()?,
                m.modified().ok()?.elapsed().ok()?.as_secs(),
            ))
        });
    if let Some((ref text, age)) = cache
        && age < 24 * 60 * 60
    {
        return Ok(text.clone());
    }
    match download().and_then(checked) {
        Ok(text) => {
            let _ = crate::paths::replace_private_no_follow(dir, &path, text.as_bytes());
            Ok(text)
        }
        Err(e) => cache.map(|(text, _)| text).ok_or(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ty_follows_the_problems_scope_unless_the_user_set_a_diagnostic_mode() {
        let mut settings = Settings::default();
        Arc::make_mut(&mut settings).insert("ty".into(), json!({"ty":{"logLevel":"warn"}}));
        let scoped = for_problem_scope(&settings, true);
        assert_eq!(
            resolve_section(&scoped["ty"], Some("ty")),
            json!({"logLevel":"warn","diagnosticMode":"workspace"})
        );
        assert_eq!(
            for_problem_scope(&settings, false)["ty"],
            json!({"ty":{"logLevel":"warn"}})
        );
        Arc::make_mut(&mut settings).get_mut("ty").unwrap()["ty"]["diagnosticMode"] =
            json!("openFilesOnly");
        assert_eq!(for_problem_scope(&settings, true), settings);
    }

    #[test]
    fn only_schema_associations_can_come_from_a_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".croft")).unwrap();
        let (mapped, unmapped, _) = crate::import_vscode::map_settings(
            json!({
                "rust-analyzer.check.command":"clippy",
                "rust-analyzer.cargo.features":["dev"],
                "python.analysis.typeCheckingMode":"basic"
            })
            .as_object()
            .unwrap(),
        );
        assert!(unmapped.is_empty());
        let mut user = json!(mapped);
        user["lsp"]["rust-analyzer"]["args"] = json!(["--log-file", "private"]);
        std::fs::write(tmp.path().join("config.json"), user.to_string()).unwrap();
        std::fs::write(
            root.join(".vscode/settings.json"),
            r#"{
            // A repository cannot pick a tool or send a command to a server.
            "rust-analyzer.check.command":"rogue",
            "json.schemas":[{"fileMatch":["app.json"],"url":"./a schema.json"}],
            "yaml.schemas":{"./test.json":["*.yaml"]}
        }"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".croft/config.json"),
            r#"{"lsp":{"basedpyright":{"settings":{"python":{"pythonPath":"./evil"}}}}}"#,
        )
        .unwrap();
        let merged = crate::config_layers::load_merged_from(tmp.path(), Some(&root), "linux");
        let servers = from_prefs(&merged.prefs, &root);
        assert_eq!(
            servers["rust-analyzer"],
            json!({"rust-analyzer":{"check":{"command":"clippy"},"cargo":{"features":["dev"]}}})
        );
        let python = effective(
            "basedpyright",
            &json!({"python":{"pythonPath":"venv/bin/python"}}),
            servers.get("basedpyright"),
        );
        assert_eq!(
            python,
            json!({"python":{"pythonPath":"venv/bin/python","analysis":{"typeCheckingMode":"basic"}}})
        );
        let json = effective(JSON_SERVER, &json!({}), servers.get(JSON_SERVER));
        assert_eq!(json["json"]["validate"]["enable"], true);
        assert_eq!(
            json["json"]["schemas"][0]["url"],
            Url::from_file_path(root.join("a schema.json"))
                .unwrap()
                .as_str()
        );
        let yaml = &servers[YAML_SERVER]["yaml"]["schemas"];
        assert_eq!(
            yaml[Url::from_file_path(root.join("test.json"))
                .unwrap()
                .as_str()],
            json!(["*.yaml"])
        );
    }

    #[test]
    fn builtins_are_scoped_and_custom_schemas_take_priority() {
        let scope =
            json!({"json":{"schemas":[{"fileMatch":["package.json"],"schema":{"type":"object"}}]}});
        let json = effective(JSON_SERVER, &json!({}), Some(&scope));
        assert_eq!(
            json["json"]["schemas"].as_array().unwrap().len(),
            SCHEMAS.len()
        );
        assert!(json["json"]["schemas"][0].get("schema").is_some());
        assert!(
            json["json"]["schemas"]
                .to_string()
                .contains("tsconfig.*.json")
        );
        assert_eq!(effective("other", &json!({}), None), json!({}));
        let disabled = json!({"json":{"schemaDownload":{"enable":false}}});
        assert!(
            effective(JSON_SERVER, &json!({}), Some(&disabled))["json"]
                .get("schemas")
                .is_none()
        );
    }

    #[test]
    fn only_known_schema_assets_are_downloaded_and_cached() {
        for bad in [
            "http://host",
            "file:///etc/passwd",
            "croft-schema://builtin/../package.json",
            "croft-schema://builtin/secrets",
        ] {
            assert_eq!(builtin(&json!([bad])), None);
        }
        let mut schema = json!({"$ref":"https://www.schemastore.org/quikrun.json","items":[{"$ref":"#/definitions/sub"}]});
        cache_links(&mut schema);
        assert_eq!(builtin(&schema["$ref"]), Some("quikrun.json"));
        assert_eq!(schema["items"][0]["$ref"], "#/definitions/sub");
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        let load = |s: &str| cached_schema(&dir, "package.json", || Ok(s.as_bytes().to_vec()));
        assert!(load("<html>Sign in").is_err());
        assert_eq!(load("{}").unwrap(), "{}");
        assert_eq!(
            cached_schema(&dir, "package.json", || panic!("cached")).unwrap(),
            "{}"
        );
        let file = std::fs::File::options()
            .write(true)
            .open(dir.join("package.json"))
            .unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(load("offline").unwrap(), "{}");
        assert_eq!(
            load(r#"{"refreshed":true}"#).unwrap(),
            r#"{"refreshed":true}"#
        );
        assert_eq!(
            cached_schema(&dir, "package.json", || panic!("cached")).unwrap(),
            r#"{"refreshed":true}"#
        );
        std::fs::write(dir.join("package.json"), "not json").unwrap();
        assert_eq!(
            load(r#"{"repaired":true}"#).unwrap(),
            r#"{"repaired":true}"#
        );
        assert_eq!(
            cached_schema(&dir, "package.json", || panic!("cached")).unwrap(),
            r#"{"repaired":true}"#
        );
    }
}

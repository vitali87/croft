//! The user's list of model servers (`providers.toml` in croft's config
//! directory), so a server's address, wire, key and limits are written once
//! and chosen by name instead of being spelled on every `croft pair`.
//!
//! ```toml
//! [fastflow]
//! base_url = "http://127.0.0.1:52625/v1"
//! timeout = 3600
//!
//! [opencode]
//! base_url = "https://opencode.ai/inference/go/v1"
//! key_env = "OPENCODE_API_KEY"   # the NAME of the variable, never the key
//! max_tokens = 16384
//! ```
//!
//! Without the file nothing changes: the endpoint comes from the pair
//! record and `ANTHROPIC_AUTH_TOKEN`, as before.

use std::path::PathBuf;

use serde::Deserialize;

use crate::session::PairTuning;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    base_url: String,
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    key_env: Option<String>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    context: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Provider {
    pub name: String,
    pub base_url: String,
    pub key_env: Option<String>,
    pub context: Option<usize>,
    pub tuning: PairTuning,
}

impl Provider {
    /// The key from the variable `key_env` names, if set and non-empty.
    pub(crate) fn key(&self) -> Option<String> {
        self.key_env
            .as_deref()
            .and_then(|v| std::env::var(v).ok())
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
    }
}

pub(crate) fn path() -> PathBuf {
    crate::paths::config_dir().join("providers.toml")
}

/// Parse the file's text. A bad entry is an error naming it, so a typo
/// shows up when the user is looking rather than as a failed turn.
pub(crate) fn parse(text: &str) -> Result<Vec<Provider>, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("providers.toml: {e}"))?;
    let mut out = Vec::new();
    for (name, value) in table {
        let entry: Entry = value
            .try_into()
            .map_err(|e| format!("providers.toml [{name}]: {e}"))?;
        let base_url = entry.base_url.trim().trim_end_matches('/').to_string();
        let parsed = url::Url::parse(&base_url)
            .map_err(|e| format!("providers.toml [{name}]: base_url: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!(
                "providers.toml [{name}]: base_url must be http or https"
            ));
        }
        if let Some(api) = &entry.api
            && !matches!(api.as_str(), "openai" | "anthropic")
        {
            return Err(format!(
                "providers.toml [{name}]: api must be openai or anthropic"
            ));
        }
        out.push(Provider {
            name,
            base_url,
            key_env: entry.key_env,
            context: entry.context,
            tuning: PairTuning {
                api: entry.api,
                max_tokens: entry.max_tokens,
                reasoning: entry.reasoning,
                timeout: entry.timeout,
            },
        });
    }
    Ok(out)
}

/// The list; empty when there is no file, and when it is unreadable (the
/// reason goes to the log, not to every caller).
pub(crate) fn load() -> Vec<Provider> {
    match std::fs::read_to_string(path()) {
        Ok(text) => parse(&text).unwrap_or_else(|e| {
            crate::output::push("Navigator", crate::output::OutputLevel::Warn, &e);
            Vec::new()
        }),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn find(name: &str) -> Option<Provider> {
    load().into_iter().find(|p| p.name == name)
}

/// The provider whose server `base_url` belongs to: same scheme, host and
/// port. A server may serve each wire under its own path (OpenCode does), so
/// the path is not compared.
pub(crate) fn for_base(providers: &[Provider], base_url: &str) -> Option<Provider> {
    let origin = |u: &str| {
        url::Url::parse(u).ok().map(|u| {
            (
                u.scheme().to_string(),
                u.host_str().map(str::to_owned),
                u.port_or_known_default(),
            )
        })
    };
    let want = origin(base_url)?;
    providers
        .iter()
        .find(|p| origin(&p.base_url).as_ref() == Some(&want))
        .cloned()
}

/// The token to send to `base_url`: its provider's own key when the list
/// has one, else `ANTHROPIC_AUTH_TOKEN` (the single-server setup).
pub(crate) fn token_for(base_url: &str) -> Option<String> {
    for_base(&load(), base_url)
        .and_then(|p| p.key())
        .or_else(|| std::env::var("ANTHROPIC_AUTH_TOKEN").ok())
}

/// Tests share one config directory, so one that writes `providers.toml`
/// holds this while others that read it wait.
#[cfg(test)]
pub(crate) static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[fastflow]
base_url = "http://127.0.0.1:52625/v1/"
timeout = 3600

[opencode]
base_url = "https://opencode.ai/inference/go/v1"
key_env = "OPENCODE_API_KEY"
max_tokens = 16384
api = "openai"
"#;

    #[test]
    fn the_list_parses_with_limits_and_a_key_name() {
        let list = parse(SAMPLE).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "fastflow");
        assert_eq!(list[0].base_url, "http://127.0.0.1:52625/v1");
        assert_eq!(list[0].tuning.timeout, Some(3600));
        assert_eq!(list[1].key_env.as_deref(), Some("OPENCODE_API_KEY"));
        assert_eq!(list[1].tuning.api.as_deref(), Some("openai"));
        assert_eq!(list[1].tuning.max_tokens, Some(16384));
    }

    #[test]
    fn a_bad_entry_is_named() {
        let e = parse("[x]\nbase_url = \"ftp://h\"").unwrap_err();
        assert!(e.contains("[x]"), "{e}");
        let e = parse("[x]\nbase_url = \"http://h\"\nkey = \"secret\"").unwrap_err();
        assert!(e.contains("[x]"), "{e}");
        let e = parse("[x]\nbase_url = \"http://h\"\napi = \"gopher\"").unwrap_err();
        assert!(e.contains("api"), "{e}");
    }

    #[test]
    fn a_server_is_found_by_origin_whatever_the_path() {
        let list = parse(SAMPLE).unwrap();
        let p = for_base(&list, "https://opencode.ai/inference/go/messages").unwrap();
        assert_eq!(p.name, "opencode");
        assert!(for_base(&list, "http://127.0.0.1:9/v1").is_none());
    }
}

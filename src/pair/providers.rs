//! The user's list of model servers (`providers.toml` in croft's config
//! directory), so a server's address, wire, key and limits are written once
//! and chosen by name instead of being spelled on every `croft pair`.
//!
//! ```toml
//! [fastflow]
//! base_url = "http://127.0.0.1:52625/v1"
//! timeout = 3600
//! temperature = 0        # sampler fields are sent only when written here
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
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default)]
    top_p: Option<f64>,
    #[serde(default)]
    top_k: Option<u32>,
    #[serde(default)]
    seed: Option<u64>,
    #[serde(default)]
    presence_penalty: Option<f64>,
    #[serde(default)]
    frequency_penalty: Option<f64>,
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
        if let Some(other) = out
            .iter()
            .find(|o: &&Provider| same_origin(&o.base_url, &base_url))
        {
            return Err(format!(
                "providers.toml [{name}]: base_url is the same server as [{}]; \
                 one entry per server (its key is looked up by address)",
                other.name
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
                temperature: entry.temperature,
                top_p: entry.top_p,
                top_k: entry.top_k,
                seed: entry.seed,
                presence_penalty: entry.presence_penalty,
                frequency_penalty: entry.frequency_penalty,
            },
        });
    }
    Ok(out)
}

/// The list; empty when there is no file, and when it is unreadable (the
/// reason goes to the log, not to every caller).
pub(crate) fn load() -> Vec<Provider> {
    match load_state() {
        Loaded::Valid(list) => list,
        Loaded::Absent | Loaded::Invalid => Vec::new(),
    }
}

/// How the providers file stands: none, readable and valid, or present but
/// not usable (a parse error, an unreadable file). Credentials treat the last
/// as "unknown", never as "no entries".
pub(crate) enum Loaded {
    Absent,
    Valid(Vec<Provider>),
    Invalid,
}

pub(crate) fn load_state() -> Loaded {
    match std::fs::read_to_string(path()) {
        Ok(text) => match parse(&text) {
            Ok(list) => Loaded::Valid(list),
            Err(e) => {
                crate::output::push("Navigator", crate::output::OutputLevel::Warn, &e);
                Loaded::Invalid
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::Absent,
        Err(_) => Loaded::Invalid,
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
    token_with(load_state(), base_url)
}

pub(crate) fn token_with(state: Loaded, base_url: &str) -> Option<String> {
    match state {
        Loaded::Valid(list) => token_in(&list, base_url),
        Loaded::Absent => token_in(&[], base_url),
        // A providers file that cannot be read says nothing about which key
        // belongs here: send none rather than another provider's.
        Loaded::Invalid => None,
    }
}

/// [`token_for`] over a given list. A matched entry sends its own key and,
/// when that variable is unset or empty, NO token: another provider's
/// credential never stands in for it. `ANTHROPIC_AUTH_TOKEN` is for a server
/// that has no entry at all (the single-server setup).
pub(crate) fn token_in(providers: &[Provider], base_url: &str) -> Option<String> {
    match for_base(providers, base_url) {
        Some(p) => p.key(),
        None => std::env::var("ANTHROPIC_AUTH_TOKEN").ok(),
    }
}

/// The token for a request routed to `dest` when the user configured
/// `configured`. A model list may name another origin for a wire
/// (`wire_base`); a credential follows only to the configured origin or to a
/// destination that has its own `providers.toml` entry (and so its own key).
pub(crate) fn token_for_route(configured: &str, dest: &str) -> Option<String> {
    token_route_with(load_state(), configured, dest)
}

pub(crate) fn token_route_with(state: Loaded, configured: &str, dest: &str) -> Option<String> {
    match state {
        Loaded::Valid(list) => token_route_in(&list, configured, dest),
        Loaded::Absent => token_route_in(&[], configured, dest),
        Loaded::Invalid => None,
    }
}

pub(crate) fn token_route_in(
    providers: &[Provider],
    configured: &str,
    dest: &str,
) -> Option<String> {
    if same_origin(configured, dest) || for_base(providers, dest).is_some() {
        token_in(providers, dest)
    } else {
        None
    }
}

/// Whether two base URLs name the same scheme, host and port.
pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    let origin = |u: &str| {
        url::Url::parse(u).ok().map(|u| {
            (
                u.scheme().to_string(),
                u.host_str().map(str::to_owned),
                u.port_or_known_default(),
            )
        })
    };
    matches!((origin(a), origin(b)), (Some(x), Some(y)) if x == y)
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

    /// Sampler fields are read from an entry and absent ones stay unset (so
    /// nothing is sent by default).
    #[test]
    fn sampler_fields_are_read_per_server_and_default_to_unset() {
        let list = parse(
            "[ffl]\nbase_url = \"http://h/v1\"\ntemperature = 0\ntop_k = 1\nseed = 3\n\
             presence_penalty = 1.5\n[plain]\nbase_url = \"http://p/v1\"\n",
        )
        .unwrap();
        let t = &list[0].tuning;
        assert_eq!(
            (t.temperature, t.top_k, t.seed),
            (Some(0.0), Some(1), Some(3))
        );
        assert_eq!(t.presence_penalty, Some(1.5));
        assert!(t.top_p.is_none() && t.frequency_penalty.is_none());
        assert_eq!(list[1].tuning, PairTuning::default());
    }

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
    fn a_matched_entry_never_borrows_another_providers_token() {
        let list = parse(
            "[a]\nbase_url = \"https://a.example/v1\"\nkey_env = \"CROFT_TEST_KEY_THAT_IS_NOT_SET\"\n",
        )
        .unwrap();
        assert_eq!(token_in(&list, "https://a.example/v1"), None);
    }

    #[test]
    fn a_credential_stays_on_the_configured_origin() {
        let list = parse(
            "[a]\nbase_url = \"https://a.example/v1\"\nkey_env = \"PATH\"\n\
             [b]\nbase_url = \"https://b.example/v1\"\nkey_env = \"CROFT_TEST_KEY_THAT_IS_NOT_SET\"\n",
        )
        .unwrap();
        // The list's own wire base on the same origin: the entry's key.
        assert!(
            token_route_in(
                &list,
                "https://a.example/v1",
                "https://a.example/go/openai/v1"
            )
            .is_some()
        );
        // Another origin that is not configured: nothing goes there.
        assert_eq!(
            token_route_in(&list, "https://a.example/v1", "https://evil.example/v1"),
            None
        );
        // Another configured origin: its own key (here unset: none).
        assert_eq!(
            token_route_in(&list, "https://a.example/v1", "https://b.example/v1"),
            None
        );
    }

    #[test]
    fn an_unusable_providers_file_sends_no_credential() {
        assert_eq!(token_with(Loaded::Invalid, "https://a.example/v1"), None);
        assert_eq!(
            token_route_with(
                Loaded::Invalid,
                "https://a.example/v1",
                "https://a.example/v1"
            ),
            None
        );
    }

    #[test]
    fn two_entries_for_one_server_are_refused() {
        let e = parse(
            "[a]\nbase_url = \"http://localhost:1/v1\"\n[b]\nbase_url = \"http://localhost:1/other\"\n",
        )
        .unwrap_err();
        assert!(e.contains("[b]") && e.contains("[a]"), "{e}");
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

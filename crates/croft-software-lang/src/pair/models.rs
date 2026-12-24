//! The endpoint's own model list (`GET <base>/v1/models`): what the "Choose
//! Model" picker offers and what lets a turn configure itself. OpenCode's list
//! carries, per model, the wire it speaks (`recommended_api`), that wire's base
//! URL, the output and context limits, and whether the provider trains on the
//! requests; a plain OpenAI-style list carries only the `id`, and every other
//! field then stays unknown (nothing is assumed from it).

use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

/// The wire a model is served on, per the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wire {
    /// `chat-completions`: croft's OpenAI wire.
    OpenAi,
    /// `messages`: croft's Anthropic wire.
    Anthropic,
    /// `responses`, `interactions`, ...: croft does not speak it (yet).
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    /// A chat model (`type` absent or `chat`); embeddings and the like are not.
    pub chat: bool,
    /// None when the list does not say (a plain OpenAI-style list).
    pub wire: Option<Wire>,
    /// The base URL the list gives for that wire.
    pub wire_base: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    /// The provider trains on requests sent to this model.
    pub training: bool,
    pub free: bool,
}

impl ModelInfo {
    /// Offered by the picker: a chat model on a wire croft speaks (or one the
    /// list does not classify, which is tried as usual).
    pub fn usable(&self) -> bool {
        self.chat && !matches!(self.wire, Some(Wire::Unsupported(_)))
    }

    /// The row's columns: id, wire, context, output room, flags.
    pub fn cells(&self) -> [String; 5] {
        let wire = match &self.wire {
            Some(Wire::OpenAi) => "openai",
            Some(Wire::Anthropic) => "anthropic",
            _ => "",
        };
        let mut flags = Vec::new();
        if self.free {
            flags.push("free");
        }
        if self.training {
            flags.push("trains on your data");
        }
        [
            self.id.clone(),
            wire.to_string(),
            self.context.map(short).unwrap_or_default(),
            self.output.map(short).unwrap_or_default(),
            flags.join(", "),
        ]
    }

    /// One picker row's text, columns joined by two spaces and a bar.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn label(&self) -> String {
        self.cells()
            .iter()
            .filter(|c| !c.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("  ·  ")
    }
}

/// The rows' text aligned in columns: ids and flags left-aligned, the numbers
/// right-aligned, a header-less table sized to its widest cell.
pub fn aligned_labels(models: &[&ModelInfo]) -> Vec<String> {
    let rows: Vec<[String; 5]> = models.iter().map(|m| m.cells()).collect();
    let mut width = [0usize; 5];
    for r in &rows {
        for (w, c) in width.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let pad = |c: &str, w: usize, right: bool| {
        let fill = " ".repeat(w.saturating_sub(c.chars().count()));
        if right {
            format!("{fill}{c}")
        } else {
            format!("{c}{fill}")
        }
    };
    rows.iter()
        .map(|r| {
            format!(
                "{}  {}  {}  {}  {}",
                pad(&r[0], width[0], false),
                pad(&r[1], width[1], false),
                pad(&r[2], width[2], true),
                pad(&r[3], width[3], true),
                r[4]
            )
            .trim_end()
            .to_string()
        })
        .collect()
}

fn short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{}M", n / 1_000_000)
    } else if n >= 1_000 {
        format!("{}k", n / 1_000)
    } else {
        n.to_string()
    }
}

/// The models in an endpoint's `/models` answer; `[]` for anything else.
pub fn parse(body: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let list = v.get("data").unwrap_or(&v);
    let Some(list) = list.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?.to_string();
            let recommended = m["recommended_api"].as_str();
            let wire = recommended.map(|r| match r {
                "chat-completions" => Wire::OpenAi,
                "messages" => Wire::Anthropic,
                other => Wire::Unsupported(other.to_string()),
            });
            let wire_base = recommended
                .and_then(|r| m["api"][r]["base_url"].as_str())
                .map(str::to_string);
            let price = |side: &str| m["cost"]["text"][side]["price"].as_f64();
            Some(ModelInfo {
                id,
                // Anthropic's list marks every model object `"type": "model"`.
                chat: m["type"]
                    .as_str()
                    .is_none_or(|t| t == "chat" || t == "model"),
                wire,
                wire_base,
                context: m["limit"]["context"].as_u64(),
                output: m["limit"]["output"].as_u64(),
                training: m["go"]["training"].as_bool().unwrap_or(false),
                free: price("input") == Some(0.0) && price("output") == Some(0.0),
            })
        })
        .collect()
}

/// `GET <base>/v1/models`, with the turn's credentials and session header.
pub fn fetch(base_url: &str) -> Result<Vec<ModelInfo>, String> {
    use super::local::{auth_for, endpoint_url, session_id, wants_session_header};
    let url = endpoint_url(base_url, "/v1/models");
    let agent = crate::net::builder(&url)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirects(0)
        .http_status_as_error(false)
        .build();
    let token = super::providers::token_for(base_url);
    let (_, bearer) = auth_for(base_url, token.as_deref());
    let mut get = agent.get(&url);
    if let Some(bearer) = &bearer {
        get = get.header("authorization", bearer);
    }
    if wants_session_header(base_url) {
        get = get.header("x-opencode-session", session_id());
    }
    let mut resp = get.call().map_err(|e| crate::net::error_kind(&e))?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    if status != 200 {
        let brief: String = body.chars().take(200).collect();
        return Err(format!("status {status}: {brief}"));
    }
    let models = parse(&body);
    if models.is_empty() {
        return Err(String::from("the endpoint listed no models"));
    }
    Ok(models)
}

/// One list per endpoint per run. A failed fetch is remembered only for
/// [`RETRY_AFTER`] (a server without `/models` is asked once a while, not
/// every turn, yet one that was down at start is picked up later), and a
/// list the picker fetched replaces whatever was cached.
type Cached = (String, Option<Vec<ModelInfo>>, std::time::Instant);
static LISTS: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

/// How long a failed discovery is believed.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Record `list` as the endpoint's current answer (None: the fetch failed),
/// replacing any earlier entry.
fn remember(base_url: &str, list: Option<Vec<ModelInfo>>) {
    if let Ok(mut lists) = LISTS.lock() {
        lists.retain(|(b, _, _)| b != base_url);
        lists.push((base_url.to_string(), list, std::time::Instant::now()));
    }
}

/// Record a failed fetch unless a list has been published meanwhile; returns
/// the list that stands.
fn remember_failure(base_url: &str) -> Option<Vec<ModelInfo>> {
    let mut lists = LISTS.lock().ok()?;
    if let Some((_, Some(list), _)) = lists.iter().find(|(b, _, _)| b == base_url) {
        return Some(list.clone());
    }
    lists.retain(|(b, _, _)| b != base_url);
    lists.push((base_url.to_string(), None, std::time::Instant::now()));
    None
}

/// A list the picker fetched: later turns use it (wire, base URL, limits).
pub fn publish(base_url: &str, list: &[ModelInfo]) {
    remember(base_url, Some(list.to_vec()));
}

/// What the endpoint's list says about `model`, fetched once per endpoint
/// (a failure is retried after [`RETRY_AFTER`]).
/// None when the endpoint has no list, does not know the model, or (under
/// test) always: the stream tests' one-shot stubs must not see an extra request.
pub fn lookup(base_url: &str, model: &str) -> Option<ModelInfo> {
    if crate::in_test_harness() || std::env::var_os("CROFT_PAIR_MODELS").is_some_and(|v| v == "off")
    {
        return None;
    }
    let cached = LISTS
        .lock()
        .ok()?
        .iter()
        .find(|(b, _, _)| b == base_url)
        .map(|(_, l, at)| (l.clone(), *at));
    let list = match cached {
        Some((Some(list), _)) => Some(list),
        Some((None, at)) if at.elapsed() < RETRY_AFTER => None,
        _ => {
            match fetch(base_url) {
                Ok(list) => {
                    remember(base_url, Some(list.clone()));
                    Some(list)
                }
                // A failure must not wipe a list the picker published while
                // this fetch was running.
                Err(_) => remember_failure(base_url),
            }
        }
    };
    list?.into_iter().find(|m| m.id == model)
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn fail_for_test(base_url: &str) -> Option<Vec<ModelInfo>> {
    remember_failure(base_url)
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn remember_failure_for_test(base_url: &str) {
    remember(base_url, None);
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn cached_for_test(base_url: &str) -> Option<Option<Vec<ModelInfo>>> {
    LISTS
        .lock()
        .ok()?
        .iter()
        .find(|(b, _, _)| b == base_url)
        .map(|(_, l, _)| l.clone())
}

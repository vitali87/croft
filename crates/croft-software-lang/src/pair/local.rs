//! Local-model transport for the pilot: one minimal Anthropic-compatible
//! `/v1/messages` streaming call per turn (Ollama, LM Studio, llama.cpp,
//! vLLM). Deliberately NOT the claude CLI: driving the full agent at a local
//! endpoint ships ~213 KB of tool schemas per turn and 500s on every Ollama
//! tested (docs/MULTIPLAYER.md, "local models"). Everything downstream of a
//! text delta — the fence machine, the apply path, notes, cancel — is the
//! shared pair machinery; only the transport differs. The endpoint is
//! stateless, so the caller owns the conversation as a message list.
//!
//! Servers that only speak the OpenAI wire (FastFlowLM, which runs models on
//! AMD NPUs, and others) are reached through `/v1/chat/completions`: an
//! endpoint whose `/v1/messages` answers a route-level 404 is switched over
//! on the spot and remembered for the session, and `CROFT_PAIR_API=openai`
//! (or `anthropic`) pins the choice.

use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};

use super::{FenceMachine, PairState, TurnEnd, apply_fence_event};

/// Ceiling for one turn's reply; fenced edits are short, and local servers
/// reject nothing under their context limit.
pub const MAX_TOKENS: u64 = 8192;

/// The cap the user chose (environment, else the record); None = unset.
/// `CROFT_PAIR_MAX_TOKENS` raises it for reasoning models, whose hidden
/// thinking eats the same budget as the answer ("reply truncated").
fn explicit_max_tokens() -> Option<u64> {
    std::env::var("CROFT_PAIR_MAX_TOKENS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| TUNING.with_borrow(|t| t.max_tokens))
}

/// Which wire a local endpoint speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Api {
    /// `POST /v1/messages` (Anthropic), `message_stop`-terminated SSE.
    Anthropic,
    /// `POST /v1/chat/completions` (OpenAI), `[DONE]`-terminated SSE.
    OpenAi,
}

/// The reply cap a turn on `model` asks for: the user's explicit cap, else
/// the model's own output room from the endpoint's list, else 8192. The
/// context fit reserves exactly this much and the request's `max_tokens` is
/// this number, so both read it once per turn from here.
pub fn reply_cap(base_url: &str, model: &str) -> u64 {
    let info = super::models::lookup(base_url, model);
    plan(info.as_ref(), base_url, None, explicit_max_tokens()).max_tokens
}

/// Endpoints whose `/v1/messages` was a route-level 404 this session; their
/// turns go straight to `/v1/chat/completions`.
static OPENAI_ENDPOINTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether this run found `base_url` to be an OpenAI-wire server (its
/// /v1/messages was a missing route and the fallback worked).
pub fn learned_openai(base_url: &str) -> bool {
    OPENAI_ENDPOINTS
        .lock()
        .is_ok_and(|l| l.iter().any(|u| u == base_url))
}

/// `CROFT_PAIR_API`: `openai` or `anthropic` pins the wire; anything else
/// (or unset) leaves it to the 404 probe.
fn pinned_api() -> Option<Api> {
    let spelled = |s: &str| match s.to_lowercase().as_str() {
        "openai" => Some(Api::OpenAi),
        "anthropic" => Some(Api::Anthropic),
        _ => None,
    };
    let from_env = if crate::in_test_harness() {
        None
    } else {
        std::env::var("CROFT_PAIR_API")
            .ok()
            .and_then(|v| spelled(&v))
    };
    from_env.or_else(|| TUNING.with_borrow(|t| t.api.as_deref().and_then(spelled)))
}

thread_local! {
    // An editor or CLI owns its settings. Each queued turn carries a
    // snapshot to its HTTP worker, so other seats cannot change it.
    static TUNING: std::cell::RefCell<crate::session::PairTuning> = Default::default();
}

pub fn configure(tuning: &crate::session::PairTuning) {
    TUNING.with_borrow_mut(|t| t.clone_from(tuning));
}

pub(super) fn turn_tuning() -> crate::session::PairTuning {
    TUNING.with_borrow(Clone::clone)
}

/// The reasoning effort of this turn: `CROFT_PAIR_REASONING`, else the
/// workspace record. It goes out as `reasoning_effort` on the OpenAI wire and
/// as `output_config.effort` on the Anthropic wire. None leaves the model's
/// own default.
fn reasoning_effort() -> Option<String> {
    std::env::var("CROFT_PAIR_REASONING")
        .ok()
        .map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .or_else(|| TUNING.with_borrow(|t| t.reasoning.clone()))
}

/// The sampler settings of this turn: the record's, each overridden by its
/// `CROFT_PAIR_*` variable (`TEMPERATURE`, `TOP_P`, `TOP_K`, `SEED`,
/// `PRESENCE_PENALTY`, `FREQUENCY_PENALTY`). Unset everywhere = not sent.
fn sampler() -> crate::session::PairTuning {
    fn env<T: std::str::FromStr>(name: &str) -> Option<T> {
        std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
    }
    let mut t = turn_tuning();
    t.temperature = env("CROFT_PAIR_TEMPERATURE").or(t.temperature);
    t.top_p = env("CROFT_PAIR_TOP_P").or(t.top_p);
    t.top_k = env("CROFT_PAIR_TOP_K").or(t.top_k);
    t.seed = env("CROFT_PAIR_SEED").or(t.seed);
    t.presence_penalty = env("CROFT_PAIR_PRESENCE_PENALTY").or(t.presence_penalty);
    t.frequency_penalty = env("CROFT_PAIR_FREQUENCY_PENALTY").or(t.frequency_penalty);
    t
}

/// One request, whole: the route, the headers and the JSON body, built per
/// wire and never mixed. The OpenAI wire carries the system prompt as the
/// first message (never a top-level `system`); the Anthropic wire carries it
/// top-level, with only user/assistant messages. The navigator has no tools,
/// so neither body has a `tools` field; one added later must be mapped per
/// wire here or refused, never dropped silently.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub path: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

/// Everything [`request`] needs besides the conversation.
pub struct RequestParams<'a> {
    pub model: &'a str,
    pub system: &'a str,
    /// The reply cap, in each wire's own field (`max_tokens` on both).
    pub cap: u64,
    pub reasoning: Option<&'a str>,
    pub sampler: &'a crate::session::PairTuning,
}

fn is_system_role(m: &Value) -> bool {
    matches!(m["role"].as_str(), Some("system" | "developer"))
}

pub fn request(api: Api, p: &RequestParams, messages: &[Value]) -> Request {
    let s = p.sampler;
    // A system/developer message already in the conversation wins over the
    // `system` argument; there is never more than one system prompt.
    let carried = messages.iter().find(|m| is_system_role(m));
    let system: Option<Value> = carried
        .map(|m| m["content"].clone())
        .or_else(|| (!p.system.is_empty()).then(|| json!(p.system)));
    let rest: Vec<Value> = messages
        .iter()
        .filter(|m| !is_system_role(m))
        .cloned()
        .collect();
    match api {
        Api::Anthropic => {
            let mut body = json!({
                "model": p.model,
                "max_tokens": p.cap,
                "stream": true,
                "messages": rest,
            });
            if let Some(system) = system {
                body["system"] = system;
            }
            if let Some(t) = s.temperature {
                body["temperature"] = json!(t.clamp(0.0, 1.0));
            }
            if let Some(v) = s.top_p {
                body["top_p"] = json!(v);
            }
            if let Some(v) = s.top_k {
                body["top_k"] = json!(v);
            }
            if let Some(effort) = p.reasoning {
                body["output_config"] = json!({ "effort": effort });
            }
            // No seed and no penalties: the Anthropic wire has neither.
            Request {
                path: "/v1/messages",
                headers: vec![("anthropic-version", String::from("2023-06-01"))],
                body,
            }
        }
        Api::OpenAi => {
            let mut all = Vec::with_capacity(rest.len() + 1);
            if let Some(system) = system {
                all.push(json!({ "role": "system", "content": system }));
            }
            all.extend(rest);
            let mut body = json!({
                "model": p.model,
                "max_tokens": p.cap,
                "stream": true,
                "messages": all,
            });
            if let Some(effort) = p.reasoning {
                body["reasoning_effort"] = json!(effort);
            }
            if let Some(v) = s.temperature {
                body["temperature"] = json!(v);
            }
            if let Some(v) = s.top_p {
                body["top_p"] = json!(v);
            }
            // top_k is a vLLM/llama.cpp extension: only when asked for.
            if let Some(v) = s.top_k {
                body["top_k"] = json!(v);
            }
            if let Some(v) = s.seed {
                body["seed"] = json!(v);
            }
            if let Some(v) = s.presence_penalty {
                body["presence_penalty"] = json!(v);
            }
            if let Some(v) = s.frequency_penalty {
                body["frequency_penalty"] = json!(v);
            }
            Request {
                path: "/v1/chat/completions",
                headers: Vec::new(),
                body,
            }
        }
    }
}

/// What the endpoint's model list says about the model, turned into this
/// turn's settings. Explicit choices (a pinned wire, a reply cap from the
/// environment or the record) always win over the list.
#[derive(Debug, PartialEq)]
struct Plan {
    /// The base URL to use (the list's own for the model's wire, else the given one).
    base_url: String,
    /// The wire the list names, unless one is pinned.
    api: Option<Api>,
    max_tokens: u64,
    /// Set when the model's wire is one croft does not speak.
    unsupported: Option<String>,
}

/// Whether a model list's `wire_base` may replace the configured endpoint.
pub fn trusted_wire_base(configured: &str, wire_base: &str) -> bool {
    let origin = |u: &str| {
        url::Url::parse(u).ok().map(|u| {
            (
                u.scheme().to_string(),
                u.host_str().map(str::to_owned),
                u.port_or_known_default(),
            )
        })
    };
    let (Some(c), Some(w)) = (origin(configured), origin(wire_base)) else {
        return false;
    };
    // A listed route carries the prompt and buffer even without a key.
    if c.0 == "https" && w.0 != "https" {
        return false;
    }
    // A destination that has its own providers.toml entry is one the user
    // configured (and its key is its own).
    c == w
        || c.0 == "https"
        || super::providers::for_base(&super::providers::load(), wire_base).is_some()
}

fn plan(
    info: Option<&super::models::ModelInfo>,
    base_url: &str,
    pinned: Option<Api>,
    explicit_max: Option<u64>,
) -> Plan {
    use super::models::Wire;
    let mut plan = Plan {
        base_url: base_url.to_string(),
        api: None,
        max_tokens: explicit_max.map_or(MAX_TOKENS, |n| n.clamp(256, 200_000)),
        unsupported: None,
    };
    let Some(info) = info else {
        return plan;
    };
    if pinned.is_none() {
        match &info.wire {
            Some(Wire::OpenAi) => plan.api = Some(Api::OpenAi),
            Some(Wire::Anthropic) => plan.api = Some(Api::Anthropic),
            Some(Wire::Unsupported(w)) => plan.unsupported = Some(w.clone()),
            None => {}
        }
        // The list's base for that wire (OpenCode serves each wire under its own).
        // A model list can be tampered with when it came over cleartext, so
        // its base is taken only for the configured origin or when the
        // configured endpoint is https (the list is then the server's own
        // word). Otherwise the conversation and any credential would go to a
        // host the list chose.
        if let Some(wire_base) = &info.wire_base
            && plan.api.is_some()
            && trusted_wire_base(base_url, wire_base)
        {
            plan.base_url = wire_base.trim_end_matches('/').to_string();
        }
    }
    if explicit_max.is_none()
        && let Some(out) = info.output
    {
        // Reasoning models spend the cap on hidden thinking: use the model's
        // own room (billed per token actually produced), within a sane ceiling.
        plan.max_tokens = out.clamp(MAX_TOKENS, 65_536);
    }
    plan
}

/// Whether a 404 means "this server has no such route" rather than "the
/// route exists and the model does not" (Ollama's `model 'x' not found`,
/// whose body names the fix and must reach the user).
fn is_missing_route(status: u16, body: &str) -> bool {
    status == 404 && !body.to_lowercase().contains("model")
}

/// The auth headers for `base_url`: `(x-api-key value, Authorization
/// value)`. Keyed Anthropic-compatible gateways read the environment token
/// as `Authorization: Bearer` (Anthropic's own `ANTHROPIC_AUTH_TOKEN`
/// convention); it is also mirrored into `x-api-key` for gateways of the
/// other style. The credential only ever travels over https or to a
/// loopback host - a cleartext remote hop gets the harmless placeholder
/// instead, so the token cannot be sniffed off the wire. Environment-only
/// on purpose: a token must never land in `pair.json`.
pub fn auth_for(base_url: &str, token: Option<&str>) -> (String, Option<String>) {
    match token {
        Some(t) if credential_allowed(base_url) => (t.to_string(), Some(format!("Bearer {t}"))),
        _ => (String::from("croft"), None),
    }
}

/// `base_url` + the route, where `path` is spelled `/v1/...`. A base that
/// already names an API version (`.../v1`, Gemini's `.../v1beta/openai`,
/// Mistral/Together style `.../v1`) keeps it: the route's own `/v1` is dropped
/// instead of doubled. A bare host or a plain prefix (`https://x/inference/go`,
/// `http://localhost:11434`) gets the full `/v1/...` as before.
pub fn endpoint_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let versioned = url::Url::parse(base).is_ok_and(|u| {
        u.path_segments().is_some_and(|mut segs| {
            segs.any(|seg| {
                seg.strip_prefix('v').is_some_and(|rest| {
                    let digits = rest.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                    !digits.is_empty()
                        && digits.chars().all(|c| c.is_ascii_digit())
                        && rest[digits.len()..]
                            .chars()
                            .all(|c| c.is_ascii_alphabetic())
                })
            })
        })
    });
    let route = if versioned {
        path.strip_prefix("/v1").unwrap_or(path)
    } else {
        path
    };
    format!("{base}{route}")
}

/// Whether `base_url` is an OpenCode gateway, which refuses a request without
/// a stable `x-opencode-session` ("MissingSessionID") so it can route a
/// conversation to one backend and reuse its prompt cache. A real URL parse:
/// the host must be `opencode.ai` or a subdomain of it.
pub fn wants_session_header(base_url: &str) -> bool {
    url::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|h| h == "opencode.ai" || h.ends_with(".opencode.ai"))
}

/// One opaque id for this croft run: every turn of the conversation carries
/// the same value, a new run starts a new one. Nothing about the user in it.
pub fn session_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("croft-{}-{nanos:x}", std::process::id())
    })
}

/// Strip userinfo, query, and fragment from `base_url` before naming the
/// endpoint in a user-facing error message (#1045, #1927).
pub fn safe_endpoint(base_url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(base_url) else {
        return String::from("(invalid endpoint)");
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.as_str().trim_end_matches('/').to_string()
}

/// Whether the credential may travel to `base_url`: https anywhere, http
/// only to a loopback host. A real URL parse, not a string scan - the
/// authority's userinfo made `http://localhost:pass@evil.example` read as
/// loopback under a colon-split check while the actual destination was the
/// remote host. Inline completions send their API key under the same rule
/// (#1927).
pub fn credential_allowed(base_url: &str) -> bool {
    let Ok(u) = url::Url::parse(base_url) else {
        return false;
    };
    match u.scheme() {
        "https" => true,
        "http" => match u.host() {
            Some(url::Host::Domain(d)) => d == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// POST one streaming `/v1/messages` turn and drive its text deltas through
/// the fence machine into the collab seat. `messages` must already end with
/// the user message; on success the assistant's full text is appended so the
/// next turn carries the conversation. Always ends the turn: state flags
/// reset and a [`TurnEnd`] sent, error or not. A cancel that landed
/// mid-stream keeps draining the HTTP body (no mid-request abort) but
/// applies nothing — the shared `cancelled` flag gates the apply path.
#[cfg(any(test, feature = "test-hooks"))]
pub fn stream_turn(
    base_url: &str,
    model: &str,
    system: &str,
    messages: &mut Vec<Value>,
    state: &Mutex<PairState>,
    turn_tx: &Sender<TurnEnd>,
) {
    stream_turn_capped(base_url, model, system, messages, state, turn_tx, u64::MAX);
}

/// [`stream_turn`] with the reply cap the caller reserved: a small declared
/// context window leaves the answer less room than [`MAX_TOKENS`], and the
/// request must not ask for more than the window can hold.
pub fn stream_turn_capped(
    base_url: &str,
    model: &str,
    system: &str,
    messages: &mut Vec<Value>,
    state: &Mutex<PairState>,
    turn_tx: &Sender<TurnEnd>,
    ceiling: u64,
) {
    stream_turn_with(
        base_url,
        model,
        system,
        messages,
        state,
        turn_tx,
        std::time::Instant::now() + turn_timeout(),
        ceiling,
    );
}

/// [`stream_turn`] with an explicit wall-clock deadline, so tests can prove
/// the ceiling interrupts a trickling stream without waiting ten minutes.
#[cfg(any(test, feature = "test-hooks"))]
pub fn stream_turn_until(
    base_url: &str,
    model: &str,
    system: &str,
    messages: &mut Vec<Value>,
    state: &Mutex<PairState>,
    turn_tx: &Sender<TurnEnd>,
    deadline: std::time::Instant,
) {
    stream_turn_with(
        base_url,
        model,
        system,
        messages,
        state,
        turn_tx,
        deadline,
        u64::MAX,
    );
}

#[allow(clippy::too_many_arguments)]
fn stream_turn_with(
    base_url: &str,
    model: &str,
    system: &str,
    messages: &mut Vec<Value>,
    state: &Mutex<PairState>,
    turn_tx: &Sender<TurnEnd>,
    deadline: std::time::Instant,
    ceiling: u64,
) {
    // What the endpoint's model list says about this model (wire, its own base
    // URL, output room, whether it trains on requests); nothing when the
    // endpoint has no list. A pinned wire or reply cap still wins.
    let info = super::models::lookup(base_url, model);
    let pinned = pinned_api();
    let plan = plan(info.as_ref(), base_url, pinned, explicit_max_tokens());
    if let Some(wire) = &plan.unsupported {
        messages.pop();
        end_turn(
            state,
            turn_tx,
            true,
            format!(
                "model {model} is served on the `{wire}` API, which croft does not speak \
                 yet; pick another one (Navigator: Choose Model)"
            ),
        );
        return;
    }
    if info.as_ref().is_some_and(|i| i.training) {
        static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
        if let Ok(mut warned) = WARNED.lock()
            && !warned.iter().any(|m| m == model)
        {
            warned.push(model.to_string());
            super::voice::diag(
                state,
                crate::output::OutputLevel::Warn,
                &format!("[pair] {model} trains on the requests sent to it (provider setting)"),
            );
        }
    }
    let configured = base_url;
    let base_url = plan.base_url.as_str();
    let endpoint = crate::pair::local::safe_endpoint(base_url);
    // The chosen wire can have a different base from discovery. Select
    // the proxy for the actual endpoint, before sending credentials.
    // Keep the per-request turn deadline below and surface error bodies.
    let agent = crate::net::builder(base_url)
        .timeout_connect(Duration::from_secs(5))
        .redirects(0)
        .http_status_as_error(false)
        .build();
    // The model's own room and any explicit cap, never above what a small
    // declared window kept for the answer.
    let max_tok = plan.max_tokens.min(ceiling);
    let reasoning = reasoning_effort();
    let sampling = sampler();
    let token = super::providers::token_for_route(configured, base_url);
    let (api_key, bearer) = auth_for(base_url, token.as_deref());
    let send = |api: Api| {
        let req = request(
            api,
            &RequestParams {
                model,
                system,
                cap: max_tok,
                reasoning: reasoning.as_deref(),
                sampler: &sampling,
            },
            messages,
        );
        let path = req.path;
        let mut post = agent
            .post(endpoint_url(base_url, path))
            .config()
            // The whole exchange (headers, cold-model wait, every body read)
            // shares the turn's remaining wall-clock budget.
            .timeout_global(Some(
                deadline.saturating_duration_since(std::time::Instant::now()),
            ))
            .build()
            .header("content-type", "application/json");
        for (name, value) in &req.headers {
            post = post.header(*name, value.as_str());
        }
        // Some gateways authenticate by this header on either wire, so a
        // pinned or fallen-back OpenAI request carries it too.
        if api == Api::Anthropic || !api_key.is_empty() {
            post = post.header("x-api-key", &api_key);
        }
        if let Some(bearer) = &bearer {
            post = post.header("authorization", bearer);
        }
        if wants_session_header(base_url) {
            post = post.header("x-opencode-session", session_id());
        }
        post.send(req.body.to_string())
    };
    // A busy or flaky endpoint (free tiers especially) answers 429 / 5xx or
    // drops the connection before any reply: retry with a growing pause while
    // nothing has streamed yet, within the turn's budget. The last answer is
    // handed back unchanged so its error text still names the real cause.
    let send = |api: Api| {
        let mut result = send(api);
        for pause in RETRY_PAUSES {
            if !should_retry(&result) {
                break;
            }
            let wake = std::time::Instant::now() + pause;
            if wake >= deadline {
                break;
            }
            if let Ok(r) = result.as_mut() {
                let _ = r.body_mut().read_to_string(); // drain before reuse
            }
            std::thread::sleep(pause);
            if state.lock().unwrap().cancelled {
                break;
            }
            result = send(api);
        }
        result
    };
    let pinned = pinned.or(plan.api);
    let mut api = pinned.unwrap_or_else(|| {
        if OPENAI_ENDPOINTS
            .lock()
            .unwrap()
            .iter()
            .any(|u| u == base_url)
        {
            Api::OpenAi
        } else {
            Api::Anthropic
        }
    });
    let mut result = send(api);
    // An endpoint with no `/v1/messages` route: try the OpenAI wire once and
    // remember the answer, unless the wire was pinned.
    if pinned.is_none() && api == Api::Anthropic {
        result = match result {
            Ok(mut r) if r.status().as_u16() == 404 => {
                let body = r.body_mut().read_to_string().unwrap_or_default();
                if is_missing_route(404, &body) {
                    api = Api::OpenAi;
                    let tried = send(api);
                    // Remember the wire only once it has worked: a brief 404
                    // on /v1/messages followed by a failing fallback leaves the
                    // endpoint unclassified so the next turn tries it again.
                    if tried.as_ref().is_ok_and(|r| r.status().is_success()) {
                        OPENAI_ENDPOINTS.lock().unwrap().push(base_url.to_string());
                    }
                    tried
                } else {
                    messages.pop();
                    end_turn(
                        state,
                        turn_tx,
                        true,
                        format!("local endpoint {endpoint}: {}", status_detail(404, &body)),
                    );
                    return;
                }
            }
            other => other,
        };
    }
    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            // The endpoint never answered the turn: pop the user message so
            // the conversation stays balanced. Leaving it made the NEXT turn
            // send [user, user], a hard 400 on strict gateways for the rest
            // of the seat's life, or a silent re-submit of the unanswered
            // ask on permissive local servers.
            messages.pop();
            end_turn(
                state,
                turn_tx,
                true,
                format!("local endpoint {endpoint}: {}", error_detail(&e)),
            );
            return;
        }
    };

    let status = resp.status().as_u16();
    // With redirects disabled a 3xx arrives as a plain response; name it
    // instead of reading an empty stream (following it would have replayed
    // the credential header to wherever Location pointed).
    if (300..400).contains(&status) {
        messages.pop();
        end_turn(
            state,
            turn_tx,
            true,
            format!("local endpoint {endpoint}: redirect refused (status {status})"),
        );
        return;
    }
    if status >= 400 {
        let body = resp.into_body().read_to_string().unwrap_or_default();
        messages.pop();
        end_turn(
            state,
            turn_tx,
            true,
            format!(
                "local endpoint {endpoint}: {}",
                status_detail(status, &body)
            ),
        );
        return;
    }

    let mut fence = FenceMachine::new();
    let mut assistant = String::new();
    // Outcome honesty: the turn only succeeded if the stream ENDED cleanly
    // (message_stop / [DONE]) with untruncated text. A mid-stream drop, the
    // read timeout, an SSE error frame, or a token-limit cut all used to be
    // reported as a finished turn while the partial edit had been reverted.
    let mut clean_end = false;
    let mut thinking = String::new();
    let mut thinking_sent = std::time::Instant::now();
    let mut thinking_len = 0;
    let mut truncated = false;
    let mut stream_error: Option<String> = None;
    // Total wall-clock ceiling: the transport's global timeout above bounds
    // every socket read by the remaining budget, so a silent or trickling
    // peer is cut mid-read at the deadline (and dropping the reader then
    // closes the socket). The deadline is enforced per CHUNK, not per line;
    // `lines()` blocks until a newline arrives, so a stream of non-newline
    // bytes would have dodged a per-line check indefinitely.
    let mut reader = resp.into_body().into_reader();
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    'stream: loop {
        // Checked even while data flows: a peer flooding bytes faster than
        // they drain must not starve the deadline.
        if std::time::Instant::now() > deadline {
            stream_error = Some(ceiling_msg());
            break;
        }
        // A single SSE line has no business being megabytes long; a cap
        // keeps a hostile or broken endpoint from ballooning memory.
        if pending.len() > 1 << 20 {
            stream_error = Some(String::from("endpoint sent an over-long SSE line"));
            break;
        }
        let n = match std::io::Read::read(&mut reader, &mut chunk) {
            Ok(0) => break, // hung up; finish() reverts open fences
            Ok(n) => n,
            Err(e) if is_timeout(&e) => {
                stream_error = Some(ceiling_msg());
                break;
            }
            Err(_) => break, // hung up; finish() reverts open fences
        };
        pending.extend_from_slice(&chunk[..n]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw[..raw.len() - 1]);
            let line = line.trim_end_matches('\r');
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            if data.trim() == "[DONE]" {
                clean_end = true;
                break 'stream;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                // Skipping silently would drop a chunk of the reply and
                // still report success; the endpoint is broken, say so.
                stream_error = Some(String::from("endpoint sent malformed SSE data"));
                break 'stream;
            };
            if api == Api::OpenAi {
                if let Some(err) = v["error"].as_object() {
                    let msg = err.get("message").and_then(Value::as_str);
                    stream_error = Some(msg.unwrap_or("stream error").to_string());
                    break 'stream;
                }
                let choice = &v["choices"][0];
                // Reasoning models stream `reasoning_content` apart from the
                // answer; only the answer reaches the fence machine, the
                // reasoning is kept for **Navigator: Show Thinking**.
                for key in ["reasoning_content", "reasoning"] {
                    if let Some(text) = choice["delta"][key].as_str() {
                        append_thinking(&mut thinking, text);
                        emit_thinking(
                            state,
                            &thinking,
                            &mut thinking_sent,
                            &mut thinking_len,
                            false,
                        );
                    }
                }
                if let Some(text) = choice["delta"]["content"].as_str()
                    && !text.is_empty()
                {
                    assistant.push_str(text);
                    for event in fence.push(text) {
                        apply_fence_event(state, event);
                    }
                }
                match choice["finish_reason"].as_str() {
                    Some("length") => {
                        truncated = true;
                        clean_end = true;
                        break 'stream;
                    }
                    // Some servers close without `[DONE]`: a finish reason
                    // is the end of the reply.
                    Some(_) => {
                        clean_end = true;
                        break 'stream;
                    }
                    None => {}
                }
                continue;
            }
            match v["type"].as_str().unwrap_or("") {
                "content_block_delta" => {
                    if v["delta"]["type"] == "thinking_delta"
                        && let Some(text) = v["delta"]["thinking"].as_str()
                    {
                        append_thinking(&mut thinking, text);
                        emit_thinking(
                            state,
                            &thinking,
                            &mut thinking_sent,
                            &mut thinking_len,
                            false,
                        );
                    }
                    if v["delta"]["type"] == "text_delta"
                        && let Some(text) = v["delta"]["text"].as_str()
                    {
                        assistant.push_str(text);
                        for event in fence.push(text) {
                            apply_fence_event(state, event);
                        }
                    }
                }
                "message_delta" if v["delta"]["stop_reason"] == "max_tokens" => {
                    truncated = true;
                }
                "message_stop" => {
                    clean_end = true;
                    break 'stream;
                }
                "error" => {
                    let msg = v["error"]["message"].as_str().unwrap_or("stream error");
                    stream_error = Some(msg.to_string());
                    break 'stream;
                }
                _ => {}
            }
        }
    }
    for event in fence.finish() {
        apply_fence_event(state, event);
    }
    emit_thinking(
        state,
        &thinking,
        &mut thinking_sent,
        &mut thinking_len,
        true,
    );
    let failure = if let Some(err) = stream_error {
        Some(err)
    } else if truncated {
        Some(format!(
            "reply truncated at the {}-token limit (raise it with `croft pair --max-tokens`)",
            max_tok
        ))
    } else if !clean_end {
        Some(String::from(match api {
            Api::Anthropic => "stream ended before message_stop",
            Api::OpenAi => "stream ended before [DONE]",
        }))
    } else if assistant.is_empty() {
        // An empty assistant message is itself a 400 on the next turn.
        Some(String::from("endpoint streamed no text"))
    } else {
        None
    };
    let asked = messages
        .last()
        .map(|m| match m["content"].as_str() {
            Some(t) => t.to_string(),
            None => m["content"].to_string(),
        })
        .unwrap_or_default();
    log_reply(base_url, system, &asked, &assistant, failure.as_deref());
    match failure {
        Some(reason) => {
            messages.pop(); // balanced: the next ask starts a clean exchange
            end_turn(
                state,
                turn_tx,
                true,
                format!("local endpoint {endpoint}: {reason}"),
            );
        }
        None => {
            messages.push(json!({ "role": "assistant", "content": assistant }));
            end_turn(state, turn_tx, false, assistant);
        }
    }
}

/// Pauses before each retry of a refused request (so up to three retries).
const RETRY_PAUSES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// Worth asking again: the endpoint is busy (429, 502-504, 529) or the
/// connection failed outright before any reply. A 4xx other than 429 is the
/// request's own fault and a timeout means the budget is gone; neither helps
/// to repeat.
fn should_retry(result: &Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> bool {
    match result {
        Ok(r) => matches!(r.status().as_u16(), 429 | 502 | 503 | 504 | 529),
        Err(e) if crate::net::certificate_error(e).is_some() => false,
        Err(ureq::Error::Timeout(_)) => false,
        Err(ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound) => true,
        Err(_) => false,
    }
}

/// `CROFT_PAIR_LOG=<file>`: append every raw reply (before fence parsing) to
/// that file, preceded by the request's last user message (the question plus
/// the buffer it carried), with the endpoint and the turn's outcome. The
/// system prompt is written once per run, before the first entry. Used to
/// study how a model deviates from the fence protocol. Best effort: a write
/// problem never affects the turn.
fn log_reply(base_url: &str, system: &str, asked: &str, reply: &str, failure: Option<&str>) {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    static SYSTEM_LOGGED: AtomicBool = AtomicBool::new(false);
    let Some(path) = std::env::var_os("CROFT_PAIR_LOG").filter(|p| !p.is_empty()) else {
        return;
    };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let outcome = failure.unwrap_or("ok");
    let Ok(mut f) = open_reply_log(std::path::Path::new(&path)) else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // An older file may be wider than that; narrow it before appending.
        if f.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o077 != 0)
        {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
    }
    if !SYSTEM_LOGGED.swap(true, Ordering::Relaxed) {
        let _ = writeln!(f, "===== system prompt =====\n{system}\n===== end =====");
    }
    let _ = writeln!(
        f,
        "===== request @{secs} {base_url} =====\n{asked}\n===== reply [{outcome}] =====\n{reply}\n===== end ====="
    );
}

/// Raw prompts and replies belong to the user running the navigator.
fn open_reply_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(file)
}

#[cfg(all(unix, test))]
#[test]
fn raw_pair_logs_are_private_and_refuse_shared_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn.log");
    let log = open_reply_log(&path).unwrap();
    assert_eq!(log.metadata().unwrap().permissions().mode() & 0o077, 0);
    let link = dir.path().join("linked");
    symlink(&path, &link).unwrap();
    assert!(open_reply_log(&link).is_err());
    log.set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    assert!(open_reply_log(&path).is_err());
}

#[test]
fn queued_tuning_is_independent_of_other_seats() {
    let previous = turn_tuning();
    let saved = crate::session::PairTuning {
        max_tokens: Some(4321),
        ..Default::default()
    };
    configure(&saved);
    let snapshot = turn_tuning();
    std::thread::spawn(move || {
        assert_eq!(turn_tuning(), Default::default());
        configure(&snapshot);
        assert_eq!(turn_tuning().max_tokens, Some(4321));
        configure(&Default::default());
    })
    .join()
    .unwrap();
    assert_eq!(turn_tuning(), saved);
    configure(&previous);
}

/// Default total wall-clock ceiling for one turn.
const TURN_DEADLINE_SECS: u64 = 600;

/// Total wall-clock ceiling for one turn, enforced by the transport's global
/// timeout: `CROFT_PAIR_TIMEOUT` (seconds), else the workspace record's, else
/// ten minutes. A slow local model needs more; a cloud endpoint can use less
/// so a dead connection is given up on sooner. Clamped to 10 s ..= 24 h.
fn turn_timeout() -> Duration {
    let secs = std::env::var("CROFT_PAIR_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| TUNING.with_borrow(|t| t.timeout))
        .unwrap_or(TURN_DEADLINE_SECS);
    Duration::from_secs(secs.clamp(10, 86_400))
}

/// The ceiling failure text, derived from [`turn_timeout`] so the message can
/// never drift from the enforced value. (A test-supplied shorter deadline
/// reuses it; those tests assert the outcome, not the wording.)
fn ceiling_msg() -> String {
    let secs = turn_timeout().as_secs();
    let span = if secs.is_multiple_of(60) {
        format!("{} minute", secs / 60)
    } else {
        format!("{secs} second")
    };
    format!("turn exceeded the {span} ceiling (raise it with `croft pair --timeout <seconds>`)")
}

/// The failure text for a transport error. HTTP statuses never land here
/// (`http_status_as_error(false)` returns them as responses, handled by
/// [`status_detail`]). Only the GLOBAL timeout is the turn ceiling; the 5
/// second connect timeout also arrives as `Error::Timeout` and must keep
/// its own name ("timeout: connect") instead of claiming ten minutes
/// passed after five seconds.
fn error_detail(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(ureq::Timeout::Global | ureq::Timeout::PerCall) => ceiling_msg(),
        ureq::Error::Timeout(_) => e.to_string(),
        other => crate::net::error_kind(other),
    }
}

/// The failure text for an HTTP error status, with the error body included:
/// the body carries the fix ("model 'x' not found, try pulling it first").
fn status_detail(status: u16, body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        format!("status {status}")
    } else {
        let short: String = body.chars().take(200).collect();
        format!("status {status}: {short}")
    }
}

/// Whether a body-read error is the transport enforcing the turn deadline
/// (the global timeout travels inside `io::Error::other`). Only the global
/// and per-call reasons count: no other timeout is configured for the body
/// phase, and a raw socket-timeout kind can only mean the same budget.
fn is_timeout(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) || e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|u| {
            matches!(
                u,
                ureq::Error::Timeout(ureq::Timeout::Global | ureq::Timeout::PerCall)
            )
        })
}

/// End a turn that was never sent (it cannot fit the context window).
pub fn refuse_turn(state: &Mutex<PairState>, turn_tx: &Sender<TurnEnd>, text: String) {
    end_turn(state, turn_tx, true, text);
}

/// The local twin of the claude reader's `result` handling: reset the
/// per-turn flags and report the turn's end.
fn end_turn(state: &Mutex<PairState>, turn_tx: &Sender<TurnEnd>, is_error: bool, text: String) {
    let mut st = state.lock().unwrap();
    let cancelled = st.cancelled;
    st.turn_active = false;
    st.cancelled = false;
    st.discarding = false;
    st.comment_only = false;
    drop(st);
    let _ = turn_tx.send(TurnEnd {
        is_error,
        cancelled,
        text,
    });
}

/// Test view of [`plan`]: (base, wire spelled, max_tokens, unsupported wire).
#[cfg(any(test, feature = "test-hooks"))]
pub fn plan_for_test(
    info: Option<&super::models::ModelInfo>,
    base_url: &str,
    pinned: Option<&str>,
    explicit_max: Option<u64>,
) -> (String, Option<&'static str>, u64, Option<String>) {
    let pinned = pinned.map(|p| {
        if p == "openai" {
            Api::OpenAi
        } else {
            Api::Anthropic
        }
    });
    let p = plan(info, base_url, pinned, explicit_max);
    let wire = p.api.map(|a| {
        if a == Api::OpenAi {
            "openai"
        } else {
            "anthropic"
        }
    });
    (p.base_url, wire, p.max_tokens, p.unsupported)
}

/// A sequence of small SSE events can greatly exceed the per-line limit.
/// Bound the display copy as well, preserving the answer stream separately.
fn append_thinking(display: &mut String, delta: &str) {
    const LIMIT: usize = 1024 * 1024;
    const END: &str = "\n[Display truncated]";
    let room = LIMIT.saturating_sub(display.len());
    if delta.len() <= room {
        display.push_str(delta);
    } else if display.len() <= LIMIT {
        display.push_str(&delta[..delta.floor_char_boundary(room)]);
        display.push_str(END);
    }
}

#[test]
fn thinking_display_bounds_unicode_streams() {
    let mut text = "a".repeat(1024 * 1024 - 1);
    append_thinking(&mut text, "界");
    assert!(text.ends_with("[Display truncated]"));
    let length = text.len();
    append_thinking(&mut text, "more");
    assert_eq!(text.len(), length);
}

/// Send the displayed portion of the turn while it streams, at most every
/// 150 ms, and flush any remaining text when the stream ends.
fn emit_thinking(
    state: &crate::pair::Mutex<PairState>,
    thinking: &str,
    last: &mut std::time::Instant,
    sent_len: &mut usize,
    force: bool,
) {
    if thinking.len() == *sent_len {
        return;
    }
    if !force && last.elapsed() < std::time::Duration::from_millis(150) {
        return;
    }
    *last = std::time::Instant::now();
    *sent_len = thinking.len();
    if thinking.trim().is_empty() {
        return;
    }
    let sink = state.lock().unwrap().events.clone();
    if let Some(tx) = sink {
        let _ = tx.send(crate::pair::PairEvent::Thinking(thinking.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_endpoint_keeps_host_and_strips_credentials() {
        assert_eq!(
            safe_endpoint("http://localhost:11434/"),
            "http://localhost:11434"
        );
        assert_eq!(
            safe_endpoint("https://user:secret@proxy.example.com:8443/v1?key=abc#frag"),
            "https://proxy.example.com:8443/v1"
        );
        assert_eq!(safe_endpoint("not-a-url"), "(invalid endpoint)");
    }

    #[test]
    fn a_model_route_must_not_downgrade_the_prompt_to_http() {
        assert!(!trusted_wire_base(
            "https://gateway.example",
            "http://gateway.example/v1"
        ));
        assert!(trusted_wire_base(
            "https://gateway.example",
            "https://gateway.example/v1"
        ));
        assert!(trusted_wire_base(
            "http://localhost:11434",
            "http://localhost:11434/v1"
        ));
    }

    /// Only the GLOBAL timeout is the turn ceiling. The 5 second connect
    /// timeout also surfaces as `Error::Timeout`; reporting it as "exceeded
    /// the 10 minute ceiling" after 5 seconds misnames the failure.
    #[test]
    fn a_connect_timeout_is_not_reported_as_the_turn_ceiling() {
        let connect = error_detail(&ureq::Error::Timeout(ureq::Timeout::Connect));
        assert!(
            !connect.contains("ceiling"),
            "a connect timeout is not the turn ceiling: {connect}"
        );
        let global = error_detail(&ureq::Error::Timeout(ureq::Timeout::Global));
        assert!(
            global.contains("ceiling"),
            "the global timeout IS the ceiling: {global}"
        );
        assert!(
            global.contains("10 minute"),
            "the ceiling text names the enforced duration: {global}"
        );
    }
}

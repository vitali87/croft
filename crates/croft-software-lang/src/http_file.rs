//! `.http` / `.rest` request files (#370): the REST-Client format — requests
//! separated by `###`, `Name: value` headers, a blank line before the body,
//! `{{variables}}` from the file's own `@name = value` lines or the env
//! files beside it (flat, or REST Client's and JetBrains' named
//! environments) — parsed, sent, and rendered as a response document the
//! editor opens as an ordinary tab.
//!
//! One divergence from REST Client worth knowing: `ureq` replaces duplicate
//! request headers, so two `Accept:` lines in a file send only the last.
//!
//! The split of responsibilities is deliberate: everything here is pure or
//! blocking-IO-free except [`send`], which the app runs on a worker thread.
//! Secrets never leave the substitution: history records the RAW request
//! text (variables unresolved), and the response document carries only the
//! raw request line plus what the server sent back.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// A response body larger than this is cut, and the document says so. The
/// viewer is an editor tab, not a download manager.
pub const RESPONSE_CAP_BYTES: usize = 8 * 1024 * 1024;

/// How long a request may take before the worker gives up.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// croft's env file beside a request file: a JSON object whose values fill
/// `{{name}}` holes, flat or split into named environments (#924).
pub const ENV_FILE: &str = ".http.env.json";

/// Every env file read beside a request file, a later one winning a name:
/// croft's own, then JetBrains' HTTP client's shared and private files.
pub const ENV_FILES: [&str; 3] = [
    ENV_FILE,
    "http-client.env.json",
    "http-client.private.env.json",
];

/// The environment whose values every environment shares, as REST Client
/// and JetBrains' HTTP client name it.
pub const SHARED_ENV: &str = "$shared";

/// One request block in a `.http` file, with the rows it spans so the app
/// can find the request under the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// First row of the block (its `###` separator or first content line).
    pub start: usize,
    /// Row of the request line itself.
    pub line: usize,
    /// One past the last row of the block.
    pub end: usize,
    /// Per-request timeout override from a `# @timeout <secs>` / `// @timeout <secs>`
    /// comment in the block header (`Some(0)` disables the timeout, #1086).
    pub timeout_secs: Option<u64>,
}

/// Whether `path` is a request file this module owns.
pub fn is_http_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("http") | Some("rest")
    )
}

/// Parse every request block in `text`. Blocks are separated by lines
/// starting with `###`; within a block, `#` and `//` lines are comments and
/// `@name = value` lines are file variables, the first remaining line is
/// `[METHOD] URL [HTTP/version]`, headers follow until a blank line, and
/// everything after is the body. A block of only variables and comments is
/// no request (#1186).
pub fn parse_requests(text: &str) -> Vec<HttpRequest> {
    let lines = file_lines(text);
    let mut out = Vec::new();
    for (s, e) in blocks(&lines) {
        if let Some(req) = parse_block(&lines, s, e) {
            out.push(req);
        }
    }
    out
}

/// The file's lines. A leading BOM (routine from Windows editors) must not
/// defeat the method test on the first request line.
fn file_lines(text: &str) -> Vec<&str> {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .collect()
}

/// The `[start, end)` rows of each `###`-separated block.
fn blocks(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("###") {
            if i > start {
                blocks.push((start, i));
            }
            start = i;
        }
    }
    if lines.len() > start {
        blocks.push((start, lines.len()));
    }
    blocks
}

/// The first row of a block that is neither the separator, a blank, a
/// comment nor a file variable: its request line, if it has one.
fn request_row(lines: &[&str], start: usize, end: usize) -> Option<usize> {
    (start..end).find(|&i| {
        let t = lines[i].trim();
        !(t.is_empty() || t.starts_with('#') || t.starts_with("//") || file_variable(t).is_some())
    })
}

/// REST Client's file variable, `@name = value` (#1186): the name and the
/// value with its outer blanks trimmed.
fn file_variable(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('@')?;
    let (name, value) = rest.split_once('=')?;
    let name = name.trim_end();
    let mut chars = name.chars();
    let first = chars.next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    valid.then(|| (name, value.trim()))
}

/// Every `@name = value` file variable in `text`, from the lines before
/// each block's request line (a body that starts with `@` is not one). A
/// later definition of a name wins, as in REST Client.
pub fn file_variables(text: &str) -> BTreeMap<String, String> {
    let lines = file_lines(text);
    let mut out = BTreeMap::new();
    for (s, e) in blocks(&lines) {
        let stop = request_row(&lines, s, e).unwrap_or(e);
        for line in &lines[s..stop] {
            if let Some((name, value)) = file_variable(line) {
                out.insert(name.to_string(), value.to_string());
            }
        }
    }
    out
}

/// The variables a request in `text` resolves against: the file's own
/// `@name = value` lines over `env` (the `.http.env.json` values), as REST
/// Client ranks them (#1186).
pub fn variables(text: &str, env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut vars = env;
    vars.extend(file_variables(text));
    vars
}

/// Per-request timeout directive (`# @timeout 120`, `// @timeout 0`,
/// `# @timeout 45s`, `# @timeout=120`) in a comment line above the request line
/// (#1086). Returns `Some(secs)` (`0` means no timeout), or `None` if the line
/// is not a valid `@timeout` directive.
fn timeout_directive(line: &str) -> Option<u64> {
    let trimmed = line.trim();
    if trimmed.starts_with("###") {
        return None;
    }
    let body = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("//"))?
        .trim();
    let (directive, rest) = body.split_at_checked("@timeout".len())?;
    if !directive.eq_ignore_ascii_case("@timeout") {
        return None;
    }
    let val = if let Some(after_eq) = rest.trim_start().strip_prefix('=') {
        after_eq.trim()
    } else if rest.starts_with(char::is_whitespace) {
        rest.trim()
    } else {
        return None;
    };
    let token = val.split_whitespace().next()?;
    let num = token
        .strip_suffix('s')
        .or_else(|| token.strip_suffix('S'))
        .unwrap_or(token);
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse::<u64>().ok()
}

/// Resolve the timeout for one `.http` send (#1086): a per-request `# @timeout`
/// comment wins over the `http_request_timeout_secs` setting, which wins over
/// [`REQUEST_TIMEOUT`] (30 s). `0` disables the timeout (`None`).
pub fn effective_timeout(
    request_override: Option<u64>,
    setting_secs: Option<u64>,
) -> Option<Duration> {
    let secs = request_override
        .or(setting_secs)
        .unwrap_or(REQUEST_TIMEOUT.as_secs());
    // Keep malformed values out of Instant arithmetic and socket timeouts.
    (secs > 0).then(|| Duration::from_secs(secs.min(86_400)))
}

fn parse_block(lines: &[&str], start: usize, end: usize) -> Option<HttpRequest> {
    // Skip the separator, blanks, comments and variables to the request line.
    let mut i = request_row(lines, start, end)?;
    let timeout_secs = lines[start..i]
        .iter()
        .rev()
        .find_map(|line| timeout_directive(line));
    let line_row = i;
    let mut parts = lines[i].split_whitespace();
    let first = parts.next()?;
    // `GET https://…` or a bare URL (GET implied). A method is an all-caps
    // token WITH a URL after it; a lone all-caps token is treated as the
    // URL, so a malformed line yields an honest send error rather than
    // silently dropping the whole block from `request_at`.
    let looks_like_method =
        first.len() <= 10 && !first.is_empty() && first.chars().all(|c| c.is_ascii_uppercase());
    let (method, url) = match parts.next() {
        Some(second) if looks_like_method => (first.to_string(), second.to_string()),
        _ => (String::from("GET"), first.to_string()),
    };
    i += 1;
    // Headers until the first blank line.
    let mut headers = Vec::new();
    while i < end {
        let t = lines[i].trim();
        if t.is_empty() {
            break;
        }
        if t.starts_with('#') || t.starts_with("//") {
            i += 1;
            continue;
        }
        if let Some((name, value)) = t.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
        i += 1;
    }
    // Body: the rest of the block, outer blank lines trimmed.
    let mut body_lines: Vec<&str> = lines[i.min(end)..end].to_vec();
    while body_lines.first().is_some_and(|l| l.trim().is_empty()) {
        body_lines.remove(0);
    }
    while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
        body_lines.pop();
    }
    let body = if body_lines.is_empty() {
        None
    } else {
        Some(body_lines.join("\n"))
    };
    Some(HttpRequest {
        method,
        url,
        headers,
        body,
        start,
        line: line_row,
        end,
        timeout_secs,
    })
}

/// The request whose block contains `row`, for "run the request under the
/// caret".
pub fn request_at(requests: &[HttpRequest], row: usize) -> Option<&HttpRequest> {
    requests.iter().find(|r| r.start <= row && row < r.end)
}

/// What the env files beside a request file hold for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvFiles {
    /// The values a request resolves against: the files' flat top-level
    /// values, under `$shared`, under the active environment's.
    pub vars: BTreeMap<String, String>,
    /// Every named environment the files define (not `$shared`), sorted.
    pub environments: Vec<String>,
}

/// Read [`ENV_FILES`] in `dir` (#924). A top-level string, number or
/// boolean is a variable, as in croft's flat format; a top-level object is
/// an environment in REST Client's and JetBrains' shape, `$shared` applying
/// to all of them and `active` (picked with HTTP: Switch Environment) on
/// top. Numbers and booleans are stringified; deeper nesting is skipped.
pub fn load_env(dir: &Path, active: Option<&str>) -> EnvFiles {
    let (mut flat, mut shared, mut chosen) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut environments = std::collections::BTreeSet::new();
    for file in ENV_FILES {
        let Ok(bytes) = std::fs::read(dir.join(file)) else {
            continue;
        };
        let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(&bytes) else {
            continue;
        };
        for (k, v) in map {
            let serde_json::Value::Object(env) = v else {
                if let Some(val) = scalar(v) {
                    flat.insert(k, val);
                }
                continue;
            };
            let layer = if k == SHARED_ENV {
                &mut shared
            } else {
                let on = active == Some(k.as_str());
                environments.insert(k);
                if !on {
                    continue;
                }
                &mut chosen
            };
            for (name, val) in env {
                if let Some(val) = scalar(val) {
                    layer.insert(name, val);
                }
            }
        }
    }
    flat.extend(shared);
    flat.extend(chosen);
    EnvFiles {
        vars: flat,
        environments: environments.into_iter().collect(),
    }
}

/// An env file value as the text it fills a hole with, if it is one.
fn scalar(v: serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Fill every `{{name}}` hole from `vars` (or the process environment for
/// `{{$env.NAME}}`), returning the result and the names that had no value.
/// A value may itself hold holes (`@url = {{base}}/v1`), which are filled
/// the same way; a name whose value refers back to itself (`@a = {{a}}`),
/// or one past the expansion budget, counts as missing. An unknown hole is
/// left verbatim so the caller can refuse to send a request whose secrets
/// or hosts would otherwise go out literally.
pub fn substitute(text: &str, vars: &BTreeMap<String, String>) -> (String, Vec<String>) {
    let mut missing = Vec::new();
    let mut expanding = Vec::new();
    let mut budget = EXPANSION_BUDGET;
    let out = expand(text, vars, &mut expanding, &mut budget, &mut missing);
    (out, missing)
}

/// How many variable values one substitution may expand, so a file whose
/// variables each repeat the next many times cannot stall the send.
const EXPANSION_BUDGET: usize = 10_000;

fn expand<'a>(
    text: &str,
    vars: &'a BTreeMap<String, String>,
    expanding: &mut Vec<&'a str>,
    budget: &mut usize,
    missing: &mut Vec<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let name = after[..close].trim();
        let value = if let Some(env_name) = name.strip_prefix("$env.") {
            std::env::var(env_name).ok()
        } else {
            match vars.get_key_value(name) {
                Some((key, v)) if *budget > 0 && !expanding.contains(&key.as_str()) => {
                    *budget -= 1;
                    expanding.push(key);
                    let v = expand(v, vars, expanding, budget, missing);
                    expanding.pop();
                    Some(v)
                }
                _ => None,
            }
        };
        match value {
            Some(v) => out.push_str(&v),
            None => {
                out.push_str(&rest[open..open + 2 + close + 2]);
                if !missing.contains(&name.to_string()) {
                    missing.push(name.to_string());
                }
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// A request with its variables already substituted, ready to send.
#[derive(Clone, Debug)]
pub struct ResolvedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

/// Substitute every hole in `req` from `vars`; the missing names cover the
/// method line, headers, and body together.
pub fn resolve(
    req: &HttpRequest,
    vars: &BTreeMap<String, String>,
) -> (ResolvedRequest, Vec<String>) {
    let mut missing: Vec<String> = Vec::new();
    let mut sub = |s: &str| {
        let (v, m) = substitute(s, vars);
        for name in m {
            // `Vec::dedup` removes only CONSECUTIVE duplicates; a name
            // missing in both the URL and a later header must still be
            // reported once.
            if !missing.contains(&name) {
                missing.push(name);
            }
        }
        v
    };
    let resolved = ResolvedRequest {
        method: req.method.clone(),
        url: sub(&req.url),
        headers: req
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), sub(v)))
            .collect(),
        body: req.body.as_deref().map(&mut sub),
    };
    (resolved, missing)
}

/// The request as a `curl` command line, single-quoted for a POSIX shell.
/// The body goes in `--data-raw`, not `--data`: curl reads a `--data` value
/// that starts with `@` as a file name, so `@channel deploy finished` would
/// fail (or send a local file) instead of posting the text (#1064).
pub fn to_curl(req: &ResolvedRequest) -> String {
    fn sq(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
    let mut out = format!("curl -X {} {}", req.method, sq(&req.url));
    for (k, v) in &req.headers {
        out.push_str(&format!(" -H {}", sq(&format!("{k}: {v}"))));
    }
    if let Some(body) = &req.body {
        out.push_str(&format!(" --data-raw {}", sq(body)));
    }
    out
}

/// What came back: enough to render the response document, never more than
/// [`RESPONSE_CAP_BYTES`] of body.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub status_text: String,
    pub http_version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

impl HttpResponse {
    /// The `content-type` header's value, lowercased, parameters dropped.
    pub fn content_type(&self) -> String {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default()
    }

    /// The `charset` parameter of the `content-type` header, if declared (#1085).
    pub fn charset(&self) -> Option<String> {
        let val = self
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())?;
        for param in val.split(';').skip(1) {
            let Some((name, raw)) = param.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("charset") {
                let cleaned = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
        None
    }
}

/// Decode `Content-Encoding` layers (`gzip`, `x-gzip`, `deflate`) in reverse
/// application order, capping decoded output at `cap` bytes so a compressed
/// payload cannot exhaust memory (#1085). Returns `Some((decoded, truncated))`
/// when at least one non-identity encoding was decoded, or `None` when the body
/// should be kept as-is (empty body, no/identity encoding, unsupported encoding,
/// or corrupt stream on an untruncated response).
fn decode_content_encoding(
    headers: &[(String, String)],
    raw: &[u8],
    wire_truncated: bool,
    cap: usize,
) -> Option<(Vec<u8>, bool)> {
    use std::io::Read;
    if raw.is_empty() {
        return None;
    }
    let encodings: Vec<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|(_, v)| v.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "identity")
        .collect();
    if encodings.is_empty() {
        return None;
    }
    let mut current = raw.to_vec();
    let mut truncated = wire_truncated;
    for enc in encodings.iter().rev() {
        let limit = cap as u64 + 1;
        let mut out = Vec::new();
        let res = match enc.as_str() {
            "gzip" | "x-gzip" => {
                let mut dec = flate2::read::MultiGzDecoder::new(current.as_slice()).take(limit);
                dec.read_to_end(&mut out)
            }
            "deflate" => {
                let mut dec = flate2::read::ZlibDecoder::new(current.as_slice()).take(limit);
                match dec.read_to_end(&mut out) {
                    Ok(n) => Ok(n),
                    Err(_) => {
                        // Some HTTP servers send raw RFC 1951 deflate without a zlib header.
                        out.clear();
                        let mut raw_dec =
                            flate2::read::DeflateDecoder::new(current.as_slice()).take(limit);
                        raw_dec.read_to_end(&mut out)
                    }
                }
            }
            _ => return None,
        };
        match res {
            Ok(_) => {
                if out.len() > cap {
                    out.truncate(cap);
                    truncated = true;
                }
                current = out;
            }
            Err(e)
                if truncated
                    && !out.is_empty()
                    && e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if out.len() > cap {
                    out.truncate(cap);
                }
                current = out;
            }
            Err(_) => return None,
        }
    }
    Some((current, truncated))
}

/// Format a timeout duration for status-bar errors (`30 s`, `1.5 s`, `250 ms`).
fn format_timeout(d: Duration) -> String {
    if d.subsec_millis() == 0 {
        format!("{} s", d.as_secs())
    } else if d.as_secs() == 0 {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}

/// Report the configured deadline without forwarding a resolved URI or
/// credentials. Body readers wrap ureq timeouts in an I/O error, which
/// `ureq::Error::from` unwraps before this check.
fn request_error(err: ureq::Error, timeout: Option<Duration>) -> String {
    if matches!(err, ureq::Error::Timeout(_))
        || matches!(&err, ureq::Error::Io(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    {
        return match timeout {
            Some(dur) => format!("timed out after {}", format_timeout(dur)),
            None => String::from("timed out"),
        };
    }
    crate::net::error_kind(&err)
}

/// Send `req` and read the response, on the caller's thread (the app runs
/// this on a worker). A non-2xx status is a RESPONSE, not an error; only a
/// transport failure (refused, DNS, TLS, timeout) is `Err`. `timeout = None`
/// imposes no client-side timeout (#1086).
pub fn send(
    req: &ResolvedRequest,
    timeout: Option<Duration>,
    cancel: crate::net::RequestCancel,
) -> Result<HttpResponse, String> {
    use std::io::Read;

    let mut agent = crate::net::builder(&req.url).cancellable(cancel);
    if let Some(limit) = timeout {
        agent = agent.timeout(limit);
    }
    let agent = agent
        .redirects(4)
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .build();
    let method = ureq::http::Method::from_bytes(req.method.as_bytes())
        .map_err(|e| format!("invalid HTTP method: {e}"))?;
    let mut builder = ureq::http::Request::builder().method(method).uri(&req.url);
    // Preserve ureq 2's `.set(k, v)` semantics (last duplicate header wins).
    let mut deduped: Vec<(&str, &str)> = Vec::with_capacity(req.headers.len());
    for (k, v) in &req.headers {
        if let Some(slot) = deduped
            .iter_mut()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
        {
            slot.1 = v.as_str();
        } else {
            deduped.push((k.as_str(), v.as_str()));
        }
    }
    for (k, v) in deduped {
        builder = builder.header(k, v);
    }
    let started = std::time::Instant::now();
    let result = match &req.body {
        Some(body) => {
            let http_req = builder
                .body(body.as_str())
                .map_err(|e| format!("invalid HTTP request: {e}"))?;
            agent.run(http_req)
        }
        None => {
            let http_req = builder
                .body(())
                .map_err(|e| format!("invalid HTTP request: {e}"))?;
            agent.run(http_req)
        }
    };
    let resp = result.map_err(|e| request_error(e, timeout))?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let status = resp.status().as_u16();
    let status_text = resp.status().canonical_reason().unwrap_or("").to_string();
    let http_version = format!("{:?}", resp.version());
    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in resp.headers() {
        headers.push((
            name.as_str().to_string(),
            String::from_utf8_lossy(value.as_bytes()).into_owned(),
        ));
    }
    let mut body = Vec::new();
    let mut reader = resp
        .into_body()
        .into_reader()
        .take(RESPONSE_CAP_BYTES as u64 + 1);
    reader
        .read_to_end(&mut body)
        .map_err(|e| request_error(e.into(), timeout))?;
    let mut truncated = body.len() > RESPONSE_CAP_BYTES;
    body.truncate(RESPONSE_CAP_BYTES);
    // Decode `Content-Encoding: gzip` / `deflate` while keeping the header in
    // `headers` so the response tab shows both the decoded body and what was
    // decoded (#1085).
    if let Some((decoded, dec_truncated)) =
        decode_content_encoding(&headers, &body, truncated, RESPONSE_CAP_BYTES)
    {
        body = decoded;
        truncated = dec_truncated;
    }
    Ok(HttpResponse {
        status,
        status_text,
        http_version,
        headers,
        body,
        truncated,
        elapsed_ms,
    })
}

/// How the response body should be materialised for the viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseKind {
    /// A text document with the given extension (`jsonc`, `xml`, `txt`):
    /// status and headers ride along as comments, the body pretty-printed.
    Text(&'static str),
    /// An image: the raw bytes are written with this extension and the
    /// editor's image path renders them.
    Image(&'static str),
}

/// Classify `content_type` into how the response opens.
pub fn response_kind(content_type: &str) -> ResponseKind {
    match content_type {
        "image/png" => ResponseKind::Image("png"),
        "image/jpeg" | "image/jpg" => ResponseKind::Image("jpg"),
        "image/gif" => ResponseKind::Image("gif"),
        "image/webp" => ResponseKind::Image("webp"),
        "image/bmp" => ResponseKind::Image("bmp"),
        t if t == "application/json" || t.ends_with("+json") => ResponseKind::Text("jsonc"),
        t if t == "application/xml" || t == "text/xml" || t.ends_with("+xml") => {
            ResponseKind::Text("xml")
        }
        _ => ResponseKind::Text("txt"),
    }
}

/// Decode `resp.body` to UTF-8 text without inserting replacement characters:
/// uses the declared `Content-Type` `charset` via `encoding_rs` when present,
/// otherwise requires valid UTF-8. Returns `None` when decoding would be lossy
/// so [`response_doc_bytes`] can keep the raw bytes for the editor's encoding
/// detection or "Reopen with Encoding" (#1085).
fn decode_body_lossless(resp: &HttpResponse) -> Option<String> {
    if let Some(label) = resp.charset()
        && let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes())
    {
        let (decoded, _, had_errors) = enc.decode(&resp.body);
        if !had_errors {
            return Some(decoded.into_owned());
        }
        return None;
    }
    std::str::from_utf8(&resp.body).ok().map(str::to_string)
}

/// Maximum JSON nesting depth pretty-printed on the UI thread (#1085). Deeper
/// payloads fall back to the original body so crafted nesting cannot trigger
/// quadratic indentation growth.
const MAX_JSON_PRETTY_DEPTH: usize = 128;

/// Maximum formatted byte length produced by [`pretty_print_json`] (#1085).
const MAX_JSON_PRETTY_BYTES: usize = RESPONSE_CAP_BYTES;

/// Pretty-print validated JSON text with 2-space indentation while keeping
/// original object key order and literal spellings intact (#1085). Returns
/// `None` if nesting exceeds [`MAX_JSON_PRETTY_DEPTH`] or the formatted output
/// would exceed [`MAX_JSON_PRETTY_BYTES`].
fn pretty_print_json(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    if len > MAX_JSON_PRETTY_BYTES {
        return None;
    }
    let mut out = String::with_capacity(len.saturating_add(len / 4).min(MAX_JSON_PRETTY_BYTES));
    let mut depth: usize = 0;
    let mut i = 0;
    let push_indent = |buf: &mut String, d: usize| -> bool {
        let extra = d.saturating_mul(2);
        if buf.len().saturating_add(extra) > MAX_JSON_PRETTY_BYTES {
            return false;
        }
        for _ in 0..d {
            buf.push_str("  ");
        }
        true
    };
    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'"' => {
                let start = i;
                i += 1;
                while i < len {
                    match bytes[i] {
                        b'\\' => i = (i + 2).min(len),
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                if out.len().saturating_add(i - start) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push_str(&input[start..i]);
            }
            b'{' | b'[' => {
                let open = bytes[i] as char;
                let close = if open == '{' { b'}' } else { b']' };
                i += 1;
                let mut look = i;
                while look < len && matches!(bytes[look], b' ' | b'\t' | b'\r' | b'\n') {
                    look += 1;
                }
                if look < len && bytes[look] == close {
                    if out.len().saturating_add(2) > MAX_JSON_PRETTY_BYTES {
                        return None;
                    }
                    out.push(open);
                    out.push(close as char);
                    i = look + 1;
                } else {
                    if depth >= MAX_JSON_PRETTY_DEPTH {
                        return None;
                    }
                    depth += 1;
                    if out.len().saturating_add(2) > MAX_JSON_PRETTY_BYTES {
                        return None;
                    }
                    out.push(open);
                    out.push('\n');
                    if !push_indent(&mut out, depth) {
                        return None;
                    }
                }
            }
            b'}' | b']' => {
                let close = bytes[i] as char;
                depth = depth.saturating_sub(1);
                if out.len().saturating_add(2) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push('\n');
                if !push_indent(&mut out, depth) {
                    return None;
                }
                if out.len().saturating_add(1) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push(close);
                i += 1;
            }
            b',' => {
                if out.len().saturating_add(2) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push(',');
                out.push('\n');
                if !push_indent(&mut out, depth) {
                    return None;
                }
                i += 1;
            }
            b':' => {
                if out.len().saturating_add(2) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push_str(": ");
                i += 1;
            }
            _ => {
                let start = i;
                i += 1;
                while i < len
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b'"'
                            | b'{'
                            | b'}'
                            | b'['
                            | b']'
                            | b','
                            | b':'
                    )
                {
                    i += 1;
                }
                if out.len().saturating_add(i - start) > MAX_JSON_PRETTY_BYTES {
                    return None;
                }
                out.push_str(&input[start..i]);
            }
        }
    }
    Some(out)
}

fn format_response_prologue(
    raw_request_line: &str,
    resp: &HttpResponse,
    ext: &str,
    ascii_only: bool,
) -> String {
    let (open, close): (&str, &str) = match ext {
        "xml" => ("<!-- ", " -->"),
        _ => ("// ", ""),
    };
    // A server header containing `-->` must not escape the XML comment
    // prologue into the document body: the tab is a viewer of untrusted
    // server output. (`//` comments are newline-delimited and ureq strips
    // newlines from header values, so the other branch needs no escape.)
    let esc = |s: &str| -> String {
        if ext == "xml" {
            s.replace("-->", "--&gt;")
        } else {
            s.to_string()
        }
    };
    let (arrow, sep) = if ascii_only {
        ("->", "|")
    } else {
        ("\u{2192}", "\u{00b7}")
    };
    let mut doc = String::new();
    let size = resp.body.len();
    doc.push_str(&format!(
        "{open}{} {arrow} HTTP/{} {} {} {sep} {} ms {sep} {size} B{close}\n",
        esc(raw_request_line),
        resp.http_version.trim_start_matches("HTTP/"),
        resp.status,
        esc(&resp.status_text),
        resp.elapsed_ms,
    ));
    for (k, v) in &resp.headers {
        doc.push_str(&format!("{open}{}: {}{close}\n", esc(k), esc(v)));
    }
    if resp.truncated {
        doc.push_str(&format!(
            "{open}body cut at {RESPONSE_CAP_BYTES} bytes{close}\n"
        ));
    }
    doc.push('\n');
    doc
}

fn format_decoded_body(ext: &str, body_text: &str) -> String {
    if ext == "jsonc" {
        let trimmed = body_text.strip_prefix('\u{feff}').unwrap_or(body_text);
        if serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_ok()
            && let Some(pretty) = pretty_print_json(trimmed)
        {
            return pretty;
        }
    }
    body_text.to_string()
}

/// Render a text response as the document the tab shows: the RAW request
/// line (variables unresolved, so a secret never lands in the file), the
/// status, timing and headers as comments in the target language, then the
/// body — pretty-printed for JSON (preserving key order), decoded using the
/// declared `charset` when present, or lossily decoded as UTF-8 otherwise.
/// Returns the file extension and the text.
#[cfg(any(test, feature = "test-hooks"))]
pub fn response_doc(raw_request_line: &str, resp: &HttpResponse) -> (&'static str, String) {
    let kind = response_kind(&resp.content_type());
    let ext = match kind {
        ResponseKind::Text(e) => e,
        // The caller routes images before coming here; falling through
        // renders the metadata alone rather than binary garbage.
        ResponseKind::Image(_) => "txt",
    };
    let mut doc = format_response_prologue(raw_request_line, resp, ext, false);
    let body_text = decode_body_lossless(resp)
        .unwrap_or_else(|| String::from_utf8_lossy(&resp.body).into_owned());
    doc.push_str(&format_decoded_body(ext, &body_text));
    if !doc.ends_with('\n') {
        doc.push('\n');
    }
    (ext, doc)
}

/// Render a text response as bytes ready to save for the editor tab (#1085).
/// When the body decodes cleanly via its declared `charset` (or as UTF-8), it
/// renders pretty-printed JSON or decoded text with comment metadata. When it cannot be losslessly decoded, an
/// ASCII comment prologue is followed by the raw server bytes so the saved file
/// never bakes in U+FFFD and the editor's encoding detection or "Reopen with
/// Encoding" can recover the original characters.
pub fn response_doc_bytes(raw_request_line: &str, resp: &HttpResponse) -> (&'static str, Vec<u8>) {
    let kind = response_kind(&resp.content_type());
    let ext = match kind {
        ResponseKind::Text(e) => e,
        ResponseKind::Image(_) => "txt",
    };
    if let Some(body_text) = decode_body_lossless(resp) {
        let mut doc = format_response_prologue(raw_request_line, resp, ext, false);
        doc.push_str(&format_decoded_body(ext, &body_text));
        if !doc.ends_with('\n') {
            doc.push('\n');
        }
        return (ext, doc.into_bytes());
    }
    let mut bytes = format_response_prologue(raw_request_line, resp, ext, true).into_bytes();
    bytes.extend_from_slice(&resp.body);
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    (ext, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: &str = "\
# users, with a token from the env file
GET {{host}}/users\n\
Authorization: Bearer {{token}}\n\
\n\
###\n\
POST {{host}}/users HTTP/1.1\n\
Content-Type: application/json\n\
\n\
{\"name\": \"ada\"}\n\
\n\
### delete one\n\
DELETE {{host}}/users/1\n";

    fn serve_once(response: Vec<u8>) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(&response);
        });
        port
    }

    /// Splits `.http` blocks on `###`, maps caret rows across whole blocks, handles
    /// bare URLs, lone-token malformed lines, and leading BOMs (#428).
    #[test]
    fn parse_requests_and_caret_mapping() {
        let reqs = parse_requests(THREE);
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "{{host}}/users");
        assert_eq!(
            reqs[0].headers,
            [(
                String::from("Authorization"),
                String::from("Bearer {{token}}")
            )]
        );
        assert_eq!(reqs[0].body, None);
        assert_eq!(reqs[1].method, "POST");
        assert_eq!(reqs[1].body.as_deref(), Some("{\"name\": \"ada\"}"));
        assert_eq!(reqs[2].method, "DELETE");
        assert_eq!(reqs[2].line, 11, "the request line, not the ### above it");

        for (row, expected) in [
            (0, Some("GET")),
            (3, Some("GET")),
            (4, Some("POST")),
            (8, Some("POST")),
            (11, Some("DELETE")),
            (99, None),
        ] {
            assert_eq!(
                request_at(&reqs, row).map(|r| r.method.as_str()),
                expected,
                "request_at row {row}"
            );
        }

        let bare = parse_requests("example.com/health\n");
        assert_eq!(
            (bare[0].method.as_str(), bare[0].url.as_str()),
            ("GET", "example.com/health")
        );

        let malformed = parse_requests("GET\nAccept: x\n\n###\nGET http://ok/\n");
        assert_eq!(malformed.len(), 2, "the malformed block is not dropped");
        assert_eq!(malformed[0].url, "GET");
        assert_eq!(request_at(&malformed, 1).unwrap().url, "GET");

        let bom = parse_requests("\u{feff}GET http://x/a\n");
        assert_eq!(
            (bom[0].method.as_str(), bom[0].url.as_str()),
            ("GET", "http://x/a")
        );
    }

    /// Resolves `{{var}}` from env maps, `$env.`, and nested `@name = value` file
    /// variables (outranking `.http.env.json`, #1186), deduplicating missing names.
    #[test]
    fn variables_resolve_from_file_env_and_process_env() {
        let mut vars = BTreeMap::new();
        vars.insert(String::from("host"), String::from("http://x.test"));
        let (s, missing) = substitute("{{host}}/u/{{id}}", &vars);
        assert_eq!(s, "http://x.test/u/{{id}}");
        assert_eq!(missing, ["id"]);

        // SAFETY: the var name is unique to this test and nothing else in
        // the tree reads it, so no concurrent reader races the mutation.
        unsafe { std::env::set_var("CROFT_HTTP_TEST_VAR", "7") };
        let (s, missing) = substitute("v={{$env.CROFT_HTTP_TEST_VAR}}", &vars);
        assert_eq!(s, "v=7");
        assert!(missing.is_empty());

        let reqs = parse_requests(THREE);
        let mut vars2 = vars.clone();
        vars2.insert(String::from("token"), String::from("s3cret"));
        let (resolved, missing) = resolve(&reqs[0], &vars2);
        assert!(missing.is_empty());
        assert_eq!(resolved.url, "http://x.test/users");
        assert_eq!(resolved.headers[0].1, "Bearer s3cret");

        // Non-consecutive duplicate missing names are reported once.
        let dup_req = HttpRequest {
            method: String::from("GET"),
            url: String::from("{{tok}}/{{host}}"),
            headers: vec![(String::from("X-A"), String::from("{{tok}}"))],
            body: None,
            start: 0,
            line: 0,
            end: 1,
            timeout_secs: None,
        };
        let (_, missing) = resolve(&dup_req, &BTreeMap::new());
        assert_eq!(missing, ["tok", "host"]);

        // A file-variable-only header block is not a request, and fills requests below it.
        let top_vars = "@base = http://127.0.0.1:8765\n\n### Fetch the hello document\nGET {{base}}/hello.json\nAccept: application/json\n";
        let reqs = parse_requests(top_vars);
        assert_eq!(reqs.len(), 1, "the @base block is no request: {reqs:?}");
        assert!(request_at(&reqs, 0).is_none(), "nothing to send on line 1");
        let (resolved, missing) = resolve(
            request_at(&reqs, 3).unwrap(),
            &variables(top_vars, BTreeMap::new()),
        );
        assert!(missing.is_empty(), "{missing:?}");
        assert_eq!(resolved.url, "http://127.0.0.1:8765/hello.json");

        // Nested file variables outrank env-file values while reading other env keys.
        let nested = "@host = {{scheme}}://api.test\n@url = {{host}}/v{{version}}\n@version = 2\n\nGET {{url}}/users\nAuthorization: Bearer {{token}}\n";
        let env = BTreeMap::from([
            (String::from("scheme"), String::from("https")),
            (String::from("token"), String::from("t0k")),
            (String::from("version"), String::from("1")),
        ]);
        let reqs = parse_requests(nested);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].line, 4);
        let (resolved, missing) = resolve(&reqs[0], &variables(nested, env));
        assert!(missing.is_empty(), "{missing:?}");
        assert_eq!(resolved.url, "https://api.test/v2/users");
        assert_eq!(resolved.headers[0].1, "Bearer t0k");
    }

    /// Guards variable extraction boundaries (ignoring `@` in bodies, headers, comments,
    /// and valueless lines) and blocks cyclic or exponential expansion bombs (#1186).
    #[test]
    fn file_variable_boundaries_and_cycle_budget_guards() {
        let text =
            "POST http://h/x\nX-At: @me\n\n@body = not a var\n\n###\n# @name login\n@notavar\n";
        assert!(
            file_variables(text).is_empty(),
            "{:?}",
            file_variables(text)
        );
        let reqs = parse_requests(text);
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].body.as_deref(), Some("@body = not a var"));
        assert_eq!(reqs[0].headers[0].1, "@me");
        assert_eq!(
            reqs[1].url, "@notavar",
            "no `=`: still a (bad) request line"
        );

        let env = BTreeMap::from([(String::from("host"), String::from("http://x"))]);
        let reqs = parse_requests("GET {{host}}/a\n");
        let (resolved, missing) = resolve(&reqs[0], &variables("GET {{host}}/a\n", env));
        assert!(missing.is_empty());
        assert_eq!(resolved.url, "http://x/a");

        let cyclic = "@a = {{b}}\n@b = {{a}}\n@c = {{nope}}/x\n\nGET {{a}}/{{c}}\n";
        let reqs = parse_requests(cyclic);
        let (_, missing) = resolve(&reqs[0], &variables(cyclic, BTreeMap::new()));
        assert!(missing.contains(&String::from("a")), "{missing:?}");
        assert!(missing.contains(&String::from("nope")), "{missing:?}");

        let mut bomb = String::new();
        for i in 0..30 {
            bomb.push_str(&format!(
                "@v{i} = {{{{v{}}}}}{{{{v{}}}}}{{{{v{}}}}}\n",
                i + 1,
                i + 1,
                i + 1
            ));
        }
        bomb.push_str("@v30 = x\nGET http://h/{{v0}}\n");
        let started = std::time::Instant::now();
        let reqs = parse_requests(&bomb);
        let (_, missing) = resolve(&reqs[0], &variables(&bomb, BTreeMap::new()));
        assert!(
            !missing.is_empty(),
            "past the budget a name counts as unresolved"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// Loads flat scalars, `$shared`, and named environments across `.http.env.json` and
    /// JetBrains shared/private env files in precedence order (#924).
    #[test]
    fn load_env_flat_shared_named_and_jetbrains_precedence() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            load_env(&dir.path().join("missing"), None),
            EnvFiles::default()
        );

        std::fs::write(
            dir.path().join(ENV_FILE),
            r#"{"version": "v0", "on": true, "$shared": {"version": "v1", "host": "http://shared"},
                "dev": {"host": "http://dev", "port": 8080}, "prod": {"host": "http://prod"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("http-client.env.json"),
            r#"{"staging": {"host": "http://staging", "token": "public"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("http-client.private.env.json"),
            r#"{"staging": {"token": "private"}}"#,
        )
        .unwrap();
        fn get<'a>(env: &'a EnvFiles, k: &str) -> Option<&'a str> {
            env.vars.get(k).map(String::as_str)
        }

        let none = load_env(dir.path(), None);
        assert_eq!(none.environments, ["dev", "prod", "staging"]);
        assert_eq!(get(&none, "host"), Some("http://shared"));
        assert_eq!(get(&none, "version"), Some("v1"));
        assert_eq!(get(&none, "on"), Some("true"));
        assert_eq!(
            get(&none, "port"),
            None,
            "an inactive environment is unread"
        );
        assert!(!none.vars.contains_key("dev"));

        let dev = load_env(dir.path(), Some("dev"));
        assert_eq!(get(&dev, "host"), Some("http://dev"));
        assert_eq!(get(&dev, "port"), Some("8080"));
        assert_eq!(get(&dev, "version"), Some("v1"), "$shared fills in");

        let staging = load_env(dir.path(), Some("staging"));
        assert_eq!(get(&staging, "host"), Some("http://staging"));
        assert_eq!(get(&staging, "token"), Some("private"));

        let gone = load_env(dir.path(), Some("qa"));
        assert_eq!(gone.vars, none.vars, "an unknown name is no environment");
    }

    /// Formats `curl` commands with POSIX single-quoting and `--data-raw` so `@`-prefixed
    /// payloads send literally rather than reading files (#1064).
    #[test]
    fn to_curl_quotes_posix_and_uses_data_raw_for_at_bodies() {
        let req = ResolvedRequest {
            method: String::from("POST"),
            url: String::from("http://x.test/it's"),
            headers: vec![(String::from("X-A"), String::from("b c"))],
            body: Some(String::from("{\"q\": \"a'b\"}")),
        };
        assert_eq!(
            to_curl(&req),
            "curl -X POST 'http://x.test/it'\\''s' -H 'X-A: b c' --data-raw '{\"q\": \"a'\\''b\"}'"
        );

        let at_req = ResolvedRequest {
            method: String::from("POST"),
            url: String::from("http://x.test/hook"),
            headers: Vec::new(),
            body: Some(String::from("@channel deploy finished")),
        };
        let curl = to_curl(&at_req);
        assert!(
            curl.ends_with(" --data-raw '@channel deploy finished'"),
            "{curl}"
        );
        assert!(!curl.contains(" --data '"), "{curl}");
    }

    /// Renders JSON (preserving key order, compact empty containers, depth cap), XML
    /// (escaping hostile `-->` headers, #428), plain/truncated text, and classifies media
    /// types (#1085).
    #[test]
    fn response_doc_formatting_key_order_and_xml_escaping() {
        let mut resp = HttpResponse {
            status: 200,
            status_text: String::from("OK"),
            http_version: String::from("HTTP/1.1"),
            headers: vec![(
                String::from("content-type"),
                String::from("application/json; charset=utf-8"),
            )],
            body: br#"{"users":[{"id":1,"name":"Ada","meta":{}},{"id":2,"name":"Grace","tags":[]}],"total":2}"#.to_vec(),
            truncated: false,
            elapsed_ms: 42,
        };
        let (ext, doc) = response_doc("GET {{host}}/users", &resp);
        assert_eq!(ext, "jsonc");
        assert!(doc.starts_with(
            "// GET {{host}}/users \u{2192} HTTP/1.1 200 OK \u{00b7} 42 ms \u{00b7} 87 B\n"
        ));
        assert!(doc.contains("// content-type: application/json"));
        let users_pos = doc.find("\"users\":").expect("users key present");
        let total_pos = doc.find("\"total\":").expect("total key present");
        assert!(
            users_pos < total_pos,
            "top-level key order preserved:\n{doc}"
        );
        let id_pos = doc.find("\"id\":").expect("id key present");
        let name_pos = doc.find("\"name\":").expect("name key present");
        assert!(id_pos < name_pos, "nested key order preserved:\n{doc}");
        assert!(doc.contains("\"meta\": {}"), "empty object compact:\n{doc}");
        assert!(doc.contains("\"tags\": []"), "empty array compact:\n{doc}");

        // Deeply nested JSON falls back to raw text past MAX_JSON_PRETTY_DEPTH (#1085).
        let deep = format!(
            "{}0{}",
            "[".repeat(MAX_JSON_PRETTY_DEPTH + 10),
            "]".repeat(MAX_JSON_PRETTY_DEPTH + 10)
        );
        assert!(pretty_print_json(&deep).is_none());
        assert_eq!(format_decoded_body("jsonc", &deep), deep);

        // XML prologue escapes hostile `-->` header values (#428).
        resp.headers = vec![
            (String::from("content-type"), String::from("text/xml")),
            (String::from("x-evil"), String::from("a --> <boom/> <!--")),
        ];
        resp.body = b"<a/>".to_vec();
        let (ext, doc) = response_doc("GET x", &resp);
        assert_eq!(ext, "xml");
        assert!(doc.contains("<!-- GET x"));
        assert!(doc.contains("a --&gt; <boom/> <!-- -->"), "{doc}");
        assert!(!doc.contains("a --> <boom/>"), "no raw escape survives");
        assert!(doc.ends_with("<a/>\n"));

        // Plain fallback + truncation notice and response_kind classification.
        resp.headers.clear();
        resp.truncated = true;
        let (ext, doc) = response_doc("GET x", &resp);
        assert_eq!(ext, "txt");
        assert!(doc.contains("// body cut at"));
        assert_eq!(response_kind("image/png"), ResponseKind::Image("png"));
        assert_eq!(
            response_kind("application/hal+json"),
            ResponseKind::Text("jsonc")
        );
    }

    /// #1086: `# @timeout <secs>` overrides the configured and default
    /// timeouts, and `0` disables the timeout altogether.
    #[test]
    fn timeout_directive_and_effective_timeout_precedence() {
        let text = "\
### Slow export
# @timeout 120
GET http://example.test/export

### Unlimited
// @timeout 0
GET http://example.test/stream

### Suffix and equals
# @timeout = 45s
# @timeout not-a-number
GET http://example.test/report

### Default
GET http://example.test/fast
";
        let reqs = parse_requests(text);
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].timeout_secs, Some(120));
        assert_eq!(reqs[1].timeout_secs, Some(0));
        assert_eq!(reqs[2].timeout_secs, Some(45));
        assert_eq!(reqs[3].timeout_secs, None);

        assert_eq!(effective_timeout(None, None), Some(Duration::from_secs(30)));
        assert_eq!(
            effective_timeout(None, Some(90)),
            Some(Duration::from_secs(90))
        );
        assert_eq!(effective_timeout(None, Some(0)), None);
        assert_eq!(
            effective_timeout(Some(120), Some(10)),
            Some(Duration::from_secs(120))
        );
        assert_eq!(effective_timeout(Some(0), Some(10)), None);
        assert_eq!(
            effective_timeout(Some(u64::MAX), None),
            Some(Duration::from_secs(86_400))
        );
        assert_eq!(timeout_directive("# @timeoutxyz 1"), None);
        assert_eq!(timeout_directive("// @TIMEOUT=15"), Some(15));
        assert_eq!(timeout_directive("# @timeout -1"), None);
        assert_eq!(timeout_directive("# @time界out 1"), None);
    }

    /// Cancelling a pending request before the worker gets to the
    /// connector must not send the request later.
    #[test]
    fn cancel_before_connect_prevents_the_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let req = ResolvedRequest {
            method: String::from("GET"),
            url: format!("http://{}/never", listener.local_addr().unwrap()),
            headers: Vec::new(),
            body: None,
        };
        let cancel = crate::net::RequestCancel::default();
        cancel.cancel();
        assert!(send(&req, Some(Duration::from_secs(1)), cancel).is_err());
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    /// #1086: a timed-out request says it timed out (naming the limit, never
    /// "Network Error" and never leaking the resolved URL), and `timeout = None`
    /// lets a slow response succeed.
    #[test]
    fn timeout_reports_timeout_without_leaking_url_and_none_allows_slow_reply() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                std::thread::sleep(Duration::from_millis(350));
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                );
            }
        });
        let req = ResolvedRequest {
            method: String::from("GET"),
            url: format!("http://127.0.0.1:{port}/slow?api_key=super-secret-value"),
            headers: Vec::new(),
            body: None,
        };
        let err = send(&req, Some(Duration::from_millis(120)), Default::default()).unwrap_err();
        assert!(
            err.contains("timed out after 120 ms"),
            "timeout must say so explicitly, got: {err}"
        );
        assert!(
            !err.contains("super-secret-value"),
            "timeout error must never leak the URL or query secrets: {err}"
        );

        let ok =
            send(&req, None, Default::default()).expect("None timeout lets the slow server reply");
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, b"ok");
    }

    /// #1085: `charset=` in `Content-Type` decodes non-UTF-8 text cleanly via
    /// `encoding_rs`, while undeclared non-UTF-8 bytes stay raw in
    /// `response_doc_bytes` instead of baking in U+FFFD (`EF BF BD`).
    #[test]
    fn response_honors_content_type_charset_and_preserves_raw_unknown_bytes() {
        let latin1_body = b"caf\xe9 cr\xe8me br\xfbl\xe9e\n".to_vec();
        let declared = HttpResponse {
            status: 200,
            status_text: String::from("OK"),
            http_version: String::from("HTTP/1.1"),
            headers: vec![(
                String::from("content-type"),
                String::from("text/plain; charset=iso-8859-1"),
            )],
            body: latin1_body.clone(),
            truncated: false,
            elapsed_ms: 3,
        };
        let (ext, bytes) = response_doc_bytes("GET {{base}}/latin1", &declared);
        assert_eq!(ext, "txt");
        let text = String::from_utf8(bytes).expect("declared charset decodes to valid UTF-8");
        assert!(
            text.contains("caf\u{e9} cr\u{e8}me br\u{fb}l\u{e9}e"),
            "latin-1 body must decode cleanly: {text}"
        );
        assert!(
            !text.contains('\u{fffd}'),
            "must not contain U+FFFD: {text}"
        );

        let undeclared = HttpResponse {
            headers: vec![(String::from("content-type"), String::from("text/plain"))],
            ..declared
        };
        let (_, raw_bytes) = response_doc_bytes("GET {{base}}/raw", &undeclared);
        assert!(
            raw_bytes
                .windows(latin1_body.len())
                .any(|w| w == latin1_body.as_slice()),
            "raw bytes must be preserved without U+FFFD substitution"
        );
        assert!(
            !raw_bytes.windows(3).any(|w| w == [0xEF, 0xBF, 0xBD]),
            "must not bake UTF-8 U+FFFD into saved bytes"
        );
    }

    /// Preserves repeated response headers and decodes `gzip`/`deflate` content encodings
    /// while keeping headers visible and enforcing the decompressed byte cap (#1085).
    #[test]
    fn send_preserves_repeated_headers_and_decodes_content_encoding() {
        use flate2::Compression;
        use flate2::write::{GzEncoder, ZlibEncoder};
        use std::io::Write;

        let cookie_port = serve_once(
            b"HTTP/1.1 200 OK\r\nset-cookie: a=1\r\nset-cookie: b=2\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                .to_vec(),
        );
        let resp = send(
            &ResolvedRequest {
                method: String::from("GET"),
                url: format!("http://127.0.0.1:{cookie_port}/"),
                headers: Vec::new(),
                body: None,
            },
            Some(Duration::from_secs(10)),
            Default::default(),
        )
        .unwrap();
        let cookies: Vec<_> = resp
            .headers
            .iter()
            .filter(|(n, _)| n == "set-cookie")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(cookies, ["a=1", "b=2"]);

        let payload = br#"{"compressed":true,"items":[1,2,3]}"#;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(payload).unwrap();
        let gz_bytes = gz.finish().unwrap();
        let mut raw_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            gz_bytes.len()
        )
        .into_bytes();
        raw_resp.extend_from_slice(&gz_bytes);
        let gz_port = serve_once(raw_resp);

        let resp = send(
            &ResolvedRequest {
                method: String::from("GET"),
                url: format!("http://127.0.0.1:{gz_port}/gzip"),
                headers: vec![(String::from("Accept-Encoding"), String::from("gzip"))],
                body: None,
            },
            Some(Duration::from_secs(10)),
            Default::default(),
        )
        .unwrap();
        assert_eq!(resp.body, payload);
        assert!(
            resp.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "gzip"),
            "content-encoding header must remain visible: {:?}",
            resp.headers
        );
        let (ext, doc) = response_doc("GET {{base}}/gzip", &resp);
        assert_eq!(ext, "jsonc");
        assert!(
            doc.contains("// content-encoding: gzip") || doc.contains("// Content-Encoding: gzip")
        );
        assert!(doc.find("\"compressed\": true").unwrap() < doc.find("\"items\": [").unwrap());

        let mut zl = ZlibEncoder::new(Vec::new(), Compression::default());
        zl.write_all(b"deflated-ok").unwrap();
        let zl_bytes = zl.finish().unwrap();
        let enc_hdr = [(String::from("Content-Encoding"), String::from("deflate"))];
        let (dec, trunc) = decode_content_encoding(&enc_hdr, &zl_bytes, false, 1024).unwrap();
        assert_eq!(dec, b"deflated-ok");
        assert!(!trunc);
        let (capped, capped_trunc) =
            decode_content_encoding(&enc_hdr, &zl_bytes, false, 4).unwrap();
        assert_eq!(capped, b"defl");
        assert!(capped_trunc);
    }
}

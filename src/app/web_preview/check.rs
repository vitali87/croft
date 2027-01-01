//! One trusted local page, one bounded set of DOM actions and one report.
//! The page never selects a file, a host command or a second navigation.
use super::{Transport, Update, messages, transport};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use url::Url;

const PLAN_LIMIT: u64 = 64 * 1024;
const TIMEOUT: &str =
    "Timed out waiting for the preview. Check the local app and its script policy";

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Step {
    Wait { selector: String },
    Click { selector: String },
    Fill { selector: String, value: String },
    Select { selector: String, value: String },
    Check { selector: String, checked: bool },
    Scroll { selector: String },
    Expect { selector: String, text: String },
    Count { selector: String, count: u32 },
}

fn read_steps(path: Option<&Path>) -> Result<Vec<Step>> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let reader: Box<dyn Read> = if path == Path::new("-") {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(path).context("Cannot open preview steps")?)
    };
    let mut raw = Vec::new();
    reader.take(PLAN_LIMIT + 1).read_to_end(&mut raw)?;
    ensure!(
        raw.len() <= PLAN_LIMIT as usize,
        "Invalid preview steps. Limit the file to 64 KiB"
    );
    let steps: Vec<Step> = serde_json::from_slice(&raw).map_err(|e| {
        anyhow::anyhow!(
            "Invalid preview steps on line {}, column {}. Expected an array of supported actions",
            e.line(),
            e.column()
        )
    })?;
    ensure!(
        steps.len() <= 64,
        "Invalid preview steps. At most 64 actions are allowed"
    );
    for step in &steps {
        let selector = match step {
            Step::Wait { selector }
            | Step::Click { selector }
            | Step::Check { selector, .. }
            | Step::Fill { selector, .. }
            | Step::Select { selector, .. }
            | Step::Scroll { selector }
            | Step::Count { selector, .. }
            | Step::Expect { selector, .. } => selector,
        };
        ensure!(
            !selector.trim().is_empty() && selector.len() <= 1024,
            "Invalid preview steps. Expected a CSS selector up to 1024 bytes"
        );
    }
    Ok(steps)
}

fn trusted_url(raw: &str) -> Option<Url> {
    if raw.len() > 8192 || raw.chars().any(char::is_control) {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    let local = match u.host()? {
        url::Host::Domain(host) => host == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    (local
        && matches!(u.scheme(), "http" | "https")
        && u.port_or_known_default()? > 0
        && u.username().is_empty()
        && u.password().is_none())
    .then_some(u)
}

pub(crate) fn run(
    raw: &str,
    path: Option<&Path>,
    screenshot: Option<&Path>,
    timeout: u16,
    cols: u16,
    rows: u16,
) -> Result<()> {
    let url = trusted_url(raw).context("Expected an HTTP(S) loopback URL without credentials")?;
    let steps = read_steps(path)?;
    if let Some(dest) = screenshot {
        ensure!(!dest.try_exists()?, "Snapshot destination already exists");
    }
    let (tx, rx) = transport::launch();
    let result = Driver {
        url,
        located: false,
        tx,
        rx,
        deadline: Instant::now() + Duration::from_secs(timeout.into()),
        marker: format!("croft-check-{}:", crate::paths::random_hex_nonce()),
        report: messages::Message::default(),
        console: Vec::new(),
    }
    .drive(&steps, screenshot, cols, rows);
    // Drop the sender and receiver first. Always reap the one-shot browser,
    // including on a failed assertion, renderer error or deadline.
    transport::join_teardowns();
    let report = result?;
    writeln!(std::io::stdout().lock(), "{report}")?;
    ensure!(
        report["ok"] == true,
        "Preview check failed. See the JSON report"
    );
    Ok(())
}

struct Driver {
    url: Url,
    located: bool,
    tx: Transport,
    rx: mpsc::Receiver<Update>,
    deadline: Instant,
    marker: String,
    report: messages::Message,
    console: Vec<Value>,
}

impl Driver {
    fn send(&self, mut request: Value, spec: Option<Value>) -> Result<()> {
        request["view"] = json!("preview");
        self.tx
            .requests
            .try_send((request, spec.map(Arc::new)))
            .map_err(|_| anyhow::anyhow!("TGK is unavailable or its request queue is full"))
    }

    fn start_steps(&self, steps: &[Step]) -> Result<()> {
        let budget = self
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        let data = json!({"steps":steps, "origin":self.url.origin().ascii_serialization(),
            "marker":self.marker, "timeout":budget.saturating_sub(400)});
        // Only serialized data enters the fixed runner. The CLI never accepts
        // raw browser requests, code, or a javascript: address.
        let js = format!(
            "void ({})({data},{})",
            include_str!("check.js"),
            messages::SENDER
        );
        let encoded = url::form_urlencoded::byte_serialize(js.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        self.send(
            json!({"op":"navigate","url":format!("javascript:{encoded}")}),
            None,
        )
    }

    fn message(&mut self, event: Value) -> Result<Option<Value>> {
        let text = event["text"].as_str().unwrap_or_default();
        if let Some(part) = text.strip_prefix(&self.marker) {
            let Some(payload) = self.report.push(part, 128 * 1024)? else {
                return Ok(None);
            };
            let mut report: Value =
                serde_json::from_str(&payload).context("Invalid preview report")?;
            ensure!(
                report["ok"].is_boolean() && report["completed"].is_u64(),
                "Invalid preview result"
            );
            report["console"] = Value::Array(std::mem::take(&mut self.console));
            return Ok(Some(report));
        }
        if self.console.len() < 32
            && matches!(event["level"].as_str(), Some("error" | "warn" | "warning"))
        {
            self.console.push(
                json!({"level":event["level"],"text":text.chars().take(512).collect::<String>()}),
            );
        }
        Ok(None)
    }

    // Both phases acknowledge frames, refuse dialogs and enforce the
    // same origin. Only startup may pass through an initial blank page.
    fn receive(&mut self) -> Result<Update> {
        loop {
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .context(TIMEOUT)?;
            let event = self.rx.recv_timeout(remaining).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => anyhow::anyhow!(TIMEOUT),
                mpsc::RecvTimeoutError::Disconnected => {
                    anyhow::anyhow!("TGK closed before the preview finished")
                }
            })?;
            match event {
                Update::Frame { id, .. } => self.send(
                    json!({"op":"ack","frame":id,"shown":true,"credit":true}),
                    None,
                )?,
                Update::Page(ref page) => {
                    if let Some(raw) = page["url"].as_str() {
                        if raw == "about:blank" && !self.located {
                            continue;
                        }
                        ensure!(
                            trusted_url(raw).is_some_and(|u| u.origin() == self.url.origin()),
                            "The preview left the selected origin"
                        );
                        self.located = true;
                    }
                    return Ok(event);
                }
                Update::Unavailable => bail!(transport::UNAVAILABLE),
                Update::Failed(reason) => bail!("TGK preview failed. {reason}"),
                Update::Question(_) => {
                    bail!("Preview needs user input. Open the page interactively to answer it")
                }
                _ => return Ok(event),
            }
        }
    }

    fn snapshot(&mut self, dest: &Path) -> Result<()> {
        // A timed-out assertion may leave very little of the step budget.
        self.deadline = Instant::now() + Duration::from_secs(2);
        self.send(json!({"op":"snapshot","request":1,"width":1600}), None)?;
        loop {
            if let Update::Snapshot(1, png) = self.receive()? {
                let bytes = png.context("Snapshot unavailable or too large")?;
                let mut f = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(dest)
                    .context("Cannot create preview snapshot")?;
                return f.write_all(&bytes).context("Cannot write preview snapshot");
            }
        }
    }

    fn drive(
        mut self,
        steps: &[Step],
        screenshot: Option<&Path>,
        cols: u16,
        rows: u16,
    ) -> Result<Value> {
        self.send(
            json!({"op":"open","cols":cols,"rows":rows,"activity":"focused"}),
            Some(json!({"url":self.url.as_str()})),
        )?;
        self.send(json!({"op":"credit"}), None)?;
        let mut started = false;
        let mut report = loop {
            match self.receive()? {
                Update::Page(page) if self.located && !started && page["loading"] == false => {
                    self.start_steps(steps)?;
                    started = true;
                }
                Update::Console(event) => {
                    if let Some(data) = self.message(event)? {
                        ensure!(started, "Unexpected preview response");
                        break data;
                    }
                }
                _ => {}
            }
        };
        if let Some(dest) = screenshot {
            match self.snapshot(dest) {
                Ok(()) => report["screenshot"] = json!(dest.display().to_string()),
                Err(error) => {
                    report["ok"] = json!(false);
                    report["screenshot_error"] = json!(error.to_string());
                }
            }
        }
        Ok(report)
    }
}

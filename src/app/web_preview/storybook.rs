//! Read Storybook's component index on explicit request. Only the chosen
//! session-local origin determines the destination. Index entries supply
//! display text and one URL-encoded story id, never a URL or a command.
use super::*;
use crate::jobs::{Job, Poll, Start};
use crate::widgets::{
    input_prompt::{InputPrompt, InputPurpose},
    list_picker::{ListPicker, ListPurpose, ListRow},
};
use anyhow::ensure;

impl App {
    pub(in crate::app) fn choose_storybook(&mut self) {
        let origin = self.port_origin();
        let current = self
            .ports
            .selected()
            .and_then(|p| session_url(p, &origin))
            .map(|u| format!("{}/", u.origin().ascii_serialization()))
            .unwrap_or_default();
        self.open_input_prompt(
            InputPrompt::new(
                InputPurpose::Storybook,
                "Browse Storybook on this host",
                "http://localhost:6006/",
            )
            .with_value(current)
            .with_hint("Enter to read the component index from a trusted loopback server"),
        );
    }

    pub(in crate::app) fn list_stories(&mut self, input: &str) {
        let Some(mut server) = local(input) else {
            self.status = "Storybook needs a loopback HTTP or HTTPS URL without credentials".into();
            return;
        };
        server.set_fragment(None);
        server.set_query(None);
        if !server.path().ends_with('/') {
            server.set_path(&format!("{}/", server.path()));
        }
        match Job::spawn("Storybook index", Start::Now, move || fetch(server)) {
            Ok(job) => {
                self.storybook = Some(job);
                self.status = "Loading Storybook components…".into();
            }
            Err(e) => self.status = format!("Cannot read Storybook · {e}"),
        }
    }

    pub(super) fn poll_storybook(&mut self) -> bool {
        let Some(job) = &self.storybook else {
            return false;
        };
        if self.popup_open() {
            return false;
        }
        let result = match job.poll() {
            Poll::Pending => return false,
            Poll::Died => Err(anyhow::anyhow!("Index worker stopped")),
            Poll::Done(result) => result,
        };
        self.storybook = None;
        match result {
            Ok(rows) => self.open_list_picker(
                ListPicker::new(ListPurpose::Storybook, "Choose a Storybook component", rows),
                "No stories in this index",
            ),
            Err(e) => self.status = format!("Cannot load Storybook · {e}"),
        }
        true
    }

    pub(in crate::app) fn open_story(&mut self, address: &str) {
        if let Some(url) = local(address) {
            self.open_web_view(Source::Port {
                url,
                server: None,
                reuse: false,
                story: true,
            });
        }
    }
}

fn local(address: &str) -> Option<url::Url> {
    let mut url = web_address(address)?;
    crate::port_detect::loopback_url_target(address)?;
    match url.host()? {
        url::Host::Ipv4(ip) if ip.is_unspecified() => url.set_host(Some("127.0.0.1")).ok()?,
        url::Host::Ipv6(ip) if ip.is_unspecified() => url.set_host(Some("[::1]")).ok()?,
        _ => {}
    }
    Some(url)
}

fn fetch(server: url::Url) -> Result<Vec<ListRow>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let mut response = agent.get(server.join("index.json")?.as_str()).call()?;
    ensure!(
        response.status().is_success(),
        "Expected a local index without redirects"
    );
    let body = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()?;
    let data: Value = serde_json::from_slice(&body).context("Expected a Storybook index.json")?;
    let entries = data["entries"]
        .as_object()
        .or_else(|| data["stories"].as_object())
        .context("No Storybook entries")?;
    let mut rows = Vec::new();
    for story in entries.values().take(10000) {
        if story.get("type").is_some() && story["type"] != "story" {
            continue;
        }
        let Some(id) = story["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            continue;
        };
        let mut url = server.join("iframe.html")?;
        url.query_pairs_mut()
            .append_pair("id", id)
            .append_pair("viewMode", "story");
        let title = dialogs::label(&story["title"]);
        let name = dialogs::label(&story["name"]);
        rows.push(ListRow {
            id: url.to_string(),
            label: format!("{title} · {name}"),
        });
    }
    rows.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(rows)
}

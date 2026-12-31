//! An extension may open one HTML panel with explicit permission. Its optional
//! bridge addresses only the program and panel named in the approved manifest.
use super::*;
use crate::ext_host::{MAX_WEBVIEW_MESSAGE, Program};
use crate::ext_proto::{OpenWebview, WebviewMessage};
use crate::jobs::{Job, Poll, Start};
use crate::mcp::registry::{ContributedWebview, webviews_in_dir};
use crate::widgets::{
    input_prompt::{InputPrompt, InputPurpose},
    list_picker::{ListPicker, ListPurpose, ListRow},
};

const CHANGED: &str = "Extension changed or disabled. Choose its webview again";

fn key(view: &ContributedWebview) -> String {
    format!("{}/{}", view.manifest_sha256, view.panel.id)
}

impl App {
    pub(in crate::app) fn choose_extension_webview(&mut self) {
        let rows = webviews_in_dir(&self.config_dir, &self.disabled_extensions)
            .into_iter()
            .map(|v| ListRow {
                id: key(&v),
                label: format!("{} · {}/{}", v.panel.title, v.manifest.id, v.panel.id),
            })
            .collect();
        self.open_list_picker(
            ListPicker::new(
                ListPurpose::ExtensionWebview,
                "Open extension webview",
                rows,
            ),
            "No enabled extension contributes a webview",
        );
    }

    fn panel_for(&mut self, selected: &str) -> Option<ContributedWebview> {
        let view = webviews_in_dir(&self.config_dir, &self.disabled_extensions)
            .into_iter()
            .find(|v| key(v) == selected);
        if view.is_none() {
            self.status = CHANGED.into();
        }
        view
    }

    pub(in crate::app) fn ask_extension_webview(&mut self, selected: &str) {
        let Some(v) = self.panel_for(selected) else {
            return;
        };
        let id = &v.manifest.id;
        let path =
            crate::ext_payload::program(&self.ext_programs.store, &v.manifest, &v.manifest_sha256);
        let path = match path {
            Ok(path) => path,
            Err(e) => {
                self.status = e.to_string();
                return;
            }
        };
        let mut details = vec![
            format!("Run {id}/{} with your user permissions", v.panel.id),
            crate::paths::abbreviate_home(&path),
            "The panel can run JavaScript and access the network.".into(),
        ];
        if v.panel.messages {
            details.push("The page can exchange JSON messages with this program.".into());
        }
        self.open_input_prompt(
            InputPrompt::confirm(
                InputPurpose::ExtensionWebview {
                    key: selected.into(),
                    approval: self.approval(id, &v.manifest_sha256),
                },
                format!("Allow {} for this tab?", v.panel.title),
                "Enter or Y to allow · Esc or N to cancel",
            )
            .with_details(details),
        );
    }

    pub(in crate::app) fn approve_extension_webview(&mut self, selected: &str, approval: &str) {
        let Some(v) = self.panel_for(selected) else {
            return;
        };
        let id = &v.manifest.id;
        if self.approval(id, &v.manifest_sha256) != approval {
            self.status = CHANGED.into();
            return;
        }
        let title = format!("{} · {id}", v.panel.title);
        if !self.open_web_view(documents::Document::standalone(title, None)) {
            return;
        }
        let program = self
            .ext_programs
            .of(&v.manifest, &v.manifest_sha256, approval.into());
        let preview = self.web_previews.last_mut().expect("just opened");
        preview.panel = Some(Panel {
            id: id.clone(),
            selected: selected.into(),
            config: self.config_dir.clone(),
            program: Arc::new(program.for_interaction()),
            request: OpenWebview {
                panel: v.panel.id,
                instance: String::new(),
            },
            messages: v.panel.messages,
            marker: String::new(),
            incoming: messages::Message::default(),
            sequence: 0,
            active: false,
            stopped: false,
            job: None,
        });
    }

    pub(in crate::app) fn stop_extension_webviews(&mut self, id: &str) {
        self.web_previews.retain(|p| {
            if !p.panel.as_ref().is_some_and(|panel| panel.id == id) {
                return true;
            }
            if let Some(tab) = self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .flat_map(|g| &mut g.editors)
                .find(|tab| tab.tab_id == p.tab_id)
            {
                tab.show_live_frame("Extension webview stopped".into(), Vec::new(), (0, 0));
            }
            false
        });
    }
}

pub(super) struct Panel {
    id: String,
    selected: String,
    config: PathBuf,
    program: Arc<Program>,
    request: OpenWebview,
    messages: bool,
    marker: String,
    incoming: messages::Message,
    sequence: u64,
    active: bool,
    stopped: bool,
    job: Option<Job<Result<Answer, String>>>,
}

enum Answer {
    Html(String),
    Reply(u64, Result<Value, String>),
}

impl Panel {
    // Disk checks and program I/O are never on the frame path. Dropping the
    // job on close, refresh or disable also cancels a blocked JSON-RPC call.
    fn start(&mut self, message: Option<(u64, Value)>) -> Result<(), String> {
        let program = self.program.clone();
        let config = self.config.clone();
        let selected = self.selected.clone();
        let request = self.request.clone();
        self.job = Some(
            Job::spawn_stoppable("extension-webview", Start::Now, move |stop| {
                // Installation files may also change outside Croft while a
                // slow program is preparing its answer.
                let registered = || {
                    webviews_in_dir(&config, &Default::default())
                        .iter()
                        .any(|v| key(v) == selected)
                };
                if !registered() {
                    return Err(CHANGED.into());
                }
                let answer = match message {
                    None => program.open_webview(&request, stop).map(Answer::Html),
                    Some((seq, body)) => {
                        let ask = WebviewMessage {
                            panel: request.panel,
                            instance: request.instance,
                            body,
                        };
                        Ok(Answer::Reply(seq, program.webview_message(&ask, stop)))
                    }
                };
                if !registered() {
                    return Err(CHANGED.into());
                }
                answer
            })
            .map_err(|e| e.to_string())?,
        );
        Ok(())
    }

    pub(super) fn page(&mut self, address: &Value) {
        // A fragment can change inside the approved document. Ignore only
        // that part in the host, the page bridge and the reply script.
        self.active =
            address.as_str().and_then(|url| url.split('#').next()) == Some("about:srcdoc");
        if !self.active {
            self.stopped = true;
            self.job = None;
        }
    }

    pub(super) fn receive(&mut self, event: &Value) -> bool {
        let text = event["text"].as_str().unwrap_or_default();
        let Some(raw) = text.strip_prefix(&self.marker) else {
            return text.starts_with("croft-panel-");
        };
        if self.messages
            && self.active
            && !self.stopped
            && self.job.is_none()
            && let Ok(Some(payload)) = self.incoming.push(raw, MAX_WEBVIEW_MESSAGE + 24)
            && let Ok((seq, body)) = serde_json::from_str::<(u64, Value)>(&payload)
            && seq > self.sequence
            && seq < (1 << 53)
        {
            // Even a duplicated console event must cause only one action.
            self.sequence = seq;
            self.stopped = self.start(Some((seq, body))).is_err();
        }
        true
    }

    fn html(&self, html: String) -> String {
        if !self.messages {
            return html;
        }
        let script = include_str!("panel.js");
        let sender = messages::SENDER;
        format!(
            r#"<!doctype html><meta charset="utf-8"><script>({script})("{}",{MAX_WEBVIEW_MESSAGE},{sender})</script>{html}"#,
            self.marker
        )
    }

    fn reply(&self, seq: u64, result: Result<Value, String>) -> Value {
        // Interpolate only JSON strings. JSON.parse preserves keys such as
        // "__proto__" as data. A different document has no receiver.
        let ok = result.is_ok();
        let body = result.unwrap_or_else(Value::String);
        let data = json!(body.to_string());
        let receiver = json!(self.marker);
        let script = format!(
            "void (location.href.split('#',1)[0]==='about:srcdoc' && window[{receiver}]?.({seq},{ok},JSON.parse({data})))"
        );
        let encoded = url::form_urlencoded::byte_serialize(script.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        json!({"op":"navigate","url":format!("javascript:{encoded}")})
    }
}

impl WebPreview {
    pub(super) fn poll_panel(&mut self) -> Result<bool, String> {
        let (Some(panel), Source::Document(doc)) = (&mut self.panel, &mut self.source) else {
            return Ok(false);
        };
        if panel.stopped || self.tx.is_none() {
            return Err("Extension webview stopped".into());
        }
        if std::mem::take(&mut self.render.refresh) {
            doc.spec = None;
            panel.active = false;
            panel.sequence = 0;
            panel.incoming = messages::Message::default();
            panel.request.instance = crate::paths::random_hex_nonce();
            panel.marker = format!("croft-panel-{}:", crate::paths::random_hex_nonce());
            panel.start(None)?;
        }
        let Some(job) = &panel.job else {
            return Ok(false);
        };
        let answer = match job.poll() {
            Poll::Pending => return Ok(false),
            Poll::Died => return Err("Extension webview worker stopped".into()),
            Poll::Done(result) => result?,
        };
        panel.job = None;
        match answer {
            Answer::Html(html) => {
                doc.spec = Some(Arc::new(json!({"html":panel.html(html)})));
                self.open_spec();
            }
            Answer::Reply(seq, reply) => {
                let command = panel.reply(seq, reply);
                self.send(command);
            }
        }
        Ok(true)
    }
}

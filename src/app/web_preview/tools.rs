//! Developer tools are opened explicitly. Page events supply display data only.
//! Only the path from a Croft prompt can be the target of a snapshot.
use super::*;
use crate::jobs::{Job, Poll, Start};
use crate::output::{self, OutputLevel as Level};
use std::collections::VecDeque;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Instant;

const CONSOLE: &str = "Browser";

#[derive(Default)]
pub(super) struct Tools {
    console: VecDeque<(Level, String)>,
    streaming: bool,
    request: u64,
    capture: Option<(PathBuf, Instant)>,
    saving: Option<Job<String>>,
}

impl Tools {
    pub(super) fn log(&mut self, event: Value) {
        let level = match event["level"].as_str() {
            Some("error") => Level::Error,
            Some("warn" | "warning") => Level::Warn,
            Some("debug") => Level::Debug,
            _ => Level::Info,
        };
        let line: String = event["text"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(2048)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if self.streaming {
            output::push(CONSOLE, level, &line);
        }
        if self.console.len() == 256 {
            self.console.pop_front();
        }
        self.console.push_back((level, line));
    }

    pub(super) fn poll(&mut self, status: &mut String) -> bool {
        if self
            .capture
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(12))
        {
            self.capture = None;
            *status = "Timed out waiting for a browser snapshot".into();
            return true;
        }
        let Some(job) = self.saving.as_ref() else {
            return false;
        };
        *status = match job.poll() {
            Poll::Pending => return false,
            Poll::Done(msg) => msg,
            Poll::Died => "Snapshot writer stopped".into(),
        };
        self.saving = None;
        true
    }

    pub(super) fn captured(&mut self, request: u64, bytes: Option<Vec<u8>>, status: &mut String) {
        if self.request != request {
            return;
        }
        let Some((path, _)) = self.capture.take() else {
            return;
        };
        let Some(bytes) = bytes else {
            *status = "Snapshot unavailable or too large".into();
            return;
        };
        match Job::spawn("save-browser-snapshot", Start::Now, move || {
            let result = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut f| f.write_all(&bytes));
            match result {
                Ok(()) => format!("Saved browser snapshot to {}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    "Snapshot destination already exists".into()
                }
                Err(e) => format!("Cannot save snapshot: {e}"),
            }
        }) {
            Ok(job) => self.saving = Some(job),
            Err(e) => *status = format!("Cannot start snapshot writer: {e}"),
        }
    }
}

impl App {
    pub(in crate::app) fn inspect_browser(&mut self) {
        let Some(p) = self
            .web_previews
            .iter_mut()
            .find(|p| p.tab_id == self.editor.tab_id)
        else {
            self.status = "Focus a browser tab to inspect its page".into();
            return;
        };
        // The URL contains only the built-in script. It cannot be supplied
        // by a terminal, extension, address field or page.
        let script = url::form_urlencoded::byte_serialize(include_bytes!("inspector.js"))
            .collect::<String>()
            .replace('+', "%20");
        p.send(json!({"op":"navigate","url":format!("javascript:{script}")}));
        self.status = "F12 toggles Elements and Network where page scripts are allowed".into();
    }

    pub(in crate::app) fn show_browser_console(&mut self) {
        let id = self.editor.tab_id;
        if !self.web_previews.iter().any(|p| p.tab_id == id) {
            self.status = "Focus a browser tab to see its console".into();
            return;
        }
        output::clear(CONSOLE);
        for p in &mut self.web_previews {
            p.tools.streaming = p.tab_id == id;
            if p.tools.streaming {
                output::push(
                    CONSOLE,
                    Level::Info,
                    &format!("Browser · {}", p.location.origin().ascii_serialization()),
                );
                for (level, line) in &p.tools.console {
                    output::push(CONSOLE, *level, line);
                }
            }
        }
        self.output.sync();
        self.output.select_by_name(CONSOLE);
        self.set_bottom_panel_tab(BottomPanelTab::Output);
    }

    pub(in crate::app) fn prompt_browser_snapshot(&mut self) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        let tab_id = self.editor.tab_id;
        if !self
            .web_previews
            .iter()
            .any(|p| p.tab_id == tab_id && p.tx.is_some())
        {
            self.status = "Focus a live preview to take a snapshot".into();
            return;
        }
        self.open_input_prompt(
            InputPrompt::new(
                InputPurpose::BrowserSnapshot { tab_id },
                "Save browser snapshot to a new file",
                "page.png",
            )
            .with_value("page.png"),
        );
    }

    pub(in crate::app) fn save_browser_snapshot(&mut self, tab_id: u64, path: &str) {
        let path = self.workspace_root().join(path);
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            self.status = "Snapshot destination needs a .png extension".into();
            return;
        }
        let Some(p) = self
            .web_previews
            .iter_mut()
            .find(|p| p.tab_id == tab_id && p.tx.is_some())
        else {
            return;
        };
        if p.tools.capture.is_some() || p.tools.saving.is_some() {
            self.status = "A snapshot is already in progress".into();
            return;
        }
        p.tools.request += 1;
        p.tools.capture = Some((path, Instant::now()));
        p.send(json!({"op":"snapshot","request":p.tools.request,"width":1600}));
        self.status = "Taking browser snapshot…".into();
    }
}

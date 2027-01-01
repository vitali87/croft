//! Exercise the same pipe, browser and PNG decoder as a live split.
//! No server, workspace document or optional JavaScript bundle is opened.
use super::{App, BottomPanelTab, Transport, Update, documents, transport};
use crate::jobs::{Job, Poll, Start};
use crate::output::{self, OutputLevel as Level};
use anyhow::{Result, ensure};
use image::{ImageFormat, ImageReader};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const RED: [u8; 3] = [220, 48, 48];
const GREEN: [u8; 3] = [32, 196, 80];
const BLUE: [u8; 3] = [40, 86, 224];

/// The OUTPUT channel the report goes to.
#[cfg(not(test))]
fn channel() -> String {
    String::from("Preview Setup")
}

/// Every test has a channel of its own: they share one process, and a check
/// that starts clears its channel, so one test could wipe another's report.
#[cfg(test)]
fn channel() -> String {
    format!("Preview Setup {:?}", std::thread::current().id())
}

pub(in crate::app) type Check = Job<Report>;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Unavailable,
    WrongFrame,
    Failed,
    TimedOut,
    Skipped,
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Self::Passed => "Passed",
            Self::Unavailable => "Could not start TGK",
            Self::WrongFrame => "Received images, but the sample never appeared",
            Self::Failed => "Failed",
            Self::TimedOut => "Timed out waiting for the sample",
            Self::Skipped => "Skipped",
        }
    }
}

#[derive(Serialize)]
pub(in crate::app) struct Report {
    ok: bool,
    tgk: Option<String>,
    html: Outcome,
    chart: Outcome,
    bundles: BTreeMap<&'static str, bool>,
}

// A blank startup frame, a placeholder and the previous view are not evidence
// that this sample rendered. Sample inside each solid area and tolerate small
// differences from the display's color profile.
fn matches_sample(bytes: &[u8], colors: [[u8; 3]; 2]) -> bool {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(24 * 1024 * 1024);
    reader.limits(limits);
    let Ok(image) = reader.decode() else {
        return false;
    };
    let image = image.into_rgba8();
    let (w, h) = image.dimensions();
    w >= 4
        && h > 0
        && [w / 4, 3 * w / 4]
            .into_iter()
            .zip(colors)
            .all(|(x, color)| {
                let p = image.get_pixel(x, h / 2);
                p[3] >= 240 && (0..3).all(|i| p[i].abs_diff(color[i]) <= 40)
            })
}

struct Probe<'a> {
    stop: &'a AtomicBool,
    tx: Transport,
    rx: mpsc::Receiver<Update>,
    version: Option<String>,
    timeout: Duration,
}

impl Probe<'_> {
    fn send(&self, request: Value, spec: Option<Value>) -> bool {
        self.tx
            .requests
            .try_send((request, spec.map(Arc::new)))
            .is_ok()
    }

    fn sample(&mut self, spec: Value, colors: [[u8; 3]; 2]) -> Outcome {
        if self.stop.load(Ordering::Relaxed) {
            return Outcome::Failed;
        }
        let deadline = Instant::now() + self.timeout;
        let open = json!({"op":"open","view":"preview","cols":40,"rows":14,"activity":"focused"});
        if !self.send(open, Some(spec)) || !self.send(json!({"op":"credit","view":"preview"}), None)
        {
            // A fast launch failure can close the request channel before we send.
            return match self.rx.try_recv() {
                Ok(Update::Unavailable) => Outcome::Unavailable,
                _ => Outcome::Failed,
            };
        }
        let mut outcome = Outcome::TimedOut;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            // Shutdown can interrupt a silent renderer without waiting out both samples.
            if self.stop.load(Ordering::Relaxed) {
                return Outcome::Failed;
            }
            match self.rx.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(Update::Hello(version)) => self.version = Some(version),
                Ok(Update::Unavailable) => return Outcome::Unavailable,
                Ok(Update::Frame { id, png, .. }) => {
                    let ack =
                        json!({"op":"ack","view":"preview","frame":id,"shown":true,"credit":true});
                    if !self.send(ack, None) {
                        return Outcome::Failed;
                    }
                    if matches_sample(&png, colors) {
                        return Outcome::Passed;
                    }
                    outcome = Outcome::WrongFrame;
                }
                Ok(Update::Failed(_) | Update::Question(_))
                | Err(mpsc::RecvTimeoutError::Disconnected) => return Outcome::Failed,
                Err(mpsc::RecvTimeoutError::Timeout) | Ok(_) => {}
            }
        }
        outcome
    }

    fn check(mut self) -> Report {
        // The right half starts transparent. It turns green only if JS runs.
        let page = r##"<!doctype html><html><body>
            <div style="position:fixed;inset:0;background:#dc3030"></div>
            <div id="right" style="position:fixed;inset:0 0 0 50%"></div>
            <script>document.getElementById("right").style.backgroundColor="#20c450";</script>
            </body></html>"##;
        let html = self.sample(json!({"html":page}), [RED, GREEN]);
        let chart = if matches!(html, Outcome::Failed | Outcome::Unavailable) {
            Outcome::Skipped
        } else {
            self.sample(
                json!({"chart":{
                    "animation":false, "grid":{"left":0,"right":0,"top":0,"bottom":0},
                    "xAxis":{"type":"category","show":false,"data":["A","B"]},
                    "yAxis":{"type":"value","show":false,"min":0,"max":1},
                    "series":[{"type":"bar","barWidth":"90%","data":[
                        {"value":1,"itemStyle":{"color":"#20c450"}},
                        {"value":1,"itemStyle":{"color":"#2856e0"}}
                    ]}]
                }}),
                [GREEN, BLUE],
            )
        };
        Report {
            ok: html == Outcome::Passed && chart == Outcome::Passed,
            tgk: self.version,
            html,
            chart,
            bundles: documents::bundle_files(),
        }
    }
}

fn inspect(command: Command, timeout: u16, stop: &AtomicBool) -> Report {
    let (tx, rx) = transport::launch_with(command);
    let report = Probe {
        stop,
        tx,
        rx,
        version: None,
        timeout: Duration::from_secs(timeout.into()),
    }
    .check();
    // Both endpoints must drop before we wait for the session to exit.
    transport::join_teardowns();
    report
}

impl Report {
    fn lines(&self) -> Vec<(Level, String)> {
        let mut lines = Vec::new();
        if let Some(v) = &self.tgk {
            lines.push((Level::Info, format!("TGK {v}")));
        }
        for (name, status) in [("HTML and JavaScript", self.html), ("ECharts", self.chart)] {
            let level = if status == Outcome::Passed {
                Level::Info
            } else {
                Level::Error
            };
            lines.push((level, format!("{name:<21} {}", status.label())));
        }
        if !self.ok {
            let hint = "Check TGK 0.2.0 or newer and its Ladybird runtime. Set CROFT_TG to the tg executable.";
            lines.push((Level::Error, hint.into()));
        }
        for (present, label) in [
            (true, "Optional files found"),
            (false, "Missing or unusable"),
        ] {
            let names: Vec<_> = self
                .bundles
                .iter()
                .filter_map(|(&name, &ok)| (ok == present).then_some(name))
                .collect();
            if !names.is_empty() {
                lines.push((Level::Info, format!("{label:<21} {}", names.join(", "))));
            }
        }
        if self.bundles.values().any(|ok| !ok) {
            let hint = "For optional previews, set CROFT_PREVIEW_LIBS to the absolute node_modules directory.";
            lines.push((Level::Info, hint.into()));
        }
        lines
    }
}

pub(crate) fn run(json: bool, timeout: u16) -> Result<()> {
    let report = inspect(transport::renderer(), timeout, &AtomicBool::new(false));
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string(&report)?)?;
    } else {
        for (_, line) in report.lines() {
            writeln!(out, "{line}")?;
        }
    }
    ensure!(
        report.ok,
        "Preview renderer check failed. See the setup report."
    );
    Ok(())
}

impl App {
    pub(in crate::app) fn check_preview_setup(&mut self) {
        if self.preview_setup.is_none() {
            output::clear(&channel());
            output::push(
                &channel(),
                Level::Info,
                "Checking two built-in samples on this host…",
            );
            let command = transport::renderer();
            match Job::spawn_stoppable("Preview setup", Start::Now, move |stop| {
                inspect(command, 5, stop)
            }) {
                Ok(job) => self.preview_setup = Some(job),
                Err(_) => output::push(
                    &channel(),
                    Level::Error,
                    "Could not start the preview check",
                ),
            }
        }
        self.output.sync();
        self.output.select_by_name(&channel());
        self.set_bottom_panel_tab(BottomPanelTab::Output);
    }

    pub(super) fn poll_preview_setup(&mut self) -> bool {
        let Some(job) = &self.preview_setup else {
            return false;
        };
        match job.poll() {
            Poll::Pending => return false,
            Poll::Died => output::push(&channel(), Level::Error, "Preview check stopped"),
            Poll::Done(report) => {
                output::clear(&channel());
                if self.supports_web_preview() {
                    output::push(
                        &channel(),
                        Level::Info,
                        "This terminal supports split previews.",
                    );
                } else {
                    output::push(
                        &channel(),
                        Level::Warn,
                        "Split previews need Croft.app, Kitty graphics or iTerm2 images and a known cell size.",
                    );
                }
                for (level, line) in report.lines() {
                    output::push(&channel(), level, &line);
                }
            }
        }
        self.preview_setup = None;
        self.output.sync();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_doctor_preserves_a_launch_error_before_the_first_request() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = transport::launch_with(Command::new(dir.path().join("missing-tg")));
        // Force the supervisor to finish before the probe queues its first message.
        transport::join_teardowns();
        let report = Probe {
            stop: &AtomicBool::new(false),
            tx,
            rx,
            version: None,
            timeout: Duration::from_secs(1),
        }
        .check();
        assert!(matches!(report.html, Outcome::Unavailable));
        assert!(matches!(report.chart, Outcome::Skipped));
    }
}

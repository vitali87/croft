//! Accept chart data over the existing per-session view socket. The client
//! waits for the host's one-line reply before writing the first option.
use super::*;
use crate::view_ipc::{self, ViewReply};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Frame {
    spec: Arc<Value>,
    bytes: usize,
}

type Latest = Arc<Mutex<Option<Result<Frame>>>>;

pub(super) struct Plot {
    stream: UnixStream,
    latest: Latest,
    next: Instant,
    replay_bytes: usize,
}

impl Drop for Plot {
    fn drop(&mut self) {
        // A producer can sit idle indefinitely. Wake the cloned reader too.
        let _ = self.stream.shutdown(std::net::Shutdown::Read);
    }
}

impl Plot {
    fn attach(stream: &UnixStream) -> Result<Self> {
        let latest = Latest::default();
        let sink = latest.clone();
        let stream = stream.try_clone()?;
        // Replace the frame budget before accepting the request. A short pipe
        // can send its whole chart and exit as soon as we reply.
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let reader = stream.try_clone()?;
        std::thread::Builder::new()
            .name("croft-plot".into())
            .spawn(move || {
                if let Err(e) = read_options(reader, &sink) {
                    *sink.lock().unwrap() = Some(Err(e));
                    crate::idle_wait::notify();
                }
            })?;
        Ok(Self {
            stream,
            latest,
            next: Instant::now(),
            replay_bytes: 0,
        })
    }
}

fn read_options(reader: UnixStream, latest: &Latest) -> Result<()> {
    let mut input = BufReader::new(reader);
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        let bytes = input
            .by_ref()
            .take(view_ipc::MAX_CHART_BYTES as u64 + 2)
            .read_until(b'\n', &mut line)?;
        if bytes == 0 {
            anyhow::ensure!(!first, "Missing ECharts option");
            return Ok(());
        }
        anyhow::ensure!(
            line.pop() == Some(b'\n'),
            "Expected a complete ECharts option up to 8 MiB"
        );
        let option = view_ipc::chart_option(&line)?;
        if first {
            first = false;
            // After EOF macOS rejects setsockopt with EINVAL even when
            // complete options are still buffered. Let the next read
            // decide when the stream ends. Keep the first valid chart.
            let _ = input.get_ref().set_read_timeout(None);
        }
        let spec = Arc::new(json!({"chart":option}));
        // Coalesce fast producers even while hidden. Never put the chart's
        // entire history on the UI queue.
        let previous = latest.lock().unwrap().replace(Ok(Frame { spec, bytes }));
        if previous.is_none() {
            crate::idle_wait::notify();
        }
    }
}

impl App {
    pub(in crate::app) fn open_plot_stream(&mut self, stream: &UnixStream) -> ViewReply {
        let chart = match Plot::attach(stream) {
            Ok(plot) => plot,
            Err(e) => {
                return ViewReply::Err {
                    message: e.to_string(),
                };
            }
        };
        if !self.open_web_view(documents::Document::standalone(
            "Interactive plot".into(),
            None,
        )) {
            return ViewReply::Err {
                message: self.status.clone(),
            };
        }
        self.web_previews.last_mut().unwrap().plot = Some(chart);
        self.status = "Interactive plot · Hover for values · Scroll to zoom · F5 reset".into();
        ViewReply::Ok
    }
}

impl WebPreview {
    #[cfg(test)]
    pub(in crate::app) fn set_test_plot_deadline(&mut self, at: Instant) -> bool {
        let plot = self.plot.as_mut().unwrap();
        plot.next = at;
        plot.latest.lock().unwrap().is_some()
    }

    // The reader wakes Croft only for the transition from empty to full.
    // A coalesced frame therefore needs its own wakeup, even after EOF.
    pub(in crate::app) fn pending_plot_deadline(&self) -> Option<Instant> {
        let plot = self.plot.as_ref()?;
        (self.tx.is_some() && self.activity != "hidden" && plot.latest.lock().unwrap().is_some())
            .then_some(plot.next)
    }

    pub(super) fn poll_plot(&mut self, status: &mut String) -> bool {
        let (Some(plot), Source::Document(doc)) = (&mut self.plot, &mut self.source) else {
            return false;
        };
        let now = Instant::now();
        if self.tx.is_none() || now < plot.next {
            return false;
        }
        // The writer can still be serializing the previous frame. Retry
        // with a delay so that an overdue deadline cannot spin the UI.
        if doc.spec.as_ref().is_some_and(|v| Arc::strong_count(v) > 1) {
            plot.next = now + Duration::from_millis(16);
            return false;
        }
        let Some(update) = plot.latest.lock().unwrap().take() else {
            return false;
        };
        let frame = match update {
            Ok(frame) => frame,
            Err(e) => {
                *status = format!("Plot · {e}");
                self.plot = None;
                return true;
            }
        };
        plot.next = Instant::now() + Duration::from_millis(66);
        plot.replay_bytes += frame.bytes;
        // TGK replays all prior updates after a theme change or unfreeze.
        // Periodically replace the chart with its complete current window.
        let replace =
            self.area.is_empty() || doc.spec.is_none() || plot.replay_bytes > 16 * 1024 * 1024;
        doc.spec = Some(frame.spec.clone());
        if replace {
            plot.replay_bytes = 0;
            self.open_spec();
        } else {
            self.queue(json!({"op":"update"}), Some(frame.spec));
        }
        true
    }
}

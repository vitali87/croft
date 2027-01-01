//! TGK process and JSONL protocol. Backpressure may stall a worker, never the UI.
use super::*;
use base64::Engine as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

const MAX_PNG: usize = 2 * 1024 * 1024;
const MAX_LINE: u64 = 4 * 1024 * 1024;
pub(super) const UNAVAILABLE: &str =
    "Cannot start tg serve. Install TGK or set CROFT_TG to its executable";

thread_local! {
    // Each UI loop joins only its own workers, including tabs which closed
    // during the grace period. Tests may run independent loops concurrently.
    static SUPERVISORS: std::cell::RefCell<Vec<thread::JoinHandle<()>>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

pub(super) fn join_teardowns() {
    for worker in SUPERVISORS.take() {
        let _ = worker.join();
    }
}

pub(super) struct Transport {
    pub(super) requests: mpsc::SyncSender<(Value, Option<Arc<Value>>)>,
    // The supervisor observes disconnection even if the writer is blocked.
    _lifetime: mpsc::Sender<()>,
}

#[derive(Clone)]
struct Events(mpsc::SyncSender<Update>);

impl Events {
    fn send_to_ui(&self, update: Update) -> Result<(), ()> {
        self.0.send(update).map_err(|_| ())?;
        crate::idle_wait::notify();
        Ok(())
    }
}

// Resolve on the caller before a background job leaves the current thread.
pub(super) fn renderer() -> Command {
    let tg = std::env::var_os("CROFT_TG").unwrap_or_else(|| crate::proc::program("tg"));
    crate::proc::command_at("tg", tg)
}

pub(super) fn launch() -> (Transport, mpsc::Receiver<Update>) {
    launch_with(renderer())
}

pub(super) fn launch_with(command: Command) -> (Transport, mpsc::Receiver<Update>) {
    let (tx, requests) = mpsc::sync_channel(128);
    let (lifetime, cancelled) = mpsc::channel();
    let (updates, rx) = mpsc::sync_channel(16);
    let updates = Events(updates);
    let supervisor = thread::spawn(move || {
        if let Err(e) = serve(command, requests, cancelled, &updates) {
            let _ = updates.send_to_ui(Update::Failed(e.to_string()));
        }
    });
    SUPERVISORS.with_borrow_mut(|workers| {
        workers.retain(|h| !h.is_finished());
        workers.push(supervisor);
    });

    (
        Transport {
            requests: tx,
            _lifetime: lifetime,
        },
        rx,
    )
}

fn serve(
    mut command: Command,
    requests: mpsc::Receiver<(Value, Option<Arc<Value>>)>,
    cancelled: mpsc::Receiver<()>,
    updates: &Events,
) -> Result<()> {
    let cache = crate::marketplace::Scratch::new(std::env::temp_dir().join(format!(
        "croft-preview-{}",
        crate::paths::random_hex_nonce()
    )))?;
    command
        .arg("serve")
        .arg("--cache")
        .arg(cache.path())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = crate::proc::spawn_retrying_busy(&mut command) else {
        let _ = updates.send_to_ui(Update::Unavailable);
        return Ok(());
    };
    let output = child.stdout.take().unwrap();
    let mut input = child.stdin.take().unwrap();
    let events = updates.clone();
    let reader = thread::spawn(move || {
        if let Err(e) = read_events(output, &events) {
            let _ = events.send_to_ui(Update::Failed(e.to_string()));
        }
    });
    let failures = updates.clone();
    let writer = thread::spawn(move || {
        let result = (|| -> std::io::Result<()> {
            writeln!(
                input,
                "{}",
                json!({"op":"frames","as":"png","limit":MAX_PNG})
            )?;
            for (mut request, spec) in requests {
                if let Some(spec) = spec {
                    if request["op"] == "update" {
                        let mut option = Arc::unwrap_or_clone(spec)["chart"].take();
                        // Don't reset the user's current zoom as samples arrive.
                        if let Some(fields) = option.as_object_mut() {
                            fields.remove("dataZoom");
                        }
                        request["update"] = option;
                    } else {
                        request["spec"] = Arc::unwrap_or_clone(spec);
                    }
                }
                writeln!(input, "{request}")?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = failures.send_to_ui(Update::Failed(e.to_string()));
        }
    });
    // Wait for the view to close independently of both pipe threads. The
    // normal case drains the queue and closes stdin without a forced kill.
    let _ = cancelled.recv();
    // EOF asks TGK to shut down its browser hosts. Bound the grace period.
    for _ in 0..40 {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: the unreaped child leads its own process group. Kill its
        // browser helpers too, so inherited pipe handles can't block shutdown.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let _ = writer.join();
    Ok(())
}

fn read_events(output: impl Read, updates: &Events) -> Result<()> {
    let mut input = BufReader::new(output);
    let mut line = Vec::new();
    loop {
        line.clear();
        let len = input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)?;
        anyhow::ensure!(
            len > 0,
            "tg serve exited. Check TGK and its Ladybird runtime"
        );
        anyhow::ensure!(line.ends_with(b"\n"), "Oversized or incomplete TGK event");
        let event: Value = serde_json::from_slice(&line)?;
        match event["event"].as_str() {
            Some("hello") => {
                if let Some(v) = event["version"].as_str()
                    && v.len() <= 32
                    && !v.is_empty()
                    && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && updates.send_to_ui(Update::Hello(v.to_owned())).is_err()
                {
                    return Ok(());
                }
            }
            Some("layout") if matches!(event["kind"].as_str(), Some("image" | "svg")) => {
                let cells = |key: &str| u16::try_from(event[key].as_u64()?).ok();
                if let (Some(cols), Some(rows)) = (cells("cols"), cells("rows"))
                    && updates
                        .send_to_ui(Update::PictureLayout(cols, rows))
                        .is_err()
                {
                    return Ok(());
                }
            }
            Some("dialog" | "menu") => {
                if updates.send_to_ui(Update::Question(event)).is_err() {
                    return Ok(());
                }
            }
            Some("selection") => {
                let text = event["text"]
                    .as_str()
                    .filter(|text| text.len() <= 1024 * 1024)
                    .unwrap_or_default();
                if updates
                    .send_to_ui(Update::Selection(text.to_owned()))
                    .is_err()
                {
                    return Ok(());
                }
            }
            Some("console" | "notice") => {
                if updates.send_to_ui(Update::Console(event)).is_err() {
                    return Ok(());
                }
            }
            Some("snapshot") => {
                let Some(request) = event["request"].as_u64() else {
                    continue;
                };
                let png = event["png"]
                    .as_str()
                    .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
                    .filter(|bytes| {
                        bytes.len() <= MAX_PNG
                            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                            && crate::iterm2_inline::validate_terminal_inline_image(bytes).is_ok()
                    });
                if updates.send_to_ui(Update::Snapshot(request, png)).is_err() {
                    return Ok(());
                }
            }
            Some("page") => {
                if updates.send_to_ui(Update::Page(event)).is_err() {
                    return Ok(());
                }
            }
            Some("error") => {
                let message = event["message"].as_str().unwrap_or("TGK failed");
                let message = message
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(180)
                    .collect::<String>();
                if event["fatal"] != false {
                    anyhow::bail!("{message}");
                }
                if updates.send_to_ui(Update::Warning(message)).is_err() {
                    return Ok(());
                }
            }
            Some("frame") => {
                let id = event["frame"].as_u64().context("Missing frame id")?;
                let data = event["png"]
                    .as_str()
                    .context("TGK 0.2.0 or newer required for PNG frames")?;
                let png = base64::engine::general_purpose::STANDARD.decode(data)?;
                anyhow::ensure!(
                    png.len() <= MAX_PNG && png.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "Invalid TGK PNG"
                );
                let size = crate::iterm2_inline::validate_terminal_inline_image(&png)?;
                if updates.send_to_ui(Update::Frame { id, png, size }).is_err() {
                    return Ok(());
                }
            }
            // A page cannot write to the host clipboard. Selection text is copied only by a user shortcut.
            _ => {}
        }
    }
}

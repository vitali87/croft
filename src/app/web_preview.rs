//! Dev-server preview. Croft owns the terminal, the tab and the input.
//! One optional `tg serve` process owns the page. Both pipes run off the UI thread.
use super::*;
use crate::idle_wait::SendToUi as _;
use crate::widgets::ports::{PortEntry, PortOrigin};
use base64::Engine as _;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

const MAX_PNG: usize = 2 * 1024 * 1024;
const MAX_LINE: u64 = 4 * 1024 * 1024;

/// A listener in a Croft shell's process tree. Read this in the socket poll
/// worker. Banners alone must never retarget an already trusted preview.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Server {
    pub(super) shell: i32,
    pub(super) pid: i32,
    pub(super) command: u64,
    pub(super) port: u16,
}

impl Server {
    pub(super) fn observe(shell: i32, hit: &crate::port_detect::PortHit) -> Option<Self> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let pid = hit.listener_pid?;
        // Two python or node processes in one terminal can serve completely
        // different projects. Compare both cwd and argv without retaining
        // command lines, which can contain credentials.
        let mut key = DefaultHasher::new();
        crate::proc::info::cwd_of_pid(pid.try_into().ok()?)?.hash(&mut key);
        crate::proc::info::process_cmdline(pid)?.hash(&mut key);
        Some(Self {
            shell,
            pid,
            command: key.finish(),
            port: hit.port,
        })
    }
}

enum Update {
    Frame {
        id: u64,
        png: Vec<u8>,
        size: (u32, u32),
        origin: Option<String>,
    },
    Failed(String),
}

pub(super) struct WebPreview {
    pub(super) tab_id: u64,
    url: url::Url,
    server: Option<Server>,
    area: Rect,
    activity: &'static str,
    overloaded: bool,
    dragging: bool,
    tx: Option<Transport>,
    rx: mpsc::Receiver<Update>,
}

struct Transport {
    requests: mpsc::SyncSender<Value>,
    // The supervisor observes disconnection even if the writer is blocked.
    _lifetime: mpsc::Sender<()>,
}

fn session_url(entry: &PortEntry, origin: &PortOrigin) -> Option<url::Url> {
    if &entry.origin != origin {
        return None;
    }
    // Croft and TGK run on the same machine as the terminal. A tunnel's
    // local port belongs to the client and could be unrelated on this host.
    let address = entry.url.clone().unwrap_or_else(|| {
        let host = if entry.remote_ipv6 {
            "[::1]"
        } else {
            "127.0.0.1"
        };
        format!("http://{host}:{}/", entry.port)
    });
    let mut url = url::Url::parse(&address).ok()?;
    let target = crate::port_detect::loopback_url_target(url.as_str())?;
    if target.port != entry.port || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    // A server's bind address is not necessarily an address we can browse.
    match url.host()? {
        url::Host::Ipv4(ip) if ip.is_unspecified() => url.set_host(Some("127.0.0.1")).ok()?,
        url::Host::Ipv6(ip) if ip.is_unspecified() => url.set_host(Some("[::1]")).ok()?,
        _ => {}
    }
    Some(url)
}

impl App {
    pub(super) fn preview_selected_port(&mut self) {
        let origin = self.port_origin();
        self.preview_port(self.ports.selected().and_then(|e| session_url(e, &origin)));
    }

    pub(super) fn preview_announced_port(&mut self, port: u16) {
        let origin = self.port_origin();
        self.preview_port(
            self.ports
                .announced_entry(port, &origin)
                .and_then(|e| session_url(e, &origin)),
        );
    }

    fn preview_port(&mut self, url: Option<url::Url>) {
        let Some(url) = url else {
            self.status = "Preview needs an HTTP or HTTPS loopback port on this host".into();
            return;
        };
        if self.cell_pixel.is_none()
            || !matches!(
                self.inline_protocol,
                crate::iterm2_inline::InlineImageProtocol::Kitty
                    | crate::iterm2_inline::InlineImageProtocol::ITerm2
            )
        {
            self.status = "Web preview needs Croft.app, Kitty graphics or iTerm2 images".into();
            return;
        }
        // Reuse the live tab, even when the user has since switched tabs.
        let existing = self.web_preview.as_ref().and_then(|p| {
            (0..self.editor_layout.leaf_count()).find_map(|idx| {
                let group = if idx == self.editor_layout.active_dfs_index() {
                    &self.editor
                } else {
                    self.editor_layout.group_ref_at_dfs(idx)?
                };
                let at = group.iter_tabs().position(|e| e.tab_id == p.tab_id)?;
                Some((idx, at))
            })
        });
        if let Some((idx, at)) = existing {
            if idx != self.editor_layout.active_dfs_index() {
                let current = std::mem::take(&mut self.editor);
                self.editor = self.editor_layout.refocus_to_dfs(current, idx);
            }
            self.editor.select(at);
        } else {
            let mut tab = Editor::new();
            tab.scratch = true;
            tab.path = Some(PathBuf::from("Web Preview"));
            tab.lines.push(String::new());
            if self.editor_layout.is_split() {
                self.focus_editor_group(false);
            } else {
                let source = std::mem::take(&mut self.editor);
                self.editor_layout
                    .split_active(source, editor_layout::SplitDir::Horizontal, true);
            }
            self.editor.push_editor(tab);
        }
        self.focus_pane(Pane::Editor);
        self.web_preview = Some(WebPreview::start(&mut self.editor, url, None));
        self.port_poll_cadence.request();
        self.status = "Web preview · F5 reload · Esc return to code".into();
    }

    /// Called only on complete listener snapshots. Follow a replacement
    /// process, never a second web server or another pane's announcement.
    pub(super) fn follow_preview_restart(&mut self, poll: &PortPoll) -> bool {
        let Some(p) = &mut self.web_preview else {
            return false;
        };
        let Some(live) = &poll.listening else {
            return false;
        };
        let Some(port) = p.url.port_or_known_default() else {
            return false;
        };
        if p.url.query().is_some() || p.url.fragment().is_some() {
            return false;
        }
        let Some(old) = p.server else {
            let mut here = poll
                .preview_servers
                .iter()
                .filter(|s| s.port == port && live.contains(&port));
            if let (Some(server), None) = (here.next(), here.next()) {
                p.server = Some(*server);
            }
            return false;
        };
        let mut matches = poll
            .preview_servers
            .iter()
            .filter(|s| s.shell == old.shell && s.command == old.command && live.contains(&s.port));
        let (Some(&new), None) = (matches.next(), matches.next()) else {
            return false;
        };
        if new.pid == old.pid
            || (new.port != port
                && (live.contains(&port)
                    || self
                        .port_poll_previous
                        .as_ref()
                        .and_then(|p| p.listening.as_ref())
                        .is_some_and(|last| last.contains(&new.port))))
        {
            return false;
        }
        let mut url = p.url.clone();
        if url.set_port(Some(new.port)).is_err() {
            return false;
        }
        let Some(tab) = self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| &mut g.editors)
            .find(|e| e.tab_id == p.tab_id && e.scratch && e.image.is_some())
        else {
            return false;
        };
        *p = WebPreview::start(tab, url, Some(new));
        true
    }

    pub(super) fn web_preview_focused(&self) -> bool {
        self.focus == Pane::Editor
            && self
                .web_preview
                .as_ref()
                .is_some_and(|p| p.tab_id == self.editor.tab_id)
    }

    pub(super) fn poll_web_preview(&mut self) -> bool {
        let Some(p) = self.web_preview.as_mut() else {
            return false;
        };
        let activity = if self.focus == Pane::Editor && self.editor.tab_id == p.tab_id {
            "focused"
        } else if self.editor.tab_id == p.tab_id
            || (self.editor_layout.leaf_count() == 2
                && self
                    .editor_layout
                    .inactive_groups()
                    .any(|g| g.tab_id == p.tab_id))
        {
            "visible"
        } else {
            "hidden"
        };
        let Some(tab) = self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| &mut g.editors)
            .find(|e| e.tab_id == p.tab_id && e.scratch && e.image.is_some())
        else {
            // Dropping the sender closes the child's stdin and reaps it off-thread.
            self.web_preview = None;
            return false;
        };
        if p.tx.is_none() {
            return false;
        }
        if p.activity != activity {
            p.activity = activity;
            if !p.area.is_empty() {
                p.send(json!({"op":"activity", "activity":activity}));
            }
        }
        let next = if p.overloaded {
            Ok(Update::Failed(
                "TGK is not keeping up. Reopen from Ports".into(),
            ))
        } else {
            p.rx.try_recv()
        };
        let error = match next {
            Ok(Update::Frame {
                id,
                png,
                size,
                origin,
            }) => {
                let origin = origin.unwrap_or_else(|| p.url.origin().ascii_serialization());
                tab.show_live_frame(format!("{origin}  ·  F5 reload  ·  Esc back"), png, size);
                // One credit per consumed frame bounds the backlog even when the
                // host terminal is slower than the page's animation.
                p.send(json!({"op":"ack","frame":id,"shown":activity != "hidden","credit":true}));
                return true;
            }
            Ok(Update::Failed(e)) => e,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => "TGK stopped".into(),
        };
        p.tx = None;
        self.status = format!("Web preview: {error}");
        tab.show_live_frame(format!("F5 retry · {}", self.status), Vec::new(), (0, 0));
        true
    }

    pub(super) fn web_preview_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc {
            self.focus_editor_group(true);
            return;
        }
        let Some(p) = self.web_preview.as_mut() else {
            return;
        };
        if key.modifiers.contains(KeyModifiers::SUPER) {
            return;
        }
        let name = match key.code {
            KeyCode::F(5) if p.tx.is_none() => {
                *p = WebPreview::start(&mut self.editor, p.url.clone(), p.server);
                return;
            }
            KeyCode::F(5) => return p.send(json!({"op":"reload"})),
            KeyCode::Char(c) => &c.to_string(),
            KeyCode::Tab | KeyCode::BackTab => "tab",
            KeyCode::Enter => "return",
            KeyCode::Backspace => "backspace",
            KeyCode::Delete => "delete",
            KeyCode::Left => "left",
            KeyCode::Right => "right",
            KeyCode::Up => "up",
            KeyCode::Down => "down",
            KeyCode::Home => "home",
            KeyCode::End => "end",
            KeyCode::PageUp => "pageup",
            KeyCode::PageDown => "pagedown",
            _ => return,
        };
        p.send(json!({
            "op":"key", "key":name,
            "shift":key.modifiers.contains(KeyModifiers::SHIFT) || key.code == KeyCode::BackTab,
            "alt":key.modifiers.contains(KeyModifiers::ALT),
            "ctrl":key.modifiers.contains(KeyModifiers::CONTROL)
        }));
    }

    pub(super) fn web_preview_paste(&mut self, text: &str) {
        if let Some(p) = &mut self.web_preview {
            p.send(json!({"op":"text","text":text}));
        }
    }

    pub(super) fn web_preview_mouse(&mut self, m: MouseEvent) -> bool {
        let Some(p) = self.web_preview.as_ref() else {
            return false;
        };
        let area = p.area;
        let from_page = matches!(
            m.kind,
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        );
        if area.is_empty()
            || (from_page && !p.dragging)
            || (!from_page && !rect_contains(area, m.column, m.row))
            || !(0..2).any(|side| {
                self.group_on_side(side)
                    .is_some_and(|g| g.tab_id == p.tab_id)
                    && self.editor_image_payload(side).is_some()
            })
        {
            return false;
        }
        // TGK takes fractional cells relative to the image, not screen pixels.
        let x = f64::from(m.column.saturating_sub(area.x).min(area.width - 1)) + 0.5;
        let y = f64::from(m.row.saturating_sub(area.y).min(area.height - 1)) + 0.5;
        let kind = match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.focus_pane(Pane::Editor);
                "press"
            }
            MouseEventKind::Up(MouseButton::Left) => "release",
            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => "move",
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => "wheel",
            _ => return false,
        };
        if let Some(p) = &mut self.web_preview {
            if matches!(kind, "press" | "release") {
                p.dragging = kind == "press";
            }
            if kind == "wheel" {
                let dy = if m.kind == MouseEventKind::ScrollUp {
                    -3
                } else {
                    3
                };
                p.send(json!({"op":"wheel", "x":x, "y":y, "dy":dy}));
            } else {
                p.send(json!({"op":"pointer","kind":kind,"button":"left","x":x,"y":y}));
            }
        }
        true
    }
}

impl WebPreview {
    fn start(tab: &mut Editor, url: url::Url, server: Option<Server>) -> Self {
        tab.show_live_frame(
            format!("Opening {}…", url.origin().ascii_serialization()),
            Vec::new(),
            (0, 0),
        );
        let (tx, requests) = mpsc::sync_channel(128);
        let (lifetime, cancelled) = mpsc::channel();
        let (updates, rx) = mpsc::channel();
        let tg = std::env::var_os("CROFT_TG").unwrap_or_else(|| crate::proc::program("tg"));
        // Resolve on the caller so tests can use a thread-local stand-in.
        let command = crate::proc::command_at("tg", tg);
        thread::spawn(move || {
            if let Err(e) = serve(command, requests, cancelled, &updates) {
                let _ = updates.send_to_ui(Update::Failed(e.to_string()));
            }
        });
        Self {
            tab_id: tab.tab_id,
            url,
            server,
            area: Rect::default(),
            activity: "focused",
            overloaded: false,
            dragging: false,
            tx: Some(Transport {
                requests: tx,
                _lifetime: lifetime,
            }),
            rx,
        }
    }

    fn send(&mut self, mut request: Value) {
        request["view"] = json!("preview");
        if let Some(tx) = &self.tx
            && let Err(mpsc::TrySendError::Full(request)) = tx.requests.try_send(request)
            && request["kind"] != "move"
        {
            // A wedged child must never block input or grow an unbounded queue.
            self.overloaded = true;
        }
    }

    /// Wait for the first actual layout so the page opens at the split's size.
    pub(super) fn place(&mut self, area: Rect) {
        let old = std::mem::replace(&mut self.area, area);
        let (cols, rows) = (area.width, area.height);
        if old.is_empty() {
            self.send(json!({"op":"open", "spec":{"url":self.url}, "cols":cols, "rows":rows, "activity":self.activity}));
            self.send(json!({"op":"credit"}));
        } else if old.width != cols || old.height != rows {
            self.send(json!({"op":"resize", "cols":cols, "rows":rows}));
        }
    }
}

fn serve(
    mut command: Command,
    requests: mpsc::Receiver<Value>,
    cancelled: mpsc::Receiver<()>,
    updates: &mpsc::Sender<Update>,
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
    let mut child = crate::proc::spawn_retrying_busy(&mut command)
        .context("Cannot start tg serve. Install TGK or set CROFT_TG to its executable")?;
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
            for request in requests {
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

fn read_events(output: impl Read, updates: &mpsc::Sender<Update>) -> Result<()> {
    let mut input = BufReader::new(output);
    let mut line = Vec::new();
    let mut origin = None;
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
            Some("page") => {
                // Reflect navigation in the header without displaying query strings.
                if let Some(address) = event["url"].as_str() {
                    origin = Some(
                        url::Url::parse(address)
                            .map(|u| u.origin().ascii_serialization())
                            .unwrap_or_else(|_| "Web Preview".into()),
                    );
                }
            }
            Some("error") => {
                let message = event["message"].as_str().unwrap_or("TGK failed");
                anyhow::bail!(
                    "{}",
                    message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(180)
                        .collect::<String>()
                );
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
                if updates
                    .send_to_ui(Update::Frame {
                        id,
                        png,
                        size,
                        origin: origin.clone(),
                    })
                    .is_err()
                {
                    return Ok(());
                }
            }
            // Page content, console and clipboard events carry no authority in Croft.
            _ => {}
        }
    }
}

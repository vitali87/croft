//! Dev-server preview. Croft owns the terminal, the tab and the input.
//! Each view owns a lazily started renderer. Both pipes run off the UI thread.
mod artifacts;
pub(super) mod check;
mod dialogs;
pub(super) mod doctor;
mod documents;
mod messages;
mod panel;
mod plot;
mod storybook;
mod tools;
mod transport;
use super::*;
use crate::widgets::ports::{PortEntry, PortOrigin};
pub(super) use artifacts::Visualizations;
use serde_json::{Value, json};
use std::sync::{Arc, mpsc};
use transport::Transport;

pub(super) type StoryIndex = crate::jobs::Job<Result<Vec<crate::widgets::list_picker::ListRow>>>;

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

#[derive(Clone)]
enum Source {
    Port {
        url: url::Url,
        server: Option<Server>,
        reuse: bool,
        story: bool,
    },
    Browser(url::Url),
    Document(Box<documents::Document>),
}

impl Source {
    fn address(&self) -> Option<&url::Url> {
        match self {
            Self::Port { url, .. } | Self::Browser(url) => Some(url),
            Self::Document(_) => None,
        }
    }

    fn spec(&self) -> Option<Arc<Value>> {
        match self {
            Self::Document(doc) => doc.spec.clone(),
            _ => Some(Arc::new(json!({"url":self.address()}))),
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Port { url, .. } => format!(
                "Preview {}",
                url.port_or_known_default().unwrap_or_default()
            ),
            Self::Document(doc) => doc.title.clone(),
            Self::Browser(url) => format!("Browser · {}", url.host_str().unwrap_or_default()),
        }
    }

    fn reuse(&self) -> bool {
        matches!(self, Self::Port { reuse: true, .. })
    }
}

fn web_address(address: &str) -> Option<url::Url> {
    if address.len() > 8192 || address.chars().any(char::is_control) {
        return None;
    }
    let url = url::Url::parse(address).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

/// A page may navigate somewhere the address field would reject. Never
/// attribute its prompts to the previous site or display embedded credentials.
fn reported_address(value: &Value) -> Option<url::Url> {
    let raw = value.as_str()?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let mut url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    url.set_password(None).ok()?;
    url.set_username("").ok()?;
    if url.as_str().len() > 8192 {
        url.set_path("/");
        url.set_query(None);
        url.set_fragment(None);
    }
    Some(url)
}

enum Update {
    Hello(String),
    Unavailable,
    Frame {
        id: u64,
        png: Vec<u8>,
        size: (u32, u32),
    },
    PictureLayout(u16, u16),
    Page(Value),
    Question(Value),
    Selection(String),
    Console(Value),
    Warning(String),
    Snapshot(u64, Option<Vec<u8>>),
    Failed(String),
}

pub(super) struct WebPreview {
    pub(super) tab_id: u64,
    source: Source,
    location: Option<url::Url>,
    render: documents::Render,
    plot: Option<plot::Plot>,
    panel: Option<panel::Panel>,
    loading: bool,
    zoom: u16,
    back: Option<bool>,
    forward: Option<bool>,
    area: Rect,
    picture: Option<(u16, u16)>,
    activity: &'static str,
    overloaded: bool,
    dragging: bool,
    question: Option<u64>,
    pending_question: Option<Value>,
    selection: String,
    tools: tools::Tools,
    tx: Option<Transport>,
    rx: mpsc::Receiver<Update>,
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

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Address,
    History(i8),
    Refresh,
    Stop,
    Zoom(i16),
}

fn shortcut(key: KeyEvent) -> Option<Action> {
    let plain = key.modifiers.is_empty();
    let command = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::META)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::F(6) if plain => Some(Action::Address),
        KeyCode::Char('l' | 'L') if command => Some(Action::Address),
        KeyCode::F(5) if plain => Some(Action::Refresh),
        KeyCode::Char('r' | 'R') if command => Some(Action::Refresh),
        KeyCode::Char('.') if command => Some(Action::Stop),
        KeyCode::Left if key.modifiers == KeyModifiers::ALT => Some(Action::History(-1)),
        KeyCode::Right if key.modifiers == KeyModifiers::ALT => Some(Action::History(1)),
        KeyCode::Char('=' | '+') if command => Some(Action::Zoom(10)),
        KeyCode::Char('-') if command => Some(Action::Zoom(-10)),
        KeyCode::Char('0') if command => Some(Action::Zoom(0)),
        _ => None,
    }
}

pub(super) fn is_browser_shortcut(key: KeyEvent) -> bool {
    shortcut(key).is_some() || (key.code == KeyCode::F(12) && key.modifiers.is_empty())
}

impl App {
    pub(super) fn shutdown_web_previews(&mut self) {
        self.web_previews.clear();
        // Setup owns its supervisor on the worker thread. Its result is
        // sent only after that thread has reaped the renderer and cache.
        if let Some(check) = self.preview_setup.take() {
            check.request_stop();
            let _ = check.wait();
        }
        transport::join_teardowns();
    }

    pub(super) fn preview_selected_port(&mut self) {
        self.open_selected_port_preview(true);
    }

    pub(super) fn open_selected_port_preview(&mut self, reuse: bool) {
        let origin = self.port_origin();
        self.preview_port(
            self.ports.selected().and_then(|e| session_url(e, &origin)),
            reuse,
        );
    }

    pub(super) fn preview_announced_port(&mut self, port: u16) {
        let origin = self.port_origin();
        self.preview_port(
            self.ports
                .announced_entry(port, &origin)
                .and_then(|e| session_url(e, &origin)),
            true,
        );
    }

    fn preview_port(&mut self, url: Option<url::Url>, reuse: bool) {
        let Some(url) = url else {
            self.status = "Preview needs an HTTP or HTTPS loopback port on this host".into();
            return;
        };
        self.open_web_view(Source::Port {
            url,
            server: None,
            reuse,
            story: false,
        });
        self.port_poll_cadence.request();
    }

    pub(super) fn browser_address(&mut self, tab_id: Option<u64>) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        let current = tab_id
            .and_then(|id| self.web_previews.iter().find(|p| p.tab_id == id))
            .and_then(|p| p.location.as_ref().map(|url| url.as_str()))
            .unwrap_or("");
        let title = if self.session.is_remote {
            "Open address on SSH host"
        } else {
            "Open address"
        };
        self.open_input_prompt(
            InputPrompt::new(
                InputPurpose::BrowserAddress { tab_id },
                title,
                "https://example.org",
            )
            .with_value(current)
            .with_hint("Enter opens a trusted HTTP or HTTPS page · Esc cancels"),
        );
    }

    pub(super) fn navigate_browser(&mut self, tab_id: Option<u64>, address: &str) {
        let Some(url) = web_address(address) else {
            self.status = "Enter an HTTP or HTTPS address without credentials".into();
            return;
        };
        let Some(id) = tab_id else {
            self.open_web_view(Source::Browser(url));
            return;
        };
        let Some(p) = self.web_previews.iter_mut().find(|p| p.tab_id == id) else {
            return;
        };
        let document = matches!(p.source, Source::Document(_));
        if p.panel.is_some() && self.editor.tab_id != id {
            self.status = "Focus the webview to change its address".into();
            return;
        }
        p.source = Source::Browser(url.clone());
        p.location = Some(url);
        if (document || p.tx.is_none()) && self.editor.tab_id == id {
            self.editor.path = Some(p.source.title().into());
            *p = WebPreview::start(&mut self.editor, p.source.clone());
        } else {
            p.send(json!({"op":"navigate","url":p.location}));
        }
    }

    fn web_tab_position(&self, matches: impl Fn(&Editor) -> bool) -> Option<(usize, usize)> {
        (0..self.editor_layout.leaf_count()).find_map(|idx| {
            let group = if idx == self.editor_layout.active_dfs_index() {
                &self.editor
            } else {
                self.editor_layout.group_ref_at_dfs(idx)?
            };
            let at = group.iter_tabs().position(&matches)?;
            Some((idx, at))
        })
    }

    fn select_web_tab(&mut self, idx: usize, at: usize) {
        if idx != self.editor_layout.active_dfs_index() {
            let current = std::mem::take(&mut self.editor);
            self.editor = self.editor_layout.refocus_to_dfs(current, idx);
        }
        self.editor.select(at);
    }

    fn supports_web_preview(&self) -> bool {
        self.cell_pixel.is_some()
            && matches!(
                self.inline_protocol,
                crate::iterm2_inline::InlineImageProtocol::Kitty
                    | crate::iterm2_inline::InlineImageProtocol::ITerm2
            )
    }

    fn open_web_view(&mut self, source: Source) -> bool {
        if !self.supports_web_preview() {
            self.status = "Web preview needs Croft.app, Kitty graphics or iTerm2 images".into();
            return false;
        }
        // Reuse the live tab, even when the user has since switched tabs.
        let existing = self
            .web_previews
            .iter()
            .find(|p| source.reuse() && p.source.reuse())
            .and_then(|p| self.web_tab_position(|e| e.tab_id == p.tab_id));
        if let Some((idx, at)) = existing {
            self.select_web_tab(idx, at);
        } else {
            let mut tab = Editor::new();
            tab.scratch = true;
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
        let id = self.editor.tab_id;
        self.web_previews.retain(|p| p.tab_id != id);
        self.editor.path = Some(PathBuf::from(source.title()));
        self.focus_pane(Pane::Editor);
        self.web_previews
            .push(WebPreview::start(&mut self.editor, source));
        self.status = "Web preview · F6 address · F5 reload · Esc return to code".into();
        true
    }

    /// Called only on complete listener snapshots. Follow a replacement
    /// process, never a second web server or another pane's announcement.
    pub(super) fn follow_preview_restart(&mut self, poll: &PortPoll) -> bool {
        let mut changed = false;
        for p in &mut self.web_previews {
            if let Some(source) = p.replacement(poll, self.port_poll_previous.as_ref())
                && let Some(tab) = self
                    .editor_layout
                    .all_groups_mut(&mut self.editor)
                    .flat_map(|g| &mut g.editors)
                    .find(|e| e.tab_id == p.tab_id && e.scratch && e.image.is_some())
            {
                tab.path = Some(PathBuf::from(source.title()));
                *p = WebPreview::start(tab, source);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn web_preview_focused(&self) -> bool {
        self.focus == Pane::Editor
            && self
                .web_previews
                .iter()
                .any(|p| p.tab_id == self.editor.tab_id)
    }

    pub(super) fn poll_web_preview(&mut self) -> bool {
        let mut changed = self.poll_storybook();
        changed |= self.poll_preview_setup();
        if self.web_previews.is_empty() {
            return changed;
        }
        changed |= self.poll_documents();
        let visible = [
            self.group_on_side(0).map(|g| g.tab_id),
            self.group_on_side(1).map(|g| g.tab_id),
        ];
        let focused = (self.focus == Pane::Editor).then_some(self.editor.tab_id);
        let mut questions = Vec::new();
        self.web_previews.retain_mut(|p| {
            let Some(tab) = self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .flat_map(|g| &mut g.editors)
                .find(|e| e.tab_id == p.tab_id && e.scratch && e.image.is_some())
            else {
                return false;
            };
            let activity = if focused == Some(p.tab_id) {
                "focused"
            } else if visible.contains(&Some(p.tab_id)) {
                "visible"
            } else {
                "hidden"
            };
            if activity != "hidden" {
                changed |= p.poll_plot(&mut self.status);
            }
            changed |= p.tools.poll(&mut self.status);
            changed |= p.poll(tab, activity, &mut self.status);
            match p.poll_panel() {
                Ok(update) => changed |= update,
                Err(why) => {
                    if p.tx.is_some() {
                        self.status = format!("Webview: {why}");
                    }
                    tab.show_live_frame(self.status.clone(), Vec::new(), (0, 0));
                    changed = true;
                    return false;
                }
            }
            if let Some(question) = p.pending_question.take() {
                questions.push((p.tab_id, question));
            }
            true
        });
        for (tab, question) in questions {
            self.offer_page_question(tab, question);
        }
        changed
    }

    pub(super) fn web_preview_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::F(12) && key.modifiers.is_empty() {
            self.inspect_browser();
            return;
        }
        if key.code == KeyCode::Esc {
            self.focus_editor_group(true);
            return;
        }
        let Some(p) = self
            .web_previews
            .iter_mut()
            .find(|p| p.tab_id == self.editor.tab_id)
        else {
            return;
        };
        if key_input::is_editor_copy_key(key) {
            let text = p.selection.clone();
            if !text.is_empty() {
                self.deliver_copied_text(&text);
            }
            return;
        }
        if key_input::is_clipboard_paste_key(key) {
            if let Some(text) = self.clipboard_text() {
                self.web_preview_paste(&text);
            }
            return;
        }
        if let Some(action) = shortcut(key) {
            if action == Action::Address {
                self.browser_address(Some(self.editor.tab_id));
            } else {
                p.act(action, &mut self.editor);
            }
            return;
        }
        if key.modifiers.contains(KeyModifiers::SUPER) {
            return;
        }
        let name = match key.code {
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
        if text.len() > 1024 * 1024 {
            self.status = "Browser paste is limited to 1 MiB".into();
            return;
        }
        if let Some(p) = self
            .web_previews
            .iter_mut()
            .find(|p| p.tab_id == self.editor.tab_id)
        {
            p.send(json!({"op":"text","text":text}));
        }
    }

    pub(super) fn end_web_preview_press(&mut self, m: MouseEvent) -> bool {
        let Some(p) = self.web_previews.iter_mut().find(|p| p.dragging) else {
            return false;
        };
        p.dragging = false;
        let (x, y) = p.page_coords(m);
        p.send(json!({"op":"pointer","kind":"release","button":"left","x":x,"y":y}));
        true
    }

    pub(super) fn web_preview_mouse(&mut self, m: MouseEvent) -> bool {
        let Some(p) = self.web_previews.iter().find(|p| {
            let area = p.area;
            (0..2).any(|s| self.group_on_side(s).is_some_and(|g| g.tab_id == p.tab_id))
                && (p.dragging
                    || (m.column >= area.x
                        && m.column < area.right()
                        && m.row >= area.y.saturating_sub(1)
                        && m.row < area.bottom()))
        }) else {
            return false;
        };
        let area = p.area;
        let id = p.tab_id;
        if !area.is_empty()
            && m.row + 1 == area.y
            && matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
        {
            let action = match m.column.saturating_sub(area.x) {
                0..=3 => Action::History(-1),
                4..=6 => Action::History(1),
                7..=9 if p.loading => Action::Stop,
                7..=9 => Action::Refresh,
                _ => Action::Address,
            };
            self.focus_pane(Pane::Editor);
            if action == Action::Address {
                self.browser_address(Some(id));
            } else if let Some(p) = self.web_previews.iter_mut().find(|p| p.tab_id == id) {
                p.act(action, &mut self.editor);
            }
            return true;
        }
        let area = p.surface();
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
        let (x, y) = p.page_coords(m);
        let kind = match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.focus_pane(Pane::Editor);
                "press"
            }
            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => "move",
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => "wheel",
            _ => return false,
        };
        if let Some(p) = self.web_previews.iter_mut().find(|p| p.tab_id == id) {
            if kind == "press" {
                p.dragging = true;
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
    // TGK takes fractional cells relative to the image, even if the tab
    // was hidden or resized while holding the button.
    fn page_coords(&self, m: MouseEvent) -> (f64, f64) {
        let cell = |at: u16, start, extent: u16| {
            f64::from(at.saturating_sub(start).min(extent.saturating_sub(1))) + 0.5
        };
        let area = self.surface();
        (
            cell(m.column, area.x, area.width),
            cell(m.row, area.y, area.height),
        )
    }

    fn replacement(&mut self, poll: &PortPoll, previous: Option<&PortPoll>) -> Option<Source> {
        let Source::Port {
            url,
            server,
            reuse,
            story,
        } = &mut self.source
        else {
            return None;
        };
        let live = poll.listening.as_ref()?;
        let port = url.port_or_known_default()?;
        if self.location.as_ref()?.origin() != url.origin()
            || (!*story && url.query().is_some())
            || url.fragment().is_some()
        {
            return None;
        }
        let Some(old) = *server else {
            let mut here = poll
                .preview_servers
                .iter()
                .filter(|s| s.port == port && live.contains(&port));
            if let (Some(entry), None) = (here.next(), here.next()) {
                *server = Some(*entry);
            }
            return None;
        };
        let mut matches = poll
            .preview_servers
            .iter()
            .filter(|s| s.shell == old.shell && s.command == old.command && live.contains(&s.port));
        let (Some(&new), None) = (matches.next(), matches.next()) else {
            return None;
        };
        if new.pid == old.pid
            || (new.port != port
                && (live.contains(&port)
                    || previous
                        .and_then(|p| p.listening.as_ref())
                        .is_some_and(|last| last.contains(&new.port))))
        {
            return None;
        }
        let mut url = url.clone();
        url.set_port(Some(new.port)).ok()?;
        Some(Source::Port {
            url,
            server: Some(new),
            reuse: *reuse,
            story: *story,
        })
    }

    fn origin(&self) -> String {
        self.location
            .as_ref()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "Unverified page".into())
    }

    fn header(&self) -> String {
        // The widget pads this by one cell. Controls are three cells each.
        let back = if self.back == Some(false) {
            "·"
        } else {
            "←"
        };
        let forward = if self.forward == Some(false) {
            "·"
        } else {
            "→"
        };
        let refresh = if self.loading { "×" } else { "↻" };
        let Some(location) = &self.location else {
            return format!(
                "{back}  {forward}  {refresh}  {}  ·  {}%",
                if matches!(self.source, Source::Document(_)) {
                    self.source.title()
                } else {
                    "Unverified page".into()
                },
                self.zoom
            );
        };
        let address = &location[..url::Position::AfterPath];
        format!(
            "{back}  {forward}  {refresh}  {address}  ·  {}%  ·  F6 address",
            self.zoom
        )
    }

    fn poll(&mut self, tab: &mut Editor, activity: &'static str, status: &mut String) -> bool {
        if self.tx.is_none() {
            return false;
        }
        if self.activity != activity {
            self.activity = activity;
            if !self.area.is_empty() {
                self.send(json!({"op":"activity", "activity":activity}));
                self.send(json!({"op":"focus","focused":activity=="focused"}));
            }
        }
        let mut changed = false;
        for _ in 0..16 {
            let next = if self.overloaded {
                Ok(Update::Failed(
                    "TGK is not keeping up. Press F5 to retry".into(),
                ))
            } else {
                self.rx.try_recv()
            };
            let error = match next {
                Ok(Update::Hello(_)) => continue,
                Ok(Update::Frame { id, png, size }) => {
                    tab.show_live_frame(self.header(), png, size);
                    self.send(
                        json!({"op":"ack","frame":id,"shown":activity != "hidden","credit":true}),
                    );
                    return true;
                }
                Ok(Update::PictureLayout(cols, rows)) => {
                    if (1..=self.area.width).contains(&cols)
                        && (1..=self.area.height).contains(&rows)
                        && matches!(&self.source,Source::Document(doc) if doc.spec.as_ref().is_some_and(|s|
                            s["image"].is_string() || s["svg"].is_string()))
                    {
                        self.picture = Some((cols, rows));
                        changed = true;
                    }
                    continue;
                }
                Ok(Update::Question(event)) => {
                    self.pending_question = Some(event);
                    return true;
                }
                Ok(Update::Snapshot(id, png)) => {
                    self.tools.captured(id, png, status);
                    changed = true;
                    continue;
                }
                Ok(Update::Console(event)) => {
                    if !self.panel.as_mut().is_some_and(|p| p.receive(&event)) {
                        self.tools.log(event);
                    }
                    continue;
                }
                Ok(Update::Selection(text)) => {
                    self.selection = text;
                    continue;
                }
                Ok(Update::Page(page)) => {
                    if let Some(address) = page.get("url") {
                        if let Some(panel) = &mut self.panel {
                            panel.page(address);
                        }
                        self.selection.clear();
                        self.location = reported_address(address);
                    }
                    if let Some(loading) = page["loading"].as_bool() {
                        self.loading = loading;
                    }
                    if let Some(z) = page["zoom"].as_f64() {
                        self.zoom = (z * 100.).round() as u16;
                    }
                    self.back = page["back"].as_bool().or(self.back);
                    self.forward = page["forward"].as_bool().or(self.forward);
                    if let Some(image) = tab.image.as_mut() {
                        image.live_header = Some(self.header());
                    }
                    changed = true;
                    continue;
                }
                Ok(Update::Warning(message)) => {
                    if activity == "focused" {
                        *status = format!("Web preview: {message}");
                        changed = true;
                    }
                    continue;
                }
                Ok(Update::Unavailable) => transport::UNAVAILABLE.into(),
                Ok(Update::Failed(e)) => e,
                Err(mpsc::TryRecvError::Empty) => return changed,
                Err(mpsc::TryRecvError::Disconnected) => "TGK stopped".into(),
            };
            self.tx = None;
            // Release a reader waiting to send the next event even if the
            // error tab stays open for retry.
            self.rx = mpsc::channel().1;
            *status = format!("Web preview: {error}");
            tab.show_live_frame(format!("F5 retry · {status}"), Vec::new(), (0, 0));
            return true;
        }
        changed
    }

    fn act(&mut self, action: Action, tab: &mut Editor) {
        match action {
            Action::Address => {}
            Action::History(delta) => self.send(json!({"op":"history","delta":delta})),
            Action::Refresh if self.tx.is_none() => {
                let plot = self.plot.take();
                *self = Self::start(tab, self.source.clone());
                self.plot = plot;
            }
            Action::Refresh if matches!(self.source, Source::Document(_)) => {
                self.render.refresh = true;
            }
            Action::Refresh => self.send(json!({"op":"reload"})),
            Action::Stop => self.send(json!({"op":"stop"})),
            Action::Zoom(delta) => {
                self.zoom = if delta == 0 {
                    100
                } else {
                    self.zoom.saturating_add_signed(delta).clamp(30, 500)
                };
                self.send(json!({"op":"zoom","level":f64::from(self.zoom)/100.}));
                if let Some(image) = tab.image.as_mut() {
                    image.live_header = Some(self.header());
                }
            }
        }
    }

    fn start(tab: &mut Editor, source: Source) -> Self {
        let location = source.address().cloned();
        tab.show_live_frame(
            format!(
                "Opening {}…",
                location
                    .as_ref()
                    .map(|url| url.origin().ascii_serialization())
                    .unwrap_or_else(|| source.title())
            ),
            Vec::new(),
            (0, 0),
        );
        let (tx, rx) = transport::launch();
        Self {
            tab_id: tab.tab_id,
            source,
            location,
            render: documents::Render::new(),
            plot: None,
            panel: None,
            loading: false,
            back: None,
            forward: None,
            zoom: 100,
            area: Rect::default(),
            picture: None,
            activity: "focused",
            overloaded: false,
            dragging: false,
            selection: String::new(),
            tools: tools::Tools::default(),
            question: None,
            pending_question: None,
            tx: Some(tx),
            rx,
        }
    }

    fn send(&mut self, request: Value) {
        self.queue(request, None);
    }

    fn queue(&mut self, mut request: Value, spec: Option<Arc<Value>>) {
        request["view"] = json!("preview");
        if let Some(tx) = &self.tx
            && let Err(mpsc::TrySendError::Full((request, _))) =
                tx.requests.try_send((request, spec))
            && request["kind"] != "move"
        {
            // A wedged child must never block input or grow an unbounded queue.
            self.overloaded = true;
        }
    }

    fn open_spec(&mut self) {
        if !self.area.is_empty()
            && let Some(spec) = self.source.spec()
        {
            self.location = self.source.address().cloned();
            self.selection.clear();
            self.queue(json!({"op":"open", "cols":self.area.width, "rows":self.area.height, "activity":self.activity}), Some(spec));
            self.send(json!({"op":"credit"}));
        }
    }

    // TGK fits pictures *inside* the requested cells. Use its actual
    // dimensions for both the terminal blit and local pointer coordinates.
    fn surface(&self) -> Rect {
        let Some((cols, rows)) = self.picture else {
            return self.area;
        };
        let w = self.area.width.min(cols);
        let h = self.area.height.min(rows);
        Rect::new(
            self.area.x + (self.area.width - w) / 2,
            self.area.y + (self.area.height - h) / 2,
            w,
            h,
        )
    }

    /// Wait for the first actual layout so the page opens at the split's size.
    pub(super) fn place(&mut self, area: Rect) -> Rect {
        let old = std::mem::replace(&mut self.area, area);
        let (cols, rows) = (area.width, area.height);
        if old.is_empty() {
            self.open_spec();
        } else if old.width != cols || old.height != rows {
            self.send(json!({"op":"resize", "cols":cols, "rows":rows}));
        }
        self.surface()
    }
}

//! croft in a window of its own (#3303): the same program as in a terminal,
//! with every shortcut its own, since no terminal takes any first.
//!
//! The window runs `croft` in a pseudo-terminal and draws what it writes. It
//! is a terminal for one program, so it has no tabs, no profiles and no
//! shortcuts but the two that change the text's size.

mod boxes;
mod draw;
mod fonts;
mod keys;
mod palette;
mod pictures;
mod session;
mod settings;
mod start;
mod stream;

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use alacritty_terminal::term::TermMode;
use anyhow::{Context as _, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersKeyState, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
use winit::window::{CursorIcon, Window, WindowId};

use draw::{CursorLook, Painter};
use fonts::Fonts;
use keys::{Pointer, Press, Wheel};
use session::{Session, Size, Told, lock};
use settings::Settings;

type Context = softbuffer::Context<Rc<Window>>;
type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

const TITLE: &str = "croft";
/// The window as it first opens, in points.
const FIRST_SIZE: LogicalSize<f64> = LogicalSize::new(1280.0, 800.0);
/// How long the cursor is on, and off, while it blinks.
const BLINK: Duration = Duration::from_millis(530);
/// How long croft may take to end once the window is closed.
const END_LIMIT: Duration = Duration::from_secs(5);

/// Open the window, with croft in it run with `args`, until croft ends.
pub fn run(args: Vec<std::ffi::OsString>) -> Result<()> {
    let launch = start::launch(args)?;
    let mut builder = EventLoop::<Told>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS as _;
        // Its menu would keep Cmd+Q, Cmd+H and others from croft.
        builder.with_default_menu(false);
    }
    let events = builder.build().context("opening a window")?;
    let settings = Settings::load();
    // The window opens and croft starts meanwhile, without a look at the disk
    // for a font: the one of the last time comes first, then all there are.
    let tell = events.create_proxy();
    let (wanted, size) = (settings.font.clone(), settings.font_size);
    std::thread::spawn(move || {
        if let Some(fonts) = Fonts::of_last_time(wanted.as_deref()) {
            let painter = Painter::new(fonts, size, 1.0);
            let _ = tell.send_event(Told::Painter(Box::new(painter)));
        }
        let fonts = Fonts::all(wanted.as_deref());
        fonts.remember(wanted.as_deref());
        let painter = Painter::new(fonts, size, 1.0);
        let _ = tell.send_event(Told::Painter(Box::new(painter)));
    });
    let mut app = App {
        launch,
        settings,
        painter: None,
        tell: events.create_proxy(),
        open: None,
        failed: None,
    };
    events.run_app(&mut app).context("running the window")?;
    match app.failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

struct App {
    launch: start::Launch,
    settings: Settings,
    /// Ready before the window was open.
    painter: Option<Box<Painter>>,
    tell: EventLoopProxy<Told>,
    open: Option<Open>,
    failed: Option<anyhow::Error>,
}

/// The window, once it is open.
struct Open {
    window: Rc<Window>,
    surface: Surface,
    // The surface is drawn through it.
    _context: Context,
    /// None until there is a font: the window is empty until then.
    painter: Option<Box<Painter>>,
    session: Session,
    size: Size,
    clipboard: Option<arboard::Clipboard>,
    mods: ModifiersState,
    /// On a Mac, the right `Option` key is held and the left one is not.
    option_types: bool,
    /// The pointer's cell, and the button held there.
    at: (usize, usize),
    held: Option<MouseButton>,
    /// What a touchpad scrolled short of a whole cell.
    scrolled: (f64, f64),
    focused: bool,
    /// When the cursor last came on, by a blink or a key.
    lit: Instant,
    /// The window was closed, and croft has until then to end.
    closing: Option<Instant>,
    /// croft ended by itself and badly; what it said last stays until a key.
    ended: bool,
}

impl ApplicationHandler<Told> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        let (size, painter) = (self.settings.font_size, self.painter.take());
        match Open::new(events, &self.launch, size, painter, self.tell.clone()) {
            Ok(open) => self.open = Some(open),
            Err(e) => {
                self.failed = Some(e);
                events.exit();
            }
        }
    }

    fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
        if let (Some(open), StartCause::ResumeTimeReached { .. }) = (&self.open, cause) {
            open.window.request_redraw();
            if open.closing.is_some_and(|until| until <= Instant::now()) {
                events.exit();
            }
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, told: Told) {
        let Some(open) = &mut self.open else {
            if let Told::Painter(painter) = told {
                self.painter = Some(painter);
            }
            return;
        };
        match told {
            Told::Painter(painter) => open.take_painter(painter),
            Told::Changed => open.window.request_redraw(),
            Told::Title(title) => open.window.set_title(&title_of(title.as_deref())),
            Told::Copied(text) => {
                if let Some(clipboard) = &mut open.clipboard {
                    let _ = clipboard.set_text(text);
                }
            }
            Told::Bell => {
                if !open.focused {
                    open.window.request_user_attention(Some(
                        winit::window::UserAttentionType::Informational,
                    ));
                }
            }
            Told::Ended { well } => {
                if well || open.closing.is_some() {
                    events.exit();
                } else {
                    open.ended = true;
                    open.window.request_redraw();
                }
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else {
            return;
        };
        match event {
            WindowEvent::CloseRequested if open.ended || open.closing.is_some() => events.exit(),
            WindowEvent::CloseRequested => {
                open.session.hang_up();
                open.closing = Some(Instant::now() + END_LIMIT);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if open.ended {
                    if event.state == ElementState::Pressed {
                        events.exit();
                    }
                } else if !is_synthetic || event.state == ElementState::Released {
                    open.key(&event);
                }
            }
            event => open.window_event(event),
        }
        let wake = open.next_wake();
        events.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        if let Some(open) = &self.open {
            let wake = open.next_wake();
            events.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        }
    }
}

impl Open {
    fn new(
        events: &ActiveEventLoop,
        launch: &start::Launch,
        font_size: f32,
        mut painter: Option<Box<Painter>>,
        tell: EventLoopProxy<Told>,
    ) -> Result<Self> {
        let attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(FIRST_SIZE);
        #[cfg(target_os = "macos")]
        let attributes = {
            use winit::platform::macos::{OptionAsAlt, WindowAttributesExtMacOS as _};
            // The right one still types the characters it has on the keyboard.
            attributes.with_option_as_alt(OptionAsAlt::OnlyLeft)
        };
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::{wayland, x11};
            // The name of the desktop entry, by which its icon is found.
            let attributes =
                wayland::WindowAttributesExtWayland::with_name(attributes, APP_ID, "croft");
            x11::WindowAttributesExtX11::with_name(attributes, APP_ID, "croft")
        };
        let window = Rc::new(
            events
                .create_window(attributes)
                .context("opening a window")?,
        );
        window.set_ime_allowed(true);
        window.set_cursor(CursorIcon::Default);
        let drawing = |e: softbuffer::SoftBufferError| anyhow::anyhow!("drawing in it: {e}");
        let context = Context::new(window.clone()).map_err(drawing)?;
        let surface = Surface::new(&context, window.clone()).map_err(drawing)?;
        let inner = window.inner_size();
        let scale = window.scale_factor() as f32;
        if let Some(painter) = &mut painter {
            painter.set_size(font_size, scale);
        }
        let size = match &painter {
            Some(painter) => painter.grid_for(inner.width, inner.height),
            None => draw::likely_grid(font_size, scale, inner.width, inner.height),
        };
        let session = Session::start(launch, size, move |told| {
            let _ = tell.send_event(told);
        })?;
        Ok(Self {
            window,
            surface,
            _context: context,
            painter,
            session,
            size,
            clipboard: arboard::Clipboard::new().ok(),
            mods: ModifiersState::empty(),
            option_types: false,
            at: (0, 0),
            held: None,
            scrolled: (0.0, 0.0),
            focused: true,
            lit: Instant::now(),
            closing: None,
            ended: false,
        })
    }

    fn take_painter(&mut self, mut painter: Box<Painter>) {
        // The size may have been changed since the window opened.
        let size = self.painter.as_ref().map_or(painter.size(), |p| p.size());
        painter.set_size(size, self.window.scale_factor() as f32);
        self.painter = Some(painter);
        self.fit(self.window.inner_size());
    }

    fn window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(size) => self.fit(size),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(painter) = &mut self.painter {
                    painter.set_size(painter.size(), scale_factor as f32);
                }
                self.fit(self.window.inner_size());
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.mods = mods.state();
                self.option_types = cfg!(target_os = "macos")
                    && mods.ralt_state() == ModifiersKeyState::Pressed
                    && mods.lalt_state() != ModifiersKeyState::Pressed;
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                self.lit = Instant::now();
                if self.session.mode().contains(TermMode::FOCUS_IN_OUT) {
                    let told = if focused { b"\x1b[I" } else { b"\x1b[O" };
                    self.session.write(told.to_vec());
                }
                self.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => self.session.write(text.into_bytes()),
            WindowEvent::DroppedFile(path) => {
                self.session.paste(&start::quoted(path.as_os_str()));
            }
            WindowEvent::CursorMoved { position, .. } => self.moved(position),
            WindowEvent::MouseInput { state, button, .. } => {
                self.held = (state == ElementState::Pressed).then_some(button);
                self.pointer(Pointer::Button(button, state));
            }
            WindowEvent::MouseWheel { delta, .. } => self.wheel(delta),
            _ => {}
        }
    }

    fn key(&mut self, event: &KeyEvent) {
        let base = event.key_without_modifiers();
        let pressed = event.state == ElementState::Pressed;
        if let Some(larger) = zoom(&base, self.mods) {
            if let (true, Some(painter)) = (pressed, &mut self.painter) {
                let step = if larger { 1.0 } else { -1.0 };
                let scale = self.window.scale_factor() as f32;
                painter.set_size(painter.size() + step, scale);
                self.fit(self.window.inner_size());
            }
            return;
        }
        if pressed && base == Key::Named(NamedKey::Insert) && self.mods == ModifiersState::SHIFT {
            let text = self.clipboard.as_mut().and_then(|c| c.get_text().ok());
            if let Some(text) = text {
                self.session.paste(&text);
            }
            return;
        }
        let press = Press {
            key: &event.logical_key,
            base: &base,
            text: event.text.as_deref(),
            mods: self.mods,
            option_types: self.option_types,
            state: event.state,
            repeat: event.repeat,
        };
        let bytes = keys::encode(&press, self.session.mode());
        if !bytes.is_empty() {
            self.lit = Instant::now();
            self.session.write(bytes);
        }
    }

    fn pointer(&self, what: Pointer) {
        let mode = self.session.mode();
        self.session
            .write(keys::encode_pointer(what, self.at, self.mods, mode));
    }

    fn moved(&mut self, to: PhysicalPosition<f64>) {
        let Some(painter) = &self.painter else {
            return;
        };
        let at = painter.cell_at(to.x, to.y, self.size);
        if at != self.at {
            self.at = at;
            self.pointer(Pointer::Moved(self.held));
        }
    }

    fn wheel(&mut self, delta: MouseScrollDelta) {
        let (x, y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (f64::from(x), f64::from(y)),
            MouseScrollDelta::PixelDelta(by) => (
                by.x / self.size.cell_w as f64,
                by.y / self.size.cell_h as f64,
            ),
        };
        let whole = |sum: &mut f64, by: f64| {
            // Turning back starts anew.
            if sum.signum() != by.signum() {
                *sum = 0.0;
            }
            *sum += by;
            let whole = sum.trunc();
            *sum -= whole;
            whole as i64
        };
        let (x, y) = (
            whole(&mut self.scrolled.0, x),
            whole(&mut self.scrolled.1, y),
        );
        let turns = [(y, Wheel::Up, Wheel::Down), (x, Wheel::Left, Wheel::Right)];
        for (n, ahead, back) in turns {
            for _ in 0..n.unsigned_abs().min(100) {
                self.pointer(Pointer::Wheel(if n > 0 { ahead } else { back }));
            }
        }
    }

    fn fit(&mut self, window: PhysicalSize<u32>) {
        let Some(painter) = &self.painter else {
            return;
        };
        let size = painter.grid_for(window.width, window.height);
        if size != self.size {
            self.size = size;
            self.session.resize(size);
        }
        self.window.request_redraw();
    }

    fn blinks(&self) -> bool {
        self.focused && lock(&self.session.screen).term.cursor_style().blinking
    }

    fn next_wake(&self) -> Option<Instant> {
        let blink = self.blinks().then(|| {
            let past = self.lit.elapsed().as_millis() / BLINK.as_millis();
            self.lit + BLINK * u32::try_from(past + 1).unwrap_or(1)
        });
        [blink, self.closing].into_iter().flatten().min()
    }

    fn draw(&mut self) {
        let blinks = self.blinks();
        let size = self.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if self.surface.resize(width, height).is_err() {
            return;
        }
        let Some(painter) = &mut self.painter else {
            let empty = draw::background(&lock(&self.session.screen));
            if let Ok(mut buffer) = self.surface.buffer_mut() {
                buffer.fill(empty);
                self.window.pre_present_notify();
                let _ = buffer.present();
            }
            return;
        };
        let look = CursorLook {
            focused: self.focused,
            blinked_off: blinks && self.lit.elapsed().as_millis() / BLINK.as_millis() % 2 == 1,
        };
        let pixels = {
            let screen = lock(&self.session.screen);
            let at = screen.term.grid().cursor.point;
            let row = usize::try_from(at.line.0).unwrap_or_default();
            let (x, y) = painter.corner_of(at.column.0, row);
            // Where a list of candidates opens for Chinese or Japanese.
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(x as u32, y as u32),
                PhysicalSize::new(painter.cell_w as u32, painter.cell_h as u32),
            );
            painter.paint(&screen, size.width, size.height, look)
        };
        if let Ok(mut buffer) = self.surface.buffer_mut() {
            buffer.copy_from_slice(pixels);
            self.window.pre_present_notify();
            let _ = buffer.present();
        }
    }
}

/// The window's title. The system draws it, which has none of the icons a
/// terminal's font may have.
fn title_of(title: Option<&str>) -> String {
    let words = title.unwrap_or_default().split_whitespace();
    let words = words.filter(|word| !word.chars().all(draw::is_icon));
    let title = words.collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        TITLE.to_string()
    } else {
        title
    }
}

/// The name of the app, as the system knows it.
#[cfg(target_os = "linux")]
const APP_ID: &str = "software.croft.Croft";

/// Whether a key asks for larger text (`true`) or smaller. On Linux not with
/// Ctrl alone: croft goes back by Ctrl+-.
fn zoom(base: &Key, mods: ModifiersState) -> Option<bool> {
    let with = if cfg!(target_os = "macos") {
        ModifiersState::SUPER
    } else {
        ModifiersState::CONTROL | ModifiersState::ALT
    };
    match base {
        Key::Character(c) if mods == with && c == "=" => Some(true),
        Key::Character(c) if mods == with && c == "-" => Some(false),
        _ => None,
    }
}

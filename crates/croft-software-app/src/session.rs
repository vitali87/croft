//! croft, running in a pseudo-terminal, and the screen it writes.

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{ClipboardType, Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb, StdSyncHandler};
use anyhow::{Context as _, Result};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::pictures::Pictures;
use crate::start::Launch;
use crate::stream::{Piece, Splitter};

/// `TERM_PROGRAM` for the croft in the window: it draws pictures, by the
/// protocol [`crate::pictures`] reads.
const TERM_PROGRAM: &str = "croft-app";

/// How long a frame may stay unfinished before what there is of it is shown.
const FRAME_LIMIT: Duration = Duration::from_millis(150);

/// What the window is told by the session, and by the search for fonts.
#[derive(Debug)]
pub enum Told {
    /// The screen changed.
    Changed,
    Title(Option<String>),
    /// croft copied this.
    Copied(String),
    Bell,
    /// There is a font to draw with, and later all of the computer's.
    Painter(Box<crate::draw::Painter>),
    /// croft ended: well, or with an error it may have written.
    Ended {
        well: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: usize,
    pub rows: usize,
    pub cell_w: usize,
    pub cell_h: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

impl Size {
    fn pty(self) -> PtySize {
        let small = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        PtySize {
            rows: small(self.rows),
            cols: small(self.cols),
            pixel_width: small(self.cols * self.cell_w),
            pixel_height: small(self.rows * self.cell_h),
        }
    }
}

/// Keeps what the emulator asks for until the bytes that asked are read, so
/// each answer goes out in the order of the questions.
#[derive(Clone, Default)]
pub struct Asked(Arc<Mutex<Vec<TermEvent>>>);

impl EventListener for Asked {
    fn send_event(&self, event: TermEvent) {
        lock(&self.0).push(event);
    }
}

pub struct Screen {
    pub term: Term<Asked>,
    pub pictures: Pictures,
    pub size: Size,
    /// A frame is half written: what is drawn of the last one stays.
    pub half: bool,
}

impl Screen {
    pub fn new(size: Size, asked: Asked) -> Self {
        let config = Config {
            scrolling_history: 1000,
            kitty_keyboard: true,
            osc52: Osc52::OnlyCopy,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size, asked),
            pictures: Pictures::default(),
            size,
            half: false,
        }
    }

    /// The color `index` has on the screen now.
    pub fn color(&self, index: usize) -> Rgb {
        self.term.colors()[index].unwrap_or_else(|| crate::palette::color(index))
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes for croft to read, or none for the window's closing, which it is told
/// of once it has everything before that.
type ToCroft = Option<Vec<u8>>;

/// Reads croft's output into the screen.
struct Reader {
    screen: Arc<Mutex<Screen>>,
    asked: Asked,
    parser: Processor<StdSyncHandler>,
    splitter: Splitter,
    answers: Sender<ToCroft>,
    /// Since when a frame is being written; it is shown once it is whole.
    frame_since: Option<Instant>,
}

impl Reader {
    /// Take in `bytes`, and say what the window is to know.
    fn read(&mut self, bytes: &[u8]) -> Vec<Told> {
        let mut told = Vec::new();
        let mut splitter = std::mem::take(&mut self.splitter);
        let screen = self.screen.clone();
        let mut screen = lock(&screen);
        splitter.feed(bytes, |piece| match piece {
            Piece::Text(text) => {
                let before = screen.term.mode().contains(TermMode::ALT_SCREEN);
                self.parser.advance(&mut screen.term, text);
                if screen.term.mode().contains(TermMode::ALT_SCREEN) != before {
                    screen.pictures.clear();
                }
                self.answer(&screen, &mut told);
            }
            Piece::Apc(apc) => {
                let at = screen.term.grid().cursor.point;
                let row = usize::try_from(at.line.0).unwrap_or_default();
                screen.pictures.command(&apc, (row, at.column.0));
            }
            Piece::Frame(begins) => {
                self.frame_since = begins.then(|| self.frame_since.unwrap_or_else(Instant::now));
            }
        });
        self.splitter = splitter;
        screen.half = self.frame_since.is_some_and(|t| t.elapsed() < FRAME_LIMIT);
        if !screen.half {
            told.push(Told::Changed);
        }
        told
    }

    /// A frame took too long.
    fn show_what_there_is(&mut self) {
        self.frame_since = None;
        lock(&self.screen).half = false;
    }

    fn answer(&self, screen: &Screen, told: &mut Vec<Told>) {
        let asked = std::mem::take(&mut *lock(&self.asked.0));
        for event in asked {
            match event {
                TermEvent::PtyWrite(text) => self.write(text),
                TermEvent::ColorRequest(index, form) => self.write(form(screen.color(index))),
                TermEvent::TextAreaSizeRequest(form) => {
                    let pty = screen.size.pty();
                    self.write(form(WindowSize {
                        num_lines: pty.rows,
                        num_cols: pty.cols,
                        cell_width: screen.size.cell_w as u16,
                        cell_height: screen.size.cell_h as u16,
                    }));
                }
                TermEvent::Title(title) => told.push(Told::Title(Some(title))),
                TermEvent::ResetTitle => told.push(Told::Title(None)),
                TermEvent::ClipboardStore(ClipboardType::Clipboard, text) => {
                    told.push(Told::Copied(text));
                }
                TermEvent::Bell => told.push(Told::Bell),
                _ => {}
            }
        }
    }

    fn write(&self, text: String) {
        let _ = self.answers.send(Some(text.into_bytes()));
    }
}

pub struct Session {
    pub screen: Arc<Mutex<Screen>>,
    master: Box<dyn MasterPty + Send>,
    to_croft: Sender<ToCroft>,
}

impl Session {
    /// Run `launch` in a terminal of `size`. `tell` is called on another thread.
    pub fn start(
        launch: &Launch,
        size: Size,
        tell: impl Fn(Told) + Send + Clone + 'static,
    ) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(size.pty())
            .context("opening a pseudo-terminal")?;
        let mut command = CommandBuilder::new(&launch.program);
        command.args(&launch.args);
        if let Some(folder) = &launch.folder {
            command.cwd(folder);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", TERM_PROGRAM);
        command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        if let Ok(app) = std::env::current_exe() {
            // For croft to open another window with.
            command.env("CROFT_APP", app);
        }
        // Left over from a terminal this was started from, they would have
        // croft write for that one.
        for name in ["KITTY_WINDOW_ID", "GHOSTTY_RESOURCES_DIR", "TMUX", "STY"] {
            command.env_remove(name);
        }
        if !["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            // An app opened from the Dock is told no language, and programs
            // then write ASCII only.
            command.env("LC_CTYPE", "UTF-8");
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("starting {}", launch.program.display()))?;
        drop(pair.slave);
        let mut hang_up = child.clone_killer();
        let mut output = pair.master.try_clone_reader().context("reading croft")?;
        let mut input = pair.master.take_writer().context("writing to croft")?;

        let (to_croft, from_window) = channel::<ToCroft>();
        std::thread::spawn(move || {
            while let Ok(bytes) = from_window.recv() {
                let Some(bytes) = bytes else {
                    // It may still ask something, so the answers go on.
                    let _ = hang_up.kill();
                    continue;
                };
                if input
                    .write_all(&bytes)
                    .and_then(|()| input.flush())
                    .is_err()
                {
                    // Its terminal is gone, and it hears of that by itself.
                    break;
                }
            }
        });
        let (chunks, read) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(n @ 1..) = output.read(&mut buffer) {
                if chunks.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let asked = Asked::default();
        let screen = Arc::new(Mutex::new(Screen::new(size, asked.clone())));
        let reader = Reader {
            screen: screen.clone(),
            asked,
            parser: Processor::new(),
            splitter: Splitter::default(),
            answers: to_croft.clone(),
            frame_since: None,
        };
        std::thread::spawn(move || {
            let mut reader = reader;
            read_all(&mut reader, &read, &tell);
            let well = child.wait().is_ok_and(|status| status.success());
            if !well {
                reader.read(b"\r\n\x1b[0m[croft ended with an error; press any key to close]");
            }
            tell(Told::Ended { well });
        });
        Ok(Self {
            screen,
            master: pair.master,
            to_croft,
        })
    }

    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.to_croft.send(Some(bytes));
        }
    }

    pub fn resize(&self, size: Size) {
        {
            let mut screen = lock(&self.screen);
            screen.size = size;
            screen.term.resize(size);
        }
        let _ = self.master.resize(size.pty());
    }

    pub fn mode(&self) -> TermMode {
        *lock(&self.screen).term.mode()
    }

    /// Paste `text`, marked as such for a program that wants it so.
    pub fn paste(&self, text: &str) {
        self.write(pasted(text, self.mode()));
    }

    /// The window is closed: croft is told as when a terminal's is, after the
    /// last key, and keeps what was not saved.
    pub fn hang_up(&self) {
        let _ = self.to_croft.send(None);
    }
}

fn read_all(reader: &mut Reader, read: &Receiver<Vec<u8>>, tell: &impl Fn(Told)) {
    loop {
        let bytes = match reader.frame_since {
            None => read.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(since) => read.recv_timeout(FRAME_LIMIT.saturating_sub(since.elapsed())),
        };
        match bytes {
            Ok(bytes) => reader.read(&bytes).into_iter().for_each(tell),
            Err(RecvTimeoutError::Timeout) => {
                reader.show_what_there_is();
                tell(Told::Changed);
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn pasted(text: &str, mode: TermMode) -> Vec<u8> {
    // Escape could end the mark early, and what follows would be typed.
    let text = text.replace('\x1b', "");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size {
        cols: 20,
        rows: 4,
        cell_w: 10,
        cell_h: 20,
    };

    fn reader() -> (Reader, Receiver<ToCroft>) {
        let (answers, said) = channel();
        let asked = Asked::default();
        let reader = Reader {
            screen: Arc::new(Mutex::new(Screen::new(SIZE, asked.clone()))),
            asked,
            parser: Processor::new(),
            splitter: Splitter::default(),
            answers,
            frame_since: None,
        };
        (reader, said)
    }

    /// The questions croft starts with are answered in their order: it takes
    /// what is missing when the last answer comes as not there.
    #[test]
    fn questions_are_answered_in_their_order() {
        let (mut reader, said) = reader();
        reader.read(b"\x1b]11;#102030\x07\x1b[?u\x1b]11;?\x07\x1b[c");
        let said: Vec<u8> = said.try_iter().flatten().flatten().collect();
        let said = String::from_utf8(said).unwrap();
        let keyboard = said.find("\x1b[?0u").expect("the keyboard protocol");
        let color = said.find("11;rgb:1010/2020/3030").expect("the color");
        let last = said.find("\x1b[?6c").expect("the attributes");
        assert!(keyboard < color && color < last, "{said:?}");
    }

    #[test]
    fn a_frame_is_shown_once_it_is_whole() {
        let (mut reader, _said) = reader();
        assert!(reader.read(b"\x1b[?2026hhalf").is_empty());
        let told = reader.read(b" done\x1b[?2026l");
        assert!(matches!(told[..], [Told::Changed]), "{told:?}");
        let told = reader.read(b"\x1b]0;a file\x07\x1b]52;c;aGk=\x07");
        assert!(
            matches!(&told[..], [Told::Title(Some(t)), Told::Copied(c), Told::Changed]
                if t == "a file" && c == "hi"),
            "{told:?}"
        );
    }

    #[test]
    fn a_paste_cannot_end_itself() {
        let marked = pasted("a\x1b[201~b\n", TermMode::BRACKETED_PASTE);
        assert_eq!(marked, b"\x1b[200~a[201~b\n\x1b[201~");
        assert_eq!(pasted("a\r\nb", TermMode::empty()), b"a\rb");
    }

    /// A program is run with the window's size, and its end is told.
    #[test]
    fn a_program_runs_in_the_window() {
        let (tell, told) = channel();
        let launch = Launch {
            program: "/bin/sh".into(),
            args: ["-c", "stty size; echo $TERM_PROGRAM"]
                .map(Into::into)
                .into(),
            folder: None,
        };
        let session = Session::start(&launch, SIZE, move |t| {
            let _ = tell.send(t);
        })
        .unwrap();
        let limit = Duration::from_secs(20);
        while !matches!(
            told.recv_timeout(limit).unwrap(),
            Told::Ended { well: true }
        ) {}
        let screen = lock(&session.screen);
        let shown: String = screen.term.grid().display_iter().map(|c| c.c).collect();
        assert!(
            shown.contains("4 20") && shown.contains("croft-app"),
            "{shown}"
        );
    }

    /// The keys typed before the window was closed are there for the program
    /// to read by the time it is told of the closing.
    #[test]
    fn the_last_keys_come_before_the_end() {
        let (tell, told) = channel();
        // `dd` waits for nothing here: it takes what has come so far.
        let script = "stty -icanon -echo min 0 time 0; \
                      trap 'echo got:$(dd bs=100 count=9 2>/dev/null); exit 0' HUP; \
                      echo ready; while :; do sleep 0.05; done";
        let launch = Launch {
            program: "/bin/sh".into(),
            args: ["-c", script].map(Into::into).into(),
            folder: None,
        };
        let session = Session::start(&launch, SIZE, move |t| {
            let _ = tell.send(t);
        })
        .unwrap();
        let shown = || -> String {
            let screen = lock(&session.screen);
            screen.term.grid().display_iter().map(|c| c.c).collect()
        };
        let limit = Duration::from_secs(20);
        while !shown().contains("ready") {
            told.recv_timeout(limit).unwrap();
        }
        for key in ["a", "b", "c"] {
            session.write(key.into());
        }
        session.hang_up();
        while !matches!(told.recv_timeout(limit).unwrap(), Told::Ended { .. }) {}
        assert!(shown().contains("got:abc"), "{}", shown());
    }
}

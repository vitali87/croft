//! Background jobs: work that runs off the UI thread and hands back one
//! result, which the UI collects on a later tick with [`Job::poll`] (#2062).
//!
//! Every job is started with a [`Start`] chosen on purpose, so work the first
//! frame does not need waits for it (`startup_gate`) and a launch draws first.
//! A job runs on a thread named after it, so the crash notice says which job
//! crashed (#2214). And a job whose thread ends without a result reads as
//! [`Poll::Died`], never as still running: a hand-rolled channel whose sender
//! the `App` also kept could not tell the two apart, and whatever it showed
//! as in progress stayed that way until a restart (#2562).
//!
//! Work asked for again with every key, where only the newest request
//! matters, goes to a [`Latest`] instead of a job per key: a few threads at
//! most, so a request stuck on a slow disk neither holds up the next one nor
//! lets others pile on (#949).

use crate::idle_wait::SendToUi;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

thread_local! {
    /// Set on a thread that runs a job, stream or worker: its owner settles
    /// its death, so croft carries on after it crashes (#2609).
    static SUPERVISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the current thread runs a job, stream or worker, whose crash
/// croft recovers from: the crash notice then says croft carried on instead
/// of asking for a restart (#2609).
pub fn on_supervised_thread() -> bool {
    SUPERVISED.get()
}

/// When a job's work may start. There is no default: each caller decides
/// whether the first frame waits for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// At once: someone is waiting on the result.
    Now,
    /// Once the first frame is on screen, which outside a launch is at once:
    /// work the first frame does not show, like Help: Update croft's check.
    AfterFirstFrame,
}

/// What a job has to report on this tick.
#[derive(Debug)]
pub enum Poll<T> {
    /// Still working.
    Pending,
    /// Finished, with its result.
    Done(T),
    /// Its thread ended without a result: the work panicked. The crash
    /// notice has already said so; the caller settles what it showed as in
    /// progress.
    Died,
}

/// One piece of background work and the result it will hand back.
pub struct Job<T> {
    rx: Receiver<T>,
    /// Set when the job is let go of, for work started with
    /// [`Job::spawn_stoppable`].
    unwanted: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl<T> Drop for Job<T> {
    /// Letting go of a job does not stop its thread; it tells work that
    /// asked to be told, which can then stop early.
    fn drop(&mut self) {
        if let Some(unwanted) = &self.unwanted {
            unwanted.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl<T: Send + 'static> Job<T> {
    /// Run `work` on a thread named `name`, starting when `start` says.
    /// Fails only when no thread can be started at all; the caller reports
    /// that at once instead of showing work in progress that never began.
    pub fn spawn(
        name: &str,
        start: Start,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                SUPERVISED.set(true);
                if start == Start::AfterFirstFrame {
                    crate::startup_gate::wait();
                }
                let _ = tx.send_to_ui(work());
            })?;
        Ok(Self { rx, unwanted: None })
    }

    /// [`Job::spawn`] for work that can stop early: `work` is handed a flag
    /// that is set once nobody wants the result, when the job is let go of,
    /// so it can stop what it waits on (a renderer for a page the reader has
    /// left) instead of running on for nothing.
    pub fn spawn_stoppable(
        name: &str,
        start: Start,
        work: impl FnOnce(&std::sync::atomic::AtomicBool) -> T + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::spawn_cancellable(name, start, move |flag| work(&flag))
    }

    /// Like [`Job::spawn_stoppable`], handing `work` a cloned [`Arc`] flag so
    /// parallel worker threads (such as Fleet Run) can share the cancel signal
    /// while still returning partial results after [`Job::request_stop`] (#1040).
    pub fn spawn_cancellable(
        name: &str,
        start: Start,
        work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> T + Send + 'static,
    ) -> std::io::Result<Self> {
        let unwanted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = unwanted.clone();
        let mut job = Self::spawn(name, start, move || work(flag))?;
        job.unwanted = Some(unwanted);
        Ok(job)
    }

    /// Signal a stoppable/cancellable job to stop early while keeping the
    /// receiver open so any partial result it returns can still be collected.
    pub fn request_stop(&self) {
        if let Some(unwanted) = &self.unwanted {
            unwanted.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A job that has already finished with `value`: for work that failed
    /// before it could start (voice input whose dialog would not open), and
    /// for tests that hand the UI a result without running the work.
    pub fn finished(value: T) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(value);
        Self { rx, unwanted: None }
    }
}

impl<T> Job<T> {
    /// Wait for the job to settle: its result, or `None` when its thread
    /// ended without one. For a caller that has asked the work to stop and
    /// must not go on until it has, like a search scan cut short.
    pub fn wait(&self) -> Option<T> {
        self.rx.recv().ok()
    }

    /// What the job has to report now. After [`Poll::Done`] or
    /// [`Poll::Died`] it has nothing more to say, so the caller drops it.
    pub fn poll(&self) -> Poll<T> {
        match self.rx.try_recv() {
            Ok(value) => Poll::Done(value),
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Died,
        }
    }
}

/// What a [`Stream`] has to report on this tick.
#[derive(Debug)]
pub enum StreamPoll<T> {
    /// One of its updates, in the order they were sent.
    Update(T),
    /// Still working, with nothing new to say.
    Pending,
    /// Its work returned: every update has been read.
    Ended,
    /// Its thread ended before its work returned: the work panicked. The
    /// crash notice has already said so; the caller settles what it showed
    /// as in progress.
    Died,
}

/// What travels from a [`Stream`]'s work to its reader.
enum StreamItem<T> {
    Update(T),
    End,
}

/// Background work that sends several updates and then ends, like a staged
/// update's build (#2062). It runs on a thread named after it, and a thread
/// that ends before its work returns reads as [`StreamPoll::Died`], never as
/// work still going: a hand-rolled channel read "gone" as "nothing new yet",
/// and whatever it showed as in progress stayed that way until a restart.
pub struct Stream<T> {
    rx: Receiver<StreamItem<T>>,
    work: StreamWork,
    /// Holds a test's stream open, as a thread still at work would.
    #[cfg(any(test, feature = "test-hooks"))]
    _open: Option<Sender<StreamItem<T>>>,
}

/// How a [`Stream`] knows its work's thread has ended. The channel alone
/// cannot say: a helper thread of the work's own may hold a clone of the
/// sink, as a remote install's log reader does while its build runs on, and
/// that keeps the channel open after the work's thread has crashed (#2605).
enum StreamWork {
    /// Its thread, watched until it ends.
    Thread(std::thread::JoinHandle<()>),
    /// Its thread ended and was joined.
    Ended,
    /// No thread of its own (a test's stream): it ends when its sender is
    /// dropped.
    #[cfg(any(test, feature = "test-hooks"))]
    Held,
}

/// Where a [`Stream`]'s work sends its updates. A clone may go to a helper
/// thread of the work's own; an update a helper sends after the work has
/// returned may never be read, so work waits for its helpers before it
/// returns.
pub struct Sink<T> {
    tx: Sender<StreamItem<T>>,
}

// Not derived: that would ask `T: Clone`, and a sink is cloned for a helper
// thread of the work's own, never its updates.
impl<T> Clone for Sink<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}

impl<T> Sink<T> {
    /// Send one update. False once the reader has gone, so long work can
    /// stop early.
    pub fn send(&self, update: T) -> bool {
        self.tx.send_to_ui(StreamItem::Update(update)).is_ok()
    }
}

impl<T: Send + 'static> Stream<T> {
    /// Run `work` on a thread named `name`, starting when `start` says.
    /// Fails only when no thread can be started at all; the caller reports
    /// that at once instead of showing work in progress that never began.
    pub fn spawn(
        name: &str,
        start: Start,
        work: impl FnOnce(&Sink<T>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                SUPERVISED.set(true);
                if start == Start::AfterFirstFrame {
                    crate::startup_gate::wait();
                }
                let sink = Sink { tx };
                work(&sink);
                let _ = sink.tx.send_to_ui(StreamItem::End);
            })?;
        Ok(Self {
            rx,
            work: StreamWork::Thread(thread),
            #[cfg(any(test, feature = "test-hooks"))]
            _open: None,
        })
    }

    /// A stream whose work has sent `updates` and is still running, for
    /// tests that hand the UI updates without running the work.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn running(updates: impl IntoIterator<Item = T>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        for update in updates {
            let _ = tx.send(StreamItem::Update(update));
        }
        Self {
            rx,
            work: StreamWork::Held,
            _open: Some(tx),
        }
    }
}

impl<T> Stream<T> {
    /// What the stream has to report now: one update at a time, so a caller
    /// drains it in a loop until [`StreamPoll::Pending`]. After
    /// [`StreamPoll::Ended`] or [`StreamPoll::Died`] it has nothing more to
    /// say, so the caller drops it.
    pub fn poll(&mut self) -> StreamPoll<T> {
        match self.rx.try_recv() {
            Ok(StreamItem::Update(update)) => return StreamPoll::Update(update),
            Ok(StreamItem::End) => return StreamPoll::Ended,
            Err(TryRecvError::Disconnected) => return StreamPoll::Died,
            Err(TryRecvError::Empty) if !self.work_ended() => return StreamPoll::Pending,
            Err(TryRecvError::Empty) => {}
        }
        // Its thread has ended, so all it sent is in the channel: read again,
        // as it may have sent its last since the read above.
        match self.rx.try_recv() {
            Ok(StreamItem::Update(update)) => StreamPoll::Update(update),
            Ok(StreamItem::End) => StreamPoll::Ended,
            Err(_) => StreamPoll::Died,
        }
    }

    /// Whether its work's thread has ended, joining it once it has.
    fn work_ended(&mut self) -> bool {
        match &self.work {
            StreamWork::Thread(thread) if !thread.is_finished() => false,
            StreamWork::Thread(_) => {
                if let StreamWork::Thread(thread) =
                    std::mem::replace(&mut self.work, StreamWork::Ended)
                {
                    let _ = thread.join();
                }
                true
            }
            StreamWork::Ended => true,
            #[cfg(any(test, feature = "test-hooks"))]
            StreamWork::Held => false,
        }
    }
}

/// How soon after a restart a second death stops a [`Worker`] instead of
/// starting it again, so a crash that repeats on the same input cannot loop.
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// What a [`Worker`] has to report on this tick.
#[derive(Debug)]
pub enum WorkerPoll<T> {
    /// One of its answers.
    Answer(T),
    /// Nothing more for now.
    Idle,
    /// Its thread had ended, and a fresh one has been started: what was
    /// sent to the old one is lost, so the caller sends again whatever the
    /// new thread needs. The crash notice has already said what happened.
    Restarted,
    /// Its thread ended again within [`RESTART_WINDOW`] of the last
    /// restart, or could not be started: it stays stopped until
    /// [`Worker::restart`]. Said once: after that the worker reads as
    /// `Idle`, so a caller that says so on the status line says it once.
    Stopped,
}

/// The body of a [`Worker`]'s thread: it reads requests until the channel
/// closes and sends its answers.
type WorkerRun<Req, Resp> = Arc<dyn Fn(Receiver<Req>, Sender<Resp>) + Send + Sync>;

/// A long-lived thread croft sends requests to and reads answers from, like
/// the git status worker (#2062). It runs on a thread named after it, and a
/// thread that ended reads as [`WorkerPoll::Restarted`] or
/// [`WorkerPoll::Stopped`], never as a quiet worker: a hand-rolled channel
/// read "gone" as "no answer yet", and whatever it fed froze until a
/// restart (#2589).
pub struct Worker<Req, Resp> {
    name: String,
    start: Start,
    run: WorkerRun<Req, Resp>,
    tx: Sender<Req>,
    rx: Receiver<Resp>,
    thread: Liveness,
    restarted_at: Option<Instant>,
    stopped: bool,
    /// [`WorkerPoll::Stopped`] has been reported for the current stop.
    stop_reported: bool,
}

/// How a [`Worker`] knows its thread has ended. The answer channel alone
/// cannot say: the thread may hand a sender to a thread of its own, as the
/// test runner does to the reader of a runner's error output, and that
/// sender keeps the channel open after the worker's thread has crashed
/// (#2592).
enum Liveness {
    /// Its thread, watched until it ends.
    Thread(std::thread::JoinHandle<()>),
    /// Its thread ended and was joined.
    Ended,
    /// No thread of its own (a test's channels): it ends when the other
    /// end of its answer channel is dropped.
    #[cfg(any(test, feature = "test-hooks"))]
    ChannelOnly,
}

impl<Req: Send + 'static, Resp: Send + 'static> Worker<Req, Resp> {
    /// Run `run` on a thread named `name`, starting when `start` says. It
    /// is run again on a fresh thread each time the worker restarts. Fails
    /// only when no thread can be started at all.
    pub fn spawn(
        name: &str,
        start: Start,
        run: impl Fn(Receiver<Req>, Sender<Resp>) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let run: WorkerRun<Req, Resp> = Arc::new(run);
        let (tx, rx, thread) = start_worker_thread(name, start, &run)?;
        Ok(Self {
            name: name.to_string(),
            start,
            run,
            tx,
            rx,
            thread: Liveness::Thread(thread),
            restarted_at: None,
            stopped: false,
            stop_reported: false,
        })
    }

    /// Send `req`. To a thread that has ended it is lost, and the next
    /// [`Self::poll`] says so.
    pub fn send(&self, req: Req) {
        let _ = self.tx.send(req);
    }

    /// What the worker has to report now: one answer at a time, so a caller
    /// drains it in a loop until [`WorkerPoll::Idle`].
    pub fn poll(&mut self) -> WorkerPoll<Resp> {
        if self.stopped {
            if std::mem::replace(&mut self.stop_reported, true) {
                return WorkerPoll::Idle;
            }
            return WorkerPoll::Stopped;
        }
        match self.rx.try_recv() {
            Ok(answer) => return WorkerPoll::Answer(answer),
            Err(TryRecvError::Disconnected) => {}
            Err(TryRecvError::Empty) => {
                if !self.thread_ended() {
                    return WorkerPoll::Idle;
                }
                // Joined, so what it sent before it ended is all in the
                // channel: that is read before it is started again.
                if let Ok(answer) = self.rx.try_recv() {
                    return WorkerPoll::Answer(answer);
                }
            }
        }
        let again = self
            .restarted_at
            .is_some_and(|at| at.elapsed() < RESTART_WINDOW);
        if again || self.restart().is_err() {
            self.stopped = true;
            self.stop_reported = true;
            return WorkerPoll::Stopped;
        }
        WorkerPoll::Restarted
    }

    /// Whether its thread has ended, joining it once it has.
    fn thread_ended(&mut self) -> bool {
        match &self.thread {
            Liveness::Thread(thread) if !thread.is_finished() => false,
            #[cfg(any(test, feature = "test-hooks"))]
            Liveness::ChannelOnly => false,
            Liveness::Ended => true,
            Liveness::Thread(_) => {
                if let Liveness::Thread(thread) =
                    std::mem::replace(&mut self.thread, Liveness::Ended)
                {
                    let _ = thread.join();
                }
                true
            }
        }
    }

    /// Start a fresh thread now, as after a death: for a caller retrying a
    /// stopped worker at the user's request.
    pub fn restart(&mut self) -> std::io::Result<()> {
        let (tx, rx, thread) = start_worker_thread(&self.name, self.start, &self.run)?;
        self.tx = tx;
        self.rx = rx;
        self.thread = Liveness::Thread(thread);
        self.restarted_at = Some(Instant::now());
        self.stopped = false;
        self.stop_reported = false;
        Ok(())
    }

    /// Whether the worker stopped and waits for [`Self::restart`].
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Start it again now if it stopped, or if its thread has ended though
    /// no [`Self::poll`] has seen it yet: for a caller acting on the user's
    /// request, which the next poll would otherwise answer with a stop.
    /// Whatever the old thread sent that was not read goes with it. True
    /// when a fresh thread started.
    pub fn restart_if_down(&mut self) -> std::io::Result<bool> {
        if !self.stopped && !self.thread_ended() {
            return Ok(false);
        }
        self.restart()?;
        Ok(true)
    }

    /// Whether its thread has ended, for a test that must see a crash no
    /// poll has seen.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_ended(&mut self) -> bool {
        self.thread_ended()
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<Req, Resp> Worker<Req, Resp> {
    /// A worker over channels a test holds the other ends of: it answers
    /// what the test sends, and ends when the test drops its sender. A
    /// restart starts a thread that ends at once.
    pub fn from_channels(tx: Sender<Req>, rx: Receiver<Resp>) -> Self {
        Self {
            name: String::from("test-worker"),
            start: Start::Now,
            run: Arc::new(|_, _| {}),
            tx,
            rx,
            thread: Liveness::ChannelOnly,
            restarted_at: None,
            stopped: false,
            stop_reported: false,
        }
    }
}

type Started<Req, Resp> = (Sender<Req>, Receiver<Resp>, std::thread::JoinHandle<()>);

fn start_worker_thread<Req: Send + 'static, Resp: Send + 'static>(
    name: &str,
    start: Start,
    run: &WorkerRun<Req, Resp>,
) -> std::io::Result<Started<Req, Resp>> {
    let (req_tx, req_rx) = std::sync::mpsc::channel();
    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
    let run = Arc::clone(run);
    let thread = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            SUPERVISED.set(true);
            if start == Start::AfterFirstFrame {
                crate::startup_gate::wait();
            }
            run(req_rx, resp_tx);
        })?;
    Ok((req_tx, resp_rx, thread))
}

/// A request on its way to a [`Latest`]'s thread: its number, and the flag
/// set once nobody wants its answer.
type Asked<Req> = (u64, Req, Arc<AtomicBool>);

/// The work a [`Latest`] does for each request.
type LatestRun<Req, Resp> = Arc<dyn Fn(Req, &AtomicBool) -> Resp + Send + Sync>;

/// A [`Worker`] for work asked for again with every key, where only the
/// latest request's answer matters and the work can wait on a disk that
/// does not answer, like listing the folder a typed path names (#949).
///
/// Its thread takes one request at a time. A new request tells the one the
/// thread is busy with that nobody wants it any more, so it can stop early,
/// and goes to a fresh thread, leaving the old one to finish on its own: a
/// request stuck on a mount that does not answer holds up only itself, and
/// a folder elsewhere asked for after it is answered at once. At most
/// [`MAX_LEFT_BEHIND`] threads are left that way while still at work; past
/// that, a request waits in a single slot, which a newer request takes over,
/// until the thread is free or a thread left behind is done. So however
/// many keys arrive while requests are stuck, no more than three threads
/// are ever on requests, and once one is free only the latest runs. Each
/// answer carries the request it answers, and only the latest request's is
/// handed back.
///
/// No thread starts until the first request, and nothing here waits.
pub struct Latest<Req, Resp> {
    name: String,
    run: LatestRun<Req, Resp>,
    worker: Option<Worker<Asked<Req>, (u64, Resp)>>,
    /// How many requests have been made: the number of the newest.
    asked: u64,
    /// The request the thread is on, with the flag that tells it nobody
    /// wants it any more.
    running: Option<(u64, Arc<AtomicBool>)>,
    /// The latest request made while the thread was busy: it goes next.
    queued: Option<(u64, Req)>,
    /// The request whose answer is wanted.
    wanted: Option<u64>,
    /// The flags of the requests whose threads were left on them. A thread
    /// holds its request's flag until it is done with it, so a flag held
    /// only here is a thread that is done.
    left_behind: Vec<Arc<AtomicBool>>,
}

/// How many threads a [`Latest`] leaves on requests nobody wants any more,
/// while they are still at work, before a new request waits instead of
/// taking a fresh thread (#949).
const MAX_LEFT_BEHIND: usize = 2;

impl<Req: Send + 'static, Resp: Send + 'static> Latest<Req, Resp> {
    /// Do `run` for each request on a thread named `name`. `run` is handed
    /// a flag that is set once nobody wants its answer.
    pub fn new(name: &str, run: impl Fn(Req, &AtomicBool) -> Resp + Send + Sync + 'static) -> Self {
        Self {
            name: name.to_string(),
            run: Arc::new(run),
            worker: None,
            asked: 0,
            running: None,
            queued: None,
            wanted: None,
            left_behind: Vec::new(),
        }
    }

    /// Ask for `req`'s answer in place of any earlier request's. It starts
    /// at once when the thread is free, or on a fresh thread when the
    /// thread can be left behind ([`Self::free_a_thread`]); otherwise it
    /// waits in place of whatever waited before. Fails only when no thread
    /// can be started at all.
    pub fn ask(&mut self, req: Req) -> std::io::Result<()> {
        self.forget();
        // An answer already in says the thread is free.
        let _ = self.collect();
        self.asked += 1;
        let id = self.asked;
        self.wanted = Some(id);
        if !self.free_a_thread() {
            self.queued = Some((id, req));
            return Ok(());
        }
        let started = self.start(id, req);
        if started.is_err() {
            self.wanted = None;
        }
        started
    }

    /// Nothing asked so far is wanted any more: a request still waiting is
    /// dropped, and the thread's request is told so.
    pub fn forget(&mut self) {
        self.wanted = None;
        self.queued = None;
        if let Some((_, unwanted)) = &self.running {
            unwanted.store(true, Ordering::Relaxed);
        }
    }

    /// The latest request's answer once it is in ([`Poll::Done`]), or
    /// [`Poll::Died`] when its work panicked; [`Poll::Pending`] until then,
    /// and when nothing is wanted. Answers to earlier requests are dropped,
    /// and the request waiting goes to the thread once it is free, or to a
    /// fresh one once a thread left behind is done.
    pub fn poll(&mut self) -> Poll<Resp> {
        let landed = self.collect();
        if self.queued.is_some()
            && self.free_a_thread()
            && let Some((id, req)) = self.queued.take()
            && self.start(id, req).is_err()
        {
            self.wanted = None;
            return Poll::Died;
        }
        landed
    }

    /// Whether a request can start now: the thread is free, or it is on a
    /// request nobody wants any more (a newer one is being asked for) and
    /// is left to finish it on its own, so the next request gets a fresh
    /// thread. False, leaving the thread busy, while [`MAX_LEFT_BEHIND`]
    /// threads left before are still at work.
    fn free_a_thread(&mut self) -> bool {
        if self.running.is_none() {
            return true;
        }
        self.left_behind.retain(|flag| Arc::strong_count(flag) > 1);
        if self.left_behind.len() >= MAX_LEFT_BEHIND {
            return false;
        }
        if let Some((_, unwanted)) = self.running.take() {
            self.left_behind.push(unwanted);
        }
        // Its channels close with it: the thread ends once its request is
        // done, and the answer it sends goes nowhere.
        self.worker = None;
        true
    }

    /// Whether no request is at work on the thread or waiting for it, for
    /// a test that must see an answer nobody wants come in and be dropped.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_idle(&self) -> bool {
        self.running.is_none() && self.queued.is_none()
    }

    /// Read what the thread has said, up to the wanted request's answer,
    /// noting when it is free.
    fn collect(&mut self) -> Poll<Resp> {
        let Some(worker) = self.worker.as_mut() else {
            return Poll::Pending;
        };
        loop {
            match worker.poll() {
                WorkerPoll::Answer((id, resp)) => {
                    if self.running.as_ref().is_some_and(|(on, _)| *on == id) {
                        self.running = None;
                    }
                    if self.wanted == Some(id) {
                        self.wanted = None;
                        return Poll::Done(resp);
                    }
                }
                WorkerPoll::Idle => return Poll::Pending,
                // The thread ended, and the request it was on went with it.
                WorkerPoll::Restarted | WorkerPoll::Stopped => {
                    let lost = self.running.take().map(|(id, _)| id);
                    if lost.is_some() && lost == self.wanted {
                        self.wanted = None;
                        return Poll::Died;
                    }
                }
            }
        }
    }

    /// Hand request `id` to the thread, starting one if there is none yet
    /// or it stopped after crashing.
    fn start(&mut self, id: u64, req: Req) -> std::io::Result<()> {
        let worker = match self.worker.as_mut() {
            Some(worker) => {
                if worker.is_stopped() {
                    worker.restart()?;
                }
                worker
            }
            None => {
                let run = Arc::clone(&self.run);
                self.worker.insert(Worker::spawn(
                    &self.name,
                    Start::Now,
                    move |rx: Receiver<Asked<Req>>, tx: Sender<(u64, Resp)>| {
                        for (id, req, unwanted) in rx {
                            let resp = run(req, &unwanted);
                            if tx.send_to_ui((id, resp)).is_err() {
                                return;
                            }
                        }
                    },
                )?)
            }
        };
        let unwanted = Arc::new(AtomicBool::new(false));
        worker.send((id, req, Arc::clone(&unwanted)));
        self.running = Some((id, unwanted));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Poll `job` until it has something other than `Pending` to say.
    fn settle<T>(job: &Job<T>) -> Poll<T> {
        let mut last = Poll::Pending;
        crate::test_budget::await_spawned(Duration::from_secs(1), "the job to settle", || {
            last = job.poll();
            !matches!(last, Poll::Pending)
        });
        last
    }

    /// Every update `stream` sends until it ends or dies, then how it
    /// finished: `true` when it ended.
    fn drain_stream<T>(stream: &mut Stream<T>) -> (Vec<T>, bool) {
        let mut updates = Vec::new();
        let mut ended = None;
        crate::test_budget::await_spawned(Duration::from_secs(1), "the stream to finish", || {
            loop {
                match stream.poll() {
                    StreamPoll::Update(update) => updates.push(update),
                    StreamPoll::Pending => return false,
                    StreamPoll::Ended => ended = Some(true),
                    StreamPoll::Died => ended = Some(false),
                }
                if ended.is_some() {
                    return true;
                }
            }
        });
        (updates, ended.expect("the stream finished"))
    }

    /// Poll `worker` until it has something other than `Idle` to say.
    fn next<Req: Send + 'static, Resp: Send + 'static>(
        worker: &mut Worker<Req, Resp>,
    ) -> WorkerPoll<Resp> {
        let mut last = WorkerPoll::Idle;
        crate::test_budget::await_spawned(Duration::from_secs(1), "the worker to report", || {
            last = worker.poll();
            !matches!(last, WorkerPoll::Idle)
        });
        last
    }

    /// An echo worker whose first `crashes` threads panic on their first
    /// request.
    fn echo_crashing(crashes: usize) -> Worker<u32, u32> {
        let started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Worker::spawn("echo", Start::Now, move |rx, tx| {
            let n = started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            for req in rx {
                if n < crashes {
                    panic!("the worker crashed (on purpose, in a test)");
                }
                let _ = tx.send(req);
            }
        })
        .unwrap()
    }

    /// Job naming, `Start::AfterFirstFrame`, stoppable cancellation, panic
    /// detection (#2562), `Job::finished`, and thread supervision (#2609).
    #[test]
    fn job_lifecycle_naming_cancellation_panic_and_finished() {
        let job = Job::spawn("check-project", Start::Now, || {
            (
                std::thread::current().name().map(String::from),
                on_supervised_thread(),
            )
        })
        .unwrap();
        match settle(&job) {
            Poll::Done((name, supervised)) => {
                assert_eq!(name.as_deref(), Some("check-project"));
                assert!(supervised, "jobs run on supervised threads");
            }
            _ => panic!("the job died"),
        }
        let plain = std::thread::spawn(on_supervised_thread).join().unwrap();
        assert!(!plain, "a plain thread is not supervised");

        // Outside a launch, as under test, a job held for the first frame starts at once.
        let deferred = Job::spawn("after-first-frame", Start::AfterFirstFrame, || 42).unwrap();
        assert!(matches!(settle(&deferred), Poll::Done(42)));

        // Letting go of a stoppable job tells its work; a kept job never hears it.
        let (heard_tx, heard_rx) = std::sync::mpsc::channel();
        let stoppable: Job<()> =
            Job::spawn_stoppable("a-stoppable-job", Start::Now, move |unwanted| {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !unwanted.load(std::sync::atomic::Ordering::Relaxed)
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let _ = heard_tx.send(unwanted.load(std::sync::atomic::Ordering::Relaxed));
            })
            .unwrap();
        assert!(heard_rx.try_recv().is_err(), "a kept job is still wanted");
        drop(stoppable);
        let heard = heard_rx
            .recv_timeout(crate::test_budget::spawn_budget(Duration::from_secs(5)))
            .expect("the work ends");
        assert!(heard, "the work heard it was no longer wanted");

        // #2562: a job whose work panics reads as dead, not as still running.
        let panicking: Job<()> = Job::spawn("a-job-that-panics", Start::Now, || {
            panic!("the work crashed (on purpose, in a test)")
        })
        .unwrap();
        assert!(matches!(settle(&panicking), Poll::Died));

        let finished = Job::finished("done");
        assert!(matches!(finished.poll(), Poll::Done("done")));
        assert!(matches!(finished.poll(), Poll::Died));
    }

    /// Stream update ordering, thread naming, supervision (#2609), panic death
    /// after buffered updates, and the `Stream::running` test helper.
    #[test]
    fn stream_ordering_naming_panic_and_running_helper() {
        let mut stream = Stream::spawn("croft-update", Start::Now, |sink| {
            sink.send(Some((
                std::thread::current().name().map(String::from),
                on_supervised_thread(),
            )));
            sink.send(None);
        })
        .unwrap();
        let (updates, ended) = drain_stream(&mut stream);
        assert_eq!(
            updates,
            [Some((Some(String::from("croft-update")), true)), None]
        );
        assert!(ended, "the stream ended");

        let mut panicking: Stream<u32> =
            Stream::spawn("a-stream-that-panics", Start::Now, |sink| {
                sink.send(1);
                panic!("the work crashed (on purpose, in a test)")
            })
            .unwrap();
        let (updates, ended) = drain_stream(&mut panicking);
        assert_eq!(updates, [1]);
        assert!(!ended, "the stream died");

        let mut running = Stream::running([1, 2]);
        assert!(matches!(running.poll(), StreamPoll::Update(1)));
        assert!(matches!(running.poll(), StreamPoll::Update(2)));
        assert!(matches!(running.poll(), StreamPoll::Pending));
    }

    /// #2605: a stream whose work crashed reads as dead while a helper
    /// thread of the work's own still holds a clone of its sink.
    #[test]
    fn a_stream_whose_work_crashed_reads_as_dead_while_a_helper_holds_its_sink() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let mut stream: Stream<u32> = Stream::spawn("a-stream-with-a-helper", Start::Now, |sink| {
            let helper = sink.clone();
            std::thread::spawn(move || {
                let _ = release_rx.recv();
                helper.send(2);
            });
            sink.send(1);
            panic!("the work crashed (on purpose, in a test)")
        })
        .unwrap();
        let (updates, ended) = drain_stream(&mut stream);
        assert_eq!(updates, [1]);
        assert!(!ended, "the stream died, its helper still running");
        let _ = release_tx.send(());
    }

    /// Worker naming, supervision (#2609), crash restart and stop throttling
    /// (#2589), and `restart_if_down` on an unpolled death (#2600).
    #[test]
    fn worker_naming_crash_recovery_stop_and_restart_if_down() {
        let mut named: Worker<(), (Option<String>, bool)> =
            Worker::spawn("git-status", Start::Now, |rx, tx| {
                for () in rx {
                    let _ = tx.send((
                        std::thread::current().name().map(String::from),
                        on_supervised_thread(),
                    ));
                }
            })
            .unwrap();
        named.send(());
        match next(&mut named) {
            WorkerPoll::Answer((name, supervised)) => {
                assert_eq!(name.as_deref(), Some("git-status"));
                assert!(supervised, "workers run on supervised threads");
            }
            other => panic!("got {other:?}"),
        }

        // #2589: a single crash restarts once and answers subsequent requests.
        let mut once = echo_crashing(1);
        once.send(1);
        assert!(matches!(next(&mut once), WorkerPoll::Restarted));
        once.send(2);
        assert!(matches!(next(&mut once), WorkerPoll::Answer(2)));

        // #2589: a second crash within the restart window stops until explicitly restarted.
        let mut twice = echo_crashing(2);
        twice.send(1);
        assert!(matches!(next(&mut twice), WorkerPoll::Restarted));
        twice.send(2);
        assert!(matches!(next(&mut twice), WorkerPoll::Stopped));
        assert!(twice.is_stopped());
        assert!(matches!(twice.poll(), WorkerPoll::Idle), "it says so once");
        assert!(twice.is_stopped(), "and stays stopped");
        twice.restart().unwrap();
        twice.send(3);
        assert!(matches!(next(&mut twice), WorkerPoll::Answer(3)));

        // #2600: a worker whose thread ended where no poll saw it restarts on request;
        // a running one is left alone.
        let mut unpolled = echo_crashing(1);
        assert!(
            !unpolled.restart_if_down().unwrap(),
            "a running worker is left be"
        );
        unpolled.send(1);
        crate::test_budget::await_spawned(Duration::from_secs(1), "the thread to end", || {
            unpolled.has_ended()
        });
        assert!(unpolled.restart_if_down().unwrap());
        unpolled.send(2);
        assert!(matches!(next(&mut unpolled), WorkerPoll::Answer(2)));
    }

    /// #2592: a thread that hands a sender to a thread of its own and then
    /// crashes is seen to have ended while that sender is still held, as
    /// the test runner's reader of a runner's error output holds one.
    #[test]
    fn a_worker_whose_thread_crashed_while_its_helper_holds_a_sender_is_started_again() {
        let (let_go, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(Some(held));
        let started = std::sync::atomic::AtomicUsize::new(0);
        let mut worker: Worker<u32, u32> = Worker::spawn("helper", Start::Now, move |rx, tx| {
            if started.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let helper_tx = tx.clone();
                let held = held.lock().unwrap().take().unwrap();
                std::thread::spawn(move || {
                    let _ = held.recv();
                    drop(helper_tx);
                });
                let _ = rx.recv();
                panic!("the worker crashed (on purpose, in a test)");
            }
            while let Ok(n) = rx.recv() {
                let _ = tx.send(n);
            }
        })
        .unwrap();
        worker.send(1);
        assert!(
            matches!(next(&mut worker), WorkerPoll::Restarted),
            "its end is seen while the helper still holds a sender"
        );
        worker.send(2);
        assert!(matches!(next(&mut worker), WorkerPoll::Answer(2)));
        let _ = let_go.send(());
    }

    /// Poll `latest` until it has something other than `Pending` to say.
    fn settle_latest<Req: Send + 'static, Resp: Send + 'static>(
        latest: &mut Latest<Req, Resp>,
    ) -> Poll<Resp> {
        let mut last = Poll::Pending;
        crate::test_budget::await_spawned(Duration::from_secs(1), "the answer to land", || {
            last = latest.poll();
            !matches!(last, Poll::Pending)
        });
        last
    }

    /// A [`Latest`] whose requests below 100 name folders on a mount that
    /// does not answer (#949 review): each request says what it was and on
    /// which thread it runs, and one on the mount waits until the test lets
    /// it go, then says whether it had heard nobody wants its answer. The
    /// most requests ever at work at once is kept.
    struct StuckMount {
        latest: Latest<u32, u32>,
        asked: Receiver<(u32, std::thread::ThreadId)>,
        heard: Receiver<(u32, bool)>,
        go: Sender<()>,
        most_at_work: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl StuckMount {
        fn new() -> Self {
            use std::sync::atomic::AtomicUsize;
            let (asked_tx, asked) = std::sync::mpsc::channel();
            let (heard_tx, heard) = std::sync::mpsc::channel();
            let (go, let_go) = std::sync::mpsc::channel::<()>();
            let let_go = std::sync::Mutex::new(let_go);
            let at_work = AtomicUsize::new(0);
            let most_at_work = Arc::new(AtomicUsize::new(0));
            let most = Arc::clone(&most_at_work);
            let latest = Latest::new("stuck-mount", move |n: u32, unwanted: &AtomicBool| {
                let now = at_work.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                let _ = asked_tx.send((n, std::thread::current().id()));
                if n < 100 {
                    let _ = let_go.lock().unwrap().recv();
                    let _ = heard_tx.send((n, unwanted.load(Ordering::Relaxed)));
                }
                at_work.fetch_sub(1, Ordering::SeqCst);
                n
            });
            Self {
                latest,
                asked,
                heard,
                go,
                most_at_work,
            }
        }

        fn budget() -> Duration {
            crate::test_budget::spawn_budget(Duration::from_secs(1))
        }

        /// The request the work was handed next, and its thread.
        fn next_asked(&self) -> (u32, std::thread::ThreadId) {
            self.asked
                .recv_timeout(Self::budget())
                .expect("the work was handed a request")
        }

        /// Let the mount answer one request stuck on it: which, and whether
        /// it had heard by then that nobody wants its answer.
        fn answer(&self) -> (u32, bool) {
            self.go.send(()).unwrap();
            self.heard
                .recv_timeout(Self::budget())
                .expect("the work goes on once the mount answers")
        }
    }

    /// #949 review: a request made after the one a [`Latest`]'s thread is
    /// stuck on was let go of (Esc on a folder on a mount that does not
    /// answer) is answered at once, on a fresh thread, with the mount still
    /// stuck. The stuck request's answer, once it comes, is dropped.
    #[test]
    fn a_latest_stuck_on_a_request_let_go_answers_the_next_on_a_fresh_thread() {
        let mut mount = StuckMount::new();
        mount.latest.ask(1).unwrap();
        let (_, stuck) = mount.next_asked();
        mount.latest.forget();

        mount.latest.ask(100).unwrap();
        assert!(
            matches!(settle_latest(&mut mount.latest), Poll::Done(100)),
            "answered without waiting for the mount"
        );
        let (local, fresh) = mount.next_asked();
        assert_eq!(local, 100);
        assert_ne!(fresh, stuck, "on a thread of its own");

        assert_eq!(mount.answer(), (1, true), "the stuck request was told");
        mount.latest.ask(101).unwrap();
        assert!(
            matches!(settle_latest(&mut mount.latest), Poll::Done(101)),
            "the stuck request's answer is dropped"
        );
        assert_eq!(mount.next_asked().0, 101);
    }

    /// #949 review: however many requests follow ones stuck on a mount that
    /// does not answer, a [`Latest`] leaves at most two threads behind on
    /// them. Past that the newest request waits, and the ones it replaced
    /// never run; once a stuck request is done, only the newest runs and is
    /// answered. No more than three requests are ever at work at once.
    #[test]
    fn a_latest_leaves_at_most_two_threads_behind_then_runs_only_the_newest() {
        let mut mount = StuckMount::new();
        for n in 1..=20 {
            mount.latest.ask(n).unwrap();
            assert!(matches!(mount.latest.poll(), Poll::Pending));
        }
        mount.latest.ask(150).unwrap();
        assert!(matches!(mount.latest.poll(), Poll::Pending));

        let mut started = std::collections::HashSet::new();
        let mut threads = std::collections::HashSet::new();
        for _ in 0..3 {
            let (n, thread) = mount.next_asked();
            started.insert(n);
            threads.insert(thread);
        }
        assert_eq!(
            started,
            std::collections::HashSet::from([1, 2, 3]),
            "two fresh threads, no more"
        );
        assert_eq!(threads.len(), 3, "each on a thread of its own");
        assert!(
            mount.latest.queued.as_ref().is_some_and(|(_, n)| *n == 150),
            "the newest waits"
        );

        let (done, told) = mount.answer();
        assert!(started.contains(&done) && told, "it was told");
        assert!(
            matches!(settle_latest(&mut mount.latest), Poll::Done(150)),
            "the newest runs once a stuck request is done"
        );
        assert_eq!(mount.next_asked().0, 150);
        for _ in 0..2 {
            let (n, told) = mount.answer();
            assert!(started.contains(&n) && told);
        }
        assert!(mount.asked.try_recv().is_err(), "nothing else ran");
        assert!(mount.most_at_work.load(Ordering::SeqCst) <= 3);
    }

    /// A [`Latest`] request whose work panicked reads as dead, and the
    /// next request is answered on a fresh thread.
    #[test]
    fn a_latest_request_whose_work_panicked_reads_as_dead() {
        let mut latest = Latest::new("echo-latest", |n: u32, _: &AtomicBool| {
            assert!(n != 0, "the work panicked (on purpose, in a test)");
            n
        });
        latest.ask(0).unwrap();
        assert!(matches!(settle_latest(&mut latest), Poll::Died));
        latest.ask(5).unwrap();
        assert!(matches!(settle_latest(&mut latest), Poll::Done(5)));
    }
}

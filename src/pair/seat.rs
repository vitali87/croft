//! Seating the pilot: connecting the collab seat, the claude and local-endpoint seats and
//! their threads, what a turn's end reports, and tearing a seat down.

use super::*;

/// Kill the claude child when the pilot unwinds, however it unwinds.
pub(super) struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the reader thread reports at each turn's `result` event.
pub(crate) struct TurnEnd {
    pub(crate) is_error: bool,
    /// The turn was cancelled by a participant (the interrupt surfaces as
    /// an error result; the driver names the real cause instead).
    pub(crate) cancelled: bool,
    pub(crate) text: String,
}

/// Connect the pilot's collab seat, retrying briefly (the dispatch just
/// ensured the relay, but its accept loop may still be coming up).
pub(super) fn connect_session(socket: &Path, name: &str) -> Result<CollabSession> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(ch) = CollabChannel::connect(socket, CollabRole::Guest) {
            return Ok(CollabSession::new(ch, name.to_string()));
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "collab relay never came up at {}",
            socket.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A seated pilot: the transport's threads over shared state. Both drivers
/// — the debug REPL ([`run_pilot`]) and the in-process
/// [`crate::pair_host::PairHost`] — run on top of this.
pub(crate) struct Pilot {
    pub(crate) state: Arc<Mutex<PairState>>,
    pub(crate) sink: TurnSink,
    pub(crate) turn_rx: Receiver<TurnEnd>,
    stop: Arc<AtomicBool>,
    transport: Transport,
}

/// The per-backend half of a seated pilot: what owns the conversation and
/// which threads to reap at shutdown.
pub(super) enum Transport {
    /// The claude CLI child: a persistent stream-json conversation over its
    /// stdio, read by a dedicated thread.
    Claude {
        guard: ChildGuard,
        reader: std::thread::JoinHandle<()>,
        pump: std::thread::JoinHandle<()>,
    },
    /// A local Anthropic-compatible endpoint: no child; a detached worker
    /// drains the queued turn bodies through one HTTP stream each and exits
    /// when the queue closes (shutdown never joins it — a mid-stream read
    /// can take minutes).
    Local { pump: std::thread::JoinHandle<()> },
}

impl Pilot {
    /// Test seam: the claude child's process id (a local seat has none).
    #[cfg(test)]
    pub(crate) fn child_id(&self) -> Option<u32> {
        match &self.transport {
            Transport::Claude { guard, .. } => Some(guard.0.id()),
            Transport::Local { .. } => None,
        }
    }

    /// The conversation is gone (claude's stdout hit EOF). A local seat has
    /// no child to lose: endpoint failures surface per turn instead.
    pub(crate) fn reader_finished(&self) -> bool {
        match &self.transport {
            Transport::Claude { reader, .. } => reader.is_finished(),
            Transport::Local { .. } => false,
        }
    }

    /// Invalidate queued turns and future commits immediately, without
    /// waiting for a relay write or a history flush on the UI thread.
    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut state) = self.state.try_lock() {
            state.cancelled = true;
        }
    }

    /// Drain any in-flight history commit and roll back before a replacement
    /// can take the seat. Both operations can block and belong on the worker.
    pub(crate) fn retire(&self) {
        history::retire(&self.stop);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.cancelled = true;
        revert_region(&mut st);
    }

    /// Tear the seat down: leave no stream badge behind, hang up, then reap.
    /// Claude: the real CLI does not reliably exit on stdin EOF (MCP
    /// teardown lingers), and the reader joins only when claude's stdout
    /// closes — so the polite exit gets a short grace before the kill. The
    /// caller's exit must never hinge on a child's manners. Local: closing
    /// the turn queue ends the worker after its current stream; it is
    /// detached, not joined, because a mid-stream HTTP read can take minutes
    /// — the armed `cancelled` flag guarantees it applies nothing more.
    pub(crate) fn shutdown(self) {
        self.retire();
        self.shutdown_retired();
    }

    pub(crate) fn shutdown_retired(self) {
        let Pilot {
            state: _,
            sink,
            turn_rx: _,
            stop: _,
            transport,
        } = self;
        match transport {
            Transport::Claude {
                mut guard,
                reader,
                pump,
            } => {
                if let TurnSink::Claude(writer) = &sink {
                    writer.lock().unwrap().take(); // EOF asks claude to end
                }
                let grace = Instant::now() + Duration::from_secs(2);
                loop {
                    match guard.0.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < grace => {
                            std::thread::sleep(Duration::from_millis(50))
                        }
                        _ => {
                            let _ = guard.0.kill();
                            break;
                        }
                    }
                }
                let _ = pump.join();
                let _ = reader.join();
            }
            Transport::Local { pump } => {
                drop(sink); // closes the turn queue; the worker exits after its stream
                let _ = pump.join();
            }
        }
    }
}

/// Connect the collab seat, spawn the claude child, and start the reader,
/// stderr, and pump threads. `events` seats the pilot inside croft (its
/// voice becomes [`crate::pair_host::PairEvent`]s); None keeps stdio.
pub(crate) fn seat_pilot(
    socket: &Path,
    name: &str,
    mut cmd: Command,
    events: Option<Sender<crate::pair_host::PairEvent>>,
) -> Result<Pilot> {
    let session = connect_session(socket, name)?;
    let state = Arc::new(Mutex::new(PairState::new(session, events.clone())));

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Own session, same reasoning as the MCP transport: a sidecar must never
    // touch croft's controlling tty; everything rides the piped stdio.
    //
    // SAFETY: `setsid` is async-signal-safe and the only call in the hook.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("spawning the claude CLI")?;
    let child_stdin = child.stdin.take().context("claude stdin missing")?;
    let child_stdout = child.stdout.take().context("claude stdout missing")?;
    let child_stderr = child.stderr.take().context("claude stderr missing")?;
    let guard = ChildGuard(child);
    let sink = TurnSink::Claude(Arc::new(Mutex::new(Some(child_stdin))));

    let stop = Arc::new(AtomicBool::new(false));
    let (turn_tx, turn_rx) = std::sync::mpsc::channel::<TurnEnd>();

    // Reader: claude's stdout events through the fence machine.
    let reader = {
        let state = Arc::clone(&state);
        std::thread::spawn(move || {
            let mut fence = FenceMachine::new();
            let mut decoder = crate::mcp::transport::LineDecoder::new();
            let mut stdout = child_stdout;
            let mut buf = [0u8; 8192];
            loop {
                let n = match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                decoder.feed(&buf[..n]);
                while let Some(msg) = decoder.next_message() {
                    handle_claude_event(&state, &mut fence, &msg, &turn_tx);
                }
            }
        })
    };

    // Stderr tee, same as the DAP transport: claude's diagnostics reach the
    // driver without touching the protocol stream.
    {
        let events = events.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(child_stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    // Seated, claude's stderr chatter (MCP startup and the
                    // like) is a diagnostic for the OUTPUT channel — as a
                    // Commentary event it was anchored into the user's file
                    // as one of the navigator's own comment boxes.
                    Ok(_) => match &events {
                        Some(_) => {
                            crate::output::push(
                                "Navigator",
                                crate::output::OutputLevel::Info,
                                &format!("[claude] {}", line.trim_end()),
                            );
                        }
                        None => eprint!("[claude] {line}"),
                    },
                }
            }
        });
    }

    // Pump: remote spans shift the streamed region; StreamCancel cancels.
    let pump = {
        let state = Arc::clone(&state);
        let sink = sink.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let req_id = AtomicU64::new(0);
            while !stop.load(Ordering::Relaxed) {
                pump_session(&state, &sink, &req_id);
                std::thread::sleep(Duration::from_millis(25));
            }
        })
    };

    Ok(Pilot {
        state,
        sink,
        turn_rx,
        stop,
        transport: Transport::Claude {
            guard,
            reader,
            pump,
        },
    })
}

/// Seat the pilot on a local Anthropic-compatible endpoint: the same collab
/// guest seat and pump as the claude transport, but no child — a worker
/// owns the conversation (the endpoint is stateless) and runs one blocking
/// [`local::stream_turn`] per queued turn body.
pub(crate) fn seat_local(
    socket: &Path,
    history: Option<PathBuf>,
    name: &str,
    base_url: &str,
    context: Option<usize>,
    model: &str,
    events: Option<Sender<crate::pair_host::PairEvent>>,
) -> Result<Pilot> {
    let session = connect_session(socket, name)?;
    let state = Arc::new(Mutex::new(PairState::new(session, events)));
    let stop = Arc::new(AtomicBool::new(false));
    let (turns_tx, turns_rx) = std::sync::mpsc::channel::<(String, crate::session::PairTuning)>();
    let (end_tx, turn_rx) = std::sync::mpsc::channel::<TurnEnd>();
    let sink = TurnSink::Local(turns_tx);

    // Detached worker: owns the conversation, exits when the queue closes.
    {
        let state = Arc::clone(&state);
        let stop = Arc::clone(&stop);
        let (base_url, model) = (base_url.to_string(), model.to_string());
        let system = system_prompt(&Provider::Local {
            base_url: base_url.clone(),
            context,
        })
        .into_owned();
        std::thread::spawn(move || {
            let mut messages: Vec<Value> = history
                .as_deref()
                .map(history::load_local)
                .unwrap_or_default();
            // No fit here: a window can only be fitted with the new user
            // turn in place, or a trim could leave an assistant reply
            // without its question at the head of the conversation.
            while let Ok((body, tuning)) = turns_rx.recv() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                local::configure(&tuning);
                messages.push(json!({ "role": "user", "content": body }));
                // One reserve per turn, read once: the fit and the reply
                // ceiling must agree even if the tuning is rewritten between.
                // Keep an explicit seat limit. Otherwise use the selected
                // model's advertised window, including after a restart.
                let context = context.or_else(|| {
                    super::models::lookup(&base_url, &model)
                        .and_then(|info| info.context)
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n > 0)
                });
                let reserve =
                    context.map(|l| context::reserve(l, local::reply_cap(&base_url, &model)));
                if let Some(limit) = context {
                    // Fit a copy: a turn that cannot fit even alone is refused
                    // and must leave the saved conversation as it was.
                    let mut fitted = messages.clone();
                    let verdict = context::fit(&system, &mut fitted, limit, reserve.unwrap_or(0));
                    if !matches!(verdict, context::Fit::TooBig { .. }) {
                        messages = fitted;
                    }
                    match verdict {
                        context::Fit::TooBig { used } => {
                            messages.pop();
                            local::refuse_turn(
                                &state,
                                &end_tx,
                                context::too_big_message(used, limit),
                            );
                            continue;
                        }
                        context::Fit::Trimmed { dropped, used } => diag(
                            &state,
                            crate::output::OutputLevel::Info,
                            &format!(
                                "[pair] context: dropped {dropped} old message(s) to stay within \
                                 {limit} tokens (now ~{used})"
                            ),
                        ),
                        context::Fit::Ok { used } if used * 5 >= limit * 4 => diag(
                            &state,
                            crate::output::OutputLevel::Warn,
                            &format!(
                                "[pair] context is {}% full (~{used}/{limit} tokens)",
                                used * 100 / limit
                            ),
                        ),
                        context::Fit::Ok { .. } => {}
                    }
                }
                // The reply may not outgrow what the window has left after
                // the prompt (an explicit larger cap is lowered to this,
                // never raised).
                let ceiling = match (context, reserve) {
                    (Some(l), Some(r)) => {
                        let used = context::estimate(&system, &messages);
                        (context::reply_room(l, used, r) as u64).max(1)
                    }
                    _ => u64::MAX,
                };
                // The turn reports its end here first: the history is
                // committed BEFORE the host hears "done", so a REPL that
                // exits right after the last turn cannot beat the save.
                let asked_at = messages.len().saturating_sub(1);
                let (inner_tx, inner_rx) = std::sync::mpsc::channel::<TurnEnd>();
                local::stream_turn_capped(
                    &base_url,
                    &model,
                    &system,
                    &mut messages,
                    &state,
                    &inner_tx,
                    ceiling,
                );
                let ends: Vec<TurnEnd> = inner_rx.try_iter().collect();
                // A cancelled turn is not a completed exchange: the ask and
                // whatever the endpoint still streamed back are dropped, so a
                // later run never sends them to the model again.
                if ends.iter().any(|e| e.cancelled) {
                    messages.truncate(asked_at);
                }
                // A seat retired mid-request (toggled off, maybe on again)
                // must not overwrite what its replacement has saved since.
                if let Some(h) = &history {
                    history::save_local_unless_retired(h, &messages, &stop);
                }
                for end in ends {
                    let _ = end_tx.send(end);
                }
            }
        });
    }

    // Pump: remote spans shift the streamed region; StreamCancel reverts
    // (no interrupt to deliver — the local stream just stops applying).
    let pump = {
        let state = Arc::clone(&state);
        let sink = sink.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let req_id = AtomicU64::new(0);
            while !stop.load(Ordering::Relaxed) {
                pump_session(&state, &sink, &req_id);
                std::thread::sleep(Duration::from_millis(25));
            }
        })
    };

    Ok(Pilot {
        state,
        sink,
        turn_rx,
        stop,
        transport: Transport::Local { pump },
    })
}
